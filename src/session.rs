//! The scheduling behind `Session`. Each side has a thread of its own, a
//! [`Lane`], that alone uses its `Hearing`; another thread hands them the sound,
//! from the devices (see `capture`) or as samples, and one hands the events on
//! (see `outbox`). `open` may take long, so it gets a thread each time.

mod echo;
#[cfg(test)]
mod feed_tests;
mod gate;
mod lane;
mod outbox;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod wiring_tests;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::capture::{self, Caught, Devices, FRAME, Out, RATE, Timeline, Wanted};
use crate::{Engine, Event, Input, Lang, Result, Span, Speaker, Why};
use echo::Theirs;
use gate::{EARLY, Gate};
use lane::Lane;
use outbox::{CHANNEL, Outbox};

/// How often a side looks at its engine when no sound comes.
const TICK: Duration = Duration::from_millis(20);
/// Pieces of sound on their way to a side, about 10 seconds; a test needn't
/// wait that long until it is full.
const QUEUE: usize = if cfg!(test) { 200 } else { 512 };
/// `start` waits for a side to open, 10 seconds with what is around it.
const OPEN: Duration = Duration::from_millis(9500);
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
/// Until then the events are collected.
const RETURN: Duration = Duration::from_millis(4950);
const DROP: Duration = Duration::from_millis(1900);

/// Text on the shared timeline; `settled`: a `Final`, which may be empty.
#[derive(Clone, Debug)]
struct Words {
    settled: bool,
    text: String,
    span: Span,
}

impl Words {
    /// `span` counts from `base`.
    fn new(settled: bool, text: &str, base: f64, span: Span) -> Words {
        Words { settled, text: text.trim().into(), span: Span { start: base + span.start, end: base + span.end } }
    }
}

/// PROBE: when `start` was called by the test that is looked at, and its `Shared`.
static PROBED: Mutex<(usize, Option<Instant>)> = Mutex::new((0, None));

#[derive(Clone, Copy)]
struct Probe(Option<Instant>);

impl Probe {
    fn new(shared: &Arc<Shared>, t: Instant) -> Probe {
        Probe::watch();
        if std::thread::current().name().is_some_and(|n| n.contains("hangs_while_opening")) {
            *lock(&PROBED) = (Arc::as_ptr(shared) as usize, Some(t));
        }
        Probe::of(shared)
    }

    fn of(shared: &Arc<Shared>) -> Probe {
        let p = lock(&PROBED);
        Probe(p.1.filter(|_| p.0 == Arc::as_ptr(shared) as usize))
    }

    fn at(&self, what: &str) {
        if let Some(t) = self.0 {
            eprintln!("PROBE {:8.1} ms {what}", t.elapsed().as_secs_f64() * 1000.0);
        }
    }

    /// Every 50 ms a new thread, from the first of the tests on: when, and how
    /// long until it runs. And how long it then takes to be through.
    fn watch() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            std::thread::spawn(|| {
                let zero = Instant::now();
                let (tx, rx) = channel::<(f64, f64, f64)>();
                std::thread::spawn(move || {
                    let mut all: Vec<_> = vec![];
                    while zero.elapsed() < Duration::from_secs(14) {
                        all.extend(rx.recv_timeout(Duration::from_millis(100)));
                    }
                    all.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let slow: Vec<_> = all.iter().filter(|a| a.1 > 250.0).step_by(4).collect();
                    eprintln!("PROBE watch: {} threads, {} began after more than 250 ms; every 4th (at s, began after ms, 1 ms of work took ms): {slow:.0?}", all.len(), all.iter().filter(|a| a.1 > 250.0).count());
                });
                while zero.elapsed() < Duration::from_secs(13) {
                    let (t, tx) = (Instant::now(), tx.clone());
                    std::thread::spawn(move || {
                        let began = t.elapsed();
                        let w = Instant::now();
                        let mut x = 0u64;
                        (0..20_000u64).for_each(|i| x = std::hint::black_box(x + i));
                        let _ = tx.send(((t - zero).as_secs_f64(), began.as_secs_f64() * 1000.0, w.elapsed().as_secs_f64() * 1000.0));
                    });
                    sleep(Duration::from_millis(50));
                }
            });
        });
    }

    /// How long a thread that only sleeps 5 ms at a time is away.
    fn beat(self) {
        let Some(t) = self.0 else { return };
        std::thread::spawn(move || {
            let (mut last, mut all) = (Instant::now(), vec![]);
            while t.elapsed() < Duration::from_secs(8) {
                sleep(Duration::from_millis(5));
                all.push((last.elapsed().as_secs_f64() * 1000.0, t.elapsed().as_secs_f64()));
                last = Instant::now();
            }
            all.sort_by(|a, b| b.0.total_cmp(&a.0));
            eprintln!("PROBE beats {}, median {:.1} ms, longest {:.1?}", all.len(), all[all.len() / 2].0, &all[..all.len().min(6)]);
        });
    }
}

struct Shared {
    out: Outbox,
    /// The language asked for, and how many times one was.
    want: Mutex<(u64, Lang)>,
    /// Since when it is to end, and whether anyone wants the last words.
    ending: OnceLock<(Instant, bool)>,
    theirs: Mutex<Theirs>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()).context("starting a thread")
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

    /// `Call` and `Room`, with `devices` for the computer's own.
    fn listen(input: Input, lang: Lang, engine: Arc<dyn Engine>, devices: Arc<dyn Devices>) -> Result<Session> {
        let (began, t0) = (Instant::now(), devices.now());
        let (speakers, wanted) = match input {
            Input::Call { mic } => (vec![Speaker::Theirs, Speaker::Mine], Wanted { system: Some(0), mic: Some((1, mic)) }),
            Input::Room { mic } => (vec![Speaker::Room], Wanted { system: None, mic: Some((0, mic)) }),
            Input::Samples { .. } => bail!("samples come from no device"),
        };
        // By itself, as it may take long; if it comes too late, it is dropped.
        let (to, caught) = sync_channel(PACKETS);
        let (tell, told) = channel();
        let (d, again) = (devices.clone(), to.clone());
        spawn("opening devices", move || drop(tell.send(d.listen(wanted, to))))?;
        let (capture, missing) = match told.recv_timeout(OPEN) {
            Ok(listening) => listening?,
            Err(RecvTimeoutError::Timeout) => bail!("the devices take too long to open"),
            Err(RecvTimeoutError::Disconnected) => bail!("opening the devices failed"),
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
        Session::with(&there, false, began, lang, engine, move |shared, sinks| {
            let mut feed = Feed::new(&shared, sinks);
            if !theirs {
                lock(&shared.theirs).over = true;
            }
            let all_lost = AtomicBool::new(false);
            let ending = || shared.ending.get().is_some() || all_lost.load(SeqCst);
            capture::run(Timeline::new(t0, speakers.len()), speakers.len(), &caught, || devices.now(), ending, |out| match out {
                Out::Frame(frame) => all_lost.store(!feed.give(speakers.iter().copied().zip(frame).collect()), SeqCst),
                Out::NewDevice(_) => feed.forget_echo(),
                Out::Lost(side, why) => feed.lose(speakers[side], why),
            });
            feed.let_all_go();
            let mut sinks = feed.sinks;
            // The last words are written while the devices end.
            sinks.iter_mut().for_each(|s| s.to = None);
            drop(capture);
            sinks
        })
    }

    /// `sound` runs on a thread of its own until the sound or the session is
    /// over, and gives the sinks back.
    fn with(speakers: &[Speaker], patient: bool, began: Instant, lang: Lang, engine: Arc<dyn Engine>, sound: impl FnOnce(Arc<Shared>, Vec<Sink>) -> Vec<Sink> + Send + 'static) -> Result<Session> {
        let called = Instant::now();
        let shared = Arc::new(Shared {
            out: Outbox::default(),
            want: Mutex::new((0, lang)),
            ending: OnceLock::new(),
            theirs: Mutex::new(Theirs::new(lang)),
        });
        let probe = Probe::new(&shared, called);
        probe.at("with");
        probe.beat();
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
            probe.at(&format!("spawned listening {speaker:?}"));
            Ok(Sink { speaker: *speaker, to: Some(to), cut, patient })
        };
        let sinks = speakers.iter().map(side).collect::<Result<Vec<_>>>()?;
        session.sides = sinks.iter().map(|s| (s.speaker, s.cut.clone())).collect();
        drop(opened);
        spawn("sound", move || {
            probe.at("sound runs");
            let sinks = sound(shared.clone(), sinks);
            // A side ends when its sound does.
            while shared.ending.get().is_none() {
                sinks.iter().for_each(|s| s.check(&shared));
                sleep(TICK);
            }
            drop((sinks, working));
        })?;

        probe.at("spawned sound, waits");
        let mut failed = vec![];
        loop {
            match opening.recv_timeout(OPEN.saturating_sub(began.elapsed())) {
                Ok(Err(why)) => failed.push(why),
                // One is enough. The other may still turn out `Lost`.
                Ok(Ok(())) => {
                    probe.at("start returns");
                    return Ok(session);
                }
                Err(RecvTimeoutError::Timeout) => bail!("the transcriber takes too long to open"),
                Err(RecvTimeoutError::Disconnected) => bail!("nothing can be transcribed: {}", failed.join("; ")),
            }
        }
    }

    pub(crate) fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    pub(crate) fn set_lang(&self, lang: Lang) {
        let mut want = lock(&self.shared.want);
        *want = (want.0 + 1, lang);
    }

    pub(crate) fn stop(self) -> Vec<Event> {
        self.close(true)
    }

    /// Does nothing the second time.
    fn close(&self, last_words: bool) -> Vec<Event> {
        let (since, _) = *self.shared.ending.get_or_init(|| (Instant::now(), last_words));
        let left = |limit: Duration| limit.saturating_sub(since.elapsed());
        // Nothing is ever sent. What is stuck goes on without us.
        let _ = self.done.recv_timeout(left(if last_words { CLOSE } else { DROP }));
        // Said here, as the side itself may be too late: its sound is gone.
        for (speaker, cut) in self.sides.iter().filter(|s| s.1.opened.get().is_none()) {
            let why = cut.get().and_then(|c| c.1.clone()).unwrap_or_else(too_long);
            self.shared.out.send(Event::Lost { speaker: *speaker, why });
        }
        self.shared.out.send(Event::Stopped);
        let mut got = vec![];
        if last_words {
            while let Ok(e) = self.events.recv_timeout(left(RETURN)) {
                got.push(e);
            }
            if got.last() != Some(&Event::Stopped) {
                got.push(Event::Stopped);
            }
        }
        got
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
    /// An engine has opened for it.
    opened: OnceLock<()>,
}

impl Cut {
    fn get(&self) -> Option<&(Instant, Option<Why>)> {
        self.at.get()
    }

    /// The first one counts.
    fn set(&self, why: Option<Why>) {
        let _ = self.at.set((Instant::now(), why));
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
        while let Some(to) = &self.to {
            match to.try_send(samples) {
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

fn too_long() -> Why {
    Why::Failed("the transcriber took too long to load".into())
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
        feed.give(vec![(Speaker::Theirs, piece(theirs)), (Speaker::Mine, piece(mine))]);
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
    bail!("listening to this computer's sound or microphone is not available here")
}
