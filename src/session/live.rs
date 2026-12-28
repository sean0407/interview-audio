//! What an app may ask a session at any moment, without waiting: how loud it is
//! and what time it is. No sound is kept here.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Mutex, OnceLock};

use super::{RATE, lock};
use crate::Level;

/// Seconds of levels that are kept for each side.
const KEEP: f64 = 10.0;

#[derive(Default)]
pub(super) struct Live {
    /// Seconds since the session began; None with samples.
    clock: OnceLock<Box<dyn Fn() -> f64 + Send + Sync>>,
    /// Samples that were played, if they are samples.
    played: AtomicUsize,
    /// Of each side, by `Speaker`.
    levels: Mutex<[VecDeque<Level>; 3]>,
    /// Tells the app that nobody takes its sound any more.
    closer: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// The last wish for a language, as `Shared::want` counts them, that is to
    /// take nothing back.
    from_now: AtomicU64,
}

impl Live {
    pub fn begins(&self, clock: impl Fn() -> f64 + Send + Sync + 'static, closer: Option<impl Fn() + Send + Sync + 'static>) {
        let _ = self.clock.set(Box::new(clock));
        if let Some(closer) = closer {
            let _ = self.closer.set(Box::new(closer));
        }
    }

    pub fn ends(&self) {
        if let Some(close) = self.closer.get() {
            close();
        }
    }

    pub fn now(&self) -> f64 {
        self.clock.get().map_or_else(|| self.played.load(SeqCst) as f64 / RATE, |c| c().max(0.0))
    }

    pub fn played(&self, samples: usize) {
        self.played.store(samples, SeqCst);
    }

    /// In order of time for each side.
    pub fn tell(&self, level: Level) {
        let mut levels = lock(&self.levels);
        let side = &mut levels[level.speaker as usize];
        side.push_back(level);
        while side.front().is_some_and(|l| l.span.end < level.span.end - KEEP) {
            side.pop_front();
        }
    }

    pub fn levels(&self) -> Vec<Level> {
        let kept = std::mem::take(&mut *lock(&self.levels));
        kept.into_iter().flatten().collect()
    }

    pub fn from_now(&self, asked: u64) {
        self.from_now.store(asked, SeqCst);
    }

    pub fn takes_nothing_back(&self, asked: u64) -> bool {
        asked > 0 && self.from_now.load(SeqCst) == asked
    }
}
