//! Without headphones the microphone also hears the loudspeakers. That shows in
//! its loudness, which then goes up and down with what is played; only then is
//! that part made silent. Words that come through all the same are compared in
//! `echo`.
//!
//! From OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::collections::VecDeque;

/// So many pieces the microphone's sound comes after what was played, for the
/// devices' times may put it up to 100 ms before that.
pub(super) const EARLY: usize = 5;
/// And it is up to 300 ms late on top: Bluetooth loudspeakers.
const LATE: usize = EARLY + 16;
/// The microphone stays open for this many pieces after the voice (240 ms).
const HOLD: usize = 12;
/// Pieces that are compared: at least 3 seconds, at most 10.
const ENOUGH: usize = 150;
const MOST: usize = 500;
/// How often that is done: every half second of their talk.
const OFTEN: usize = 25;
/// Pieces for which an echo that was measured counts: 2 minutes.
const LASTS: usize = 6000;
/// How much both have to go up and down together, for 1. Two people who talk at
/// the same time get to 0.65 in ten hours, an echo to 0.8 and more.
const ALIKE: f32 = 0.7;
/// Below this in the last 3 seconds, `MISSES` times in a row, there is no echo
/// any more: the person has put on headphones.
const UNLIKE: f32 = 0.5;
const MISSES: usize = 4;
/// In so many of them the microphone then hears much less than the echo.
const LESS: usize = ENOUGH / 10;
/// The microphone's loudness below which nobody would understand a word.
const FAINT: f32 = 0.0005;

/// What was played lately, the last first, and the microphone's loudness.
type Both = ([f32; LATE], f32);

pub(super) struct Gate {
    /// How loud the computer plays, fading like a room's echo does; and
    /// lately, as loudspeakers may be late.
    played: f32,
    lately: [f32; LATE],
    /// While something played.
    both: VecDeque<Both>,
    fresh: usize,
    misses: usize,
    /// How loud what is played gets to the microphone, for 1: usually, for the
    /// loudest of the last pieces.
    echo: f32,
    /// And at its loudest. With short peaks that is much more.
    peak: f32,
    /// Pieces for which that still counts.
    leaks: usize,
    /// Pieces that still pass after the voice.
    open: usize,
}

fn rms(s: &[f32]) -> f32 {
    (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt()
}

fn loudest(played: &[f32; LATE]) -> f32 {
    played.iter().fold(0.0, |m, v| m.max(*v))
}

impl Gate {
    pub fn new() -> Gate {
        Gate { played: 0.0, lately: [0.0; LATE], both: VecDeque::new(), fresh: 0, misses: 0, echo: 0.0, peak: 0.0, leaks: 0, open: 0 }
    }

    /// The same 20 ms of both sides: the loudspeakers' part of `mine` becomes
    /// silent, the rest stays as it is. Says so when it has just measured that
    /// the microphone hears them, or that it doesn't any more.
    pub fn pass(&mut self, theirs: &[f32], mine: &mut [f32]) -> Option<bool> {
        self.plays(theirs);
        self.hears(mine)
    }

    /// Whether it may leave anything out at the moment.
    pub fn leaks(&self) -> bool {
        self.leaks > 0
    }

    /// The first half of `pass`, while the microphone's sound isn't there yet.
    pub fn plays(&mut self, theirs: &[f32]) {
        self.lately.rotate_right(1);
        self.lately[0] = rms(theirs);
        // An echo is gone after about half a second.
        self.played = loudest(&self.lately).max(self.played * 0.85);
    }

    fn hears(&mut self, mine: &mut [f32]) -> Option<bool> {
        if self.leaks > 0 {
            self.leaks -= 1;
            if self.leaks == 0 {
                // It has to be measured anew.
                self.both.clear();
            }
        }

        let loud = rms(mine);
        let mut found = None;
        if loudest(&self.lately) > 0.004 {
            self.both.push_back((self.lately, loud));
            if self.both.len() > MOST {
                self.both.pop_front();
            }
            self.fresh += 1;
            if self.fresh >= OFTEN && self.both.len() >= ENOUGH {
                self.fresh = 0;
                found = self.measure();
            }
        }

        if self.leaks == 0 || loud > (3.0 * self.echo).max(1.5 * self.peak) * self.played {
            self.open = HOLD;
        } else {
            self.open = self.open.saturating_sub(1);
        }
        if self.open == 0 {
            mine.fill(0.0);
        }
        found
    }

    fn measure(&mut self) -> Option<bool> {
        let echo = self.echo;
        let all = self.both.make_contiguous();
        let last = &all[all.len() - ENOUGH..];
        // An echo only adds to what the person says: where the microphone hears
        // much less than it, there is none.
        let less = last.iter().filter(|b| b.1 < 0.3 * echo * loudest(&b.0)).count();
        if self.leaks > 0 && alike(last).0 < UNLIKE && less >= LESS {
            self.misses += 1;
            if self.misses < MISSES {
                return None;
            }
            // What was before says nothing about now.
            (self.leaks, self.misses) = (0, 0);
            self.both.clear();
            return Some(false);
        }
        self.misses = 0;
        let (much, late) = alike(all);
        if much < ALIKE {
            return None;
        }
        let mut ratios: Vec<f32> = all.iter().map(|b| b.1 / loudest(&b.0)).collect();
        let at = ratios.len() * 6 / 10;
        self.echo = *ratios.select_nth_unstable_by(at, f32::total_cmp).1;
        // What was loud itself, against the very piece that it is the echo of.
        let mut peaks: Vec<f32> = all.iter().filter(|b| b.0[late] >= 0.5 * loudest(&b.0)).map(|b| b.1 / b.0[late]).collect();
        let at = peaks.len() / 2;
        self.peak = if peaks.is_empty() { 0.0 } else { *peaks.select_nth_unstable_by(at, f32::total_cmp).1 };
        self.leaks = LASTS;
        Some(true)
    }
}

/// How much both go up and down together, for the lateness that fits best, and
/// that.
fn alike(both: &[Both]) -> (f32, usize) {
    let n = both.len() as f32;
    // As the ear hears it, and a loud word of the person counts no more than
    // the loudest echo, or it would outweigh all the rest.
    let ear = |loud: f32| (loud + 0.001).ln();
    let mut louds: Vec<f32> = both.iter().map(|b| b.1).collect();
    let at = louds.len() * 8 / 10;
    let most = *louds.select_nth_unstable_by(at, f32::total_cmp).1;
    let mine = |b: &Both| ear(b.1.min(most));
    let mean = both.iter().map(mine).sum::<f32>() / n;
    if mean < ear(FAINT) {
        return (0.0, 0);
    }
    let at = |late: usize| {
        let theirs = both.iter().map(|b| ear(b.0[late])).sum::<f32>() / n;
        let (mut tt, mut mm, mut tm) = (0.0, 0.0, 0.0);
        for (t, m) in both.iter().map(|b| (ear(b.0[late]) - theirs, mine(b) - mean)) {
            (tt, mm, tm) = (tt + t * t, mm + m * m, tm + t * m);
        }
        tm / (tt * mm).sqrt()
    };
    // NaN if one of them is constant, which is not more than anything.
    (0..LATE).map(|late| (at(late), late)).fold((0.0, 0), |most, a| if a.0 > most.0 { a } else { most })
}

#[cfg(test)]
mod tests {
    use super::super::{FRAME, RATE};
    use super::*;

    fn noise(x: &mut u32) -> f32 {
        *x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        *x as i32 as f32 / i32::MAX as f32
    }

    /// Syllables of noise, each as long and as loud as it happens to be.
    fn talk(secs: f64, loud: f32, seed: u32) -> Vec<f32> {
        let (mut x, mut y) = (seed, seed ^ 0x5555);
        let mut out = vec![];
        while out.len() < (secs * RATE) as usize {
            let len = (RATE as f32 * (0.18 + 0.09 * noise(&mut y))) as usize;
            let peak = loud * (0.6 + 0.4 * noise(&mut y));
            out.extend((0..len).map(|i| noise(&mut x) * peak * (std::f32::consts::PI * i as f32 / len as f32).sin()));
        }
        out.truncate((secs * RATE) as usize);
        out
    }

    /// Loudspeakers in a room: later, quieter, and with reflections.
    fn room(s: &[f32], gain: f32, late: usize) -> Vec<f32> {
        let mut out = vec![0.0; s.len()];
        for (ms, g) in [(35, 1.0), (52, 0.5), (90, 0.35), (160, 0.15)] {
            let d = (RATE as usize / 1000) * (ms + late);
            for i in d..s.len() {
                out[i] += s[i - d] * g * gain;
            }
        }
        out
    }

    fn add(to: &mut [f32], at: f64, s: Vec<f32>) {
        for (t, v) in to[(at * RATE) as usize..].iter_mut().zip(s) {
            *t += v;
        }
    }

    /// What passes of `mic`, and whether an echo was measured.
    fn pass(system: &[f32], mic: &[f32]) -> (Vec<f32>, bool) {
        let mut g = Gate::new();
        let mut out = mic.to_vec();
        let mut measured = false;
        for (s, m) in system.chunks(FRAME).zip(out.chunks_mut(FRAME)) {
            measured |= g.pass(s, m) == Some(true);
        }
        assert!(out.iter().zip(mic).all(|(o, m)| *o == 0.0 || o == m), "changed, not silenced");
        (out, measured)
    }

    /// How much of it isn't silent, in seconds `from` to `to`.
    fn part(out: &[f32], from: f64, to: f64) -> f64 {
        let part = &out[(from * RATE) as usize..(to * RATE) as usize];
        part.chunks(FRAME).filter(|f| rms(f) > 0.0).count() as f64 / (part.len() / FRAME) as f64
    }

    #[test]
    fn loudspeakers_are_left_out_and_the_voice_is_not() {
        let quiet = |secs: f64| vec![0.0; (secs * RATE) as usize];
        // They talk for 10 s, then the person, then they again.
        let system = [talk(10.0, 0.2, 1), quiet(4.0), talk(4.0, 0.2, 2)].concat();
        for (gain, late) in [(0.02, 0), (0.15, 0), (0.6, 0), (0.15, 200), (0.6, 200)] {
            // The last one hardly speaks up.
            for loud in [0.15, 0.002] {
                let mut mic = room(&system, gain, late);
                add(&mut mic, 0.0, talk(18.0, 0.0005, 4));
                add(&mut mic, 10.0, talk(4.0, loud, 3));
                let (out, measured) = pass(&system, &mic);
                assert!(measured, "loudspeakers at {gain}, {late}");
                // It takes a few seconds to be sure.
                let echo = part(&out, 4.0, 9.9);
                assert!(echo < 0.05, "loudspeakers at {gain}, {late}: {echo}");
                let own = part(&out, 11.0, 14.0);
                assert!(own > 0.95, "the voice at {loud}, loudspeakers at {gain}, {late}: {own}");
                let later = part(&out, 14.4, 18.0);
                assert!(later < 0.05, "loudspeakers again at {gain}, {late}: {later}");
            }
        }
    }

    /// A loud word now and then doesn't hide the echo of the rest.
    #[test]
    fn loudspeakers_are_found_while_the_person_answers() {
        for seed in 1..10 {
            let mut system = talk(20.0, 0.2, seed);
            // Between their sentences.
            for pause in system.chunks_mut((2.5 * RATE) as usize) {
                pause[..(0.5 * RATE) as usize].fill(0.0);
            }
            let mut mic = room(&system, 0.15, 0);
            add(&mut mic, 0.0, talk(20.0, 0.0005, seed + 100));
            for at in [0.0, 5.0, 10.0, 15.0] {
                add(&mut mic, at, talk(0.5, 0.15, seed + 200));
            }
            assert!(pass(&system, &mic).1, "{seed}");
        }
    }

    /// Then all that the person says passes, however softly; till then talking
    /// for long over the loudspeakers doesn't look like that.
    #[test]
    fn headphones_are_noticed() {
        for seed in 1..10 {
            let system = talk(40.0, 0.2, seed);
            let mut mic = room(&system, 0.15, 0);
            mic[20 * RATE as usize..].fill(0.0);
            add(&mut mic, 0.0, talk(40.0, 0.0005, seed + 100));
            add(&mut mic, 10.0, talk(5.0, 0.15, seed + 200));
            add(&mut mic, 20.0, talk(20.0, 0.03, seed + 300));
            let (out, _) = pass(&system, &mic);
            assert!(part(&out, 15.5, 20.0) < 0.05, "{seed}");
            assert_eq!(part(&out, 30.0, 40.0), 1.0, "{seed}");
        }
    }

    #[test]
    fn what_was_measured_counts_for_two_minutes() {
        for (secs, passes) in [(100.0, 0.0), (125.0, 1.0)] {
            let system = [talk(10.0, 0.2, 1), vec![0.0; (secs * RATE) as usize], talk(1.0, 0.2, 2)].concat();
            let mut mic = room(&system, 0.15, 0);
            add(&mut mic, 0.0, talk(secs + 11.0, 0.0005, 4));
            let (out, _) = pass(&system, &mic);
            assert_eq!(part(&out, secs + 10.4, secs + 10.9), passes, "after {secs}");
        }
    }

    /// Even if only the pauses tell.
    #[test]
    fn steady_sound_with_pauses_is_left_out() {
        let steady = |loud: f32| -> Vec<f32> { (0..8 * RATE as usize).map(|i| if i % 48_000 < 38_400 { loud } else { 0.0 }).collect() };
        let system = steady(0.02);
        let mut mic = steady(0.004);
        mic[..9_600].fill(0.2);
        mic[5 * 48_000..5 * 48_000 + 24_000].fill(0.2);
        let (out, _) = pass(&system, &mic);
        assert_eq!(part(&out, 4.0, 5.0), 0.0);
        assert_eq!(part(&out, 5.0, 5.5), 1.0);
        assert_eq!(part(&out, 6.0, 8.0), 0.0);
    }

    /// Whatever they do, all that the person says passes.
    #[test]
    fn with_headphones_nothing_is_left_out() {
        for seed in 1..30 {
            // They never stop, or it is a noisy line, or both talk at once.
            let system = talk(40.0, 0.2, seed);
            let mut mic = talk(40.0, 0.0005, seed + 100);
            for i in 0..10 {
                add(&mut mic, i as f64 * 4.0, talk(1.0 + (seed % 3) as f64, 0.1, seed * 50 + i));
            }
            let (out, measured) = pass(&system, &mic);
            assert!(!measured, "{seed}");
            assert_eq!(out, mic);
        }
    }
}
