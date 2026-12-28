//! The scheduling behind `Session`. Each side has a thread of its own, a
//! [`Lane`], that alone uses its `Hearing`; another thread hands them the sound,
//! from the devices (see `capture`) or as samples, and one hands the events on
//! (see `outbox`). `open` may take long, so it gets a thread each time.

mod echo;
#[cfg(test)]
mod feed_tests;
mod gate;
mod lane;
mod live;
#[cfg(all(test, windows, feature = "local"))]
mod leak_tests;
mod outbox;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wiring_tests;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::capture::{self, Caught, Devices, FRAME, Missing, Nothing, Out, RATE, Timeline, Wanted, peak};
use crate::{Engine, Event, Input, Lang, Level, Mic, Result, Source, Span, Speaker, Why};
use echo::Theirs;
use gate::{EARLY, Gate};
use lane::Lane;
use live::Live;
use outbox::{CHANNEL, Outbox};

/// How often a side looks at its engine when no sound comes.
const TICK: Duration = Duration::from_millis(20);
/// Pieces of sound on their way to a side, about 10 seconds; a test needn't
/// wait that long until it is full.
const QUEUE: usize = if cfg!(test) { 200 } else { 512 };
/// `start` waits for a side to open, 10 seconds with what is around it.
const OPEN: Duration = Duration::from_millis(9500);
/// With the app's sound it waits no longer than this for a microphone, so that
/// the transcriber has the rest of that. The microphone may still come until
/// `MIC`: then it is `Lost`.
const SOON: Duration = Duration::from_secs(1);
const MIC: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 7 });
/// A side that doesn't keep up has this long to hand over what it understood.
const STUCK: Duration = Duration::from_secs(2);
/// And one whose device is gone: `finish` has 4 seconds.
const LAST: Duration = Duration::from_secs(5);
/// Packets on their way from the devices, at least 5 seconds of both.
const PACKETS: usize = 1000;
/// `stop` returns within 5 seconds: `finish` has 4. A bit before, no words wait
/// for anything any more. Dropping it takes at most 2.
const LAST_WORDS: Duration = Duration::from_millis(4500);
const CLOSE: Duration = Duration::from_millis(4750);
const DROP: Duration = Duration::from_millis(1900);

/// Text on the shared timeline; `settled`: a `Final`, which may be empty.
#[derive(Clone, Debug)]
struct Words {
    settled: bool,
    /// Settled by one that went on: that is all there was to say.
    sure: bool,
    text: String,
    span: Span,
}

impl Words {
    /// `span` counts from `base`.
    fn new(settled: bool, text: &str, base: f64, span: Span) -> Words {
        Words { settled, sure: settled, text: text.trim().into(), span: Span { start: base + span.start, end: base + span.end } }
    }
}

struct Shared {
    out: Outbox,
    /// The language asked for, and how many times one was.
    want: Mutex<(u64, Lang)>,
    /// Since when it is to end, and whether anyone wants the last words.
    ending: OnceLock<(Instant, bool)>,
    theirs: Mutex<Theirs>,
    live: Live,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()).context("starting a thread")
}

/// What listens until it is dropped, and what it can't listen to.
type Listening = (Box<dyn Send>, Missing);

const NOT_OPENED: &str = "opening the devices failed";

/// Why the only device can't be had.
fn reason(e: &anyhow::Error) -> Why {
    e.downcast_ref::<Nothing>().and_then(|n| n.0.first()).map_or_else(|| Why::Failed(format!("{e:#}")), |m| m.1.clone())
}

/// A microphone that takes its time, while the app's sound goes on.
struct Opening {
    told: Receiver<Result<Listening>>,
    until: Instant,
    to: SyncSender<Caught>,
}

impl Opening {
    /// Itself while it still takes. What listens goes to `capture`.
    fn look(self, capture: &RefCell<Box<dyn Send>>) -> Option<Opening> {
        let lost = match self.told.try_recv() {
            Err(TryRecvError::Empty) if Instant::now() < self.until => return Some(self),
            Ok(Ok((listens, missing))) => {
                capture.replace(listens);
                missing.into_iter().next().map(|m| m.1)
            }
            Ok(Err(e)) => Some(reason(&e)),
            Err(TryRecvError::Disconnected) => Some(Why::Failed(NOT_OPENED.into())),
            Err(TryRecvError::Empty) => {
                // If it opens after all, it is closed where it was opened; or, if
                // it just did, there: that may take a moment.
                let told = self.told;
                let _ = spawn("closing devices", move || drop(told));
                Some(Why::Failed("the devices take too long to open".into()))
            }
        };
        if let Some(why) = lost {
            let _ = self.to.try_send(Caught::Lost(1, why));
        }
        None
    }
}

pub(crate) struct Session {
    shared: Arc<Shared>,
    events: Receiver<Event>,
    /// Disconnected once the threads with the sound and the engine are done.
    done: Receiver<()>,
    sides: Vec<(Speaker, Arc<Cut>)>,
}

impl Session {
    pub(crate) fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session> {
        match input {
            Input::Samples { theirs, mine, realtime } => {
                let t0 = Instant::now();
                Session::with(&[Speaker::Theirs, Speaker::Mine], !realtime, t0, lang, engine, move |shared, mut sinks| {
                    play(&shared, &mut sinks, &theirs, &mine, realtime.then_some(t0));
                    sinks
                })
            }
            _ => Session::listen(input, lang, engine, devices()?),
        }
    }

    /// All but `Samples`, with `devices` for the computer's own.
    fn listen(input: Input, lang: Lang, engine: Arc<dyn Engine>, devices: Arc<dyn Devices>) -> Result<Session> {
        let (began, t0) = (Instant::now(), devices.now());
        let (mut speakers, mut fed) = (vec![Speaker::Theirs, Speaker::Mine], None);
        let wanted = match input {
            Input::Call { mic } => Wanted { system: Some(0), mic: Some((1, mic)) },
            Input::Sides { theirs, mic } => {
                let system = match theirs {
                    Source::Computer => Some(0),
                    Source::Fed(theirs) => {
                        fed = Some(theirs);
                        None
                    }
                };
                let mic = match mic {
                    Mic::Off => {
                        speakers.pop();
                        None
                    }
                    Mic::Default => Some((1, None)),
                    Mic::Id(id) => Some((1, Some(id))),
                };
                Wanted { system, mic }
            }
            Input::Room { mic } => {
                speakers = vec![Speaker::Room];
                Wanted { system: None, mic: Some((0, mic)) }
            }
            Input::Samples { .. } => bail!("samples come from no device"),
        };
        let clock = |d: Arc<dyn Devices>| move || d.now() - t0;
        if let Some(fed) = &fed {
            fed.begins(clock(devices.clone()));
        }
        let closer = fed.as_ref().map(|f| f.closer());
        // By itself, as it may take long; if it comes too late, it is dropped.
        let (to, caught) = sync_channel(PACKETS);
        let (tell, told) = channel();
        let (d, again) = (devices.clone(), to.clone());
        let nothing = wanted.system.is_none() && wanted.mic.is_none();
        if !nothing {
            spawn("opening devices", move || drop(tell.send(d.listen(wanted, to))))?;
        }
        let mut opening = None;
        let (capture, missing): Listening = if nothing {
            (Box::new(()), vec![])
        } else {
            match told.recv_timeout(if fed.is_some() { SOON } else { OPEN }) {
                Ok(Ok(listening)) => listening,
                // The app's sound goes on without its microphone.
                Ok(Err(e)) if fed.is_some() => (Box::new(()), vec![(1, reason(&e))]),
                Ok(Err(e)) => return Err(e),
                Err(RecvTimeoutError::Timeout) if fed.is_some() => {
                    opening = Some(Opening { told, until: began + MIC, to: again.clone() });
                    (Box::new(()), vec![])
                }
                Err(RecvTimeoutError::Timeout) => bail!("the devices take too long to open"),
                Err(RecvTimeoutError::Disconnected) if fed.is_some() => (Box::new(()), vec![(1, Why::Failed(NOT_OPENED.into()))]),
                Err(RecvTimeoutError::Disconnected) => bail!(NOT_OPENED),
            }
        };
        let there: Vec<Speaker> = speakers.iter().enumerate().filter(|(i, _)| missing.iter().all(|m| m.0 != *i)).map(|s| *s.1).collect();
        if there.is_empty() {
            bail!("nothing can be listened to: {missing:?}");
        }
        for m in missing {
            // Nothing else is on its way of this side.
            let _ = again.try_send(Caught::Lost(m.0, m.1));
        }
        drop(again);
        let theirs = there.contains(&Speaker::Theirs);
        let now = clock(devices.clone());
        let session = Session::with(&there, false, began, lang, engine, move |shared, sinks| {
            let mut feed = Feed::new(&shared, sinks);
            if !theirs {
                lock(&shared.theirs).over = true;
            }
            let (told, sides) = (shared.clone(), speakers.clone());
            let mut timeline = Timeline::new(t0, speakers.len()).tell(move |side, span, peak| told.live.tell(Level { speaker: sides[side], span, peak }));
            if let Some(fed) = fed {
                timeline = timeline.feed(0, fed);
            }
            let all_lost = AtomicBool::new(false);
            let (capture, opening) = (RefCell::new(capture), RefCell::new(opening));
            let ending = || {
                opening.replace_with(|o| o.take().and_then(|o| o.look(&capture)));
                shared.ending.get().is_some() || all_lost.load(SeqCst)
            };
            capture::run(timeline, speakers.len(), &caught, || devices.now(), ending, |out| match out {
                Out::Frame(frame) => all_lost.store(!feed.give(speakers.iter().copied().zip(frame).collect()), SeqCst),
                Out::NewDevice(_) => feed.forget_echo(),
                Out::Lost(side, why) => feed.lose(speakers[side], why),
            });
            feed.let_all_go();
            let mut sinks = feed.sinks;
            // The last words are written while the devices end.
            sinks.iter_mut().for_each(|s| s.to = None);
            drop((capture, opening));
            sinks
        })?;
        session.shared.live.begins(now, closer);
        Ok(session)
    }

    /// `sound` runs on a thread of its own until the sound or the session is
    /// over, and gives the sinks back.
    fn with(speakers: &[Speaker], patient: bool, began: Instant, lang: Lang, engine: Arc<dyn Engine>, sound: impl FnOnce(Arc<Shared>, Vec<Sink>) -> Vec<Sink> + Send + 'static) -> Result<Session> {
        let shared = Arc::new(Shared {
            out: Outbox::default(),
            want: Mutex::new((0, lang)),
            ending: OnceLock::new(),
            theirs: Mutex::new(Theirs::new(lang)),
            live: Live::default(),
        });
        let (to_caller, events) = sync_channel(CHANNEL);
        let (working, done) = channel();
        let s = shared.clone();
        spawn("events", move || s.out.pump(to_caller))?;
        // From here on, dropping it ends whatever has started.
        let mut session = Session { shared: shared.clone(), events, done, sides: vec![] };

        let (opened, opening) = channel();
        let side = |speaker: &Speaker| -> Result<Sink> {
            let (to, sound) = sync_channel(QUEUE);
            let cut = Arc::new(Cut::default());
            let lane = Lane::new(*speaker, lang, engine.clone(), shared.clone(), sound, cut.clone(), patient, opened.clone());
            let working = working.clone();
            spawn("listening", move || {
                lane.live();
                drop(working);
            })?;
            Ok(Sink { speaker: *speaker, to: Some(to), cut, patient })
        };
        let sinks = speakers.iter().map(side).collect::<Result<Vec<_>>>()?;
        session.sides = sinks.iter().map(|s| (s.speaker, s.cut.clone())).collect();
        drop(opened);
        spawn("sound", move || {
            let sinks = sound(shared.clone(), sinks);
            // A side ends when its sound does.
            while shared.ending.get().is_none() {
                sinks.iter().for_each(|s| s.check(&shared));
                sleep(TICK);
            }
            drop((sinks, working));
        })?;

        let mut failed = vec![];
        loop {
            match opening.recv_timeout(OPEN.saturating_sub(began.elapsed())) {
                Ok(Err(why)) => failed.push(why),
                // One is enough. The other may still turn out `Lost`.
                Ok(Ok(())) => return Ok(session),
                Err(RecvTimeoutError::Timeout) => bail!("the transcriber takes too long to open"),
                Err(RecvTimeoutError::Disconnected) => bail!("nothing can be transcribed: {}", failed.join("; ")),
            }
        }
    }

    pub(crate) fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    pub(crate) fn levels(&self) -> Vec<Level> {
        self.shared.live.levels()
    }

    pub(crate) fn now(&self) -> f64 {
        self.shared.live.now()
    }

    pub(crate) fn set_lang(&self, lang: Lang) {
        let mut want = lock(&self.shared.want);
        *want = (want.0 + 1, lang);
    }

    pub(crate) fn set_lang_from_now(&self, lang: Lang) {
        let mut want = lock(&self.shared.want);
        *want = (want.0 + 1, lang);
        self.shared.live.from_now(want.0);
    }

    pub(crate) fn stop(self) -> Vec<Event> {
        self.close(true)
    }

    /// Does nothing the second time.
    fn close(&self, last_words: bool) -> Vec<Event> {
        let (since, _) = *self.shared.ending.get_or_init(|| (Instant::now(), last_words));
        self.shared.live.ends();
        let left = |limit: Duration| limit.saturating_sub(since.elapsed());
        // Nothing is ever sent. What is stuck goes on without us.
        let _ = self.done.recv_timeout(left(if last_words { CLOSE } else { DROP }));
        // Said here, as the side itself may be too late: its sound is gone.
        for (speaker, cut) in &self.sides {
            if let Some(why) = cut.lost() {
                self.shared.out.send(Event::Lost { speaker: *speaker, why });
            }
        }
        self.shared.out.send(Event::Stopped);
        if !last_words {
            return vec![];
        }
        // First what is with the caller already.
        let rest = self.shared.out.rest();
        self.events.try_iter().chain(rest).collect()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close(false);
    }
}

/// Since when a side gets no more sound though the session goes on, and why if
/// its device is gone; without that it doesn't keep up. The side itself says
/// that it is `Lost`, after what it still has to say.
#[derive(Default)]
struct Cut {
    at: OnceLock<(Instant, Option<Why>)>,
    sound: Mutex<Sound>,
}

/// The samples that a side got, and up to where engines got through all of them:
/// one ended well there, another took over from it there, or it is written down.
#[derive(Default)]
struct Sound {
    got: usize,
    heard: usize,
    /// Engines that another took over from, of which nobody knows yet, or ever,
    /// whether they got through their part of that.
    owed: usize,
    /// What went wrong.
    why: Option<Why>,
}

impl Cut {
    fn get(&self) -> Option<&(Instant, Option<Why>)> {
        self.at.get()
    }

    /// The first one counts.
    fn set(&self, why: Option<Why>) {
        let _ = self.at.set((Instant::now(), why));
    }

    /// It has so many samples.
    fn got(&self, all: usize) {
        let mut sound = lock(&self.sound);
        sound.got = sound.got.max(all);
    }

    /// An engine got through what is between these seconds.
    fn heard(&self, from: f64, to: f64) {
        let mut sound = lock(&self.sound);
        if (from * RATE).round() as usize <= sound.heard {
            sound.heard = sound.heard.max((to * RATE).round() as usize);
        }
    }

    /// Why the side is lost if the session ends as it is now: its device is
    /// gone, or nobody got through some of its sound.
    fn lost(&self) -> Option<Why> {
        let gone = self.get().map(|c| c.1.clone().unwrap_or_else(too_slow));
        let sound = lock(&self.sound);
        if sound.heard >= sound.got && sound.owed == 0 { gone } else { sound.why.clone().or(gone).or_else(|| Some(unheard())) }
    }
}

/// Where a side's sound goes.
struct Sink {
    speaker: Speaker,
    to: Option<SyncSender<Vec<f32>>>,
    cut: Arc<Cut>,
    /// Sound that can wait.
    patient: bool,
}

impl Sink {
    /// It is `Lost` even if it is stuck for good.
    fn check(&self, shared: &Shared) {
        if let Some((since, gone)) = self.cut.get()
            && since.elapsed() >= if gone.is_some() { LAST } else { STUCK }
        {
            shared.out.send(Event::Lost { speaker: self.speaker, why: gone.clone().unwrap_or_else(too_slow) });
        }
    }

    /// Never waits for a side that is stuck, unless the sound can wait.
    fn give(&mut self, mut samples: Vec<f32>, shared: &Shared) {
        let some = samples.len();
        while let Some(to) = &self.to {
            // Counted before the side can say that it has it.
            let mut sound = lock(&self.cut.sound);
            let sent = to.try_send(samples);
            sound.got += if sent.is_ok() { some } else { 0 };
            drop(sound);
            match sent {
                Ok(()) => return,
                Err(TrySendError::Disconnected(_)) => {
                    self.to = None;
                    return;
                }
                Err(TrySendError::Full(_)) if !self.patient => {
                    self.to = None;
                    self.cut.set(None);
                    return;
                }
                Err(TrySendError::Full(_)) if shared.ending.get().is_some() => return,
                Err(TrySendError::Full(back)) => {
                    samples = back;
                    sleep(Duration::from_millis(2));
                }
            }
        }
    }
}

/// Nothing else is known to be wrong.
fn unheard() -> Why {
    Why::Failed("some of the sound was never written down".into())
}

fn too_slow() -> Why {
    Why::Failed("the transcriber doesn't keep up".into())
}

/// Hands both sides on, without the loudspeakers' part of the microphone.
struct Feed<'a> {
    shared: &'a Shared,
    sinks: Vec<Sink>,
    gate: Gate,
    /// The microphone's last pieces, until it is known what was played up to
    /// `EARLY` pieces later. Only while there is an echo does the microphone's
    /// side wait for that; else it has them already (true).
    held: VecDeque<(Vec<f32>, bool)>,
    /// Samples so far.
    fed: usize,
}

impl Feed<'_> {
    fn new(shared: &Shared, sinks: Vec<Sink>) -> Feed<'_> {
        Feed { shared, sinks, gate: Gate::new(), held: VecDeque::new(), fed: 0 }
    }

    /// The same piece of time of every side. Whether anyone still listens.
    fn give(&mut self, mut frame: Vec<(Speaker, Vec<f32>)>) -> bool {
        self.fed += frame.first().map_or(0, |f| f.1.len());
        if let [(Speaker::Theirs, theirs), (Speaker::Mine, mine)] = &mut frame[..] {
            let (theirs, mine) = (std::mem::take(theirs), std::mem::take(mine));
            let waits = self.gate.leaks();
            if !waits {
                // Nothing is left out any more: what waited for that.
                let waited: Vec<_> = self.held.iter_mut().filter_map(|(m, has)| (!std::mem::replace(has, true)).then(|| m.clone())).collect();
                waited.into_iter().chain([mine.clone()]).for_each(|m| self.hand(Speaker::Mine, m));
            }
            self.held.push_back((mine, !waits));
            if self.held.len() > EARLY {
                self.let_go(&theirs);
            } else {
                self.gate.plays(&theirs);
            }
            self.hand(Speaker::Theirs, theirs);
        } else {
            frame.into_iter().for_each(|(speaker, samples)| self.hand(speaker, samples));
        }
        self.sinks.iter().for_each(|s| s.check(self.shared));
        self.sinks.iter().any(|s| s.to.is_some())
    }

    fn hand(&mut self, speaker: Speaker, samples: Vec<f32>) {
        if let Some(sink) = self.sinks.iter_mut().find(|s| s.speaker == speaker) {
            sink.give(samples, self.shared);
        }
    }

    /// The microphone's oldest piece, now that `theirs` is played.
    fn let_go(&mut self, theirs: &[f32]) {
        let Some((mut mine, has)) = self.held.pop_front() else { return };
        if let Some(leaks) = self.gate.pass(theirs, &mut mine) {
            lock(&self.shared.theirs).leaks(leaks.then_some(self.fed as f64 / RATE));
        }
        if !has {
            self.hand(Speaker::Mine, mine);
        }
    }

    /// Nothing that they play now matters to what is held.
    fn let_all_go(&mut self) {
        while !self.held.is_empty() {
            self.let_go(&[]);
        }
    }

    /// Another device hears the loudspeakers in another way, or not at all.
    fn forget_echo(&mut self) {
        self.let_all_go();
        self.gate = Gate::new();
        lock(&self.shared.theirs).leaks(None);
    }

    /// Its device is gone. The side itself says so, after its last words.
    fn lose(&mut self, speaker: Speaker, why: Why) {
        self.let_all_go();
        match self.sinks.iter_mut().find(|s| s.speaker == speaker) {
            Some(sink) => {
                sink.cut.set(Some(why));
                sink.to = None;
            }
            None => self.shared.out.send(Event::Lost { speaker, why }),
        }
    }
}

/// Plays both sides from `t0` on, each piece when it would have been heard; as
/// fast as they take it without one. The shorter one goes on in silence.
fn play(shared: &Shared, sinks: &mut Vec<Sink>, theirs: &[f32], mine: &[f32], t0: Option<Instant>) {
    let len = theirs.len().max(mine.len());
    let mut feed = Feed::new(shared, std::mem::take(sinks));
    for at in (0..len).step_by(FRAME) {
        let to = (at + FRAME).min(len);
        if let Some(t0) = t0 {
            sleep((t0 + Duration::from_secs_f64(to as f64 / RATE)).saturating_duration_since(Instant::now()));
        }
        if shared.ending.get().is_some() {
            break;
        }
        let piece = |s: &[f32]| {
            let mut p = s[at.min(s.len())..to.min(s.len())].to_vec();
            p.resize(to - at, 0.0);
            p
        };
        let frame = vec![(Speaker::Theirs, piece(theirs)), (Speaker::Mine, piece(mine))];
        shared.live.played(to);
        let span = Span { start: at as f64 / RATE, end: to as f64 / RATE };
        frame.iter().for_each(|(speaker, s)| shared.live.tell(Level { speaker: *speaker, span, peak: peak(s) }));
        feed.give(frame);
    }
    feed.let_all_go();
    *sinks = feed.sinks;
}

#[cfg(test)]
thread_local! {
    /// A test's devices, for what it starts on its thread.
    static MADE_UP: std::cell::RefCell<Option<Arc<dyn Devices>>> = const { std::cell::RefCell::new(None) };
}

/// The computer's own.
fn devices() -> Result<Arc<dyn Devices>> {
    #[cfg(test)]
    if let Some(made_up) = MADE_UP.with_borrow(|d| d.clone()) {
        return Ok(made_up);
    }
    // A test never listens to the person at the computer.
    #[cfg(target_os = "macos")]
    if !cfg!(test) {
        return Ok(Arc::new(crate::mac::Mac));
    }
    #[cfg(windows)]
    if !cfg!(test) {
        return Ok(Arc::new(crate::win::Windows::default()));
    }
    bail!("listening to this computer's sound or microphone is not available here")
}
