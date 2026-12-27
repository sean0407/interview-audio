//! The events on their way to the caller. A caller that takes none loses old
//! ones; the sides never wait for it.

use std::collections::VecDeque;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Condvar, Mutex};
use std::thread::sleep;
use std::time::Duration;

use super::lock;
use crate::{Event, Speaker};

/// The caller's channel. What is in it can't be taken back, so it is short; a
/// caller that looks in from time to time still finds more than one.
pub(super) const CHANNEL: usize = 64;
/// At most 10 000 with the channel.
const WAITING: usize = 10_000 - CHANNEL;
/// How long a full channel is left alone.
const FULL: Duration = Duration::from_millis(5);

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

impl Queue {
    fn pop(&mut self) -> Option<(u64, Event)> {
        let partial = match (self.partials.front(), self.others.front()) {
            (Some(p), Some(o)) => p.0 < o.0,
            (p, _) => p.is_some(),
        };
        if partial { self.partials.pop_front() } else { self.others.pop_front() }
    }

    /// It comes next again.
    fn first(&mut self, event: (u64, Event)) {
        if matches!(event.1, Event::Partial { .. }) { self.partials.push_front(event) } else { self.others.push_front(event) }
    }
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

    /// All that the caller's channel hasn't got, in order.
    pub fn rest(&self) -> Vec<Event> {
        let mut q = lock(&self.queue);
        std::iter::from_fn(|| q.pop()).map(|e| e.1).collect()
    }

    /// Hands them on until `Stopped`, or until the caller is gone. Each is in the
    /// queue or in the channel, never in between.
    pub fn pump(&self, to: SyncSender<Event>) {
        let mut q = lock(&self.queue);
        loop {
            let Some((n, event)) = q.pop() else {
                if q.closed {
                    return;
                }
                q = self.more.wait(q).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            match to.try_send(event) {
                Ok(()) => {}
                Err(TrySendError::Disconnected(_)) => return,
                Err(TrySendError::Full(event)) => {
                    q.first((n, event));
                    drop(q);
                    sleep(FULL);
                    q = lock(&self.queue);
                }
            }
        }
    }
}
