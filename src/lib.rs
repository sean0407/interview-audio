//! Sound capture, who is speaking, and speech to text on this computer. The
//! agreed interfaces are in CONTRACT.md; sound stays in memory only.

mod fake;
mod session;

use std::sync::Arc;
use std::sync::mpsc::Receiver;

pub use anyhow::Result;

/// The engines that turn sound into text. `apple()` comes with W1.
pub mod engine {
    pub use crate::fake::{Ear, Fake, Line, Model, Script, What, fake, voice};
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    ZhTw,
    EnUs,
}

/// What the computer plays, the microphone, or a microphone that several people
/// share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    Theirs,
    Mine,
    Room,
}

/// Seconds since `start()`, on one timeline for both sides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The speech model is being fetched.
    Downloading,
    Ready(Speaker),
    /// Replaced by the next `Partial` or `Final` of the same speaker. One with
    /// no text clears what was sent and won't be settled: an echo after all, or
    /// a blank `Final`.
    Partial { speaker: Speaker, text: String, span: Span },
    /// Does not change any more; in order of time for each speaker.
    Final { speaker: Speaker, text: String, span: Span },
    /// This side has changed to the new language. Its earlier text that starts
    /// at `from` or later is void, and comes again in the new one. Asking for
    /// the language it is in is answered at once with `from` as now, and makes
    /// nothing void.
    Lang { speaker: Speaker, lang: Lang, from: f64 },
    /// This side could not change to `lang`, and goes on as it was. After
    /// `set_lang` each side gets this or `Lang`, unless a later `set_lang`
    /// took its place, the side is lost or the session stopped.
    LangFailed { speaker: Speaker, lang: Lang },
    /// This side has stopped; the other goes on.
    Lost { speaker: Speaker, why: Why },
    /// The last event.
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    NoPermission,
    NoDevice,
    NoModel,
    Failed(String),
}

pub enum Input {
    /// The computer's sound is `Theirs`, the microphone `Mine`; the echo of the
    /// loudspeakers is left out.
    Call { mic: Option<String> },
    /// One microphone, `Room`.
    Room { mic: Option<String> },
    /// For tests: 48 kHz mono, sample `i` of either side is at `i / 48000`
    /// seconds. When they run out the session goes on until it is stopped.
    Samples { theirs: Vec<f32>, mine: Vec<f32>, realtime: bool },
}

pub struct Session {
    inner: session::Session,
}

impl Session {
    /// An error if neither side can be opened; one that can't is `Lost`.
    pub fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session> {
        session::Session::start(input, lang, engine).map(|inner| Session { inner })
    }

    pub fn events(&self) -> &Receiver<Event> {
        self.inner.events()
    }

    /// The new language takes over once it is ready; what was said in the last
    /// 10 seconds is heard again in it. If it fails, the old one goes on.
    pub fn set_lang(&self, lang: Lang) {
        self.inner.set_lang(lang)
    }

    /// The events that are left, with `Stopped`.
    pub fn stop(self) -> Vec<Event> {
        self.inner.stop()
    }
}

pub trait Engine: Send + Sync {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>>;
}

/// One side's transcriber. Its spans count from the first sample pushed to it.
pub trait Hearing: Send {
    /// 48 kHz mono. An error, not a wait, when it can't keep up.
    fn push(&mut self, samples: &[f32]) -> Result<()>;
    /// Does not wait.
    fn poll(&mut self) -> Vec<Heard>;
    /// Waits at most 4 seconds.
    fn finish(self: Box<Self>) -> Vec<Heard>;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    Downloading,
    Ready,
    Partial(String, Span),
    Final(String, Span),
    Failed(Why),
}
