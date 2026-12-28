//! `Theirs` from the app itself, live: [`Source::Fed`](crate::Source::Fed). What
//! is agreed about its time is in CONTRACT.md.

use std::fmt;

/// Sound that waits for its time, in seconds, together with the piece that comes.
pub const AHEAD: f64 = 2.0;
/// A piece that comes this late still follows the one before without a gap.
pub const LATE: f64 = 0.2;

/// The app's end: 48 kHz mono, piece by piece. May be used on any thread.
/// Dropping it is the same as [`Feeder::finish`].
pub struct Feeder {
    _built_later: (),
}

/// The session's end, for [`Source::Fed`](crate::Source::Fed).
pub struct Fed {
    _built_later: (),
}

/// Nothing of the piece was taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// More than [`AHEAD`] would wait. The same piece may be tried again later.
    TooFast,
    /// The session is over, or never began.
    Over,
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Refused::TooFast => "the sound comes faster than it is heard",
            Refused::Over => "nobody listens to it any more",
        })
    }
}

impl std::error::Error for Refused {}

/// Both ends. Sound may be pushed before the session starts: it begins with it.
///
/// ```no_run
/// use interview_audio::{Input, Lang, Mic, Refused, Session, Source, engine};
///
/// # fn main() -> interview_audio::Result<()> {
/// let (feeder, theirs) = interview_audio::fed();
/// let input = Input::Sides { theirs: Source::Fed(theirs), mic: Mic::Default };
/// let session = Session::start(input, Lang::ZhTw, engine::fake(Default::default()))?;
/// for piece in vec![0.0; 480_000].chunks(4800) {
///     while feeder.push(piece) == Err(Refused::TooFast) {
///         std::thread::sleep(std::time::Duration::from_millis(50));
///     }
/// }
/// feeder.finish();
/// let loud = session.levels().iter().rfind(|l| l.peak > 0.01).map(|l| l.span.end);
/// println!("quiet for {:?} seconds", loud.map(|end| session.now() - end));
/// session.stop();
/// # Ok(())
/// # }
/// ```
pub fn fed() -> (Feeder, Fed) {
    (Feeder { _built_later: () }, Fed { _built_later: () })
}

impl Feeder {
    /// The piece begins where the one before ended; or now, if that is over by
    /// more than [`LATE`], with silence in between. It is heard when its time has
    /// come, not before. Never waits: takes all of it, or nothing.
    pub fn push(&self, _samples: &[f32]) -> Result<(), Refused> {
        Err(Refused::Over)
    }

    /// No more comes. What waits is still heard, then `Theirs` goes on in silence:
    /// it isn't `Lost`, and the microphone goes on.
    pub fn finish(self) {}
}
