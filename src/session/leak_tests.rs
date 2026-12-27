//! How many of the loudspeakers' sentences get through as the person's own, with
//! the engine for Windows: with the wait there is, and with the full second
//! after each sentence that there was. By hand: the workflow "An hour of talk".

use std::path::PathBuf;

use super::gate::Gate;
use super::lane::OTHER_WRITTEN;
use super::*;
use crate::Input;

/// A room and a microphone that makes all as loud as the rest, the room's own
/// noise too: `Gate` can't tell by the loudness that it is an echo, so only the
/// words do.
fn microphone(played: &[f32]) -> Vec<f32> {
    let late = (0.15 * RATE) as usize;
    let heard: Vec<f32> = std::iter::repeat_n(0.0, late).chain(played.iter().copied()).take(played.len()).collect();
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

const LOUD: f32 = 0.05;
const ROOM: f32 = 0.04;

/// What the loudspeakers play, and how many sentences.
fn talk(minutes: f64) -> (Vec<f32>, usize) {
    let sounds = PathBuf::from(std::env::var_os("SPEECH_SOUNDS").expect("SPEECH_SOUNDS"));
    let list = std::fs::read_to_string(sounds.join("list.tsv")).unwrap();
    let (mut out, mut n) = (vec![0.0; RATE as usize], 0);
    for row in list.lines().map(|l| l.split('\t').collect::<Vec<_>>()).cycle() {
        if out.len() as f64 > (minutes * 60.0 - 12.0) * RATE {
            break;
        }
        let wav = std::fs::read(sounds.join(row[0])).unwrap();
        let samples: Vec<f32> = wav[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
        let at = |i: usize| (row[i].parse::<f64>().unwrap() * RATE) as usize;
        out.extend(&samples[at(3)..at(4)]);
        out.extend(vec![0.0; ([0.4, 1.6, 0.9, 2.2, 0.6][n % 5] * RATE) as usize]);
        n += 1;
    }
    out.extend(vec![0.0; 4 * RATE as usize]);
    (out, n)
}

#[test]
#[ignore = "takes 12 minutes: the workflow \"An hour of talk\""]
fn no_more_echoes_get_through_than_with_the_longer_wait() {
    let (theirs, said) = talk(4.0);
    let mine = microphone(&theirs);
    let mut gate = Gate::new();
    let found = theirs.chunks(FRAME).zip(mine.chunks(FRAME)).filter(|(t, m)| gate.pass(t, &mut m.to_vec()) == Some(true)).count();
    assert_eq!(found, 0, "the loudness gives it away, so the words aren't compared");
    let folder = PathBuf::from(std::env::var_os("SPEECH_MODEL").expect("SPEECH_MODEL"));
    let engine = crate::x_asr::local_from(folder);
    drop(engine.open(Lang::ZhTw).map(|h| h.finish()));
    let through = [("before", Some(None), true), ("now", None, true), ("with silent loudspeakers", None, false)].map(|(name, other, plays)| {
        OTHER_WRITTEN.set(other);
        let input = Input::Samples { theirs: if plays { theirs.clone() } else { vec![0.0; theirs.len()] }, mine: mine.clone(), realtime: true };
        let s = crate::Session::start(input, Lang::ZhTw, engine.clone()).unwrap();
        std::thread::sleep(Duration::from_secs_f64(theirs.len() as f64 / RATE));
        let got = s.stop();
        let of = |who: Speaker| -> Vec<String> {
            got.iter().filter_map(|e| if let Event::Final { speaker, text, .. } = e { (*speaker == who).then(|| text.clone()) } else { None }).collect()
        };
        let (theirs, mine) = (of(Speaker::Theirs), of(Speaker::Mine));
        println!("echoes, {name}: {said} sentences played, {} written down, {} got through as the person's: {mine:?}", theirs.len(), mine.len());
        mine.len()
    });
    // Else it proves nothing.
    assert!(through[2] * 3 >= said * 2, "the echo can't be understood: {through:?}");
    assert!(through[1] <= through[0], "more echoes get through: {through:?}");
}
