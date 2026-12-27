//! How many of the loudspeakers' sentences get through as the person's own, with
//! the engine for Windows: with the full second that each may wait, and as it
//! is, where it waits only for the other side's words. By hand: the workflow
//! "An hour of talk".

use std::path::PathBuf;
use std::sync::atomic::Ordering::SeqCst;

use super::gate::Gate;
use super::lane::SOONER;
use super::*;
use crate::{Heard, Hearing, Input};

const LOUD: f32 = 0.05;
const ROOM: f32 = 0.04;
/// Tells `Late` which side it hears. Nobody would hear that.
const MARK: f32 = 0.0005;

/// A room, as (seconds later, how loud), and a microphone that makes all as loud
/// as the rest, the room's own noise too: `Gate` can't tell by the loudness that
/// it is an echo, so only the words do.
fn microphone(played: &[f32], room: &[(f64, f32)]) -> Vec<f32> {
    let mut heard = vec![0.0; played.len()];
    for (late, loud) in room {
        let late = (late * RATE) as usize;
        heard[late..].iter_mut().zip(played).for_each(|(h, p)| *h += p * loud);
    }
    let (mut gain, mut hiss, mut x) = (1.0, 0.0, 1u32);
    let mut out = vec![];
    for piece in heard.chunks(FRAME) {
        let loud = (piece.iter().map(|v| v * v).sum::<f32>() / piece.len() as f32).sqrt();
        let to = LOUD / loud.max(0.01);
        // Up to that loudness it is noise.
        let noise = (ROOM * ROOM - (loud * to).powi(2)).max(0.0).sqrt() * 3f32.sqrt();
        for (i, v) in piece.iter().enumerate() {
            let part = i as f32 / FRAME as f32;
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            out.push(v * (gain + (to - gain) * part) + x as i32 as f32 / i32::MAX as f32 * (hiss + (noise - hiss) * part));
        }
        (gain, hiss) = (to, noise);
    }
    out
}

struct Talk {
    /// What the loudspeakers play, and how many sentences.
    theirs: Vec<f32>,
    said: usize,
    /// What the person says, and from when to when, in seconds.
    own: Vec<f32>,
    when: Vec<(f64, f64)>,
}

/// After every four sentences of theirs one of the person's own, before the last
/// of theirs is written down and shortly before they go on.
fn talk(minutes: f64) -> Talk {
    let sounds = PathBuf::from(std::env::var_os("SPEECH_SOUNDS").expect("SPEECH_SOUNDS"));
    let list = std::fs::read_to_string(sounds.join("list.tsv")).unwrap();
    let silence = |secs: f64| vec![0.0; (secs * RATE) as usize];
    let mut t = Talk { theirs: silence(1.0), said: 0, own: silence(1.0), when: vec![] };
    t.theirs[..FRAME].fill(MARK);
    for (n, row) in list.lines().map(|l| l.split('\t').collect::<Vec<_>>()).cycle().enumerate() {
        if t.theirs.len() as f64 > (minutes * 60.0 - 12.0) * RATE {
            break;
        }
        let wav = std::fs::read(sounds.join(row[0])).unwrap();
        let samples: Vec<f32> = wav[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        let at = |i: usize| (row[i].parse::<f64>().unwrap() * RATE) as usize;
        let clip = &samples[at(3)..at(4)];
        let quiet = vec![0.0; clip.len()];
        if n % 5 == 4 {
            let from = t.own.len() as f64 / RATE;
            t.when.push((from, from + clip.len() as f64 / RATE));
            t.own.extend(clip);
            t.theirs.extend(quiet);
        } else {
            t.theirs.extend(clip);
            t.own.extend(quiet);
            t.said += 1;
        }
        let pause = silence([0.4, 1.6, 0.9, 0.5, 0.5][n % 5]);
        t.theirs.extend(&pause);
        t.own.extend(&pause);
    }
    t.theirs.extend(silence(4.0));
    t.own.extend(silence(4.0));
    t
}

/// The engine, with another word on whether its words stay; the loudspeakers'
/// come `late`.
struct Late {
    engine: Arc<dyn Engine>,
    words_stay: bool,
    late: Duration,
}

struct LateEar {
    ear: Box<dyn Hearing>,
    late: Duration,
    begun: bool,
    wait: VecDeque<(Instant, Heard)>,
}

impl Engine for Late {
    fn words_stay(&self) -> bool {
        self.words_stay
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        Ok(Box::new(LateEar { ear: self.engine.open(lang)?, late: self.late, begun: false, wait: VecDeque::new() }))
    }
}

impl Hearing for LateEar {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        if !std::mem::replace(&mut self.begun, true) && samples[0] != MARK {
            self.late = Duration::ZERO;
        }
        self.ear.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        let late = if self.begun { self.late } else { Duration::ZERO };
        self.wait.extend(self.ear.poll().into_iter().map(|h| (Instant::now() + late, h)));
        std::iter::from_fn(|| self.wait.pop_front_if(|w| w.0 <= Instant::now()).map(|w| w.1)).collect()
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        self.wait.into_iter().map(|w| w.1).chain(self.ear.finish()).collect()
    }
}

/// The sentences of the loudspeakers that count as the person's, and how many
/// of the person's own there are.
fn through(theirs: Vec<f32>, mine: Vec<f32>, when: &[(f64, f64)], engine: Late) -> (Vec<String>, usize) {
    let secs = mine.len() as f64 / RATE;
    let s = crate::Session::start(Input::Samples { theirs, mine, realtime: true }, Lang::ZhTw, Arc::new(engine)).unwrap();
    sleep(Duration::from_secs_f64(secs));
    let (mut echoes, mut own) = (vec![], vec![false; when.len()]);
    for e in s.stop() {
        if let Event::Final { speaker: Speaker::Mine, text, span } = e {
            let middle = (span.start + span.end) / 2.0;
            match when.iter().position(|w| w.0 < middle && middle < w.1) {
                Some(i) => own[i] = true,
                None => echoes.push(text),
            }
        }
    }
    (echoes, own.iter().filter(|o| **o).count())
}

#[test]
#[ignore = "takes 12 minutes: the workflow \"An hour of talk\""]
fn no_more_echoes_get_through_than_with_the_full_wait() {
    let t = talk(3.0);
    let desk: &[(f64, f32)] = &[(0.15, 1.0)];
    let hall: &[(f64, f32)] = &[(0.15, 1.0), (0.185, 0.6), (0.24, 0.45), (0.33, 0.3), (0.45, 0.2), (0.6, 0.12)];
    let [desk, hall] = [desk, hall].map(|room| {
        let mut mine = microphone(&t.theirs, room);
        mine.iter_mut().zip(&t.own).for_each(|(m, o)| *m += o);
        let mut gate = Gate::new();
        let found = t.theirs.chunks(FRAME).zip(mine.chunks(FRAME)).filter(|(t, m)| gate.pass(t, &mut m.to_vec()) == Some(true)).count();
        assert_eq!(found, 0, "the loudness gives it away, so the words aren't compared");
        mine
    });
    let model = crate::x_asr::local_from(PathBuf::from(std::env::var_os("SPEECH_MODEL").expect("SPEECH_MODEL")));
    assert!(model.words_stay());
    drop(model.open(Lang::ZhTw).map(|h| h.finish()));
    let engine = |words_stay, late| Late { engine: model.clone(), words_stay, late: Duration::from_secs_f64(late) };
    // Both at the same time: the computer is as busy for the one as the other.
    let both = |a: (&[f32], &[f32], Late), b: (&[f32], &[f32], Late)| {
        std::thread::scope(|s| [a, b].map(|(theirs, mine, e)| s.spawn(|| through(theirs.to_vec(), mine.to_vec(), &t.when, e))).map(|h| h.join().unwrap()))
    };
    let silent = vec![0.0; t.theirs.len()];
    let alone = both((&silent, &desk, engine(true, 0.0)), (&silent, &hall, engine(true, 0.0))).map(|a| a.0.len());
    println!("echoes: {} sentences played; with silent loudspeakers {alone:?} are understood, at a desk and in a hall", t.said);
    let mut wrong = vec![];
    for (name, mine, late, alone) in [("a desk", &desk, 0.0, alone[0]), ("a desk, their words 0.9 s late", &desk, 0.9, alone[0]), ("a hall", &hall, 0.0, alone[1])] {
        SOONER.store(0, SeqCst);
        let [(full, own_full), (now, own)] = both((&t.theirs, mine, engine(false, late)), (&t.theirs, mine, engine(true, late)));
        let sooner = SOONER.load(SeqCst);
        println!(
            "echoes, {name}: {} got through with the full wait, {} now, of {alone}; {own_full} and {own} of the person's {} came; {sooner} sentences didn't wait as long\n  full: {full:?}\n  now: {now:?}",
            full.len(), now.len(), t.when.len()
        );
        // Without the first ones it proves nothing.
        for (bad, what) in [
            (alone * 3 < t.said * 2, "the echo can't be understood"),
            (full.len() * 2 > alone, "the full wait doesn't hold most of them back"),
            (sooner == 0, "none waited less"),
            (now.len() > full.len(), "more echoes get through"),
            (own * 3 < t.when.len() * 2 || own + 1 < own_full, "the person's own words are missing"),
        ] {
            if bad {
                wrong.push(format!("{name}: {what}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
