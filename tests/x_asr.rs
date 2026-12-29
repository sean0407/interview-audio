//! The real speech model on Windows: what any engine has to do, and what it
//! writes. Needs its folder (SPEECH_MODEL) and the sounds that
//! `bench/windows/measure.py make` speaks (SPEECH_SOUNDS); the workflow "Local
//! engine" makes both. No microphone.

#![cfg(all(windows, feature = "local"))]

mod hearing;
mod hour;
mod times;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use hearing::{hearing_contract, hearing_keeps_a_backlog};
use interview_audio::engine::local_from;
use interview_audio::{Engine, Event, Heard, Hearing, Input, Lang, Session, Span, Speaker, Why};

const ZH: Lang = Lang::ZhTw;
const EN: Lang = Lang::EnUs;
const THEIRS: Speaker = Speaker::Theirs;
const MINE: Speaker = Speaker::Mine;
const RATE: usize = 48000;
const PATIENCE: Duration = Duration::from_secs(60);

fn folder(name: &str) -> PathBuf {
    let f = PathBuf::from(std::env::var_os(name).unwrap_or_else(|| panic!("{name} is not set; see the top of this file")));
    assert!(f.is_dir(), "{name}: no folder {}", f.display());
    f
}

/// One for all tests: it takes seconds to load, and an app has one too.
fn x_asr() -> Arc<dyn Engine> {
    static ONE: OnceLock<Arc<dyn Engine>> = OnceLock::new();
    ONE.get_or_init(|| local_from(folder("SPEECH_MODEL"))).clone()
}

struct Clip {
    samples: Vec<f32>,
    start: f64,
    end: f64,
}

/// As measure.py writes it.
fn wav(path: &Path) -> Vec<f32> {
    let b = std::fs::read(path).unwrap();
    assert!(&b[36..40] == b"data" && b[24..28] == 48000u32.to_le_bytes());
    b[44..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect()
}

/// A clip of clips.tsv in the first voice there is: speech, then 3 seconds of
/// silence.
fn clip(name: &str) -> Clip {
    let sounds = folder("SPEECH_SOUNDS");
    let list = std::fs::read_to_string(sounds.join("list.tsv")).unwrap();
    let row: Vec<&str> = list.lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|r| r[2] == name).expect("in list.tsv");
    let samples = wav(&sounds.join(row[0]));
    Clip { samples, start: row[3].parse().unwrap(), end: row[4].parse().unwrap() }
}

fn silence(secs: usize) -> Vec<f32> {
    vec![0.0; secs * RATE]
}

fn finals(got: &[Event], of: Speaker) -> Vec<(String, Span)> {
    got.iter().filter_map(|e| if let Event::Final { speaker, text, span } = e { (*speaker == of).then(|| (text.clone(), *span)) } else { None }).collect()
}

/// Only letters, small: what is a word and what a space isn't the point here.
fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

fn all(of: &[(String, Span)]) -> String {
    plain(&of.iter().map(|f| f.0.as_str()).collect::<String>())
}

fn none_lost(got: &[Event]) {
    let bad: Vec<_> = got.iter().filter(|e| matches!(e, Event::Lost { .. } | Event::LangFailed { .. })).collect();
    assert!(bad.is_empty(), "{bad:?}");
}

/// Events until `done`, each with when it came.
fn until(s: &Session, got: &mut Vec<Event>, what: &str, done: impl Fn(&[Event]) -> bool) {
    let t = Instant::now();
    while !done(got) {
        assert!(t.elapsed() < PATIENCE, "never {what}: {got:?}");
        got.extend(s.events().recv_timeout(Duration::from_millis(50)));
    }
}

fn both(got: &[Event], is: impl Fn(&Event) -> Option<Speaker>) -> bool {
    [THEIRS, MINE].iter().all(|w| got.iter().any(|e| is(e) == Some(*w)))
}

fn ready(e: &Event) -> Option<Speaker> {
    if let Event::Ready(s) = e { Some(*s) } else { None }
}

// ---- what any engine has to do ----

#[test]
fn it_does_what_any_engine_has_to() {
    hearing_contract(x_asr());
}

fn backlog(lang: Lang, name: &str) {
    let mut ten = clip(name).samples;
    ten.resize(10 * RATE, 0.0);
    hearing_keeps_a_backlog(x_asr(), lang, &ten.repeat(12));
}

#[test]
fn two_minutes_at_once_are_all_written_down_in_chinese() {
    backlog(ZH, "plain1");
}

#[test]
fn two_minutes_at_once_are_all_written_down_in_english() {
    backlog(EN, "en1");
}

#[test]
fn no_words_out_of_silence_or_noise() {
    let mut x = 1u32;
    let noise: Vec<f32> = (0..10 * RATE)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x as i32 as f32 / i32::MAX as f32) * 0.003
        })
        .collect();
    let s = Session::start(Input::Samples { theirs: noise, mine: silence(10), realtime: false }, ZH, x_asr()).expect("start");
    let mut got = vec![];
    until(&s, &mut got, "ready", |got| both(got, ready));
    std::thread::sleep(Duration::from_secs(5));
    got.extend(s.stop());
    assert!(!got.iter().any(|e| matches!(e, Event::Final { .. })), "words out of nothing: {got:?}");
    none_lost(&got);
}

// ---- what it writes ----

#[test]
fn both_sides_as_they_speak() {
    let (zh, en) = (clip("mixed1"), clip("en1"));
    let (zh_end, en_end) = (zh.end, en.end);
    let mut theirs = zh.samples;
    theirs.extend(silence(3));
    // Loaded before: how long after the talk the words come is measured here.
    drop(x_asr().open(ZH).map(|h| h.finish()));
    let s = Session::start(Input::Samples { theirs, mine: en.samples, realtime: true }, ZH, x_asr()).expect("start");
    let (start, mut got, mut last) = (Instant::now(), vec![], [0.0f64; 2]);
    while start.elapsed() < Duration::from_secs_f64(zh_end.max(en_end) + 4.0) {
        if let Ok(e) = s.events().recv_timeout(Duration::from_millis(20)) {
            if let Event::Final { speaker, .. } = &e {
                last[(*speaker == MINE) as usize] = start.elapsed().as_secs_f64();
            }
            got.push(e);
        }
    }
    let late = [last[0] - zh_end, last[1] - en_end];
    println!("last sentence settled {late:?} seconds after the talk");
    let spoken = [finals(&got, THEIRS), finals(&got, MINE)];
    println!("{spoken:#?}");
    got.extend(s.stop());
    none_lost(&got);
    assert!(late.iter().all(|l| *l < 3.0), "settled {late:?} seconds after the talk");
    for (side, begin, end) in [(&spoken[0], zh.start, zh_end), (&spoken[1], en.start, en_end)] {
        assert!(!side.is_empty());
        let (first, last) = (side[0].1, side.last().unwrap().1);
        assert!((first.start - begin).abs() < 0.8 && (last.end - end).abs() < 0.8, "talk from {begin} to {end}, written as from {} to {}", first.start, last.end);
        assert!(side.iter().all(|f| f.1.start <= f.1.end) && side.windows(2).all(|w| w[0].1.end <= w[1].1.start), "{side:?}");
    }
    // The writing of Taiwan, and nothing from the other side.
    let zh = all(&spoken[0]);
    assert!(!zh.contains(|c| "们说简网库过为时对请问后资数据".contains(c)), "{zh}");
    assert!(zh.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) && !all(&spoken[1]).chars().any(|c| c > '\u{2e80}'), "{spoken:?}");
}

#[test]
fn finish_gives_the_last_words() {
    for (lang, name) in [(EN, "en1"), (ZH, "plain1")] {
        let c = clip(name);
        // All of it, in peace, to compare with.
        let hear = |samples: &[f32]| {
            let mut h = x_asr().open(lang).expect("open");
            samples.chunks(4800).for_each(|s| h.push(s).expect("push"));
            plain(&h.finish().iter().filter_map(|h| if let Heard::Final(t, _) = h { Some(t.as_str()) } else { None }).collect::<String>())
        };
        let (whole, cut) = (hear(&c.samples), hear(&c.samples[..((c.end + 0.05) * RATE as f64) as usize]));
        assert!(whole.chars().count() > 5, "{whole}");
        let end: String = whole.chars().skip(whole.chars().count() - 3).collect();
        assert!(cut.ends_with(&end), "{cut:?} instead of {whole:?}");
    }
}

/// The first words after 25 seconds without any, as when the other one talks.
#[test]
fn the_first_words_after_a_long_silence_are_there() {
    let names: Vec<String> = (1..=8).map(|i| format!("plain{i}")).chain((1..=12).map(|i| format!("mixed{i}"))).collect();
    let mut lost = vec![];
    for (i, name) in names.iter().enumerate() {
        let speech = |name: &str| {
            let c = clip(name);
            c.samples[(c.start * RATE as f64) as usize..(c.end * RATE as f64) as usize].to_vec()
        };
        let sound = [silence(1), speech(&names[(i + 7) % names.len()]), silence(25)].concat();
        let begins = sound.len() as f64 / RATE as f64;
        let mut h = x_asr().open(ZH).expect("open");
        [sound, speech(name), silence(1)].concat().chunks(4800).for_each(|s| h.push(s).expect("push"));
        // Its end is what `finish` waits for; before that it takes its time.
        let (mut heard, t) = (vec![], Instant::now());
        while t.elapsed() < Duration::from_secs(20) && !heard.iter().any(|h| matches!(h, Heard::Partial(_, s) if s.start > begins - 1.0 && s.end > s.start + 1.0)) {
            heard.extend(h.poll());
            std::thread::sleep(Duration::from_millis(20));
        }
        heard.extend(h.finish());
        let got: String = heard.iter().filter_map(|h| if let Heard::Final(t, s) = h { (s.start > begins - 1.0).then_some(t.as_str()) } else { None }).collect();
        let text = include_str!("../bench/windows/clips.tsv").lines().map(|l| l.split('\t').collect::<Vec<_>>()).find(|r| r[0] == name).unwrap()[2];
        let first: Vec<char> = plain(text).chars().take(3).collect();
        if !plain(&got).chars().take(4).any(|c| first.contains(&c)) {
            lost.push((name, got));
        }
    }
    // One in twenty begins with a word the model doesn't know, silence or not.
    println!("first words lost: {lost:?}");
    assert!(lost.len() <= 1, "{lost:?}");
}

#[test]
fn talk_without_a_pause_is_settled_on_the_way() {
    let c = clip("plain1");
    let talk = c.samples[(c.start * RATE as f64) as usize..(c.end * RATE as f64) as usize].to_vec();
    let times = 90 * RATE / talk.len() + 1;
    let mut h = x_asr().open(ZH).expect("open");
    for s in talk.repeat(times).chunks(10 * RATE) {
        h.push(s).expect("push");
    }
    let (mut heard, t) = (vec![], Instant::now());
    while t.elapsed() < Duration::from_secs(60) && !heard.iter().any(|h| matches!(h, Heard::Final(_, s) if s.end > 60.0)) {
        heard.extend(h.poll());
        std::thread::sleep(Duration::from_millis(50));
    }
    heard.extend(h.finish());
    let spans: Vec<Span> = heard.iter().filter_map(|h| if let Heard::Final(_, s) = h { Some(*s) } else { None }).collect();
    assert!(spans.iter().any(|s| s.end > 60.0) && spans.iter().all(|s| s.end - s.start < 32.0), "{spans:?}");
}

#[test]
fn it_changes_to_the_language_that_is_spoken() {
    let c = clip("en1");
    let mut theirs = c.samples.clone();
    theirs.extend(&c.samples);
    let s = Session::start(Input::Samples { theirs, mine: silence(1), realtime: true }, ZH, x_asr()).expect("start");
    let mut got = vec![];
    until(&s, &mut got, "ready", |got| both(got, ready));
    s.set_lang(EN);
    until(&s, &mut got, "changed", |got| both(got, |e| if let Event::Lang { speaker, lang: EN, .. } = e { Some(*speaker) } else { None }));
    let second = c.samples.len() as f64 / RATE as f64 + c.end - 0.8;
    until(&s, &mut got, "to the end", |got| finals(got, THEIRS).iter().any(|f| f.1.end > second));
    got.extend(s.stop());
    none_lost(&got);
}

// ---- how long a change takes in the middle of a sentence ----

/// `secs` of talk that never comes to an end: the first part of one sentence
/// after the other, so that the model has no reason for a full stop. It still
/// writes one now and then.
fn endless(names: &[String], secs: f64) -> Vec<f32> {
    let want = (secs * RATE as f64) as usize;
    let parts: Vec<f32> = names
        .iter()
        .flat_map(|name| {
            let c = clip(name);
            let to = c.start + (c.end - c.start) * 0.6;
            c.samples[(c.start * RATE as f64) as usize..(to * RATE as f64) as usize].to_vec()
        })
        .collect();
    parts.iter().copied().cycle().take(want).collect()
}

/// How long the model takes to write all of this down, which it gets as a new
/// language does: 10 seconds at a time, 20 times as fast as they were said. And
/// the longest sentence that was open on the way.
fn gets_through(sound: &[f32]) -> (Duration, Span) {
    let mut h = x_asr().open(EN).expect("open");
    let t = Instant::now();
    while !h.poll().contains(&Heard::Ready) {
        assert!(t.elapsed() < PATIENCE, "never ready");
        std::thread::sleep(Duration::from_millis(5));
    }
    let secs = sound.len() as f64 / RATE as f64;
    let (mut pieces, mut longest, t) = (sound.chunks(10 * RATE).enumerate().peekable(), Span { start: 0.0, end: 0.0 }, Instant::now());
    loop {
        while let Some((_, piece)) = pieces.next_if(|(i, _)| t.elapsed() >= Duration::from_millis(500) * *i as u32) {
            h.push(piece).expect("push");
        }
        for heard in h.poll() {
            let (open, s) = match heard {
                Heard::Partial(_, s) => (true, s),
                Heard::Final(_, s) => (false, s),
                Heard::Failed(why) => panic!("{why:?}"),
                _ => continue,
            };
            if open && s.end - s.start > longest.end - longest.start {
                longest = s;
            }
            // It writes the last words only once it has heard more.
            if s.end > secs - 1.5 {
                return (t.elapsed(), longest);
            }
        }
        assert!(t.elapsed() < PATIENCE, "it doesn't get through {secs} seconds");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What a `Hearing` for English got: whether any of it wasn't silent, how many
/// samples, and when it was ready.
#[derive(Default)]
struct Got {
    loud: bool,
    samples: usize,
    ready: Option<Instant>,
}

/// The model, and what those for English got.
struct Watched(Arc<dyn Engine>, Arc<Mutex<Vec<Got>>>);

struct WatchedEar(Box<dyn Hearing>, Arc<Mutex<Vec<Got>>>, Option<usize>);

impl Engine for Watched {
    fn open(&self, lang: Lang) -> interview_audio::Result<Box<dyn Hearing>> {
        let ear = self.0.open(lang)?;
        let mut got = self.1.lock().unwrap();
        let id = (lang == EN).then_some(got.len());
        if id.is_some() {
            got.push(Got::default());
        }
        Ok(Box::new(WatchedEar(ear, self.1.clone(), id)))
    }

    fn words_stay(&self) -> bool {
        self.0.words_stay()
    }
}

impl Hearing for WatchedEar {
    fn push(&mut self, samples: &[f32]) -> interview_audio::Result<()> {
        if let Some(i) = self.2 {
            let got = &mut self.1.lock().unwrap()[i];
            got.loud |= samples.iter().any(|v| *v != 0.0);
            got.samples += samples.len();
        }
        self.0.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        let heard = self.0.poll();
        if let Some(i) = self.2
            && heard.contains(&Heard::Ready)
        {
            self.1.lock().unwrap()[i].ready = Some(Instant::now());
        }
        heard
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        self.0.finish()
    }
}

/// They talk, and another language is asked for once a sentence has been open
/// for `open` seconds. Whether there was one.
fn change_in_a_sentence(talk: &[f32], open: f64) -> bool {
    // So that even in a short sentence there are 10 seconds to hear again.
    let theirs = [silence(3), talk.to_vec()].concat();
    let length = theirs.len() as f64 / RATE as f64;
    let seen: Arc<Mutex<Vec<Got>>> = Arc::default();
    let s = Session::start(Input::Samples { theirs, mine: silence(1), realtime: true }, ZH, Arc::new(Watched(x_asr(), seen.clone()))).expect("start");
    let (mut got, mut began) = (vec![], None);
    let (open, start) = loop {
        if let Ok(e) = s.events().recv_timeout(Duration::from_millis(20)) {
            match &e {
                Event::Partial { speaker: THEIRS, text, span } => began = (!text.is_empty()).then_some(span.start),
                Event::Final { speaker: THEIRS, .. } => began = None,
                _ => {}
            }
            got.push(e);
        }
        let now = s.now();
        if let Some(b) = began.filter(|b| now - b >= open) {
            break (now - b, b);
        }
        if now > length - 2.0 {
            return false;
        }
    };
    let asked = Instant::now();
    s.set_lang(EN);
    let change = |e: &Event| if let Event::Lang { speaker: THEIRS, lang: EN, from } = e { Some(*from) } else { None };
    until(&s, &mut got, "changed", |got| got.iter().any(|e| change(e).is_some()));
    let (changed, now) = (Instant::now(), s.now());
    // The other side's got nothing, or only silence.
    let (samples, ready) = seen.lock().unwrap().iter().find(|g| g.loud).map(|g| (g.samples, g.ready.expect("ready"))).expect("English heard them");
    let from = got.iter().find_map(change).unwrap();
    let caught_up = changed - ready;
    // It has all of the sound by now, give or take what is on its way.
    let again = samples as f64 / RATE as f64 - caught_up.as_secs_f64();
    println!(
        "a sentence open for {open:.1} s: about {again:.1} s heard again; {:.2} s from set_lang to Lang, {:.2} s of it from Ready on; `from` is {from:.1}, {:.1} s back, and the sentence began at {start:.1}",
        (changed - asked).as_secs_f64(), caught_up.as_secs_f64(), now - from
    );
    got.extend(s.stop());
    none_lost(&got);
    // Else time was up, and it took over from now.
    assert!(caught_up < x_asr().catch_up_timeout(), "it didn't catch up: {caught_up:?}");
    // A long one comes whole if it wasn't older than 30 seconds when English
    // began to hear it again, however long that took. Not too close to that.
    let age = now - caught_up.as_secs_f64() - start;
    if (10.0..29.0).contains(&age) {
        assert!((from - start).abs() < 1.0, "it began at {start:.1}, and is heard again only from {from:.1}");
    }
    true
}

/// Printed, for this computer. A sentence is cut by a full stop, a pause of 0.7
/// seconds, or after 30: which talk stays open for long only the model tells.
#[test]
fn how_long_a_change_in_a_long_sentence_takes() {
    let names = |of: &str, n: usize| (1..=n).map(|i| format!("{of}{i}")).collect::<Vec<_>>();
    let mut best: Option<(f64, Vec<f32>)> = None;
    for (of, n) in [("mixed", 12), ("en", 4), ("plain", 8)] {
        let talk = endless(&names(of, n), 36.0);
        let (ten, _) = gets_through(&talk[..10 * RATE]);
        let (thirty, s) = gets_through(&talk[..30 * RATE]);
        let open = s.end - s.start;
        println!("{of}: {ten:.2?} to get through 10 s, {thirty:.2?} through 30 s; the longest open sentence is {open:.1} s, from {:.1}", s.start);
        if best.as_ref().is_none_or(|b| open > b.0) {
            // From a bit before it, as the model needs a beginning.
            best = Some((open, talk[((s.start - 0.3).max(0.0) * RATE as f64) as usize..].to_vec()));
        }
        if open > 20.0 {
            break;
        }
    }
    let (open, talk) = best.unwrap();
    // Time to catch up, before it is cut.
    let long = (open - 2.0).min(25.0);
    if long <= 10.5 || !change_in_a_sentence(&talk, long) {
        println!("no sentence stayed open for more than 10 seconds: only the times above tell");
    }
    if !change_in_a_sentence(&talk, 7.0_f64.min(open - 1.0)) {
        println!("no short one either");
    }
}

// ---- without a model that works ----

/// The model's folder, but for one file.
fn copy(name: &str, but: &str, instead: Option<&[u8]>) -> PathBuf {
    let to = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&to).unwrap();
    for f in ["tokens.txt", "encoder.int8.onnx", "decoder.onnx", "joiner.int8.onnx"] {
        if f != but {
            std::fs::copy(folder("SPEECH_MODEL").join(f), to.join(f)).unwrap();
        } else if let Some(b) = instead {
            std::fs::write(to.join(f), b).unwrap();
        }
    }
    to
}

fn fails(folder: PathBuf) -> Why {
    let mut h = local_from(folder).open(ZH).expect("open");
    let t = Instant::now();
    loop {
        for heard in h.poll() {
            match heard {
                Heard::Failed(why) => return why,
                other => assert!(other != Heard::Ready, "ready without a model"),
            }
        }
        assert!(t.elapsed() < Duration::from_secs(30), "neither ready nor failed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn without_the_model_it_says_so() {
    assert_eq!(fails(Path::new(env!("CARGO_TARGET_TMPDIR")).join("not there")), Why::NoModel);
    for f in ["tokens.txt", "encoder.int8.onnx", "decoder.onnx", "joiner.int8.onnx"] {
        assert_eq!(fails(copy(&format!("without {f}"), f, None)), Why::NoModel, "{f}");
    }
}

/// It must not take the app with it: a copy that was broken off, or is
/// something else.
#[test]
fn with_a_broken_model_it_fails_and_the_app_lives() {
    for f in ["tokens.txt", "encoder.int8.onnx", "decoder.onnx", "joiner.int8.onnx"] {
        let whole = std::fs::read(folder("SPEECH_MODEL").join(f)).unwrap();
        let mut other = whole.clone();
        other[whole.len() / 2] ^= 1;
        for (i, broken) in [&whole[..whole.len() / 2], &b"nothing like it"[..], &[], &other].into_iter().enumerate() {
            let why = fails(copy(&format!("broken {f} {i}"), f, Some(broken)));
            assert!(matches!(&why, Why::Failed(w) if w.contains(f)), "{f} {i}: {why:?}");
        }
    }
}

#[test]
fn a_folder_with_any_name_will_do() {
    let mut h = local_from(copy("語音 模型 é", "", None)).open(ZH).expect("open");
    let t = Instant::now();
    while !h.poll().contains(&Heard::Ready) {
        assert!(t.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(20));
    }
}
