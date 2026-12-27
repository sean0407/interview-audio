//! The scheduling behind `Session`. Each side has a thread of its own, a
//! [`Lane`], that alone uses its `Hearing`; another thread plays the sound to
//! them, and one hands the events on (see `outbox`). `open` may take long, so
//! it gets a thread each time.

mod echo;
mod gate;
mod lane;
mod outbox;
#[cfg(test)]
mod tests;

use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::{Engine, Event, Input, Lang, Result, Span, Speaker, Why};
use echo::Theirs;
use gate::Gate;
use lane::Lane;
use outbox::{CHANNEL, Outbox};

const RATE: f64 = 48000.0;
/// 20 ms.
const FRAME: usize = 960;
/// How often a side looks at its engine when no sound comes.
const TICK: Duration = Duration::from_millis(20);
/// Pieces of sound on their way to a side, about 10 seconds; a test needn't
/// wait that long until it is full.
const QUEUE: usize = if cfg!(test) { 200 } else { 512 };
/// `start` waits for a side to open, 10 seconds with what is around it.
const OPEN: Duration = Duration::from_millis(9500);
/// A side that doesn't keep up has this long to hand over what it understood.
const STUCK: Duration = Duration::from_secs(2);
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
}

impl Session {
    pub(crate) fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session> {
        let t0 = Instant::now();
        let Input::Samples { theirs, mine, realtime } = input else {
            bail!("listening to this computer's sound or microphone is not available yet");
        };
        let shared = Arc::new(Shared {
            out: Outbox::default(),
            want: Mutex::new((0, lang)),
            ending: OnceLock::new(),
            theirs: Mutex::new(Theirs::new(lang)),
        });
        let (to_caller, events) = sync_channel(CHANNEL);
        let (working, done) = channel();
        let s = shared.clone();
        spawn("events", move || s.out.pump(to_caller))?;
        // From here on, dropping it ends whatever has started.
        let session = Session { shared: shared.clone(), events, done };

        let (opened, opening) = channel();
        let side = |speaker| -> Result<Sink> {
            let (to, sound) = sync_channel(QUEUE);
            let behind = Arc::new(OnceLock::new());
            let lane = Lane::new(speaker, lang, engine.clone(), shared.clone(), sound, behind.clone(), !realtime, opened.clone());
            let working = working.clone();
            spawn("listening", move || {
                lane.live();
                drop(working);
            })?;
            Ok(Sink { speaker, to: Some(to), behind, patient: !realtime })
        };
        let sinks = (side(Speaker::Theirs)?, side(Speaker::Mine)?);
        drop(opened);
        spawn("sound", move || {
            play(&shared, sinks, &theirs, &mine, realtime.then_some(t0));
            drop(working);
        })?;

        let mut failed = vec![];
        loop {
            match opening.recv_timeout(OPEN.saturating_sub(t0.elapsed())) {
                Ok(Err(why)) => failed.push(why),
                // One is enough. The other may still turn out `Lost`.
                Ok(Ok(())) => return Ok(session),
                Err(RecvTimeoutError::Timeout) => bail!("the transcriber takes too long to open"),
                Err(RecvTimeoutError::Disconnected) => bail!("neither side can be transcribed: {}", failed.join("; ")),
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

/// Where a side's sound goes.
struct Sink {
    speaker: Speaker,
    to: Option<SyncSender<Vec<f32>>>,
    /// Since when it doesn't keep up and gets no more. The side itself says that
    /// it is `Lost`, after what it still has to say.
    behind: Arc<OnceLock<Instant>>,
    /// Sound that can wait.
    patient: bool,
}

impl Sink {
    /// It is `Lost` even if it is stuck for good.
    fn check(&self, shared: &Shared) {
        if self.behind.get().is_some_and(|t| t.elapsed() >= STUCK) {
            shared.out.send(Event::Lost { speaker: self.speaker, why: too_slow() });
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
                    let _ = self.behind.set(Instant::now());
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

fn too_slow() -> Why {
    Why::Failed("the transcriber doesn't keep up".into())
}

/// Plays both sides from `t0` on, each piece when it would have been heard; as
/// fast as they take it without one. The shorter one goes on in silence.
fn play(shared: &Shared, mut sinks: (Sink, Sink), theirs: &[f32], mine: &[f32], t0: Option<Instant>) {
    let len = theirs.len().max(mine.len());
    let mut gate = Gate::new();
    for at in (0..len).step_by(FRAME) {
        let to = (at + FRAME).min(len);
        if let Some(t0) = t0 {
            sleep((t0 + Duration::from_secs_f64(to as f64 / RATE)).saturating_duration_since(Instant::now()));
        }
        if shared.ending.get().is_some() {
            return;
        }
        let piece = |s: &[f32]| {
            let mut p = s[at.min(s.len())..to.min(s.len())].to_vec();
            p.resize(to - at, 0.0);
            p
        };
        let (theirs, mut mine) = (piece(theirs), piece(mine));
        if let Some(leaks) = gate.pass(&theirs, &mut mine) {
            lock(&shared.theirs).leaks(leaks.then_some(to as f64 / RATE));
        }
        sinks.0.give(theirs, shared);
        sinks.1.give(mine, shared);
        [&sinks.0, &sinks.1].iter().for_each(|s| s.check(shared));
    }
    // A side ends when its sound does.
    while shared.ending.get().is_none() {
        [&sinks.0, &sinks.1].iter().for_each(|s| s.check(shared));
        sleep(TICK);
    }
}
