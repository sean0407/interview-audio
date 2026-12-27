//! A stand-in engine that says what its script tells it to, when the sound it
//! was given has got that far.
//!
//! `open` does not tell which side it is for, so the sound does: [`voice`] is
//! quiet for `Theirs` and louder for `Mine`, and rises a little with time, so
//! that a sample also tells when it is from. A session must hand the samples on
//! as they are (it may silence some).

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use crate::{Engine, Heard, Hearing, Lang, Result, Span, Speaker, Why};

const RATE: f64 = 48000.0;
const THEIRS: f64 = 0.002;
const THEIRS_LOUD: f64 = 0.02;
const MINE: f64 = 0.2;

fn sound(level: f64, secs: f64) -> Vec<f32> {
    (0..(secs * RATE) as usize).map(|i| (level * (1.0 + i as f64 / RATE / 1000.0)) as f32).collect()
}

/// `secs` of sound of one side, from the start of the timeline.
pub fn voice(speaker: Speaker, secs: f64) -> Vec<f32> {
    sound(if speaker == Speaker::Theirs { THEIRS } else { MINE }, secs)
}

/// The [`voice`] of `Theirs`, loud enough for loudspeakers to be heard in a
/// microphone.
pub fn voice_loud(secs: f64) -> Vec<f32> {
    sound(THEIRS_LOUD, secs)
}

/// Which side a sample is of, how loud that voice is, and its time.
fn read(v: f32) -> (Speaker, f64, f64) {
    let (speaker, level) = match v {
        v if v < 0.01 => (Speaker::Theirs, THEIRS),
        v if v < 0.05 => (Speaker::Theirs, THEIRS_LOUD),
        _ => (Speaker::Mine, MINE),
    };
    (speaker, level, (v as f64 / level - 1.0) * 1000.0)
}

/// How one language's model behaves.
#[derive(Clone, Debug, Default)]
pub struct Model {
    /// From `open` until `Ready`.
    pub ready_after: Duration,
    /// Says `Downloading` first.
    pub downloads: bool,
    /// And again every so often until it is ready; zero: only once.
    pub download_every: Duration,
    /// Says this instead of `Ready`.
    pub broken: Option<Why>,
    /// Which calls of `open` for this language fail, counting from 0.
    pub refuses: Vec<usize>,
    /// How long `open` takes, whether it then fails or not.
    pub open_takes: Duration,
}

#[derive(Clone, Debug)]
pub enum What {
    Partial(String, Span),
    Final(String, Span),
    /// This many partials at once.
    Flood(usize),
    Fail(Why),
    /// This many finals at once, "final 0" and on, one after the other.
    Finals(usize),
    /// This many sentences, each a partial and then its final.
    Turns(usize),
    /// `push` returns an error from here on.
    Overrun,
}

/// Something that happens to one side in one language once it has heard up to
/// `at` seconds of the timeline; with an infinite `at`, in `finish`. Spans are
/// on the timeline.
#[derive(Clone, Debug)]
pub struct Line {
    pub speaker: Speaker,
    pub lang: Lang,
    pub at: f64,
    pub what: What,
}

#[derive(Clone, Debug, Default)]
pub struct Script {
    pub zh: Model,
    pub en: Model,
    pub lines: Vec<Line>,
    /// How long `finish` takes.
    pub finish_takes: Duration,
    /// Shorter than the real [`Engine::load_timeout`], to test it.
    pub load_timeout: Option<Duration>,
    /// Likewise for [`Engine::catch_up_timeout`].
    pub catch_up_timeout: Option<Duration>,
    /// And for [`Engine::load_buffer`].
    pub load_buffer: Option<Duration>,
    /// Keeps the samples every `Hearing` gets, for [`Fake::sound`].
    pub keeps_sound: bool,
}

/// What became of one `open` that succeeded.
#[derive(Clone, Debug)]
pub struct Ear {
    pub lang: Lang,
    /// None until it got a sample that isn't silent.
    pub speaker: Option<Speaker>,
    /// The timeline seconds of the sound it got, from and to.
    pub from: f64,
    pub to: f64,
    pub samples: usize,
    /// It got sound that isn't the [`voice`] of its side at that time, nor
    /// silence: scaled, filtered or moved.
    pub altered: bool,
    pub finished: bool,
    pub dropped: bool,
}

#[derive(Default)]
struct State {
    ears: Vec<Ear>,
    /// What each of them got, if that is kept.
    sounds: Vec<Vec<f32>>,
    /// Calls of `open`, per language.
    opens: [usize; 2],
    /// Threads that have called in and are still there.
    threads: HashSet<ThreadId>,
}

pub struct Fake {
    script: Arc<Script>,
    state: Arc<Mutex<State>>,
    /// The test's own thread, which is not counted.
    maker: ThreadId,
}

pub fn fake(script: Script) -> Arc<Fake> {
    Arc::new(Fake { script: Arc::new(script), state: Arc::default(), maker: std::thread::current().id() })
}

impl Fake {
    /// Calls of `open`, those refused too.
    pub fn opens(&self) -> usize {
        lock(&self.state).opens.iter().sum()
    }

    pub fn ears(&self) -> Vec<Ear> {
        lock(&self.state).ears.clone()
    }

    /// All that the first `Hearing` of `speaker` got, if the script keeps it.
    pub fn sound(&self, speaker: Speaker) -> Vec<f32> {
        let state = lock(&self.state);
        let id = state.ears.iter().position(|e| e.speaker == Some(speaker));
        id.map_or_else(Vec::new, |i| state.sounds[i].clone())
    }

    /// Threads other than the maker's that called in and haven't ended.
    pub fn threads(&self) -> usize {
        lock(&self.state).threads.len()
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes its thread off the list when the thread ends.
struct Present(Arc<Mutex<State>>);

impl Drop for Present {
    fn drop(&mut self) {
        lock(&self.0).threads.remove(&std::thread::current().id());
    }
}

thread_local!(static PRESENT: RefCell<Vec<Present>> = const { RefCell::new(Vec::new()) });

fn arrive(state: &Arc<Mutex<State>>, maker: ThreadId) {
    let id = std::thread::current().id();
    if id != maker && lock(state).threads.insert(id) {
        // Too late during a thread's own end: it is leaving anyway.
        if PRESENT.try_with(|p| p.borrow_mut().push(Present(state.clone()))).is_err() {
            lock(state).threads.remove(&id);
        }
    }
}

impl Engine for Fake {
    fn load_timeout(&self) -> Duration {
        self.script.load_timeout.unwrap_or(Duration::from_secs(30))
    }

    fn catch_up_timeout(&self) -> Duration {
        self.script.catch_up_timeout.unwrap_or(Duration::from_secs(15))
    }

    fn load_buffer(&self) -> Duration {
        self.script.load_buffer.unwrap_or(Duration::from_secs(120))
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        arrive(&self.state, self.maker);
        let model = if lang == Lang::ZhTw { &self.script.zh } else { &self.script.en };
        let mut state = lock(&self.state);
        let nth = state.opens[lang as usize];
        state.opens[lang as usize] += 1;
        drop(state);
        std::thread::sleep(model.open_takes);
        if model.refuses.contains(&nth) {
            anyhow::bail!("open refused");
        }
        let mut state = lock(&self.state);
        let id = state.ears.len();
        state.ears.push(Ear { lang, speaker: None, from: 0.0, to: 0.0, samples: 0, altered: false, finished: false, dropped: false });
        state.sounds.push(Vec::new());
        drop(state);
        Ok(Box::new(Listening {
            script: self.script.clone(),
            state: self.state.clone(),
            maker: self.maker,
            model: model.clone(),
            id,
            lang,
            opened: Instant::now(),
            told_download: None,
            told_ready: false,
            level: 0.0,
            done: vec![false; self.script.lines.len()],
        }))
    }
}

struct Listening {
    script: Arc<Script>,
    state: Arc<Mutex<State>>,
    maker: ThreadId,
    model: Model,
    id: usize,
    lang: Lang,
    opened: Instant,
    /// When it last said `Downloading`.
    told_download: Option<Instant>,
    told_ready: bool,
    /// How loud the voice of its side is.
    level: f64,
    done: Vec<bool>,
}

impl Listening {
    fn ear(&self) -> Ear {
        lock(&self.state).ears[self.id].clone()
    }

    /// The lines of this side and language that have not happened yet.
    fn open_lines<'a>(&'a self, ear: &'a Ear) -> impl Iterator<Item = (usize, &'a Line)> {
        self.script
            .lines
            .iter()
            .enumerate()
            .filter(|(i, l)| !self.done[*i] && l.lang == self.lang && Some(l.speaker) == ear.speaker)
    }

    /// What is due, in order; `end`: also what only comes in `finish`.
    fn due(&mut self, end: bool) -> Vec<Heard> {
        let ear = self.ear();
        let mut due: Vec<(usize, f64, What)> = self
            .open_lines(&ear)
            .filter(|(_, l)| l.at <= ear.to + 1e-3 || (end && l.at.is_infinite()))
            .filter(|(_, l)| !matches!(l.what, What::Overrun))
            .map(|(i, l)| (i, l.at, l.what.clone()))
            .collect();
        due.sort_by(|a, b| a.1.total_cmp(&b.1));
        let own = |s: Span| Span { start: (s.start - ear.from).max(0.0), end: s.end - ear.from };
        // Sound it never got makes no words.
        let got = |s: Span| s.end > ear.from + 0.05;
        let mut out = vec![];
        for (i, at, what) in due {
            self.done[i] = true;
            match what {
                What::Partial(t, s) if got(s) => out.push(Heard::Partial(t, own(s))),
                What::Final(t, s) if got(s) => out.push(Heard::Final(t, own(s))),
                What::Flood(n) => {
                    let s = own(Span { start: at - 0.1, end: at });
                    out.extend((0..n).map(|i| Heard::Partial(format!("flood {i}"), s)));
                }
                What::Finals(n) | What::Turns(n) => {
                    let turns = matches!(self.script.lines[i].what, What::Turns(_));
                    let each = 0.1 / n as f64;
                    for i in 0..n {
                        let a = at - 0.1 + i as f64 * each;
                        let s = own(Span { start: a, end: a + each });
                        if turns {
                            out.push(Heard::Partial(format!("part {i}"), s));
                        }
                        out.push(Heard::Final(format!("final {i}"), s));
                    }
                }
                What::Fail(why) => out.push(Heard::Failed(why)),
                _ => {}
            }
        }
        out
    }
}

impl Hearing for Listening {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        arrive(&self.state, self.maker);
        {
            let mut state = lock(&self.state);
            if self.script.keeps_sound {
                state.sounds[self.id].extend_from_slice(samples);
            }
            let ear = &mut state.ears[self.id];
            if ear.speaker.is_none()
                && let Some(i) = samples.iter().position(|v| *v > 0.0)
            {
                let (speaker, level, t) = read(samples[i]);
                ear.speaker = Some(speaker);
                self.level = level;
                ear.from = (t - (ear.samples + i) as f64 / RATE).max(0.0);
            }
            if ear.speaker.is_some() {
                let level = self.level;
                let start = ear.from + ear.samples as f64 / RATE;
                ear.altered |= samples.iter().enumerate().any(|(i, v)| {
                    let meant = level * (1.0 + (start + i as f64 / RATE) / 1000.0);
                    *v != 0.0 && (*v as f64 - meant).abs() > meant * 1e-5
                });
            }
            ear.samples += samples.len();
            ear.to = ear.from + ear.samples as f64 / RATE;
        }
        let ear = self.ear();
        if self.open_lines(&ear).any(|(_, l)| matches!(l.what, What::Overrun) && l.at <= ear.to) {
            anyhow::bail!("can't keep up");
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        arrive(&self.state, self.maker);
        let mut out = vec![];
        let every = self.model.download_every;
        let again = self.told_download.is_none_or(|t| !self.told_ready && !every.is_zero() && t.elapsed() >= every);
        if self.model.downloads && again {
            self.told_download = Some(Instant::now());
            out.push(Heard::Downloading);
        }
        if !self.told_ready && self.opened.elapsed() >= self.model.ready_after {
            self.told_ready = true;
            out.push(self.model.broken.clone().map_or(Heard::Ready, Heard::Failed));
        }
        out.extend(self.due(false));
        out
    }

    fn finish(mut self: Box<Self>) -> Vec<Heard> {
        arrive(&self.state, self.maker);
        std::thread::sleep(self.script.finish_takes);
        lock(&self.state).ears[self.id].finished = true;
        self.due(true)
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        arrive(&self.state, self.maker);
        lock(&self.state).ears[self.id].dropped = true;
    }
}
