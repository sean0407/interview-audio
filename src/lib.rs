//! Sound capture, who is speaking, and speech to text on this computer. The
//! agreed interfaces are in CONTRACT.md; sound stays in memory only.

#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))] // Only these have devices.
mod capture;
mod fake;
mod fed;
#[cfg(all(windows, feature = "local"))]
mod local;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(test, all(windows, feature = "local")))]
mod sentences;
mod session;
#[cfg(any(test, windows))]
mod win;
#[cfg(all(windows, feature = "local"))]
mod x_asr;
#[cfg(test)]
mod access_tests;

use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

pub use anyhow::Result;
pub use fed::{AHEAD, Fed, Feeder, LATE, Refused, fed};

/// The engines that turn sound into text.
pub mod engine {
    pub use crate::fake::{Ear, Fake, Line, Model, Script, What, fake, voice, voice_loud};
    #[cfg(target_os = "macos")]
    pub use crate::mac::{Apple, apple};
    #[cfg(all(windows, feature = "local"))]
    pub use crate::x_asr::{local, local_from};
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

/// What a session may listen to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Microphone,
    /// What the computer plays. On a Mac it is part of recording the screen;
    /// on Windows it needs no permission.
    SystemSound,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Granted,
    /// For `SystemSound` on a Mac perhaps only not asked yet.
    Denied,
    NotAsked,
}

/// Whether this app may listen to it. Only looks: never asks the person.
///
/// On Windows don't call it on the thread of the windows, least of all the first
/// time: Windows asks a service of its own, for which Microsoft names no time
/// limit. Mostly it takes a few milliseconds, about 60 if the person wasn't asked
/// yet, and calls at the same time wait for each other.
pub fn access(device: Device) -> Access {
    #[cfg(target_os = "macos")]
    return mac::access(device);
    #[cfg(windows)]
    return win::access(device);
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = device;
        Access::Denied
    }
}

/// Makes the system ask the person, if it hasn't been decided yet: only after
/// they pressed a button for it.
///
/// On Windows call it on the thread of the windows (Microsoft's rule for
/// `RequestAccessAsync`). It doesn't wait for the person, but returns mostly
/// `NotAsked`: look with [`access`] later, once or twice a second. It looks
/// itself first, so call [`access`] on another thread before.
///
/// On a Mac don't call it on that thread, as it waits for the answer, 60
/// seconds at most. For the Mac's sound macOS doesn't
/// tell the answer, so this returns at once: look with [`access`] later; it may
/// count only once the app is started again. For the microphone a Mac app needs
/// `NSMicrophoneUsageDescription` in its Info.plist, or macOS ends it.
pub fn ask(device: Device) -> Access {
    #[cfg(target_os = "macos")]
    return mac::ask(device);
    #[cfg(windows)]
    return win::ask(device);
    #[cfg(not(any(target_os = "macos", windows)))]
    access(device)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    /// For [`Input`].
    pub id: String,
    pub name: String,
    /// The computer's own choice, which `None` in [`Input`] stands for.
    pub is_default: bool,
}

/// The microphones there are. Needs no permission, and opens none.
pub fn microphones() -> Vec<Microphone> {
    #[cfg(target_os = "macos")]
    return mac::microphones();
    #[cfg(windows)]
    return win::microphones();
    #[cfg(not(any(target_os = "macos", windows)))]
    vec![]
}

/// Which microphone, if any. (In the other kinds of [`Input`] `None` is the
/// computer's own choice, not none.)
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mic {
    Off,
    /// The computer's own choice.
    Default,
    /// [`Microphone::id`].
    Id(String),
}

/// Where the sound of `Theirs` is from.
pub enum Source {
    /// What the computer plays.
    Computer,
    /// The app hands it over, live. The computer's sound isn't listened to.
    Fed(Fed),
}

/// How loud a moment of one side was; nothing of what was said.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    pub speaker: Speaker,
    /// On the timeline of the text, 20 ms at most.
    pub span: Span,
    /// The largest sample, 0 to 1, as the device has it: with the loudspeakers'
    /// echo in the microphone.
    pub peak: f32,
}

pub enum Input {
    /// The computer's sound is `Theirs`, the microphone `Mine`; the echo of the
    /// loudspeakers is left out.
    Call { mic: Option<String> },
    /// Each side by itself, named: `theirs` is `Theirs`, the microphone `Mine`.
    /// With [`Mic::Off`] there is only `Theirs`: no microphone is opened, looked
    /// at or needs a permission, and nothing is ever said of `Mine`.
    Sides { theirs: Source, mic: Mic },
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
    /// `Ok` once at least one side is open; one that can't be is `Lost`. An
    /// error if neither can, or neither has after 10 seconds.
    pub fn start(input: Input, lang: Lang, engine: Arc<dyn Engine>) -> Result<Session> {
        session::Session::start(input, lang, engine).map(|inner| Session { inner })
    }

    pub fn events(&self) -> &Receiver<Event> {
        self.inner.events()
    }

    /// How loud both sides were since the last call, each in order of time. Doesn't
    /// wait. A side's sound is here within 50 ms of coming from its device,
    /// whatever the other side or the transcriber does, and before `Ready` too;
    /// where a device gives nothing there is no level. Of what nobody takes, the
    /// last 10 seconds are kept.
    pub fn levels(&self) -> Vec<Level> {
        self.inner.levels()
    }

    /// Seconds since `start()`, on the timeline of text and levels: how long they
    /// have been quiet is this less the end of their last loud [`Level`]. With
    /// `Samples` it is how much was played.
    pub fn now(&self) -> f64 {
        self.inner.now()
    }

    /// The new language takes over once it has caught up; what was said in the
    /// last 10 seconds is heard again in it, and a sentence that isn't settled
    /// yet from its beginning, up to 30 seconds back. Until then the old one
    /// goes on. If it fails, the old one goes on.
    pub fn set_lang(&self, lang: Lang) {
        self.inner.set_lang(lang)
    }

    /// Like `set_lang`, but every sentence of the old language stays, and nothing
    /// is heard again: once the new one is ready, the old one says its last words,
    /// and the new one hears what comes after that.
    pub fn set_lang_from_now(&self, lang: Lang) {
        self.inner.set_lang_from_now(lang)
    }

    /// The events that are left, with `Stopped`. Sound capture ends within 2
    /// seconds; this returns within 5, collecting the events included, with
    /// what was given within 4. Dropping the session instead returns within 2.
    pub fn stop(self) -> Vec<Event> {
        self.inner.stop()
    }
}

pub trait Engine: Send + Sync {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>>;

    /// How long after the call of `open` a model that has said neither `Ready`
    /// nor `Failed` counts as failed. Each `Downloading` starts it again. The
    /// same language asked for later is opened anew. Only a stand-in engine
    /// says anything else than this.
    fn load_timeout(&self) -> Duration {
        Duration::from_secs(30)
    }

    /// How long a new language, once it is ready and hears the last seconds,
    /// may take to catch up with the old one. Then, whether it has heard words
    /// or not, it takes over from that moment on, voiding nothing. Only a
    /// stand-in engine says anything else than this.
    fn catch_up_timeout(&self) -> Duration {
        Duration::from_secs(15)
    }

    /// How much sound is kept for the first model of a side while it loads, to
    /// be heard once it is `Ready`. With more than this the side is `Lost`.
    /// Only a stand-in engine says anything else than this.
    fn load_buffer(&self) -> Duration {
        Duration::from_secs(120)
    }

    /// Whether a word, once written, is never taken back, and all before it is
    /// written too. Then the microphone's words needn't wait any longer for an
    /// echo once the other side has written down more than they lasted.
    fn words_stay(&self) -> bool {
        false
    }
}

/// One side's transcriber. Its spans count from the first sample pushed to it.
/// It may say `Ready` before it got any sound, and while it fetches a model it
/// says `Downloading` at least every 10 seconds. Dropping it returns at once;
/// slow cleaning up goes on in the background.
pub trait Hearing: Send {
    /// 48 kHz mono, up to 10 seconds of it at once. An error, not a wait, when
    /// it can't keep up.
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
