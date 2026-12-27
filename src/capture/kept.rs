//! Looks after what listens to a device: if it breaks it is begun anew, but not
//! for ever. The same for every system; `t` is always given, so that a test
//! needn't wait. It must not go on while the computer sleeps: a Mac's `Instant`
//! doesn't, Windows' does.

use std::time::{Duration, Instant};

use super::Caught;
use crate::Why;

/// How often it is looked whether all is still there; a system may look more
/// often. The first wait between two tries.
pub(crate) const LOOK: Duration = Duration::from_millis(500);
/// So many times within `CALM` it is begun anew, not more.
pub(crate) const AGAIN: usize = 5;
const CALM: Duration = Duration::from_secs(30);

pub(crate) fn failed(why: impl std::fmt::Display) -> Why {
    Why::Failed(why.to_string())
}

/// How what listens to a device is.
#[derive(Debug, PartialEq)]
pub(crate) enum How {
    /// Begun, and too short a time ago to say more.
    Begun,
    Well,
    /// It runs, but no sound comes that can be used.
    Quiet,
    /// It stopped, or its device isn't there any more.
    Broke,
    ForGood(Why),
}

/// How long to try again.
pub(crate) struct Patience {
    /// It is lost after so long without.
    pub back: Duration,
    /// Having run for so long, it counts as well again.
    pub calm: Duration,
    /// The time between two tries gets longer, up to this.
    pub pause: Duration,
    /// It is begun so many times within `CALM`, not more.
    pub again: usize,
}

/// One side. `T` is what listens to it at the moment.
pub(crate) struct Kept<T> {
    pub side: usize,
    patience: Patience,
    pub now: Option<T>,
    /// When that was begun.
    began: Instant,
    /// Since when it isn't well.
    since: Option<Instant>,
    /// Not to be tried before, and how long to wait the next time.
    next: Instant,
    pause: Duration,
    /// When it was begun anew.
    begun: Vec<Instant>,
    /// It was begun anew because no sound came, and none has since.
    quiet: bool,
}

impl<T> Kept<T> {
    pub fn new(side: usize, patience: Patience, now: T) -> Kept<T> {
        let t = Instant::now();
        Kept { side, patience, now: Some(now), began: t, since: None, next: t, pause: LOOK, begun: vec![], quiet: false }
    }

    /// The computer slept until `t`. What was gone before gets all of its time
    /// again: only now can it come back.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn slept(&mut self, t: Instant) {
        (self.since, self.next, self.pause) = (None, t, LOOK);
    }

    /// Looks after it at `t`: if it is gone, another in its place. Why it is
    /// lost, if it is.
    pub fn look(&mut self, t: Instant, how: impl FnOnce(&T) -> How, tell: &dyn Fn(Caught), begin: impl FnOnce() -> Result<T, Why>) -> Option<Why> {
        match self.now.as_ref().map_or(How::Broke, how) {
            How::Begun => None,
            How::Well => {
                self.quiet = false;
                if t.duration_since(self.began) >= self.patience.calm {
                    (self.since, self.pause) = (None, LOOK);
                }
                None
            }
            How::Quiet if self.quiet => Some(failed("no sound comes from the microphone")),
            How::Quiet => {
                self.quiet = true;
                self.again(t, tell, begin)
            }
            How::Broke => self.again(t, tell, begin),
            How::ForGood(why) => Some(why),
        }
    }

    fn again(&mut self, t: Instant, tell: &dyn Fn(Caught), begin: impl FnOnce() -> Result<T, Why>) -> Option<Why> {
        let stopped = self.now.take().is_some();
        let since = *self.since.get_or_insert(t);
        if stopped {
            // Nothing is heard until there is another: what was measured with
            // the old one is forgotten now.
            tell(Caught::NewDevice(self.side));
        }
        let long = t.duration_since(since) >= self.patience.back;
        self.begun.retain(|b| t.duration_since(*b) < CALM);
        if self.begun.len() >= self.patience.again || (stopped && long) {
            return Some(failed("it stops again and again"));
        }
        if t < self.next {
            return None;
        }
        self.next = t + self.pause.min(self.patience.pause);
        self.pause *= 2;
        match begin() {
            Ok(now) => {
                self.begun.push(t);
                (self.now, self.began) = (Some(now), t);
                if self.patience.calm.is_zero() {
                    self.since = None;
                }
                None
            }
            Err(why) => (why == Why::NoPermission || long).then_some(why),
        }
    }
}
