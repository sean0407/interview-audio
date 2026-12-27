//! The capture without a device: made-up system buffers with made-up clocks.

use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use super::*;

/// As long as the computer has been on.
const T0: f64 = 98765.4321;

fn tone(hz: f64, t: f64) -> f32 {
    ((std::f64::consts::TAU * hz * t).sin() * 0.5) as f32
}

/// A device whose clock is off by `ppm` millionths, heard in pieces of uneven
/// size. `hears` tells what sounds at a time on the timeline.
struct Device {
    rate: f64,
    ppm: f64,
    /// The next sample is heard at this second of the timeline.
    at: f64,
}

impl Device {
    fn new(rate: f64, ppm: f64, at: f64) -> Device {
        Device { rate, ppm, at }
    }

    fn packet(&mut self, len: usize, hears: impl Fn(f64) -> f32) -> Packet {
        let step = 1.0 / (self.rate * (1.0 + self.ppm / 1e6));
        let samples = (0..len).map(|i| hears(self.at + i as f64 * step)).collect();
        let p = Packet { at: T0 + self.at, rate: self.rate, samples };
        self.at += len as f64 * step;
        p
    }

    /// About `secs` seconds of it.
    fn plays(&mut self, t: &mut Timeline, side: usize, secs: f64, hears: impl Fn(f64) -> f32) {
        let (until, base) = (self.at + secs, (self.rate / 100.0) as usize);
        for i in 0.. {
            let left = ((until - self.at) * self.rate).round() as usize;
            if left == 0 {
                return;
            }
            let p = self.packet((base + i % 7).min(left), &hears);
            t.push(side, p);
        }
    }
}

/// All that is ready at second `now`, added to `out`.
fn pull(t: &mut Timeline, now: f64, out: &mut [Vec<f32>]) {
    while let Some(f) = t.pull(T0 + now) {
        assert_eq!(f.len(), out.len(), "one piece a side");
        for (o, f) in out.iter_mut().zip(f) {
            assert_eq!(f.len(), FRAME);
            o.extend(f);
        }
        assert!(out[0].len() as f64 / RATE <= now + 1.0, "sound from the future");
    }
}

fn one(t: &mut Timeline, now: f64) -> Vec<f32> {
    let mut out = [vec![]];
    pull(t, now, &mut out);
    let [out] = out;
    out
}

fn i(secs: f64) -> usize {
    (secs * RATE).round() as usize
}

fn peak(s: &[f32]) -> f32 {
    s.iter().fold(0.0, |m, v| m.max(v.abs()))
}

/// How far `out` is from what `hears` says, from second `a` to `b`.
fn off(out: &[f32], a: f64, b: f64, hears: impl Fn(f64) -> f32) -> f32 {
    assert!(out.len() >= i(b), "only {} seconds came", out.len() as f64 / RATE);
    (i(a)..i(b)).map(|k| (out[k] - hears(k as f64 / RATE)).abs()).fold(0.0, f32::max)
}

/// The longest silence in `out`, in seconds.
fn hole(out: &[f32]) -> f64 {
    let (mut most, mut run) = (0usize, 0usize);
    for v in out {
        run = if v.abs() < 1e-3 { run + 1 } else { 0 };
        most = most.max(run);
    }
    most as f64 / RATE
}

// ---- the system's buffers ----

#[test]
fn every_layout_is_read() {
    let layout = |float, bits, channels, planar| Layout { float, bits, channels, planar };
    let f32s = |v: &[f32]| v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
    let close = |got: Option<Vec<f32>>, want: &[f32], what: &str| {
        let got = got.unwrap_or_else(|| panic!("{what}: can't be read"));
        assert_eq!(got.len(), want.len(), "{what}");
        assert!(got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6), "{what}: {got:?}, not {want:?}");
    };
    let mono = f32s(&[0.25, -0.5, 1.0]);
    close(decode(layout(true, 32, 1, false), &[&mono], 3), &[0.25, -0.5, 1.0], "float mono");
    close(decode(layout(true, 32, 1, true), &[&mono], 3), &[0.25, -0.5, 1.0], "float mono, planar");
    close(decode(layout(true, 32, 2, false), &[&f32s(&[0.2, 0.4, -0.2, 0.6])], 2), &[0.3, 0.2], "float stereo");
    close(decode(layout(true, 32, 2, true), &[&f32s(&[0.2, -0.2]), &f32s(&[0.4, 0.6])], 2), &[0.3, 0.2], "float stereo, planar");
    close(decode(layout(true, 32, 4, false), &[&f32s(&[0.2, 0.4, 9.0, 9.0, -0.2, 0.6, 9.0, 9.0])], 2), &[0.3, 0.2], "the first two of four channels");
    let f64s: Vec<u8> = [0.25f64, -0.5].iter().flat_map(|v| v.to_le_bytes()).collect();
    close(decode(layout(true, 64, 1, false), &[&f64s], 2), &[0.25, -0.5], "64-bit float");
    let i16s: Vec<u8> = [16384i16, -32768].iter().flat_map(|v| v.to_le_bytes()).collect();
    close(decode(layout(false, 16, 1, false), &[&i16s], 2), &[0.5, -1.0], "16-bit");
    let i24s: Vec<u8> = [4194304i32, -4194304, -1].iter().flat_map(|v| v.to_le_bytes()[..3].to_vec()).collect();
    close(decode(layout(false, 24, 1, false), &[&i24s], 3), &[0.5, -0.5, -1.0 / 8388608.0], "24-bit");
    let i32s: Vec<u8> = [1i32 << 30, i32::MIN].iter().flat_map(|v| v.to_le_bytes()).collect();
    close(decode(layout(false, 32, 1, false), &[&i32s], 2), &[0.5, -1.0], "32-bit");
    // Shorter than it says, or a channel is missing: no crash.
    close(decode(layout(true, 32, 1, false), &[&mono[..6]], 3), &[0.25, 0.0, 0.0], "a short buffer");
    assert!(decode(layout(true, 32, 2, true), &[&mono], 3).is_none_or(|s| s.len() == 3));
    assert!(decode(layout(true, 32, 1, false), &[], 3).is_none_or(|s| s.len() == 3));
    // Said, not taken for silence.
    assert_eq!(decode(layout(false, 8, 1, false), &[&[1, 2, 3]], 3), None);
    assert_eq!(decode(layout(true, 32, 0, false), &[&mono], 3), None);
}

// ---- the rate ----

#[test]
fn any_rate_becomes_48_khz_at_the_right_time() {
    for rate in [16000.0, 24000.0, 44100.0, 48000.0, 96000.0] {
        let mut t = Timeline::new(T0, 1);
        // It starts a little after the session.
        Device::new(rate, 0.0, 0.1).plays(&mut t, 0, 1.9, |s| tone(1000.0, s));
        let out = one(&mut t, 3.0);
        assert!(peak(&out[..i(0.095)]) < 1e-3, "{rate} Hz: silence before it");
        let e = off(&out, 0.11, 1.98, |s| tone(1000.0, s));
        assert!(e < 0.01, "{rate} Hz: off by {e}");
    }
}

#[test]
fn what_comes_at_48_khz_is_left_as_it_is() {
    let mut x = 1u32;
    let noise: Vec<f32> = (0..48000)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x as i32 as f32 / i32::MAX as f32
        })
        .collect();
    let mut t = Timeline::new(T0, 1);
    for (k, s) in noise.chunks(512).enumerate() {
        t.push(0, Packet { at: T0 + (k * 512) as f64 / RATE, rate: RATE, samples: s.to_vec() });
    }
    assert!(one(&mut t, 0.99)[..47000] == noise[..47000], "changed");
}

#[test]
fn what_48_khz_cant_hold_is_filtered_out() {
    let mut t = Timeline::new(T0, 1);
    Device::new(96000.0, 0.0, 0.0).plays(&mut t, 0, 1.0, |s| tone(30000.0, s));
    let out = one(&mut t, 2.0);
    let p = peak(&out[i(0.05)..i(0.95)]);
    assert!(p < 0.01, "30 kHz came out as something else, {p}");
}

// ---- the time ----

#[test]
fn without_packets_there_is_silence_in_time() {
    let mut t = Timeline::new(T0, 1);
    let mut out = [vec![]];
    // Nothing at all: still, sound goes on, a second behind at most.
    for k in 1..=30 {
        let now = k as f64 / 10.0;
        pull(&mut t, now, &mut out);
        assert!(out[0].len() as f64 / RATE >= now - 1.0, "at {now}: {} samples", out[0].len());
    }
    assert_eq!(peak(&out[0]), 0.0);
    // Then someone speaks, stops, and speaks again; no packets in between.
    for start in [3.2, 5.0] {
        let mut d = Device::new(RATE, 0.0, start);
        for _ in 0..50 {
            let p = d.packet(480, |s| tone(440.0, s));
            t.push(0, p);
            pull(&mut t, d.at, &mut out);
        }
    }
    pull(&mut t, 7.0, &mut out);
    let [out] = out;
    assert!(off(&out, 3.201, 3.699, |s| tone(440.0, s)) < 0.01);
    assert_eq!(peak(&out[i(3.71)..i(4.99)]), 0.0, "silence in between");
    assert!(off(&out, 5.001, 5.499, |s| tone(440.0, s)) < 0.01);
    assert_eq!(peak(&out[i(5.51)..]), 0.0, "and after");
}

#[test]
fn packets_may_come_late_but_not_be_waited_for_forever() {
    let mut t = Timeline::new(T0, 2);
    let mut out = [vec![], vec![]];
    let (mut a, mut b) = (Device::new(RATE, 0.0, 0.0), Device::new(RATE, 0.0, 0.0));
    // One comes at once, the other 0.3 seconds late.
    for k in 0..200 {
        let p = a.packet(480, |s| tone(440.0, s));
        t.push(0, p);
        if k >= 30 {
            let p = b.packet(480, |s| tone(700.0, s));
            t.push(1, p);
        }
        pull(&mut t, a.at, &mut out);
    }
    assert!(off(&out[1], 0.01, 1.4, |s| tone(700.0, s)) < 0.01, "late sound is lost");
    // Now it stops coming: the first goes on.
    for _ in 0..200 {
        let p = a.packet(480, |s| tone(440.0, s));
        t.push(0, p);
        pull(&mut t, a.at, &mut out);
    }
    assert!(out[0].len() as f64 / RATE >= a.at - 1.0, "waits for the other side");
    assert!(off(&out[0], 0.01, 2.9, |s| tone(440.0, s)) < 0.01);
    // Much too late: its time is over. It doesn't push anything aside.
    let had = out[1].len();
    let p = b.packet(480, |_| 0.9);
    t.push(1, p);
    pull(&mut t, a.at + 1.0, &mut out);
    assert!(peak(&out[1][had..]) < 0.01, "sound from long ago came out now");
}

#[test]
fn an_ended_side_is_not_waited_for() {
    let mut t = Timeline::new(T0, 2);
    let mut out = [vec![], vec![]];
    t.end(1);
    let mut d = Device::new(RATE, 0.0, 0.0);
    d.plays(&mut t, 0, 1.0, |s| tone(440.0, s));
    // At once, though `now` isn't past it yet.
    pull(&mut t, 1.0, &mut out);
    assert!(out[0].len() >= i(0.95), "waited for the side that ended: {}", out[0].len());
    assert!(off(&out[0], 0.01, 0.95, |s| tone(440.0, s)) < 0.01);
    assert_eq!(peak(&out[1]), 0.0);
}

#[test]
fn sound_from_before_the_start_is_left_out() {
    let mut t = Timeline::new(T0, 1);
    Device::new(RATE, 0.0, -0.25).plays(&mut t, 0, 1.0, |s| if s < -0.001 { 0.9 } else { tone(440.0, s) });
    let out = one(&mut t, 2.0);
    assert!(off(&out, 0.0, 0.7, |s| tone(440.0, s)) < 0.01);
}

#[test]
fn small_unevenness_in_the_times_makes_no_breaks() {
    for rate in [RATE, 44100.0] {
        let mut t = Timeline::new(T0, 1);
        let mut d = Device::new(rate, 0.0, 0.0);
        for k in 0..300 {
            let mut p = d.packet((rate / 100.0) as usize, |s| tone(1000.0, s));
            p.at += [0.0, 0.0008, -0.0008, 0.0003][k % 4];
            t.push(0, p);
        }
        let out = one(&mut t, 4.0);
        // Moved by up to a millisecond as a whole, but in one piece: a sine is
        // known from its last two samples.
        let k = 2.0 * (std::f64::consts::TAU * 1000.0 / RATE).cos();
        let worst = out[i(0.1)..i(2.9)].windows(3).map(|w| (w[2] as f64 - k * w[1] as f64 + w[0] as f64).abs()).fold(0.0, f64::max);
        assert!(worst < 0.005, "{rate} Hz: a break of {worst}");
    }
}

#[test]
fn a_jump_ahead_leaves_silence_and_a_jump_back_repeats_nothing() {
    for rate in [RATE, 44100.0] {
        let mut t = Timeline::new(T0, 1);
        Device::new(rate, 0.0, 0.0).plays(&mut t, 0, 1.0, |s| tone(440.0, s));
        // Half a second is missing.
        Device::new(rate, 0.0, 1.5).plays(&mut t, 0, 1.0, |s| tone(440.0, s));
        // The next packets say they are from 0.2 seconds ago.
        Device::new(rate, 0.0, 2.3).plays(&mut t, 0, 1.0, |s| tone(440.0, s));
        let out = one(&mut t, 5.0);
        let sound = |a, b| {
            let e = off(&out, a, b, |s| tone(440.0, s));
            assert!(e < 0.02, "{rate} Hz: off by {e} from {a} to {b}");
        };
        sound(0.01, 0.99);
        assert!(peak(&out[i(1.01)..i(1.49)]) < 1e-3, "{rate} Hz: silence where nothing came");
        sound(1.51, 2.28);
        sound(2.52, 3.28);
        assert!(peak(&out[i(3.31)..]) < 1e-3, "{rate} Hz: too much sound");
    }
}

#[test]
fn a_packet_that_makes_no_sense_does_no_harm() {
    let good = |d: &mut Device, t: &mut Timeline| d.plays(t, 0, 0.5, |s| tone(440.0, s));
    for (at, rate) in [(f64::NAN, RATE), (f64::INFINITY, RATE), (f64::NEG_INFINITY, RATE), (1e12, RATE), (-1e12, RATE), (T0 + 3600.0, RATE), (T0 + 0.5, 0.0), (T0 + 0.5, f64::NAN), (T0 + 0.5, -48000.0), (T0 + 0.5, 1e-9)] {
        let mut t = Timeline::new(T0, 1);
        let mut d = Device::new(RATE, 0.0, 0.0);
        let mut out = [vec![]];
        good(&mut d, &mut t);
        pull(&mut t, 0.5, &mut out);
        t.push(0, Packet { at, rate, samples: vec![0.0; 480] });
        t.push(0, Packet { at: T0 + 0.5, rate: RATE, samples: vec![] });
        good(&mut d, &mut t);
        assert!(t.held() <= i(KEEP + 1.0), "{at} {rate}: holds {}", t.held());
        pull(&mut t, 2.0, &mut out);
        assert!(off(&out[0], 0.01, 0.49, |s| tone(440.0, s)) < 0.02, "{at} {rate}: before");
        assert!(off(&out[0], 0.55, 0.98, |s| tone(440.0, s)) < 0.02, "{at} {rate}: after");
    }
}

// ---- the clocks ----

/// Two devices, each `ppm` fast or slow, for `secs`: a knock every 5 seconds is
/// at its time on both sides. Returns how far off the worst was.
fn drift(secs: f64, devices: [(f64, f64); 2]) -> f64 {
    let knock = |s: f64| if s.rem_euclid(5.0) < 0.002 && s > 1.0 { 0.9 } else { 0.1 };
    let mut t = Timeline::new(T0, 2);
    let mut d = devices.map(|(rate, ppm)| Device::new(rate, ppm, 0.0));
    let (mut worst, mut knocks) = (0.0f64, [0; 2]);
    let (mut n, mut last, mut run) = ([0usize; 2], [0.0f64; 2], [0usize; 2]);
    while d[0].at < secs {
        for (side, d) in d.iter_mut().enumerate() {
            let p = d.packet((d.rate / 50.0) as usize, knock);
            t.push(side, p);
        }
        while let Some(f) = t.pull(T0 + d[0].at) {
            for (side, f) in f.iter().enumerate() {
                for v in f {
                    let s = n[side] as f64 / RATE;
                    n[side] += 1;
                    if *v > 0.5 && s - last[side] > 1.0 {
                        last[side] = s;
                        knocks[side] += 1;
                        worst = worst.max((s - (s / 5.0).round() * 5.0).abs());
                    }
                    run[side] = if v.abs() < 0.01 && s > 0.1 { run[side] + 1 } else { 0 };
                    assert!(run[side] < i(0.006), "side {side}: a hole at {s} seconds");
                }
            }
        }
    }
    let want = ((secs - 3.0) / 5.0) as usize;
    assert!(knocks.iter().all(|k| *k >= want && *k <= want + 2), "{knocks:?} knocks, not {want}");
    worst
}

/// By samples alone they would be 0.12 (0.04) seconds off in the end. As it is
/// never more than 0.02, it doesn't grow: 2 hours are in the next one.
#[test]
fn clocks_that_differ_stay_together() {
    for (secs, devices) in [(300.0, [(RATE, 0.0), (RATE, 400.0)]), (300.0, [(RATE, 400.0), (RATE, -400.0)]), (100.0, [(RATE, 0.0), (44100.0, -400.0)])] {
        let worst = drift(secs, devices);
        assert!(worst < 0.02, "{devices:?}: {worst} seconds off");
    }
}

/// The agreed limit itself: 0.1 seconds after 2 hours, where samples alone
/// would put them 0.72 apart.
#[test]
#[ignore = "takes a while: cargo test --release --lib two_hours -- --ignored (no device is used)"]
fn two_hours_of_clocks_that_differ() {
    let worst = drift(7200.0, [(RATE, 50.0), (RATE, -50.0)]);
    assert!(worst < 0.1, "{worst} seconds off");
}

// ---- another device ----

#[test]
fn another_device_starts_anew() {
    for (old, new) in [(RATE, 16000.0), (44100.0, RATE), (16000.0, 44100.0), (RATE, RATE)] {
        let mut t = Timeline::new(T0, 1);
        let mut out = [vec![]];
        Device::new(old, 300.0, 0.0).plays(&mut t, 0, 2.0, |s| tone(440.0, s));
        pull(&mut t, 1.5, &mut out);
        t.new_device(0);
        // It takes a moment, and its clock runs the other way.
        Device::new(new, -300.0, 2.6).plays(&mut t, 0, 2.0, |s| tone(700.0, s));
        pull(&mut t, 6.0, &mut out);
        let what = format!("{old} to {new} Hz");
        // Up to 2 ms beside its time, so no comparison sample by sample.
        let level = |a, b| {
            let o = &out[0][i(a)..i(b)];
            (o.iter().map(|v| (v * v) as f64).sum::<f64>() / o.len() as f64).sqrt()
        };
        let whole = 0.5 / 2f64.sqrt();
        assert!((level(0.02, 1.98) - whole).abs() < 0.02, "{what}: the old one's sound stays, {}", level(0.02, 1.98));
        assert!(peak(&out[0][i(2.01)..i(2.59)]) < 1e-3, "{what}: silence while it changes");
        assert!((level(2.61, 4.58) - whole).abs() < 0.02, "{what}: the new one's sound, {}", level(2.61, 4.58));
        assert!(hole(&out[0][i(2.61)..i(4.58)]) < 0.006, "{what}: a hole");
        assert!(peak(&out[0][i(4.62)..]) < 1e-3, "{what}: it lasts too long");
        // The pitch: how often it crosses zero.
        let ups = out[0][i(3.0)..i(4.0)].windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((699..=701).contains(&ups), "{what}: {ups} Hz");
    }
}

/// The default microphone can change without a word.
#[test]
fn another_rate_without_notice_is_taken_too() {
    let mut t = Timeline::new(T0, 1);
    Device::new(RATE, 0.0, 0.0).plays(&mut t, 0, 1.0, |s| tone(440.0, s));
    Device::new(16000.0, 0.0, 1.0).plays(&mut t, 0, 1.0, |s| tone(440.0, s));
    let out = one(&mut t, 3.0);
    assert!(off(&out, 0.01, 0.98, |s| tone(440.0, s)) < 0.01);
    assert!(off(&out, 1.02, 1.98, |s| tone(440.0, s)) < 0.01);
}

// ---- memory ----

#[test]
fn no_more_than_10_seconds_are_held() {
    for rate in [RATE, 44100.0] {
        let mut t = Timeline::new(T0, 2);
        let mut d = Device::new(rate, 0.0, 0.0);
        // A minute that nobody takes, while the other side sends nothing.
        for _ in 0..60 {
            d.plays(&mut t, 0, 1.0, |s| tone(440.0, s));
            assert!(t.held() <= i(2.0 * (KEEP + 1.0)), "{rate} Hz: holds {}", t.held());
        }
        assert!((49.0..=51.0).contains(&t.lost()), "{rate} Hz: {} seconds lost", t.lost());
        // What is missing is silence; what is there is in its place.
        let mut out = [vec![], vec![]];
        pull(&mut t, 61.0, &mut out);
        assert!(out[0].len() >= i(60.0), "{rate} Hz: {} samples", out[0].len());
        let (mut heard, mut empty) = (0, 0);
        for k in 0..600 {
            let (a, b) = (k as f64 / 10.0 + 0.005, k as f64 / 10.0 + 0.095);
            match peak(&out[0][i(a)..i(b)]) {
                p if p < 1e-3 => empty += 1,
                _ if off(&out[0], a, b, |s| tone(440.0, s)) < 0.02 => heard += 1,
                _ => {}
            }
        }
        assert!(heard >= 90 && heard + empty >= 596, "{rate} Hz: {heard} pieces in place, {empty} silent, of 600");
        // And it goes on from there.
        assert!(t.held() <= FRAME * 4, "{rate} Hz: still holds {}", t.held());
        d.at = 62.0;
        d.plays(&mut t, 0, 1.0, |s| tone(440.0, s));
        pull(&mut t, 64.0, &mut out);
        assert!(off(&out[0], 62.01, 62.98, |s| tone(440.0, s)) < 0.02, "{rate} Hz: afterwards");
    }
}

#[test]
fn it_holds_little_when_all_is_well() {
    let mut t = Timeline::new(T0, 2);
    let mut d = [Device::new(44100.0, 0.0, 0.0), Device::new(RATE, 0.0, 0.0)];
    let mut out = [vec![], vec![]];
    for _ in 0..100 {
        for (side, d) in d.iter_mut().enumerate() {
            d.plays(&mut t, side, 0.1, |s| tone(440.0, s));
        }
        pull(&mut t, d[0].at, &mut out);
        assert!(t.held() <= i(0.5), "holds {}", t.held());
    }
    assert_eq!(t.lost(), 0.0);
}

// ---- running it ----

/// Runs it on a thread with the real clock, and returns what came out.
fn runs(sides: usize, limit: Duration, feed: impl FnOnce(std::sync::mpsc::SyncSender<Caught>, &dyn Fn() -> f64)) -> (Vec<Out>, Duration) {
    let (to, from) = sync_channel(1000);
    let t0 = Instant::now();
    let clock = move || T0 + t0.elapsed().as_secs_f64();
    let running = std::thread::spawn(move || {
        let mut out = vec![];
        run(Timeline::new(T0, sides), sides, &from, clock, || t0.elapsed() >= limit, |o| out.push(o));
        (out, t0.elapsed())
    });
    feed(to, &clock);
    running.join().expect("run panicked")
}

fn lost(out: &[Out]) -> Vec<(usize, &Why)> {
    out.iter().filter_map(|o| if let Out::Lost(s, w) = o { Some((*s, w)) } else { None }).collect()
}

fn failed(w: &Why) -> bool {
    matches!(w, Why::Failed(why) if !why.trim().is_empty())
}

#[test]
fn a_lost_side_is_told_once_and_the_other_goes_on() {
    let (out, _) = runs(2, Duration::from_millis(2500), |to, now| {
        to.send(Caught::Lost(1, Why::NoPermission)).unwrap();
        to.send(Caught::Lost(1, Why::NoDevice)).unwrap();
        while now() < T0 + 2.0 {
            let _ = to.send(Caught::Sound(0, Packet { at: now(), rate: RATE, samples: vec![0.5; 480] }));
            std::thread::sleep(Duration::from_millis(10));
        }
        // It stays connected until `ending`.
        while to.send(Caught::NewDevice(0)).is_ok() {
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    assert_eq!(lost(&out), [(1, &Why::NoPermission)]);
    let after = out.iter().skip_while(|o| !matches!(o, Out::Lost(..)));
    let sound = after.filter(|o| matches!(o, Out::Frame(f) if f[0].iter().any(|v| *v == 0.5))).count();
    assert!(sound >= 25, "only {sound} pieces of the other side's sound");
}

#[test]
fn a_capture_that_goes_away_or_comes_to_an_end_is_noticed() {
    let (out, _) = runs(2, Duration::from_secs(30), |to, _| {
        to.send(Caught::Lost(0, Why::NoDevice)).unwrap();
        // Dropped here: whoever sent it is gone.
    });
    let l = lost(&out);
    assert!(l.len() == 2 && l[0] == (0, &Why::NoDevice) && l[1].0 == 1 && failed(l[1].1), "{l:?}");

    let (out, took) = runs(2, Duration::from_secs(30), |to, _| {
        to.send(Caught::Lost(0, Why::NoDevice)).unwrap();
        to.send(Caught::Lost(1, Why::NoPermission)).unwrap();
        let t = Instant::now();
        while to.send(Caught::NewDevice(0)).is_ok() && t.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert_eq!(lost(&out), [(0, &Why::NoDevice), (1, &Why::NoPermission)]);
    assert!(took < Duration::from_secs(8), "goes on without a side: {took:?}");
}

/// Also when nothing comes at all.
#[test]
fn it_ends_when_told_to() {
    let mut keep = None;
    let (out, took) = runs(1, Duration::from_millis(1500), |to, _| keep = Some(to));
    assert!(took < Duration::from_millis(3000), "ended after {took:?}");
    assert!(lost(&out).is_empty(), "nothing was wrong: {:?}", lost(&out));
    let frames = out.iter().filter(|o| matches!(o, Out::Frame(_))).count();
    assert!(frames >= 10, "silence goes on without packets: {frames} pieces");
}
