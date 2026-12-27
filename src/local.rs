//! Speech to text by a model that runs in this process, for Windows. This is
//! everything between a model and `Hearing`: threads, a backlog, the end, and
//! what fails. The model itself, behind [`Model`] and [`Stream`], is in x_asr.rs.
//! tests/local.rs puts it through the checks for any engine.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail};

use crate::{Engine, Heard, Hearing, Lang, Result, Span, Why};

/// Samples that may wait for the model: 3 minutes. It has to take 2.
const WAITING: usize = 180 * 48000;
/// The model gets this much at a time, half a second: between two pieces it
/// can be told to stop.
const PIECE: usize = 24000;
/// `finish` has 4 seconds.
const FINISH: Duration = Duration::from_millis(3850);

/// A model in memory. Both sides use the same one, at the same time.
pub trait Model: Send + Sync {
    fn stream(&self, lang: Lang) -> Result<Box<dyn Stream>>;
}

/// What a model makes of one side's sound. One that only takes whole sentences
/// finds their ends itself.
pub trait Stream {
    /// 48 kHz mono, the next piece. What is new since the last one, in order.
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<Words>>;
    /// There is no more sound: the words that are left.
    fn end(&mut self) -> Result<Vec<Words>>;
}

/// Text in the writing of the language asked for, its seconds counted from the
/// stream's first sample.
pub struct Words {
    pub text: String,
    pub span: Span,
    /// Doesn't change any more.
    pub settled: bool,
}

type Load = dyn Fn() -> Result<Arc<dyn Model>, Why> + Send + Sync;

pub struct Local {
    model: Arc<Shared>,
    words_stay: bool,
}

struct Shared {
    load: Box<Load>,
    loaded: Mutex<Option<Arc<dyn Model>>>,
}

impl Shared {
    /// Loads it the first time; whoever comes meanwhile waits. After a failure
    /// the next one tries again.
    fn get(&self) -> Result<Arc<dyn Model>, Why> {
        let mut loaded = lock(&self.loaded);
        if loaded.is_none() {
            *loaded = Some((self.load)()?);
        }
        loaded.clone().ok_or(Why::NoModel)
    }
}

impl Local {
    /// `load` runs on a thread of its own, at the first `open`. Whether the
    /// model never takes a word back: see [`Engine::words_stay`].
    pub fn new(words_stay: bool, load: impl Fn() -> Result<Arc<dyn Model>, Why> + Send + Sync + 'static) -> Arc<Local> {
        Arc::new(Local { model: Arc::new(Shared { load: Box::new(load), loaded: Mutex::new(None) }), words_stay })
    }
}

impl Engine for Local {
    fn words_stay(&self) -> bool {
        self.words_stay
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        let (sound, from) = channel();
        let (working, gone) = channel();
        let state = Arc::new(State::default());
        let (model, own) = (self.model.clone(), state.clone());
        let work = move || {
            let done = catch_unwind(AssertUnwindSafe(|| work(&model, lang, from, &own)));
            let mut said = lock(&own.said);
            match done {
                Ok(Ok(())) => said.settle(),
                Ok(Err(why)) => said.fail(why),
                Err(_) => said.fail(Why::Failed("the speech model broke down".into())),
            }
            drop(said);
            drop(working);
        };
        std::thread::Builder::new().name("sound to text".into()).spawn(work).context("starting a thread")?;
        Ok(Box::new(Ear { sound: Some(sound), given: false, state, gone }))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn failed(e: anyhow::Error) -> Why {
    Why::Failed(format!("{e:#}"))
}

#[derive(Default)]
struct State {
    said: Mutex<Said>,
    /// Samples the model hasn't heard yet.
    waiting: AtomicUsize,
    /// Nobody wants to know any more.
    closed: AtomicBool,
}

#[derive(Default)]
struct Said {
    /// Not yet asked for.
    heard: Vec<Heard>,
    /// Text that isn't settled.
    open: Option<(String, Span)>,
    failed: bool,
}

impl Said {
    fn take(&mut self, words: Words) {
        let Words { text, span, settled } = words;
        let blank = text.trim().is_empty();
        // Silence is nothing to tell, unless it takes words back.
        if blank && self.open.is_none() {
            return;
        }
        if settled {
            self.open = None;
            self.heard.push(Heard::Final(text, span));
        } else if self.open.as_ref().is_none_or(|(t, s)| *t != text || *s != span) {
            self.open = (!blank).then(|| (text.clone(), span));
            self.heard.push(Heard::Partial(text, span));
        }
    }

    /// Nobody will settle the last words any more: they count as they are.
    fn settle(&mut self) {
        self.heard.extend(self.open.take().map(|(text, span)| Heard::Final(text, span)));
    }

    /// Only the first reason counts.
    fn fail(&mut self, why: Why) {
        self.settle();
        if !std::mem::replace(&mut self.failed, true) {
            self.heard.push(Heard::Failed(why));
        }
    }
}

/// Until there is no more sound, or nobody wants to know.
fn work(model: &Shared, lang: Lang, from: Receiver<Vec<f32>>, state: &State) -> Result<(), Why> {
    let mut stream = model.get()?.stream(lang).map_err(failed)?;
    lock(&state.said).heard.push(Heard::Ready);
    while let Ok(samples) = from.recv() {
        for piece in samples.chunks(PIECE) {
            if state.closed.load(SeqCst) {
                return Ok(());
            }
            let words = stream.hear(piece).map_err(failed)?;
            let mut said = lock(&state.said);
            words.into_iter().for_each(|w| said.take(w));
            state.waiting.fetch_sub(piece.len(), SeqCst);
        }
    }
    if !state.closed.load(SeqCst) {
        let words = stream.end().map_err(failed)?;
        let mut said = lock(&state.said);
        words.into_iter().for_each(|w| said.take(w));
    }
    Ok(())
}

struct Ear {
    /// None once there is no more sound.
    sound: Option<Sender<Vec<f32>>>,
    /// It got some.
    given: bool,
    state: Arc<State>,
    /// Disconnected once all it had to say is said.
    gone: Receiver<()>,
}

impl Hearing for Ear {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        if self.state.waiting.load(SeqCst) + samples.len() > WAITING {
            bail!("the speech model doesn't keep up");
        }
        self.state.waiting.fetch_add(samples.len(), SeqCst);
        self.given = true;
        if self.sound.as_ref().is_none_or(|s| s.send(samples.to_vec()).is_err()) {
            bail!("the speech model stopped");
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        std::mem::take(&mut lock(&self.state.said).heard)
    }

    fn finish(mut self: Box<Self>) -> Vec<Heard> {
        self.sound = None;
        let late = self.gone.recv_timeout(FINISH) == Err(RecvTimeoutError::Timeout);
        let mut said = lock(&self.state.said);
        // Nobody knows what else was said.
        if late && self.given {
            said.fail(Why::Failed("the speech model took too long to finish".into()));
        }
        std::mem::take(&mut said.heard)
    }
}

/// The thread ends after the piece it is at, and lets go of the sound.
impl Drop for Ear {
    fn drop(&mut self) {
        self.state.closed.store(true, SeqCst);
    }
}
