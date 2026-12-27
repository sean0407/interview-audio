//! An hour of talk on both sides, at its own speed, as an app would hear it:
//! with pauses, a change of language in between, and nothing lost, said twice,
//! late or piling up. By hand: the workflow "An hour of talk".

use std::time::{Duration, Instant};

use interview_audio::{Event, Input, Lang, Session, Speaker};

use super::{EN, MINE, RATE, THEIRS, ZH, folder, none_lost, silence, wav, x_asr};

/// Between two sentences, in seconds. The model takes 0.7 for an end.
const PAUSES: [f64; 7] = [0.4, 1.6, 3.5, 0.9, 8.0, 2.2, 25.0];
/// The language changes so many times less one.
const BLOCKS: usize = 6;

struct Said {
    speaker: Speaker,
    block: usize,
    /// Which clip.
    clip: String,
    start: f64,
    end: f64,
    text: String,
    /// Silence before and after it.
    before: f64,
    after: f64,
}

fn lang(block: usize) -> Lang {
    if block % 2 == 0 { ZH } else { EN }
}

/// The sound of one side and what is said in it. The two sides never say the
/// same: that would be an echo.
fn talk(speaker: Speaker, block_secs: f64) -> (Vec<f32>, Vec<Said>) {
    let sounds = folder("SPEECH_SOUNDS");
    let texts = include_str!("../../bench/windows/clips.tsv");
    let list = std::fs::read_to_string(sounds.join("list.tsv")).unwrap();
    let clips: Vec<_> = list
        .lines()
        .map(|l| l.split('\t').collect::<Vec<_>>())
        .filter(|r| r[2].trim_start_matches(char::is_alphabetic).parse::<usize>().unwrap() % 2 == (speaker == MINE) as usize)
        .map(|r| {
            let text = texts.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|t| t[0] == r[2]).unwrap()[2];
            let (a, b): (f64, f64) = (r[3].parse().unwrap(), r[4].parse().unwrap());
            let at = |t: f64| (t * RATE as f64) as usize;
            (if r[1] == "zh-TW" { ZH } else { EN }, text, r[0].to_string(), wav(&sounds.join(r[0]))[at(a)..at(b)].to_vec())
        })
        .collect();
    let mut sound = silence((block_secs * BLOCKS as f64) as usize + 10);
    let (mut said, mut n): (Vec<Said>, usize) = (vec![], (speaker == MINE) as usize * 3);
    for block in 0..BLOCKS {
        let of: Vec<_> = clips.iter().filter(|c| c.0 == lang(block)).collect();
        let border = (block + 1) as f64 * block_secs;
        let mut at = block as f64 * block_secs + 2.0 + n as f64 % 3.0;
        loop {
            let (_, text, clip, samples) = of[n % of.len()];
            let end = at + samples.len() as f64 / RATE as f64;
            if end > border - 1.5 {
                break;
            }
            let i = (at * RATE as f64) as usize;
            sound[i..i + samples.len()].copy_from_slice(samples);
            let before = at - said.last().map_or(0.0, |s| s.end);
            if let Some(s) = said.last_mut() {
                s.after = before;
            }
            said.push(Said { speaker, block, clip: clip.clone(), start: at, end, text: text.to_string(), before, after: 10.0 });
            at = end + PAUSES[n % PAUSES.len()];
            n += 1;
        }
    }
    (sound, said)
}

/// As measure.py counts: each Chinese character, each word of others. Letters
/// that stand alone are one word, as "K P I" is KPI.
fn tokens(text: &str) -> Vec<String> {
    let mut all: Vec<String> = vec![String::new()];
    for c in text.to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            all.last_mut().unwrap().push(c);
        } else {
            all.push(if c.is_alphanumeric() { c.to_string() } else { String::new() });
            all.push(String::new());
        }
    }
    all.retain(|t| !t.is_empty());
    let mut words: Vec<String> = vec![];
    let mut spelt = false;
    for t in all {
        let letter = t.len() == 1 && t.as_bytes()[0].is_ascii_alphabetic();
        match words.last_mut() {
            Some(w) if letter && spelt => w.push_str(&t),
            _ => words.push(t),
        }
        spelt = letter;
    }
    words
}

/// Wrong tokens, and the most of them in a row that are missing or too many.
fn compare(want: &[String], got: &[String]) -> (usize, usize, usize) {
    let w = got.len() + 1;
    let mut d = vec![0u32; (want.len() + 1) * w];
    for i in 0..=want.len() {
        for j in 0..w {
            d[i * w + j] = match (i, j) {
                (0, n) | (n, 0) => n as u32,
                _ => (d[(i - 1) * w + j - 1] + (want[i - 1] != got[j - 1]) as u32).min(d[(i - 1) * w + j] + 1).min(d[i * w + j - 1] + 1),
            };
        }
    }
    let (mut i, mut j, mut run, mut most) = (want.len(), got.len(), [0; 2], [0; 2]);
    while i + j > 0 {
        let here = d[i * w + j];
        if i > 0 && j > 0 && here == d[(i - 1) * w + j - 1] + (want[i - 1] != got[j - 1]) as u32 {
            (i, j, run) = (i - 1, j - 1, [0; 2]);
        } else if i > 0 && here == d[(i - 1) * w + j] + 1 {
            (i, run) = (i - 1, [run[0] + 1, 0]);
        } else {
            (j, run) = (j - 1, [0, run[1] + 1]);
        }
        most = [most[0].max(run[0]), most[1].max(run[1])];
    }
    (d[want.len() * w + got.len()] as usize, most[0], most[1])
}

#[test]
fn the_counting_is_right() {
    let t = |s: &str| tokens(s);
    assert_eq!(t("我用 PostgreSQL，3.5"), ["我", "用", "postgresql", "3", "5"]);
    assert_eq!(t("K P I 和 A B test"), ["kpi", "和", "ab", "test"]);
    assert_eq!(compare(&t("一二三四"), &t("一二三四")), (0, 0, 0));
    assert_eq!(compare(&t("一二三四"), &t("一四")), (2, 2, 0));
    assert_eq!(compare(&t("一二三"), &t("一二三一二三")), (3, 0, 3));
}

/// What this process has asked for and not given back, in MB.
fn memory() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        size: u32,
        faults: u32,
        /// The last is the private use.
        rest: [usize; 9],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn K32GetProcessMemoryInfo(process: *mut std::ffi::c_void, to: *mut Counters, size: u32) -> i32;
    }
    let mut c = Counters { size: size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: `c` is as long as it says, and of the documented form.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.size) };
    assert!(ok != 0, "no numbers from Windows");
    c.rest[8] as f64 / 1048576.0
}

#[test]
#[ignore = "takes SPEECH_MINUTES, or an hour: the workflow \"An hour of talk\""]
fn an_hour_of_talk() {
    let minutes: f64 = std::env::var("SPEECH_MINUTES").map_or(60.0, |m| m.parse().unwrap());
    let block_secs = minutes * 60.0 / BLOCKS as f64;
    let ((theirs, a), (mine, b)) = (talk(THEIRS, block_secs), talk(MINE, block_secs));
    let said: Vec<Said> = a.into_iter().chain(b).collect();
    println!("{} sentences in {minutes} minutes", said.len());
    drop(x_asr().open(ZH).map(|h| h.finish()));

    let length = theirs.len() as f64 / RATE as f64;
    let start = Instant::now();
    let s = Session::start(Input::Samples { theirs, mine, realtime: true }, ZH, x_asr()).expect("start");
    // Text, from, to, when it came.
    let mut written: Vec<(Speaker, String, f64, f64, f64)> = vec![];
    // Where a sentence ended, and when it came: also of those void later.
    let mut settled: Vec<(Speaker, f64, f64)> = vec![];
    let (mut got, mut block, mut used) = (vec![], 0, vec![]);
    let mut take = |e: Event, now: f64| match e {
        Event::Final { speaker, text, span } => {
            settled.push((speaker, span.end, now));
            written.push((speaker, text, span.start, span.end, now));
        }
        // What it had written since then is void.
        Event::Lang { speaker, from, lang } => {
            println!("{now:.1}: {speaker:?} in {lang:?} from {from:.1}");
            written.retain(|w| w.0 != speaker || w.2 < from);
        }
        Event::Partial { .. } => {}
        other => got.push(other),
    };
    while start.elapsed().as_secs_f64() < length {
        if let Ok(e) = s.events().recv_timeout(Duration::from_millis(20)) {
            take(e, start.elapsed().as_secs_f64());
        }
        let now = start.elapsed().as_secs_f64();
        if block + 1 < BLOCKS && now >= (block + 1) as f64 * block_secs {
            block += 1;
            s.set_lang(lang(block));
        }
        if now >= used.len() as f64 * length / 60.0 {
            used.push(memory());
        }
    }
    let end = start.elapsed().as_secs_f64();
    s.stop().into_iter().for_each(|e| take(e, end));
    none_lost(&got);
    println!("memory, MB: {:?}", used.iter().map(|m| m.round()).collect::<Vec<_>>());

    let mut wrong = vec![];
    let mut at_first = std::collections::HashMap::new();
    let mut slowest = (f64::MIN, THEIRS, "");
    for block in 0..BLOCKS {
        for speaker in [THEIRS, MINE] {
            let (from, to) = (block as f64 * block_secs, (block + 1) as f64 * block_secs);
            let here: Vec<&Said> = said.iter().filter(|s| s.speaker == speaker && s.block == block).collect();
            let mut finals: Vec<_> = written.iter().filter(|w| w.0 == speaker && w.2 >= from && w.2 < to).collect();
            finals.sort_by(|a, b| a.2.total_cmp(&b.2));
            let want = tokens(&here.iter().map(|s| s.text.as_str()).collect::<Vec<_>>().join(" "));
            let have = tokens(&finals.iter().map(|w| w.1.as_str()).collect::<Vec<_>>().join(" "));
            let (errors, missing, more) = compare(&want, &have);
            let rate = errors as f64 / want.len().max(1) as f64;
            // Where it says a sentence begins, and when it is settled.
            let begins = |s: &Said| finals.iter().map(|w| w.2 - s.start).min_by(|a, b| a.abs().total_cmp(&b.abs())).unwrap_or(f64::INFINITY);
            let off: Vec<(&str, f64)> = here.iter().filter(|s| s.before > 1.5).map(|s| (s.clip.as_str(), begins(s))).collect();
            // Each clip against itself, the first time it was said: some words
            // always come later than others.
            let mut moved: Vec<f64> = off.iter().map(|(clip, at)| at - *at_first.entry((speaker == MINE, *clip)).or_insert(*at)).collect();
            moved.sort_by(f64::total_cmp);
            let drift = moved.get(moved.len() / 2).copied().unwrap_or(0.0);
            let late: Vec<f64> = here
                .iter()
                .filter(|s| s.after > 3.4)
                .map(|s| settled.iter().filter(|w| w.0 == speaker && (w.1 - s.end).abs() < 1.0).map(|w| w.2 - s.end).reduce(f64::min).unwrap_or(f64::INFINITY))
                .collect();
            for (s, late) in here.iter().filter(|s| s.after > 3.4).zip(&late) {
                if *late > slowest.0 {
                    slowest = (*late, speaker, &s.text);
                }
            }
            let most = off.iter().fold(0.0f64, |m, x| m.max(x.1.abs()));
            println!(
                "block {block} {speaker:?}: {} sentences, {:.1}% of {} tokens wrong, at most {missing} missing and {more} too many in a row; begins at most {most:.2} s off, {drift:+.2} s from the first time; settled at most {:.2} s after its end",
                here.len(), rate * 100.0, want.len(), late.iter().fold(f64::MIN, |m, x| m.max(*x))
            );
            if rate > 0.2 || missing >= 8 || more >= 8 {
                wrong.push(format!("block {block} {speaker:?}: words lost or said twice\nwant {want:?}\nhave {:?}", finals.iter().map(|w| (&w.1, w.2, w.3)).collect::<Vec<_>>()));
            }
            if most > 1.0 || drift.abs() > 0.1 {
                wrong.push(format!("block {block} {speaker:?}: its times are off: {off:.2?}, moved {moved:.2?}"));
            }
            if late.iter().any(|l| !(0.0..3.0).contains(l)) {
                wrong.push(format!("block {block} {speaker:?}: settled too late or never: {late:.2?}\n{:?}", finals.iter().map(|w| (&w.1, w.2, w.3, w.4)).collect::<Vec<_>>()));
            }
        }
    }
    let (late, speaker, text) = slowest;
    println!("slowest: {speaker:?} settled {late:.2} s after its end: {text}");
    if late > 2.7 {
        println!("::warning::the slowest sentence took {late:.2} s, more than the 2.7 it should; 3 is the limit");
    }
    // The first minutes fill what is kept anyway.
    // At the very end the sound given to the session is let go.
    let growth = used[used.len() - 2] - used[used.len() / 6];
    println!("memory grew by {growth:.0} MB after the first sixth");
    if growth > 100.0 {
        wrong.push(format!("memory grew by {growth:.0} MB"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
}
