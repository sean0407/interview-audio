//! From what the devices hand over to one stream of 48 kHz mono a side, all on
//! one timeline. Nothing here knows a device or an operating system: that is in
//! `mac` and `win`, which read the system's buffers with [`decode`] and send
//! them on as [`Caught`].
//!
//! Times are seconds on the computer's own clock (the host clock on a Mac), the
//! same for all devices. A device's own clock may run a little fast or slow:
//! where its sound belongs is told by the time of each packet, not by how many
//! samples came before.
//!
//! Reading the buffers and the resampler's filter are from OpenIV (MIT OR
//! Apache-2.0), which derives from rec-rs.

use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender};
use std::thread::sleep;
use std::time::Duration;

use crate::{Fed, Result, Span, Why};

pub(crate) mod kept;
#[cfg(test)]
mod tests;

pub(crate) const RATE: f64 = 48000.0;
/// 20 ms, as `Session` takes it.
pub(crate) const FRAME: usize = 960;
/// Sound of a side that hasn't come this many seconds after its time counts as
/// silence, so that the other side goes on and sentences get settled: some
/// devices hand over nothing while it is quiet.
pub(crate) const WAIT: f64 = 0.5;
/// At most this many seconds are held for a side, whatever comes in.
pub(crate) const KEEP: f64 = 10.0;

/// A packet this many seconds beside its time is not from an uneven clock:
/// something is missing, or came twice.
const JUMP: f64 = 0.02;
/// A clock that is off by this much is put right, by fading over from one place
/// to the other: too little for the words to suffer.
const SLIP: f64 = 0.0005;
/// Seconds over which the unevenness of the packets' times is evened out.
const EVEN: f64 = 2.0;
/// Any other rate is a mistake.
pub(crate) const RATES: std::ops::RangeInclusive<f64> = 4000.0..=768000.0;
/// No sound is from so many seconds later than now: its time is wrong.
const FUTURE: f64 = 1.0;
/// Sound from so many seconds before the last is no uneven packet: the time of
/// that one was wrong, or another device has another.
const BACK: f64 = 0.25;
/// How often `run` looks whether it is to end.
const TICK: Duration = Duration::from_millis(10);
/// Packets that `run` takes before it hands on what is ready.
const AT_ONCE: usize = 1000;

/// How the samples in a system buffer are laid out (LPCM, little-endian).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layout {
    pub float: bool,
    /// 32 or 64 for `float`, else 16, 24 (packed) or 32.
    pub bits: u32,
    pub channels: usize,
    /// A buffer for each channel, instead of all in one.
    pub planar: bool,
}

/// `frames` samples of mono: the mean of the first two channels, as OpenIV does
/// it. None for a layout it can't read; what a buffer is short of is silence.
pub(crate) fn decode(layout: Layout, buffers: &[&[u8]], frames: usize) -> Option<Vec<f32>> {
    let Layout { float, bits, channels, planar } = layout;
    let read: fn(&[u8]) -> f32 = match (float, bits) {
        (true, 32) => |b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        (true, 64) => |b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32,
        (false, 16) => |b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
        (false, 24) => |b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8388608.0,
        (false, 32) => |b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2147483648.0,
        _ => return None,
    };
    if channels == 0 {
        return None;
    }
    let size = bits as usize / 8;
    let sample = |buffer: usize, i: usize| buffers.get(buffer).and_then(|b| b.get(i * size..(i + 1) * size)).map_or(0.0, read);
    let mono = |i| match (channels, planar) {
        (1, _) => sample(0, i),
        // One of the two is missing: the other says it all.
        (_, true) if buffers.len() < 2 => sample(0, i),
        (_, true) => (sample(0, i) + sample(1, i)) / 2.0,
        _ => (sample(0, i * channels) + sample(0, i * channels + 1)) / 2.0,
    };
    Some((0..frames).map(mono).collect())
}

/// What a device hands over at once.
#[derive(Clone, Debug)]
pub(crate) struct Packet {
    /// When its first sample was heard.
    pub at: f64,
    /// Samples a second, as the device calls it.
    pub rate: f64,
    pub samples: Vec<f32>,
}

/// The largest sample, 0 to 1; one that is no number is silence.
pub(crate) fn peak(samples: &[f32]) -> f32 {
    samples.iter().filter(|v| v.is_finite()).fold(0.0, |m, v| v.abs().max(m)).min(1.0)
}

// ---- the rate ----

/// Taps on each side of a resampled sample.
const HALF_TAPS: f64 = 24.0;
/// Places between two samples for which the filter is worked out beforehand;
/// between them a straight line is close enough.
const PLACES: usize = 512;

fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    for k in 1..32 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
    }
    sum
}

/// From one rate to 48 kHz: a Kaiser-windowed sinc, low-passed below the lower
/// of both Nyquist rates. OpenIV works the filter out for each sample; here it
/// is in a table.
struct Resampler {
    /// Input samples for one of the output.
    step: f64,
    /// Input samples that are used on each side of an output sample.
    reach: usize,
    /// `PLACES` + 1 rows of 2 * `reach` taps.
    table: Vec<f32>,
    /// Input that is still needed; the next output sample is at `pos` in it.
    hist: Vec<f32>,
    pos: f64,
}

impl Resampler {
    fn new(from: f64) -> Resampler {
        // Cutoff (cycles per input sample).
        let fc = 0.5 * (RATE / from).min(1.0) * 0.94;
        let h = HALF_TAPS / (2.0 * fc).min(1.0);
        let reach = h.ceil() as usize;
        let beta = 8.0;
        let mut table = Vec::with_capacity((PLACES + 1) * 2 * reach);
        for place in 0..=PLACES {
            let at = place as f64 / PLACES as f64;
            let tap = |j: usize| {
                let x = j as f64 - (reach - 1) as f64 - at;
                if x.abs() >= h {
                    return 0.0;
                }
                let arg = std::f64::consts::PI * 2.0 * fc * x;
                let sinc = if arg.abs() < 1e-12 { 1.0 } else { arg.sin() / arg };
                sinc * bessel_i0(beta * (1.0 - (x / h).powi(2)).max(0.0).sqrt())
            };
            let row: Vec<f64> = (0..2 * reach).map(tap).collect();
            // A level stays as it is, wherever between two samples.
            let sum: f64 = row.iter().sum();
            table.extend(row.iter().map(|v| (v / sum) as f32));
        }
        Resampler { step: from / RATE, reach, table, hist: vec![0.0; reach], pos: reach as f64 }
    }

    /// Something else begins: the first output is `pos` samples after the first
    /// one that comes.
    fn restart(&mut self, pos: f64) {
        self.hist.clear();
        self.hist.resize(self.reach, 0.0);
        self.pos = self.reach as f64 + pos;
    }

    fn push(&mut self, samples: &[f32]) -> Vec<f32> {
        self.hist.extend_from_slice(samples);
        let (taps, mut out) = (2 * self.reach, Vec::with_capacity((samples.len() as f64 / self.step) as usize + 2));
        loop {
            let c = self.pos as usize;
            let first = c + 1 - self.reach;
            let Some(heard) = self.hist.get(first..first + taps) else { break };
            let place = (self.pos - c as f64) * PLACES as f64;
            let row = (place as usize).min(PLACES - 1);
            let (part, row) = ((place - row as f64) as f32, row * taps);
            let (a, b) = (&self.table[row..row + taps], &self.table[row + taps..row + 2 * taps]);
            out.push(heard.iter().zip(a.iter().zip(b)).map(|(s, (a, b))| s * (a + (b - a) * part)).sum());
            self.pos += self.step;
        }
        let used = (self.pos as usize + 1 - self.reach).min(self.hist.len());
        self.hist.drain(..used);
        self.pos -= used as f64;
        out
    }

    /// Nothing more comes: what still waits for what is after it.
    fn rest(&mut self) -> Vec<f32> {
        let left = self.hist.len() as f64 - self.pos;
        let mut out = self.push(&vec![0.0; self.reach + 1]);
        out.truncate((left / self.step).ceil().max(0.0) as usize);
        out
    }
}

// ---- the time ----

/// A device whose packets follow each other.
struct Stream {
    rate: f64,
    /// None at 48 kHz.
    resampler: Option<Resampler>,
    /// When the next packet should be heard, in seconds of the timeline, going
    /// by the samples so far.
    next: f64,
    /// Where its next sample goes.
    to: i64,
    /// How much later than that the packets really are, evened out.
    late: f64,
}

/// One side's sound from `Timeline::pulled` on. NaN where there is none.
#[derive(Default)]
struct Side {
    ready: VecDeque<f32>,
    stream: Option<Stream>,
    ended: bool,
    /// How loud it was has been told up to there, in seconds.
    told: f64,
}

/// Told how loud a moment of a side was.
type Tell = Box<dyn FnMut(usize, Span, f32)>;

/// Puts the packets of one or two sides where they belong.
pub(crate) struct Timeline {
    t0: f64,
    sides: Vec<Side>,
    /// Samples that were handed on, of each side.
    pulled: i64,
    lost: f64,
    /// The side whose sound no device has: the app hands it over.
    fed: Option<(usize, Fed)>,
    tell: Option<Tell>,
    /// The devices' clock when the last packet was taken.
    now: f64,
}

/// `s` made longer by `slip` samples, or shorter, without a break: it begins as
/// `s` does, ends as `s` does, and fades over in between.
pub(crate) fn slipped(s: &[f32], slip: i64) -> Vec<f32> {
    let by = slip.unsigned_abs() as usize;
    let (len, both) = (s.len(), s.len().saturating_sub(by));
    let fade = |i: usize, a: f32, b: f32| a + (b - a) * (i as f32 / both.max(1) as f32);
    if slip < 0 {
        return (0..both).map(|i| fade(i, s[i], s[i + by])).collect();
    }
    let longer = |i| match i {
        i if i < by => s[i],
        i if i >= len => s[i - by],
        i => fade(i - by, s[i], s[i - by]),
    };
    (0..len + by).map(longer).collect()
}

impl Timeline {
    /// Its first sample is at `t0`; sound from before that is left out.
    pub fn new(t0: f64, sides: usize) -> Timeline {
        Timeline { t0, sides: (0..sides).map(|_| Side::default()).collect(), pulled: 0, lost: 0.0, fed: None, tell: None, now: f64::INFINITY }
    }

    /// `side` is what the app hands over; `run` takes it, nothing is pushed.
    pub fn feed(mut self, side: usize, fed: Fed) -> Timeline {
        self.fed = Some((side, fed));
        self
    }

    /// Tells how loud every side is as soon as its sound is here: `pull` may
    /// wait for the other one.
    pub fn tell(mut self, tell: impl FnMut(usize, Span, f32) + 'static) -> Timeline {
        self.tell = Some(Box::new(tell));
        self
    }

    /// Never fails: a packet whose time or rate makes no sense mustn't harm
    /// what comes after it. At 48 kHz the samples stay as they are, but for a
    /// clock that has to be put right.
    pub fn push(&mut self, side: usize, packet: Packet) {
        let Packet { at, rate, mut samples } = packet;
        let at = at - self.t0;
        if samples.is_empty() || !at.is_finite() || !RATES.contains(&rate) || self.sides.get(side).is_none_or(|s| s.ended) {
            return;
        }
        let (secs, from) = (samples.len() as f64 / rate, self.pulled as f64 / RATE);
        if at + secs < from {
            // Its time is over.
            return;
        }
        if at >= from + KEEP {
            self.lost += secs;
            return;
        }
        for v in samples.iter_mut().filter(|v| !v.is_finite()) {
            *v = 0.0;
        }
        self.loud(side, at, rate, &samples);

        let follows = self.sides[side].stream.as_ref().is_some_and(|s| s.rate == rate && (at - s.next).abs() < JUMP);
        if !follows {
            self.begin(side, at, rate);
        }
        let Some(stream) = &mut self.sides[side].stream else { return };
        stream.late += (at - stream.next - stream.late) * (1.0 - (-secs / EVEN).exp());
        stream.next += secs;
        let mut out = match &mut stream.resampler {
            Some(r) => r.push(&samples),
            None => samples,
        };
        if stream.late.abs() > SLIP {
            // As much as this packet can take.
            let most = out.len() as i64 / 4;
            let slip = ((stream.late * RATE).round() as i64).clamp(-most, most);
            if slip != 0 {
                out = slipped(&out, slip);
                stream.late -= slip as f64 / RATE;
                stream.next += slip as f64 / RATE;
            }
        }
        let to = stream.to;
        stream.to += out.len() as i64;
        self.put(side, to, &out);
    }

    /// Says how loud `samples` from `at` on are, 20 ms at a time. Packets aren't
    /// quite on time: what was told already isn't told again. One whose time
    /// jumps must not keep the next ones from being told.
    fn loud(&mut self, side: usize, at: f64, rate: f64, samples: &[f32]) {
        let (Some(tell), Some(s)) = (&mut self.tell, self.sides.get_mut(side)) else { return };
        let some = ((rate * FRAME as f64 / RATE) as usize).max(1);
        for (i, piece) in samples.chunks(some).enumerate() {
            let start = at + (i * some) as f64 / rate;
            if start > self.now - self.t0 + FUTURE {
                return;
            }
            if start < s.told - BACK {
                s.told = start.max(0.0);
            }
            let span = Span { start: start.max(s.told), end: start + piece.len() as f64 / rate };
            if span.end > span.start {
                s.told = span.end;
                tell(side, span, peak(piece));
            }
        }
    }

    /// What the app handed over, up to `now`: the rest isn't heard yet. Where it
    /// can't hand over anything any more is silence, for which nobody waits.
    fn take_fed(&mut self, now: f64) {
        let Some((side, fed)) = &self.fed else { return };
        let (side, (pieces, quiet)) = (*side, fed.take(now - self.t0));
        for (to, mut samples) in pieces {
            for v in samples.iter_mut().filter(|v| !v.is_finite()) {
                *v = 0.0;
            }
            self.loud(side, to as f64 / RATE, RATE, &samples);
            self.put(side, to, &samples);
        }
        let (pulled, Some(s)) = (self.pulled, self.sides.get_mut(side)) else { return };
        let silent = quiet.map_or(0, |to| (to - pulled).clamp(0, (KEEP * RATE) as i64)) as usize;
        if silent > s.ready.len() {
            s.ready.resize(silent, f32::NAN);
        }
    }

    /// The packets from `at` on don't go with those before.
    fn begin(&mut self, side: usize, at: f64, rate: f64) {
        let mut resampler = self.finish(side).filter(|old| old.0 == rate).and_then(|old| old.1);
        let to = if rate == RATE {
            (at * RATE).round()
        } else {
            // The first place after `at`, and how far that is into the input.
            let to = (at * RATE - 1e-6).ceil();
            resampler.get_or_insert_with(|| Resampler::new(rate)).restart(((to / RATE - at) * rate).max(0.0));
            to
        };
        self.sides[side].stream = Some(Stream { rate, resampler, next: at, to: to as i64, late: 0.0 });
    }

    /// The end of what a stream says. Its rate and its resampler, to use again.
    fn finish(&mut self, side: usize) -> Option<(f64, Option<Resampler>)> {
        let Stream { rate, mut resampler, to, .. } = self.sides.get_mut(side)?.stream.take()?;
        if let Some(r) = &mut resampler {
            let rest = r.rest();
            self.put(side, to, &rest);
        }
        Some((rate, resampler))
    }

    /// Where nothing is yet: what came first stays.
    fn put(&mut self, side: usize, to: i64, samples: &[f32]) {
        // What the app hands over is limited there, and none of it is left out.
        let most = if self.fed.as_ref().is_some_and(|f| f.0 == side) { usize::MAX } else { (KEEP * RATE) as usize };
        let ready = &mut self.sides[side].ready;
        for (i, v) in samples.iter().enumerate() {
            // What is too late is left out.
            let Ok(at) = usize::try_from(to + i as i64 - self.pulled) else { continue };
            if at >= most {
                self.lost += (samples.len() - i) as f64 / RATE;
                return;
            }
            if at >= ready.len() {
                ready.resize(at, f32::NAN);
                ready.push_back(*v);
            } else if ready[at].is_nan() {
                ready[at] = *v;
            }
        }
    }

    /// What comes next is from another device, with a clock and perhaps a rate
    /// of its own. What came before stays.
    pub fn new_device(&mut self, side: usize) {
        self.finish(side);
    }

    /// Nothing more comes for this side: silence, without waiting for it.
    pub fn end(&mut self, side: usize) {
        self.finish(side);
        if let Some(s) = self.sides.get_mut(side) {
            s.ended = true;
        }
    }

    /// The next `FRAME` samples of every side, once all of them are there or
    /// `now` is `WAIT` past them. None until then: call it until it says so.
    pub fn pull(&mut self, now: f64) -> Option<Vec<Vec<f32>>> {
        let there = |s: &Side| s.ended || s.ready.len() >= FRAME;
        // With all of them over there would be no end to it.
        let any = self.sides.iter().any(|s| !s.ended || !s.ready.is_empty());
        let late = now - self.t0 >= (self.pulled + FRAME as i64) as f64 / RATE + WAIT;
        if !any || !(late || self.sides.iter().all(there)) {
            return None;
        }
        self.pulled += FRAME as i64;
        let take = |s: &mut Side| {
            let mut f: Vec<f32> = s.ready.drain(..FRAME.min(s.ready.len())).map(|v| if v.is_nan() { 0.0 } else { v }).collect();
            f.resize(FRAME, 0.0);
            f
        };
        Some(self.sides.iter_mut().map(take).collect())
    }

    /// Where the sound of a side that has come so far ends.
    fn came(&self, side: usize) -> i64 {
        self.pulled + self.sides.get(side).map_or(0, |s| s.ready.len() as i64)
    }

    /// Samples held at the moment, all sides and what waits in filters
    /// together.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        let waits = |s: &Side| s.stream.as_ref().and_then(|s| s.resampler.as_ref()).map_or(0, |r| r.hist.len());
        self.sides.iter().map(|s| s.ready.len() + waits(s)).sum()
    }

    /// Seconds of sound left out because too much was held. It is silence in
    /// what comes out; everything else stays in its place.
    pub fn lost(&self) -> f64 {
        self.lost
    }
}

// ---- running it ----

/// What to listen to, and which side of [`Caught`] it is.
#[derive(Clone, Debug)]
pub(crate) struct Wanted {
    pub system: Option<usize>,
    /// The microphone's ID, or None for the computer's own choice.
    pub mic: Option<(usize, Option<String>)>,
}

/// The sides that can't be had, and why.
pub(crate) type Missing = Vec<(usize, Why)>;

/// The error of `listen` when none can be had: it says why for each.
#[derive(Debug)]
pub(crate) struct Nothing(pub Missing);

impl std::fmt::Display for Nothing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "nothing to listen to: {}", self.0.iter().map(|m| format!("{:?}", m.1)).collect::<Vec<_>>().join(", "))
    }
}

impl std::error::Error for Nothing {}

/// The computer's devices, or a test's.
pub(crate) trait Devices: Send + Sync {
    /// The clock of the packets' times.
    fn now(&self) -> f64;

    /// Listens until what it returns is dropped, which takes at most 2 seconds.
    /// Never waits for `to`. A side that can't be had is in `Missing`, one that
    /// goes away later is `Caught::Lost`; an error, [`Nothing`], if none can be
    /// had.
    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)>;
}

/// What a capture reports, by side.
#[derive(Debug)]
pub(crate) enum Caught {
    Sound(usize, Packet),
    NewDevice(usize),
    Lost(usize, Why),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Out {
    /// `FRAME` samples of every side.
    Frame(Vec<Vec<f32>>),
    /// What comes next of this side is from another device.
    NewDevice(usize),
    Lost(usize, Why),
}

/// Runs `timeline` from what comes in `from` until `ending` says so or no side
/// is left. If `from` is disconnected before that, every side that is left is
/// `Lost`, but for the one that the app feeds: that one goes on. Each side is
/// `Lost` at most once, after the sound that came before.
/// `now` is the devices' clock.
pub(crate) fn run(mut timeline: Timeline, sides: usize, from: &Receiver<Caught>, now: impl Fn() -> f64, ending: impl Fn() -> bool, mut out: impl FnMut(Out)) {
    let mut left: Vec<usize> = (0..sides).collect();
    // What is told once the sound before it is out.
    let mut later: VecDeque<(i64, Out)> = VecDeque::new();
    while !ending() && !left.is_empty() {
        let first = from.recv_timeout(TICK);
        let gone = matches!(first, Err(RecvTimeoutError::Disconnected));
        if gone && timeline.fed.is_some() {
            // Nothing else makes it wait.
            sleep(TICK);
        }
        // Before the rest is taken: were it after, and this thread had to wait
        // in between, what came meanwhile would be late though it is there.
        let at = now();
        for caught in first.into_iter().chain(from.try_iter().take(AT_ONCE)) {
            match caught {
                Caught::Sound(side, packet) => {
                    timeline.now = now();
                    timeline.push(side, packet);
                }
                Caught::NewDevice(side) if left.contains(&side) => {
                    timeline.new_device(side);
                    later.push_back((timeline.came(side), Out::NewDevice(side)));
                }
                Caught::Lost(side, why) if left.contains(&side) => {
                    left.retain(|s| *s != side);
                    timeline.end(side);
                    later.push_back((timeline.came(side), Out::Lost(side, why)));
                }
                Caught::NewDevice(_) | Caught::Lost(..) => {}
            }
        }
        if gone {
            let fed = timeline.fed.as_ref().map(|f| f.0);
            for side in left.extract_if(.., |s| Some(*s) != fed) {
                timeline.end(side);
                later.push_back((timeline.came(side), Out::Lost(side, Why::Failed("the capture ended by itself".into()))));
            }
        }
        timeline.take_fed(at);
        hand_on(&mut timeline, at, &mut later, &mut out);
    }
    // What has come counts, but nothing more is waited for.
    for caught in from.try_iter().take(AT_ONCE) {
        if let Caught::Sound(side, packet) = caught {
            timeline.now = now();
            timeline.push(side, packet);
        }
    }
    let at = now();
    timeline.take_fed(at);
    hand_on(&mut timeline, at + WAIT, &mut later, &mut out);
    later.into_iter().for_each(|(_, o)| out(o));
    if timeline.lost() > 0.0 {
        eprintln!("interview-audio: {:.1} seconds of sound were left out, too much came at once", timeline.lost());
    }
}

fn hand_on(timeline: &mut Timeline, now: f64, later: &mut VecDeque<(i64, Out)>, out: &mut impl FnMut(Out)) {
    loop {
        while let Some((_, o)) = later.iter().position(|l| l.0 <= timeline.pulled).and_then(|i| later.remove(i)) {
            out(o);
        }
        let Some(frame) = timeline.pull(now) else { return };
        out(Out::Frame(frame));
    }
}
