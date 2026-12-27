//! What can be looked at without asking anyone. `ask` is never called in a test:
//! it would open a window on the computer of whoever runs it.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::{Access, Device, access, microphones};

#[test]
fn access_is_told_at_once_and_stays() {
    for device in [Device::Microphone, Device::SystemSound] {
        let t = Instant::now();
        let first = access(device);
        assert!((0..5).all(|_| access(device) == first), "{device:?}: looking changed it");
        // Whoever asks the person has to wait for them.
        assert!(t.elapsed() < Duration::from_secs(2), "{device:?}: {:?}", t.elapsed());
        if cfg!(windows) && device == Device::SystemSound {
            assert_eq!(first, Access::Granted, "Windows has no permission for it");
        }
    }
    assert_ne!(access(Device::SystemSound), Access::NotAsked, "a Mac can't tell, Windows never asks");
}

/// Threads come and go; what one looked at mustn't be needed by the next.
#[test]
fn any_thread_may_look() {
    for _ in 0..20 {
        let look = || (access(Device::Microphone), microphones());
        let there: Vec<_> = (0..4).map(|_| std::thread::spawn(look)).collect();
        there.into_iter().for_each(|t| assert_eq!(t.join().expect("it crashed"), look(), "looked at the same time"));
    }
}

/// There may be none: a computer in the cloud.
#[test]
fn microphones_are_listed_without_permission() {
    let before = access(Device::Microphone);
    let mics = microphones();
    assert_eq!(access(Device::Microphone), before);
    assert!(mics.iter().all(|m| !m.id.is_empty() && !m.name.is_empty()), "{mics:?}");
    assert_eq!(mics.iter().map(|m| &m.id).collect::<HashSet<_>>().len(), mics.len(), "one ID each: {mics:?}");
    assert!(mics.iter().filter(|m| m.is_default).count() <= 1, "{mics:?}");
    assert!(mics.is_empty() || mics.iter().any(|m| m.is_default), "one is the computer's own choice: {mics:?}");
}
