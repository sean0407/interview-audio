//! Listens to a [`Computer`]'s devices and keeps at it: another default device,
//! one that is unplugged or taken by another program, a computer that slept. A
//! side that can't go on is `Lost`, with the reason, never just silent.
//!
//! Each side has a thread of its own: opening one device may take long, and
//! what is not read within half a second is too late for the timeline.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::capture::kept::{AGAIN, How, Kept, LOOK, Patience, failed};
use crate::capture::{Caught, Layout, Missing, Packet, RATES, Wanted, decode};
use crate::{Access, Result, Why};

#[cfg(test)]
mod tests;

/// How often the devices are read: Windows keeps `HELD` seconds for us.
const TICK: Duration = Duration::from_millis(10);
pub(super) const HELD: f64 = 2.0;
/// How often it is looked whether all is still there. What another default
/// device plays until then is missed.
const CHECK: Duration = Duration::from_millis(100);
/// What Windows takes at most to begin. `Session` waits a bit longer.
const BEGIN: Duration = Duration::from_secs(7);
/// A microphone sends sound all the time, also silence. After this long without
/// something is wrong with it.
const QUIET: Duration = Duration::from_secs(5);
/// Permission has to be gone for so long until that is believed.
const SURE: Duration = Duration::from_millis(500);
/// Dropping a capture takes at most 2 seconds, however long Windows takes.
const END: Duration = Duration::from_millis(1700);
/// Packets that wait here while nobody takes them, about 5 seconds, on top of
/// those on their way. With more the side is lost: a hole nobody knows of would
/// be worse.
const WAITING: usize = 500;
/// The clock never stands still for so long but when the computer sleeps:
/// `capture::run` looks at it all the time. More than `Session` needs to open.
const ASLEEP: f64 = 12.0;
/// A sound's time is not right if it is from longer ago than Windows keeps it,
/// or from so far ahead.
const OLD: f64 = HELD + 0.5;
const AHEAD: f64 = 0.5;
/// Anything louder counts as sound: -80 dB.
const HEARD: f32 = 0.0001;
/// So many seconds after a sound the call may go on.
const PAUSE: f64 = 1.0;

/// After sleep, or when a headset connects, it takes a while until Windows has
/// the devices again.
const PATIENCE: Patience = Patience { back: Duration::from_secs(10), calm: Duration::ZERO, pause: LOOK, again: AGAIN };

// ---- what is asked of Windows ----

/// Which of the devices that Windows uses by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Usual {
    Microphone,
    /// Where calls are played, and everything else. Windows may have two: a
    /// headset has often one for calls and one for music.
    Calls,
    Sound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Microphone,
    /// What a loudspeaker or a headphone plays.
    Playing,
}

/// Why something can't be had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// There is no such device, or not any more, or it is another now.
    Gone,
    /// Another program has it to itself.
    InUse,
    /// The person doesn't let this app.
    Denied,
    Other(String),
}

/// What Windows says went wrong.
pub(super) fn fault(code: u32, text: impl std::fmt::Display) -> Fault {
    match code {
        // AUDCLNT_E_DEVICE_INVALIDATED, AUDCLNT_E_RESOURCES_INVALIDATED,
        // ERROR_NOT_FOUND; ERROR_FILE_NOT_FOUND from a device just unplugged.
        0x88890004 | 0x88890026 | 0x80070490 | 0x80070002 => Fault::Gone,
        // AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_EXCLUSIVE_MODE_ONLY
        0x8889000A | 0x88890012 => Fault::InUse,
        // E_ACCESSDENIED
        0x80070005 => Fault::Denied,
        // AUDCLNT_E_SERVICE_NOT_RUNNING
        0x88890010 => Fault::Other("Windows' sound service doesn't run".into()),
        _ => Fault::Other(format!("Windows says {code:08x}: {text}")),
    }
}

fn why(fault: Fault) -> Why {
    match fault {
        Fault::Gone => Why::NoDevice,
        Fault::InUse => failed("another program has the device to itself"),
        Fault::Denied => Why::NoPermission,
        Fault::Other(text) => Why::Failed(text),
    }
}

/// How the samples come: WAVEFORMATEXTENSIBLE.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Wave {
    /// `PCM`, `FLOAT`, or something else.
    pub kind: u32,
    /// The room for a sample; what it doesn't fill is at the bottom.
    pub bits: u16,
    pub channels: u16,
    pub rate: u32,
    /// Bytes for a sample of all channels.
    pub frame: u16,
}

pub(super) const PCM: u32 = 1;
pub(super) const FLOAT: u32 = 3;

fn layout(w: Wave) -> Result<Layout, Why> {
    let layout = Layout { float: w.kind == FLOAT, bits: w.bits.into(), channels: w.channels.into(), planar: false };
    let known = matches!(w.kind, PCM | FLOAT) && w.frame as usize == layout.channels * layout.bits as usize / 8;
    // Sound at an impossible rate would be left out without a word.
    if known && RATES.contains(&w.rate.into()) && decode(layout, &[], 0).is_some() {
        Ok(layout)
    } else {
        Err(failed(format!("the sound comes in a format that can't be read: {w:?}")))
    }
}

/// What Windows hands over at once.
#[derive(Clone, Debug)]
pub(super) struct Piece {
    pub frames: usize,
    /// None: silence, whatever is in the buffer.
    pub bytes: Option<Vec<u8>>,
    /// When its first sample was heard on `Computer::clock`, if it knows.
    pub at: Option<f64>,
}

/// A device that is listened to until it is dropped. It stays on its thread.
pub(super) trait Listening {
    fn wave(&self) -> Wave;
    /// The next piece, in order. None if there is no more yet; never waits.
    fn read(&mut self) -> Result<Option<Piece>, Fault>;
}

/// Windows, or a test's.
pub(super) trait Computer: Send + Sync + 'static {
    type Listening: Listening;
    /// Seconds. It goes on while the computer sleeps.
    fn clock(&self) -> f64;
    /// Whether this app may use the microphone.
    fn may(&self) -> Access;
    /// The ID of what it uses now.
    fn usual(&self, which: Usual) -> Result<String, Fault>;
    fn open(&self, kind: Kind, id: &str) -> Result<Self::Listening, Fault>;
}

/// AppCapabilityAccessStatus
fn may(status: i32) -> Access {
    match status {
        4 => Access::Granted,
        3 => Access::NotAsked,
        _ => Access::Denied,
    }
}

/// `ask` gives an AppCapabilityAccessStatus. Asked by several at once Windows
/// says now and then that the person wasn't asked yet, though they were: that is
/// only believed if it stays so.
pub(super) fn sure(mut ask: impl FnMut() -> i32, wait: impl Fn()) -> Access {
    for _ in 0..4 {
        match may(ask()) {
            Access::NotAsked => wait(),
            answer => return answer,
        }
    }
    may(ask())
}

// ---- time ----

/// The computer's clock without the time it slept: an hour of sleep would be an
/// hour of silence to write down.
#[derive(Default)]
pub(super) struct Awake(Mutex<Seen>);

#[derive(Default)]
struct Seen {
    last: Option<f64>,
    slept: f64,
}

impl Awake {
    /// What the clock says, to be called all the time.
    pub fn now(&self, clock: f64) -> f64 {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let last = seen.last.unwrap_or(clock);
        if clock - last > ASLEEP {
            seen.slept += clock - last;
        }
        seen.last = Some(last.max(clock));
        clock - seen.slept
    }

    /// For a time that the clock said a moment ago.
    fn of(&self, clock: f64) -> f64 {
        clock - self.0.lock().unwrap_or_else(|e| e.into_inner()).slept
    }
}

/// When the pieces of a device were heard.
#[derive(Default)]
struct Times {
    /// Where the last one ended.
    end: Option<f64>,
}

impl Times {
    /// `at`: what the device says, which some don't know, or have wrong.
    fn place(&mut self, at: Option<f64>, secs: f64, now: f64) -> f64 {
        let come = now - secs;
        let right = |at: &f64| (-AHEAD..=OLD).contains(&(come - at));
        let follows = self.end.filter(|end| (end - come).abs() < 0.2);
        let at = at.filter(right).or(follows).unwrap_or(come);
        self.end = Some(at + secs);
        at
    }
}

// ---- one side ----

#[derive(Clone, Debug)]
enum What {
    /// All that the computer plays.
    Playing,
    /// The one with this ID, or the computer's own choice.
    Microphone(Option<String>),
}

impl What {
    /// What it is at the moment, the one for calls first.
    fn ids(&self, computer: &impl Computer) -> Result<Vec<String>, Fault> {
        match self {
            What::Microphone(Some(id)) => Ok(vec![id.clone()]),
            What::Microphone(None) => Ok(vec![computer.usual(Usual::Microphone)?]),
            What::Playing => {
                let mut ids = vec![computer.usual(Usual::Calls)?, computer.usual(Usual::Sound)?];
                ids.dedup();
                Ok(ids)
            }
        }
    }
}

struct Ear<L> {
    listening: L,
    layout: Layout,
    rate: f64,
    times: Times,
}

/// What listens for a side at the moment.
struct Ears<L> {
    ids: Vec<String>,
    /// One for each.
    ears: Vec<Ear<L>>,
    fault: Option<Fault>,
    /// Since when there is no permission.
    denied: Cell<Option<Instant>>,
    /// When sound came last, or it began; and whether any did.
    came: (Instant, bool),
    /// With two of them: until when the one for calls is heard and not the
    /// other. A side has room for one at a time, and a call is what matters.
    call: f64,
}

impl<L: Listening> Ears<L> {
    fn begin<C: Computer<Listening = L>>(computer: &C, what: &What, t: Instant) -> Result<Ears<L>, Why> {
        let kind = match what {
            What::Playing => Kind::Playing,
            // Opening it could make Windows ask the person.
            What::Microphone(_) if computer.may() != Access::Granted => return Err(Why::NoPermission),
            What::Microphone(_) => Kind::Microphone,
        };
        let ids = what.ids(computer).map_err(why)?;
        let open = |id: &String| {
            let listening = computer.open(kind, id).map_err(why)?;
            let wave = listening.wave();
            Ok(Ear { layout: layout(wave)?, rate: wave.rate.into(), listening, times: Times::default() })
        };
        let ears = ids.iter().map(open).collect::<Result<Vec<_>, Why>>()?;
        Ok(Ears { ids, ears, fault: None, denied: Cell::default(), came: (t, false), call: f64::NEG_INFINITY })
    }

    /// All that has come, for `to`.
    fn read(&mut self, t: Instant, now: impl Fn() -> f64, awake: &Awake, mut to: impl FnMut(Packet)) {
        let two = self.ears.len() > 1;
        for (i, ear) in self.ears.iter_mut().enumerate() {
            while self.fault.is_none() {
                let piece = match ear.listening.read() {
                    Ok(Some(piece)) if piece.frames > 0 => piece,
                    Ok(_) => break,
                    Err(fault) => {
                        self.fault = Some(fault);
                        break;
                    }
                };
                let secs = piece.frames as f64 / ear.rate;
                // First, as it may notice that the computer slept.
                let now = now();
                let at = ear.times.place(piece.at.map(|at| awake.of(at)), secs, now);
                let samples = match &piece.bytes {
                    // Its layout was looked at when it began.
                    Some(bytes) => decode(ear.layout, &[bytes], piece.frames).unwrap_or_default(),
                    None => vec![0.0; piece.frames],
                };
                self.came = (t, true);
                if two {
                    if i == 0 && samples.iter().any(|v| v.abs() > HEARD) {
                        self.call = self.call.max(at + secs + PAUSE);
                    }
                    if (at < self.call) != (i == 0) {
                        continue;
                    }
                }
                to(Packet { at, rate: ear.rate, samples });
            }
        }
    }

    fn how<C: Computer<Listening = L>>(&self, computer: &C, what: &What, t: Instant) -> How {
        let microphone = matches!(what, What::Microphone(_));
        // Without it Windows may hand over silence instead of an error.
        let denied = microphone && computer.may() != Access::Granted;
        self.denied.set(if denied { self.denied.get().or(Some(t)) } else { None });
        let sure = self.denied.get().is_some_and(|since| t.saturating_duration_since(since) >= SURE);
        if sure || self.fault == Some(Fault::Denied) {
            return How::ForGood(Why::NoPermission);
        }
        let others = match what.ids(computer) {
            Ok(ids) => ids != self.ids,
            Err(fault) => fault == Fault::Gone,
        };
        match self.came {
            _ if self.fault.is_some() || others => How::Broke,
            // While nothing is played nothing comes.
            _ if !microphone => How::Well,
            (last, _) if t.saturating_duration_since(last) >= QUIET => How::Quiet,
            (_, true) => How::Well,
            (_, false) => How::Begun,
        }
    }
}

/// On its way to `capture::run`, which may be busy for a while.
struct Outbox {
    to: SyncSender<Caught>,
    waiting: VecDeque<Caught>,
}

impl Outbox {
    fn put(&mut self, caught: Caught) {
        self.waiting.push_back(caught);
        self.flush();
    }

    /// Never waits. Whether all is gone.
    fn flush(&mut self) -> bool {
        while let Some(caught) = self.waiting.pop_front() {
            match self.to.try_send(caught) {
                Ok(()) => {}
                Err(TrySendError::Full(back)) => {
                    self.waiting.push_front(back);
                    return false;
                }
                // Nobody listens any more: it is about to end.
                Err(TrySendError::Disconnected(_)) => self.waiting.clear(),
            }
        }
        true
    }
}

struct Side<C: Computer> {
    computer: Arc<C>,
    awake: Arc<Awake>,
    side: usize,
    what: What,
    out: RefCell<Outbox>,
    kept: Kept<Ears<C::Listening>>,
    checked: Instant,
}

impl<C: Computer> Side<C> {
    fn begin(computer: Arc<C>, awake: Arc<Awake>, side: usize, what: What, to: SyncSender<Caught>, t: Instant) -> Result<Side<C>, Why> {
        let ears = Ears::begin(&*computer, &what, t)?;
        let out = RefCell::new(Outbox { to, waiting: VecDeque::new() });
        Ok(Side { computer, awake, side, what, out, kept: Kept::new(side, PATIENCE, ears), checked: t })
    }

    /// Hands on what has come, and looks after the devices. Why the side is
    /// lost, if it is; then it is over.
    fn step(&mut self, t: Instant) -> Option<Why> {
        let (computer, awake, what, out) = (&*self.computer, &*self.awake, &self.what, &self.out);
        out.borrow_mut().flush();
        if let Some(ears) = &mut self.kept.now {
            ears.read(t, || awake.now(computer.clock()), awake, |packet| out.borrow_mut().put(Caught::Sound(self.side, packet)));
        }
        if out.borrow().waiting.len() > WAITING {
            return Some(failed("the sound isn't taken in time"));
        }
        if t.saturating_duration_since(self.checked) < CHECK {
            return None;
        }
        self.checked = t;
        self.kept.look(t, |ears| ears.how(computer, what, t), &|caught| out.borrow_mut().put(caught), || Ears::begin(computer, what, t))
    }

    /// Lets the devices go, then says why, once there is room for it.
    fn lose(self, why: Why, ending: impl Fn() -> bool) {
        drop(self.kept);
        let mut out = self.out.into_inner();
        out.waiting.push_back(Caught::Lost(self.side, why));
        while !out.flush() && !ending() {
            sleep(TICK);
        }
    }
}

// ---- all of them ----

/// Dropping it ends the capture, with the mark Windows shows for it.
struct Capture {
    ending: Arc<AtomicBool>,
    done: Receiver<()>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.ending.store(true, SeqCst);
        // Nothing is ever sent: it is over when the last thread is.
        let _ = self.done.recv_timeout(END);
    }
}

/// As `Devices::listen` has it.
pub(super) fn listen<C: Computer>(computer: Arc<C>, awake: Arc<Awake>, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
    listen_for(computer, awake, wanted, to, BEGIN)
}

/// `begin`: how long Windows may take.
fn listen_for<C: Computer>(computer: Arc<C>, awake: Arc<Awake>, wanted: Wanted, to: SyncSender<Caught>, begin: Duration) -> Result<(Box<dyn Send>, Missing)> {
    let ending = Arc::new(AtomicBool::new(false));
    let (working, done) = channel();
    let capture = Capture { ending: ending.clone(), done };
    let playing = wanted.system.map(|side| (side, What::Playing));
    let microphone = wanted.mic.map(|(side, id)| (side, What::Microphone(id)));
    let mut opening = vec![];
    for (side, what) in playing.into_iter().chain(microphone) {
        let (tell, told) = channel();
        let given_up = Arc::new(AtomicBool::new(false));
        let (computer, awake, to, working) = (computer.clone(), awake.clone(), to.clone(), working.clone());
        let (all, this) = (ending.clone(), given_up.clone());
        std::thread::Builder::new()
            .name("devices".into())
            .spawn(move || {
                keep(computer, awake, side, what, to, &|| all.load(SeqCst) || this.load(SeqCst), tell);
                drop(working);
            })
            .context("starting a thread")?;
        opening.push((side, told, given_up));
    }
    drop((working, to));
    let (since, all) = (Instant::now(), opening.len());
    let mut missing: Missing = vec![];
    for (side, told, given_up) in opening {
        let begun = told.recv_timeout(begin.saturating_sub(since.elapsed()));
        if let Err(why) = begun.unwrap_or_else(|_| Err(failed("Windows doesn't answer"))) {
            // If it begins after all it ends at once.
            given_up.store(true, SeqCst);
            missing.push((side, why));
        }
    }
    if missing.len() == all {
        bail!("nothing to listen to: {}", missing.iter().map(|m| format!("{:?}", m.1)).collect::<Vec<_>>().join(", "));
    }
    Ok((Box::new(capture), missing))
}

/// Listens until `ending`. First it tells, once, whether it can.
fn keep<C: Computer>(computer: Arc<C>, awake: Arc<Awake>, side: usize, what: What, to: SyncSender<Caught>, ending: &dyn Fn() -> bool, first: Sender<Result<(), Why>>) {
    let mut side = match Side::begin(computer, awake, side, what, to, Instant::now()) {
        Ok(side) => side,
        Err(why) => {
            let _ = first.send(Err(why));
            return;
        }
    };
    let _ = first.send(Ok(()));
    while !ending() {
        if let Some(why) = side.step(Instant::now()) {
            side.lose(why, ending);
            return;
        }
        sleep(TICK);
    }
}
