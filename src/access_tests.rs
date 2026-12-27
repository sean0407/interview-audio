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
        if cfg!(not(target_os = "macos")) {
            assert_eq!(first, Access::Denied);
        }
    }
    assert_ne!(access(Device::SystemSound), Access::NotAsked, "a Mac can't tell");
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
    if cfg!(target_os = "macos") {
        assert!(mics.is_empty() || mics.iter().any(|m| m.is_default), "one is the Mac's own choice: {mics:?}");
    } else {
        assert!(mics.is_empty());
    }
}
