//! The events on their way to the caller. A caller that takes none loses old
//! ones; the sides never wait for it.

use std::collections::VecDeque;
use std::sync::mpsc::SyncSender;
use std::sync::{Condvar, Mutex};

use super::lock;
use crate::{Event, Speaker};

/// The caller's channel. What is in it can't be taken back, so it is short; a
/// caller that looks in from time to time still finds more than one.
pub(super) const CHANNEL: usize = 64;
/// At most 10 000 with the channel and the one `pump` holds.
const WAITING: usize = 10_000 - CHANNEL - 1;

#[derive(Default)]
pub(super) struct Outbox {
    queue: Mutex<Queue>,
    more: Condvar,
}

/// Each event with its number; the partials apart, as they go first.
#[derive(Default)]
struct Queue {
    partials: VecDeque<(u64, Event)>,
    others: VecDeque<(u64, Event)>,
    count: u64,
    lost: Vec<Speaker>,
    closed: bool,
}

impl Outbox {
    /// Nothing of a side goes out after its `Lost`, nor anything after
    /// `Stopped`: a thread that was stuck may still try.
    pub fn send(&self, event: Event) {
        let mut q = lock(&self.queue);
        let side = match &event {
            Event::Ready(s) => Some(*s),
            Event::Partial { speaker, .. } | Event::Final { speaker, .. } | Event::Lost { speaker, .. } => Some(*speaker),
            Event::Lang { speaker, .. } | Event::LangFailed { speaker, .. } => Some(*speaker),
            Event::Downloading | Event::Stopped => None,
        };
        if q.closed || side.is_some_and(|s| q.lost.contains(&s)) {
            return;
        }
        match &event {
            Event::Lost { speaker, .. } => q.lost.push(*speaker),
            Event::Stopped => q.closed = true,
            _ => {}
        }
        q.count += 1;
        let numbered = (q.count, event);
        if matches!(numbered.1, Event::Partial { .. }) { q.partials.push_back(numbered) } else { q.others.push_back(numbered) }
        if q.partials.len() + q.others.len() > WAITING && q.partials.pop_front().is_none() {
            let ends = |e: &Event| matches!(e, Event::Lost { .. } | Event::Stopped);
            let answers = |e: &Event| matches!(e, Event::Lang { .. } | Event::LangFailed { .. });
            let old = q.others.iter().position(|e| !ends(&e.1) && !answers(&e.1));
            // Only answers left: someone asks and asks, and never looks.
            let old = old.or_else(|| q.others.iter().position(|e| !ends(&e.1)));
            old.and_then(|i| q.others.remove(i));
        }
        self.more.notify_one();
    }

    /// Waits for the next one; None after `Stopped`.
    fn next(&self) -> Option<Event> {
        let mut q = lock(&self.queue);
        loop {
            let partial = match (q.partials.front(), q.others.front()) {
                (Some(p), Some(o)) => p.0 < o.0,
                (p, _) => p.is_some(),
            };
            let first = if partial { q.partials.pop_front() } else { q.others.pop_front() };
            if first.is_some() || q.closed {
                return first.map(|e| e.1);
            }
            q = self.more.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// All that `pump` hasn't taken, in order.
    pub fn rest(&self) -> Vec<Event> {
        let mut q = lock(&self.queue);
        let mut all: Vec<_> = std::mem::take(&mut q.partials).into_iter().chain(std::mem::take(&mut q.others)).collect();
        all.sort_by_key(|e| e.0);
        all.into_iter().map(|e| e.1).collect()
    }

    /// Hands them on until `Stopped`, or until the caller is gone.
    pub fn pump(&self, to: SyncSender<Event>) {
        while let Some(e) = self.next() {
            if to.send(e).is_err() {
                return;
            }
        }
    }
}
