//! Without headphones the microphone also hears the loudspeakers: that part
//! becomes silence, by loudness. Words that come through all the same are
//! compared in `echo`.
//!
//! From OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::collections::VecDeque;

use super::{FRAME, RATE};

/// 300 ms: Bluetooth loudspeakers.
const LATE: usize = 15;
/// The microphone stays open for this many samples after the voice (240 ms).
const HOLD: usize = 12 * FRAME;

pub(super) struct Gate {
    /// How loud the computer plays, fading like a room's echo does; and
    /// lately, as loudspeakers may be late.
    played: f32,
    late: VecDeque<f32>,
    /// The microphone's loudness by what is played, lately.
    ratios: VecDeque<f32>,
    /// How loud what is played gets to the microphone, for 1.
    echo: f32,
    /// Samples that still pass after the voice.
    open: usize,
}

fn rms(s: &[f32]) -> f32 {
    (s.iter().map(|v| v * v).sum::<f32>() / s.len().max(1) as f32).sqrt()
}

impl Gate {
    pub fn new() -> Gate {
        // Until it is known, only a voice louder than the call counts.
        Gate { played: 0.0, late: VecDeque::new(), ratios: VecDeque::new(), echo: 1.0, open: 0 }
    }

    /// What the computer plays.
    pub fn plays(&mut self, s: &[f32]) {
        for f in s.chunks(FRAME) {
            self.late.push_back(rms(f));
            if self.late.len() > LATE {
                self.late.pop_front();
            }
            let loudest = self.late.iter().fold(0.0f32, |m, v| m.max(*v));
            // An echo is gone after about half a second.
            self.played = loudest.max(self.played * 0.85f32.powf(f.len() as f32 / FRAME as f32));
        }
    }

    /// The microphone's sound of the same time: the loudspeakers' part becomes
    /// silent, the rest stays as it is.
    pub fn mine(&mut self, s: &mut [f32]) {
        for f in s.chunks_mut(FRAME) {
            let loud = rms(f);
            if self.played > 0.004 {
                self.ratios.push_back(loud / self.played);
                // 15 seconds.
                if self.ratios.len() > 15 * RATE as usize / FRAME {
                    self.ratios.pop_front();
                }
                if self.ratios.len() >= 25 {
                    let mut r: Vec<f32> = self.ratios.iter().copied().collect();
                    let at = r.len() * 6 / 10;
                    self.echo = *r.select_nth_unstable_by(at, f32::total_cmp).1;
                }
            }
            // While nothing plays, all of it passes, however quiet.
            if loud > 3.0 * self.echo * self.played {
                self.open = HOLD;
            } else {
                self.open = self.open.saturating_sub(f.len());
            }
            if self.open == 0 {
                f.fill(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Syllables of noise, about as talk goes up and down.
    fn talk(secs: f32, loud: f32, seed: u32) -> Vec<f32> {
        let mut x = seed;
        (0..(secs * RATE as f32) as usize)
            .map(|i| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                let t = i as f32 / RATE as f32;
                (x as i32 as f32 / i32::MAX as f32) * loud * (0.55 + 0.45 * (t * 25.0 + seed as f32).sin())
            })
            .collect()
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

    /// The part of `mic` that passes, in seconds `from` to `to`.
    fn passes(system: &[f32], mic: &[f32], from: f32, to: f32) -> f32 {
        let mut g = Gate::new();
        let mut out = mic.to_vec();
        for (s, m) in system.chunks(FRAME).zip(out.chunks_mut(FRAME)) {
            g.plays(s);
            g.mine(m);
        }
        assert!(out.iter().zip(mic).all(|(o, m)| *o == 0.0 || o == m), "changed, not silenced");
        let part = &out[(from * RATE as f32) as usize..(to * RATE as f32) as usize];
        part.chunks(FRAME).filter(|f| rms(f) > 0.0).count() as f32 / (part.len() / FRAME) as f32
    }

    #[test]
    fn loudspeakers_are_left_out_and_the_voice_is_not() {
        let quiet = |secs: f32| vec![0.0; (secs * RATE as f32) as usize];
        // They talk for 6 s, then the person, then both.
        let system = [talk(6.0, 0.2, 1), quiet(4.0), talk(4.0, 0.2, 2)].concat();
        for (gain, late) in [(0.02, 0), (0.15, 0), (0.6, 0), (0.15, 230), (0.6, 230)] {
            // The last one hardly speaks up.
            for loud in [0.15, 0.002] {
                let mut mic = room(&system, gain, late);
                add(&mut mic, 0.0, talk(14.0, 0.001, 4));
                add(&mut mic, 6.0, talk(4.0, loud, 3));
                let echo = passes(&system, &mic, 0.0, 5.9);
                assert!(echo < 0.05, "loudspeakers at {gain}: {echo}");
                let own = passes(&system, &mic, 7.0, 10.0);
                assert!(own > 0.95, "the voice at {loud}, loudspeakers at {gain}: {own}");
                let later = passes(&system, &mic, 10.3, 14.0);
                assert!(later < 0.05, "loudspeakers again at {gain}: {later}");
            }
        }
        // With headphones the voice also passes while they talk.
        let mut mic = talk(14.0, 0.001, 4);
        add(&mut mic, 11.0, talk(2.0, 0.15, 5));
        let both = passes(&system, &mic, 11.1, 12.9);
        assert!(both > 0.9, "{both}");
    }
}
