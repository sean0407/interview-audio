//! How long `access` takes. In a program of its own: there the first look is
//! really the first, and none waits for another one's, as Windows is asked by one
//! at a time. Among the other tests this measured mostly that waiting.

use std::time::{Duration, Instant};

use interview_audio::{Access, Device, access};

/// Windows may have to start what answers, and Microsoft names no limit. With
/// nobody else asking it took less than 0.04 s in the cloud, so whatever needs
/// this long is something new.
const FIRST: Duration = Duration::from_secs(2);
/// Apps look twice a second, so a look may take half of that. It is at most five
/// questions of a few milliseconds and four pauses of 10, which Windows makes 16.
const LATER: Duration = Duration::from_millis(250);

/// Tells all the times if one is too long.
fn slow(times: &[Duration]) -> Option<String> {
    let limit = |i| if i == 0 { FIRST } else { LATER };
    let i = (0..times.len()).find(|&i| times[i] >= limit(i))?;
    Some(format!("look {} took {:?}, the limit is {:?}; all of them: {times:?}", i + 1, times[i], limit(i)))
}

#[test]
fn access_is_told_at_once_and_stays() {
    for device in [Device::Microphone, Device::SystemSound] {
        let look = |_| {
            let t = Instant::now();
            let said = access(device);
            (said, t.elapsed())
        };
        let (said, times): (Vec<_>, Vec<_>) = (0..6).map(look).unzip();
        println!("{device:?}: {:?} in {times:?}", said[0]);
        assert!(said.iter().all(|s| *s == said[0]), "{device:?}: looking changed it: {said:?}");
        // Whoever asks the person has to wait for them.
        assert_eq!(slow(&times), None, "{device:?}");
        if cfg!(windows) && device == Device::SystemSound {
            assert_eq!(said[0], Access::Granted, "Windows has no permission for it");
        }
    }
    assert_ne!(access(Device::SystemSound), Access::NotAsked, "a Mac can't tell, Windows never asks");
}

#[test]
fn a_slow_look_is_found_and_all_times_are_told() {
    let ms = |all: [u64; 3]| all.map(Duration::from_millis);
    assert_eq!(slow(&ms([1999, 249, 0])), None);
    assert!(slow(&ms([2000, 1, 1])).is_some_and(|s| s.starts_with("look 1 ") && s.ends_with("[2s, 1ms, 1ms]")));
    // Less than 2 s in all, and yet too slow.
    assert!(slow(&ms([5, 6, 250])).is_some_and(|s| s.starts_with("look 3 ") && s.ends_with("[5ms, 6ms, 250ms]")));
}
