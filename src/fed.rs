//! `Theirs` from the app itself, live: [`Source::Fed`](crate::Source::Fed). What
//! is agreed about its time is in CONTRACT.md.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::capture::{RATE, slipped};

/// Sound that waits for its time, in seconds, together with the piece that comes.
pub const AHEAD: f64 = 2.0;
/// A piece that comes this late still follows the one before without a gap.
pub const LATE: f64 = 0.2;

/// The clock of what makes the sound may run a little fast or slow. That shows
/// in how far ahead of its time the sound comes, looked at for so many seconds:
/// single pieces are late as an app's timer is.
const EVEN: f64 = 10.0;
/// More than this in that time is no clock, but how the app hands it over.
const STEP: f64 = 0.02;
/// Less is let be.
const SLIP: f64 = 0.001;
/// Only sound that is handed over as it is made tells of a clock: in pieces no
/// longer than this, and not so far ahead.
const SMALL: f64 = 0.25;
const SOON: f64 = 0.5;

/// Seconds since the session began.
type Clock = Box<dyn Fn() -> f64 + Send>;

/// What both ends share. Places are samples since the session began.
#[derive(Default)]
struct Line {
    /// None until it begins: no time goes by.
    clock: Option<Clock>,
    /// Pieces whose time hasn't come, in order, and where each begins.
    waits: VecDeque<(i64, VecDeque<f32>)>,
    /// Where the last piece ends.
    end: i64,
    /// No more comes.
    finished: bool,
    /// Nobody listens any more.
    over: bool,
    drift: Drift,
}

/// How far ahead of its time the sound comes, in samples.
#[derive(Default)]
struct Drift {
    /// As it was first.
    first: Option<i64>,
    /// Since when it is looked at now, and the most of it since: a piece may
    /// come late, but not early.
    lately: Option<(i64, i64)>,
    /// So much too long is what was handed over.
    owed: i64,
}

impl Drift {
    /// A piece came at `now`.
    fn see(&mut self, now: i64, ahead: i64) {
        let (since, most) = self.lately.map_or((now, ahead), |(since, most)| (since, most.max(ahead)));
        self.lately = Some((since, most));
        if self.owed != 0 || now - since < place(EVEN) {
            return;
        }
        self.lately = None;
        let off = most - *self.first.get_or_insert(most);
        if off.abs() > place(STEP) {
            self.first = Some(most);
        } else if off.abs() > place(SLIP) {
            self.owed = off;
        }
    }

    /// The piece with its part of that put right, by fading over, as with a
    /// device's clock.
    fn right(&mut self, samples: &[f32]) -> Option<Vec<f32>> {
        let most = samples.len() as i64 / 4;
        let some = self.owed.clamp(-most, most);
        if some == 0 {
            return None;
        }
        self.owed -= some;
        // What was seen until now was before that.
        self.lately = None;
        Some(slipped(samples, -some))
    }
}

fn place(secs: f64) -> i64 {
    (secs * RATE).round() as i64
}

fn lock(line: &Mutex<Line>) -> MutexGuard<'_, Line> {
    line.lock().unwrap_or_else(|e| e.into_inner())
}

/// The app's end: 48 kHz mono, piece by piece. May be used on any thread.
/// Dropping it is the same as [`Feeder::finish`].
pub struct Feeder(Arc<Mutex<Line>>);

/// The session's end, for [`Source::Fed`](crate::Source::Fed).
pub struct Fed(Arc<Mutex<Line>>);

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
    let line = Arc::<Mutex<Line>>::default();
    (Feeder(line.clone()), Fed(line))
}

impl Feeder {
    /// The piece begins where the one before ended; or now, if that is over by
    /// more than [`LATE`], with silence in between. It is heard when its time has
    /// come, not before. Never waits: takes all of it, or nothing.
    pub fn push(&self, samples: &[f32]) -> Result<(), Refused> {
        let mut line = lock(&self.0);
        if line.over {
            return Err(Refused::Over);
        }
        let now = line.clock.as_ref().map_or(0, |c| place(c().max(0.0)));
        let some = samples.len() as i64;
        if (line.end - now).max(0) + some > place(AHEAD) {
            return Err(Refused::TooFast);
        }
        if samples.is_empty() {
            return Ok(());
        }
        let start = if now - line.end > place(LATE) { now } else { line.end };
        let ahead = line.end - now;
        let right = if line.clock.is_none() || start != line.end || some > place(SMALL) || ahead > place(SOON) {
            line.drift = Drift::default();
            None
        } else {
            line.drift.see(now, ahead);
            line.drift.right(samples)
        };
        let samples = right.as_deref().unwrap_or(samples);
        // Many small ones are kept as one.
        match line.waits.back_mut() {
            Some((at, last)) if *at + last.len() as i64 == start => last.extend(samples),
            _ => line.waits.push_back((start, samples.iter().copied().collect())),
        }
        line.end = start + samples.len() as i64;
        Ok(())
    }

    /// No more comes. What waits is still heard, then `Theirs` goes on in silence:
    /// it isn't `Lost`, and the microphone goes on.
    pub fn finish(self) {}
}

impl Drop for Feeder {
    fn drop(&mut self) {
        lock(&self.0).finished = true;
    }
}

impl Fed {
    /// The session begins.
    pub(crate) fn begins(&self, clock: impl Fn() -> f64 + Send + 'static) {
        lock(&self.0).clock = Some(Box::new(clock));
    }

    /// Ends it from elsewhere, before the session's end is dropped.
    pub(crate) fn closer(&self) -> impl Fn() + Send + Sync + 'static {
        let line = self.0.clone();
        move || lock(&line).over = true
    }

    /// The samples whose time has come by `now`, and where they go. Then up to
    /// where nothing can come any more, if all of them are taken: it is the end,
    /// or too late for a piece to follow the last one.
    pub(crate) fn take(&self, now: f64) -> (Vec<(i64, Vec<f32>)>, Option<i64>) {
        let (mut line, now, mut due) = (lock(&self.0), place(now), vec![]);
        while let Some((at, piece)) = line.waits.front_mut()
            && *at < now
        {
            let some = piece.len().min((now - *at) as usize);
            due.push((*at, piece.drain(..some).collect()));
            *at += some as i64;
            if !piece.is_empty() {
                break;
            }
            line.waits.pop_front();
        }
        let quiet = line.waits.is_empty() && (line.finished || now - line.end > place(LATE));
        (due, quiet.then_some(now))
    }
}

impl Drop for Fed {
    fn drop(&mut self) {
        let mut line = lock(&self.0);
        (line.over, line.waits, line.clock) = (true, VecDeque::new(), None);
    }
}
