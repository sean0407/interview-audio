//! macOS's own recognition behind `engine::apple()`: the checks for any engine,
//! its small program's comings and goings, and the same words as OpenIV.
//!
//! No test here listens to anything: the sound is made by `say` and handed over
//! as samples. The few that open a microphone or the Mac's sound are at the
//! end; they are ignored, and do nothing without `AUDIO_DEVICES=yes` either.
//!
//! What a Mac can't do (no speech model, no such voice) is skipped, and said so
//! even when the test's output is hidden. `AUDIO_NO_SKIP=1` makes that a
//! failure: for the Mac where it has to work.
#![cfg(target_os = "macos")]

mod hearing;

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use hearing::{hearing_contract, hearing_keeps_a_backlog};
use interview_audio::engine::apple;
use interview_audio::{Engine, Event, Heard, Hearing, Input, Lang, Session, Speaker, Why};

const ZH: Lang = Lang::ZhTw;
const EN: Lang = Lang::EnUs;
const RATE: usize = 48000;

/// How long to wait for something that must happen.
const PATIENCE: Duration = Duration::from_secs(20);
/// "2 秒內", with room for a busy computer.
const CLOSE: Duration = Duration::from_millis(3000);
/// `finish` 的 "最多等 4 秒", likewise.
const FINISH: Duration = Duration::from_millis(5000);

/// The programs of one test must not be taken for another's.
fn alone() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

// ---- what this Mac can do ----

/// Written past what hides a passing test's output.
fn skipped(why: &str) {
    let name = std::thread::current().name().unwrap_or("?").to_string();
    assert!(std::env::var_os("AUDIO_NO_SKIP").is_none(), "{name} can't run here: {why}");
    let _ = writeln!(std::io::stderr(), "SKIPPED {name}: {why}");
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        let _ = writeln!(std::io::stdout(), "\n::warning title=Skipped {name}::{why}");
    }
}

fn locale(lang: Lang) -> &'static str {
    if lang == ZH { "zh-TW" } else { "en-US" }
}

fn run(c: &mut Command) -> Output {
    c.stdin(Stdio::null()).output().unwrap_or_else(|e| panic!("{c:?}: {e}"))
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).trim().into()
}

/// A folder for the tests' own files.
fn folder(name: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn data(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Why `lang` can't be written down here, asked of macOS itself and not of what
/// is tested.
fn no_model(lang: Lang) -> Option<String> {
    static THERE: OnceLock<Result<String, String>> = OnceLock::new();
    let there = THERE.get_or_init(|| {
        let dir = folder("speech");
        let program = dir.join("speech");
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/speech.swift");
        let target = format!("{}-apple-macosx26.0", if cfg!(target_arch = "aarch64") { "arm64" } else { "x86_64" });
        let o = run(Command::new("xcrun").args(["swiftc", "-parse-as-library", "-target", &target, "-o"]).arg(&program).arg(source));
        if !o.status.success() {
            return Err(format!("the check for a speech model doesn't compile: {}", String::from_utf8_lossy(&o.stderr)));
        }
        let o = run(&mut Command::new(&program));
        let _ = std::fs::remove_dir_all(&dir);
        if o.status.success() { Ok(text(&o)) } else { Err(format!("the check for a speech model failed: {}", o.status)) }
    });
    match there {
        // Before macOS 26 the program doesn't start.
        Err(why) => Some(why.clone()),
        Ok(there) if there.lines().any(|l| l == locale(lang)) => None,
        Ok(_) => Some(format!("macOS has no speech model for {} on this Mac", locale(lang))),
    }
}

/// Skips the test, unless there are models for `langs`.
macro_rules! needs {
    ($($lang:expr),*) => {
        if let Some(why) = [$($lang),*].into_iter().find_map(no_model) {
            return skipped(&why);
        }
    };
}

// ---- speech ----

struct Clip {
    name: String,
    voice: String,
    lang: Lang,
    text: String,
}

fn clips() -> Vec<Clip> {
    let lines = data("clips.txt");
    let clip = |l: &str| {
        let f: Vec<&str> = l.splitn(4, '|').collect();
        let lang = if f[2] == "zh-TW" { ZH } else { EN };
        Clip { name: f[0].into(), voice: f[1].into(), lang, text: f[3].into() }
    };
    lines.lines().filter(|l| !l.is_empty() && !l.starts_with('#')).map(clip).collect()
}

struct Spoken {
    samples: Vec<f32>,
    sha256: String,
}

/// `say` writes it to a file, which is gone again afterwards; nothing is heard.
fn speak(clip: &Clip) -> Result<Spoken, String> {
    let voices = text(&run(Command::new("say").args(["-v", "?"])));
    // Without it `say` takes another voice, and doesn't tell.
    if !voices.lines().any(|l| l.starts_with(&format!("{} ", clip.voice)) && l.contains(&locale(clip.lang).replace('-', "_"))) {
        return Err(format!("this Mac has no voice {} for {}", clip.voice, locale(clip.lang)));
    }
    let dir = folder("say");
    let wav = dir.join("speech.wav");
    let o = run(Command::new("say").args(["-v", &clip.voice, "--data-format=LEF32@48000", "-o"]).arg(&wav).arg(&clip.text));
    if !o.status.success() {
        return Err(format!("say: {}", String::from_utf8_lossy(&o.stderr)));
    }
    let sha256 = text(&run(Command::new("shasum").args(["-a", "256"]).arg(&wav))).split(' ').next().unwrap().to_string();
    let b = std::fs::read(&wav).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&dir);
    let mut at = 12;
    while let Some(head) = b.get(at..at + 8) {
        let size = u32::from_le_bytes(head[4..8].try_into().unwrap()) as usize;
        if &head[..4] == b"data" {
            let samples = b[at + 8..(at + 8 + size).min(b.len())].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
            return Ok(Spoken { samples, sha256 });
        }
        at += 8 + size + size % 2;
    }
    Err("say wrote no sound".into())
}

/// The sound of a clip, or the test is skipped.
macro_rules! spoken {
    ($name:expr) => {
        match speak(clips().iter().find(|c| c.name == $name).expect("a clip")) {
            Ok(s) => s.samples,
            Err(why) => return skipped(&why),
        }
    };
}

fn silence(secs: usize) -> Vec<f32> {
    vec![0.0; secs * RATE]
}

fn has_words(s: &str) -> bool {
    s.chars().any(char::is_alphanumeric)
}

// ---- programs ----

/// Every program that this one started, and those started in turn, with the
/// ones that ended but were never waited for.
fn children() -> HashSet<u32> {
    children_of(std::process::id())
}

fn children_of(of: u32) -> HashSet<u32> {
    let ps = Command::new("ps").args(["-axo", "pid=,ppid="]).stdout(Stdio::piped()).spawn().unwrap();
    let own = ps.id();
    let o = ps.wait_with_output().unwrap();
    let all: Vec<(u32, u32)> = text(&o)
        .lines()
        .filter_map(|l| {
            let mut n = l.split_whitespace().map(|n| n.parse().ok());
            Some((n.next()??, n.next()??))
        })
        .filter(|(pid, _)| *pid != own)
        .collect();
    let mut found = HashSet::new();
    let mut from = vec![of];
    while let Some(p) = from.pop() {
        from.extend(all.iter().filter(|(pid, parent)| *parent == p && found.insert(*pid)).map(|(pid, _)| *pid));
    }
    found
}

/// Still there, also if whoever started it is not.
fn runs(pid: u32) -> bool {
    run(Command::new("ps").args(["-o", "pid=", "-p", &pid.to_string()])).status.success()
}

fn signal(name: &str, pids: &HashSet<u32>) {
    for p in pids {
        assert!(run(Command::new("kill").arg(name).arg(p.to_string())).status.success(), "kill {name} {p}");
    }
}

#[track_caller]
fn eventually(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < limit, "not after {limit:?}: {what}");
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Those that weren't there `before` are gone.
#[track_caller]
fn all_gone(what: &str, before: &HashSet<u32>) {
    eventually(&format!("{what}: its program is gone"), CLOSE, || children().is_subset(before));
}

/// An open `Hearing` that is `Ready`, with its programs.
fn open(lang: Lang) -> (Box<dyn Hearing>, HashSet<u32>) {
    let before = children();
    let mut h = apple().open(lang).expect("open");
    let t = Instant::now();
    loop {
        let heard = h.poll();
        assert!(!heard.iter().any(|h| matches!(h, Heard::Failed(_))), "{heard:?}");
        if heard.contains(&Heard::Ready) {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(30), "never ready");
        std::thread::sleep(Duration::from_millis(20));
    }
    let new: HashSet<u32> = children().difference(&before).copied().collect();
    assert!(!new.is_empty(), "no program of its own: these tests look for one");
    (h, new)
}

/// Does `f` on a thread of its own: a call that never returns fails the test
/// instead of holding it up.
#[track_caller]
fn within<T: Send + 'static>(what: &str, limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (to, from) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = to.send(f());
    });
    match from.recv_timeout(limit) {
        Ok(v) => v,
        Err(RecvTimeoutError::Timeout) => panic!("{what} didn't return within {limit:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("{what} panicked"),
    }
}

// ---- the checks for any engine ----

#[test]
fn it_does_what_any_engine_has_to() {
    let _one = alone();
    needs!(ZH, EN);
    let before = children();
    hearing_contract(apple());
    all_gone("after the checks", &before);
}

/// Two minutes with talk in every 10 seconds, all at once.
fn backlog(lang: Lang, clip: &str) {
    let _one = alone();
    needs!(lang);
    let mut ten = spoken!(clip);
    ten.resize(10 * RATE, 0.0);
    hearing_keeps_a_backlog(apple(), lang, &ten.repeat(12));
}

#[test]
fn two_minutes_at_once_are_all_written_down_in_chinese() {
    backlog(ZH, "zh_plain");
}

#[test]
fn two_minutes_at_once_are_all_written_down_in_english() {
    backlog(EN, "en_plain");
}

// ---- the same as OpenIV ----

/// What a session makes of one side, with where each sentence starts.
fn session(speaker: Speaker, lang: Lang, mut sound: Vec<f32>, realtime: bool, want: usize) -> Vec<(f64, String)> {
    // As OpenIV does: silence, so that the last sentence is over.
    sound.extend(silence(6));
    let limit = Duration::from_secs_f64(sound.len() as f64 / RATE as f64) + PATIENCE;
    let quiet = silence(1);
    let (theirs, mine) = if speaker == Speaker::Theirs { (sound, quiet) } else { (quiet, sound) };
    let s = Session::start(Input::Samples { theirs, mine, realtime }, lang, apple()).expect("start");
    let mut got: Vec<Event> = vec![];
    let finals = |got: &[Event]| -> Vec<(f64, String)> {
        got.iter()
            .filter_map(|e| match e {
                Event::Final { speaker: s, text, span } if *s == speaker => Some((span.start, text.clone())),
                _ => None,
            })
            .collect()
    };
    let t = Instant::now();
    // Until all is there. If it never is, the comparison tells what is missing.
    while finals(&got).len() < want && t.elapsed() < limit {
        if let Ok(e) = s.events().recv_timeout(Duration::from_millis(100)) {
            got.push(e);
        }
    }
    got.extend(s.stop());
    let bad: Vec<&Event> = got.iter().filter(|e| matches!(e, Event::Lost { .. } | Event::LangFailed { .. })).collect();
    assert!(bad.is_empty(), "{bad:?}");
    finals(&got)
}

/// Only white space is evened out.
fn even(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct OpenIv {
    macos: String,
    /// By clip: the sound's SHA-256 and the lines.
    clips: Vec<(String, String, Vec<(f64, String)>)>,
}

fn openiv() -> OpenIv {
    let mut o = OpenIv { macos: String::new(), clips: vec![] };
    for l in data("openiv.txt").lines().filter(|l| !l.starts_with('#')) {
        let (first, rest) = l.split_once(' ').unwrap_or((l, ""));
        match first {
            "openiv" => {}
            "macos" => o.macos = rest.into(),
            "clip" => {
                let (name, sha) = rest.split_once(' ').expect("a name and a sum");
                o.clips.push((name.into(), sha.into(), vec![]));
            }
            start => o.clips.last_mut().expect("a clip").2.push((start.parse().expect("seconds"), rest.into())),
        }
    }
    o
}

fn same_as_openiv(name: &str, speaker: Speaker, realtime: bool) {
    let _one = alone();
    let clip = clips().into_iter().find(|c| c.name == name).expect("in clips.txt");
    needs!(clip.lang);
    let theirs = openiv();
    let (_, sha256, want) = theirs.clips.into_iter().find(|c| c.0 == name).expect("in openiv.txt");
    // Another macOS has another model, and other voices: what OpenIV would have
    // made of it there isn't known.
    let again = "tests/data/openiv.sh writes it anew, with OpenIV";
    let macos = text(&run(Command::new("sw_vers").arg("-buildVersion")));
    if macos != theirs.macos {
        return skipped(&format!("what OpenIV wrote is from macOS {}, this is {macos}; {again}", theirs.macos));
    }
    let sound = match speak(&clip) {
        Ok(s) if s.sha256 == sha256 => s.samples,
        Ok(_) => return skipped(&format!("`say` speaks {name} in another way than for OpenIV; {again}")),
        Err(why) => return skipped(&why),
    };
    let got = session(speaker, clip.lang, sound, realtime, want.len());
    let words = |l: &[(f64, String)]| l.iter().map(|(_, t)| even(t)).collect::<Vec<_>>();
    assert_eq!(words(&got), words(&want), "{name}: not what OpenIV writes (if the speech model is new: {again})");
    for ((a, t), (b, _)) in got.iter().zip(&want) {
        assert!((a - b).abs() < 0.02, "{name}: {t:?} is at {a}, OpenIV has it at {b}");
    }
}

/// No clip is forgotten, and the empty comparison doesn't pass.
#[test]
fn there_is_something_to_compare_with_for_every_clip() {
    let theirs = openiv();
    let names: Vec<String> = clips().into_iter().map(|c| c.name).collect();
    assert!(names.len() >= 6);
    assert_eq!(names, theirs.clips.iter().map(|c| c.0.clone()).collect::<Vec<_>>());
    assert!(theirs.clips.iter().all(|c| c.1.len() == 64 && c.2.iter().any(|l| has_words(&l.1))));
}

macro_rules! same {
    ($($test:ident: $clip:literal;)*) => {$(
        #[test]
        fn $test() {
            same_as_openiv($clip, Speaker::Theirs, false);
        }
    )*};
}

same! {
    same_as_openiv_in_chinese: "zh_plain";
    same_as_openiv_with_english_terms_in_chinese: "zh_terms";
    same_as_openiv_with_pauses: "zh_pause";
    same_as_openiv_at_length_in_chinese: "zh_long";
    same_as_openiv_in_english: "en_plain";
    same_as_openiv_with_terms_in_english: "en_terms";
    same_as_openiv_at_length_in_english: "en_long";
}

#[test]
fn same_as_openiv_as_it_is_spoken() {
    same_as_openiv("zh_terms", Speaker::Theirs, true);
}

#[test]
fn same_as_openiv_from_the_microphone_side() {
    same_as_openiv("en_terms", Speaker::Mine, false);
}

// ---- another language ----

#[test]
fn it_changes_to_the_language_that_is_spoken() {
    let _one = alone();
    needs!(ZH, EN);
    let before = children();
    let mut theirs = spoken!("en_plain");
    theirs.extend(silence(6));
    let s = Session::start(Input::Samples { theirs, mine: silence(1), realtime: true }, ZH, apple()).expect("start");
    let mut got = vec![];
    let mut until = |what: &str, done: &dyn Fn(&[Event]) -> bool| {
        let t = Instant::now();
        while !done(&got) {
            assert!(t.elapsed() < PATIENCE * 2, "never {what}: {got:?}");
            if let Ok(e) = s.events().recv_timeout(Duration::from_millis(100)) {
                got.push(e);
            }
        }
    };
    let both = |got: &[Event], f: fn(&Event) -> Option<Speaker>| [Speaker::Theirs, Speaker::Mine].iter().all(|w| got.iter().any(|e| f(e) == Some(*w)));
    until("ready", &|got| both(got, |e| if let Event::Ready(s) = e { Some(*s) } else { None }));
    s.set_lang(EN);
    until("changed", &|got| both(got, |e| if let Event::Lang { speaker, lang: EN, .. } = e { Some(*speaker) } else { None }));
    until("in English", &|got| got.iter().any(|e| matches!(e, Event::Final { speaker: Speaker::Theirs, text, .. } if text.contains("project you are proud of"))));
    eventually("the programs for the old language are gone", CLOSE, || children().difference(&before).count() <= 2);
    s.stop();
    all_gone("after stop", &before);
}

// ---- its program ----

#[test]
fn dropping_it_ends_its_program_whatever_it_is_doing() {
    let _one = alone();
    needs!(ZH);
    let before = children();
    let drops = |what: &str, h: Box<dyn Hearing>| {
        let t = Instant::now();
        within("dropping it", PATIENCE, move || drop(h));
        assert!(t.elapsed() < Duration::from_secs(1), "{what}: dropping took {:?}", t.elapsed());
        all_gone(what, &before);
    };
    drops("still loading", apple().open(ZH).expect("open"));
    drops("ready, without any sound", open(ZH).0);
    let (mut h, _) = open(ZH);
    for _ in 0..12 {
        h.push(&silence(10)).expect("2 minutes");
    }
    drops("with 2 minutes to write down", h);
    // It neither reads nor ends by itself any more.
    let (mut h, program) = open(ZH);
    signal("-STOP", &program);
    h.push(&silence(10)).expect("10 seconds");
    drops("stuck", h);
}

#[test]
fn finish_returns_whatever_its_program_does() {
    let _one = alone();
    needs!(ZH);
    let before = children();
    let finishes = |what: &str, h: Box<dyn Hearing>| {
        let heard = within(what, FINISH, move || h.finish());
        all_gone(what, &before);
        let words = heard.iter().find(|h| matches!(h, Heard::Final(t, _) if has_words(t)));
        assert!(words.is_none(), "{what}: words out of nothing: {words:?}");
    };
    // OpenIV's program waits forever when its input ends before any sound.
    finishes("without any sound", open(ZH).0);
    finishes("still loading", apple().open(ZH).expect("open"));
    let (mut h, program) = open(ZH);
    signal("-STOP", &program);
    h.push(&silence(10)).expect("10 seconds");
    finishes("stuck", h);
    let (h, program) = open(ZH);
    signal("-KILL", &program);
    finishes("killed", h);
}

/// `finish` gives what was said last, though nobody asked with `poll`.
#[test]
fn finish_gives_the_last_words() {
    let _one = alone();
    needs!(EN);
    let sound = spoken!("en_plain");
    let (mut h, _) = open(EN);
    for s in sound.chunks(4800) {
        h.push(s).expect("push");
    }
    let heard = within("finish", FINISH, move || h.finish());
    let said: Vec<&str> = heard.iter().filter_map(|h| if let Heard::Final(t, _) = h { Some(t.as_str()) } else { None }).collect();
    assert!(said.concat().contains("Thank you for coming in today") && said.concat().contains("your own part in it was"), "{heard:?}");
}

#[test]
fn a_program_that_is_stuck_is_told_not_waited_for() {
    let _one = alone();
    needs!(ZH);
    let (mut h, program) = open(ZH);
    signal("-STOP", &program);
    // 2 minutes it must take; 10 more it can't hold for good.
    let told = within("push", PATIENCE, move || {
        for i in 0..72 {
            let t = Instant::now();
            let r = h.push(&silence(10));
            assert!(t.elapsed() < Duration::from_secs(3), "push waited {:?}", t.elapsed());
            if let Err(e) = r {
                assert!(i >= 12, "only {i} times 10 seconds: {e}");
                return format!("{e:#}");
            }
        }
        String::new()
    });
    assert!(!told.trim().is_empty(), "12 minutes went into a program that reads nothing");
}

#[test]
fn a_program_that_dies_is_failed_and_harms_nothing() {
    let _one = alone();
    needs!(ZH);
    for sig in ["-KILL", "-SEGV"] {
        let before = children();
        let (mut h, program) = open(ZH);
        h.push(&silence(1)).expect("push");
        signal(sig, &program);
        let mut heard = vec![];
        eventually("it says that its program is gone", PATIENCE, || {
            // It may refuse the sound, or take it: no crash and no wait.
            let _ = h.push(&silence(1));
            heard.extend(h.poll());
            heard.iter().any(|h| matches!(h, Heard::Failed(_)))
        });
        std::thread::sleep(Duration::from_millis(300));
        heard.extend(h.poll());
        let failed: Vec<&Heard> = heard.iter().filter(|h| matches!(h, Heard::Failed(_))).collect();
        assert!(matches!(failed[..], [Heard::Failed(Why::Failed(why))] if !why.trim().is_empty()), "{sig}: {failed:?}");
        drop(h);
        all_gone(sig, &before);
    }
}

#[test]
fn one_side_that_dies_leaves_the_other_alone() {
    let _one = alone();
    needs!(ZH);
    let (mut theirs, mut mine) = (spoken!("zh_plain"), spoken!("zh_pause"));
    // Something is still to be said once the program is gone.
    theirs.splice(0..0, silence(4));
    mine.splice(0..0, silence(4));
    theirs.extend(silence(12));
    mine.extend(silence(6));
    let before = children();
    let s = Session::start(Input::Samples { theirs, mine, realtime: true }, ZH, apple()).expect("start");
    let (mut got, t) = (vec![], Instant::now());
    while got.iter().filter(|e| matches!(e, Event::Ready(_))).count() < 2 {
        assert!(t.elapsed() < PATIENCE, "never ready: {got:?}");
        got.extend(s.events().recv_timeout(Duration::from_millis(100)));
    }
    let one = children().difference(&before).copied().min().expect("a program for each side");
    signal("-KILL", &HashSet::from([one]));
    let lost = |got: &[Event]| got.iter().filter_map(|e| if let Event::Lost { speaker, why } = e { Some((*speaker, why.clone())) } else { None }).collect::<Vec<_>>();
    let other = |got: &[Event]| {
        let l = lost(got);
        got.iter().any(|e| matches!(e, Event::Final { speaker, text, .. } if has_words(text) && l.iter().all(|l| l.0 != *speaker)))
    };
    let t = Instant::now();
    while lost(&got).is_empty() || !other(&got) {
        assert!(t.elapsed() < PATIENCE * 2, "one lost and the other going on: {got:?}");
        got.extend(s.events().recv_timeout(Duration::from_millis(100)));
    }
    got.extend(s.stop());
    assert!(matches!(&lost(&got)[..], [(_, Why::Failed(_))]), "{:?}", lost(&got));
    all_gone("after stop", &before);
}

#[test]
fn a_session_leaves_no_program_behind() {
    let _one = alone();
    needs!(ZH);
    let before = children();
    for stop in [true, false] {
        for wait in [0, 1500] {
            let s = Session::start(Input::Samples { theirs: silence(30), mine: silence(30), realtime: true }, ZH, apple()).expect("start");
            std::thread::sleep(Duration::from_millis(wait));
            if stop {
                assert_eq!(s.stop().last(), Some(&Event::Stopped));
            } else {
                drop(s);
            }
            all_gone(if stop { "stopped" } else { "dropped" }, &before);
        }
    }
}

// ---- in a program of its own: these run themselves again ----

/// Runs one of the `child_` tests below by itself; it writes to `dir`.
fn child(name: &str, dir: &Path) -> Command {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(["--exact", name, "--ignored", "--nocapture", "--test-threads=1"]).env("AUDIO_CHILD", dir).stdin(Stdio::null());
    c
}

/// Where it writes; None if someone else started it.
fn is_child() -> Option<PathBuf> {
    std::env::var_os("AUDIO_CHILD").map(PathBuf::from)
}

/// The app is gone all at once: its programs must not stay for good.
#[test]
fn an_app_that_crashes_leaves_no_program_behind() {
    let _one = alone();
    needs!(ZH);
    for sound in ["none", "some"] {
        let dir = folder("crash");
        // Its output is not looked at: a program that stays would hold it open.
        let status = child("child_that_crashes", &dir).env("AUDIO_SOUND", sound).stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
        assert!(!status.success(), "it should have crashed");
        let pids = std::fs::read_to_string(dir.join("pids")).expect("it opened one");
        let _ = std::fs::remove_dir_all(&dir);
        let pids: Vec<u32> = pids.split_whitespace().map(|p| p.parse().unwrap()).collect();
        assert!(!pids.is_empty());
        let t = Instant::now();
        while pids.iter().any(|p| runs(*p)) {
            if t.elapsed() > Duration::from_secs(10) {
                // Ours to clean up.
                pids.iter().for_each(|p| drop(run(Command::new("kill").arg("-KILL").arg(p.to_string()))));
                panic!("{sound} sound: {pids:?} still run 10 seconds after the app is gone");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
#[ignore = "an_app_that_crashes_leaves_no_program_behind runs it"]
fn child_that_crashes() {
    let Some(dir) = is_child() else { return };
    let (mut h, program) = open(ZH);
    if std::env::var("AUDIO_SOUND").is_ok_and(|s| s == "some") {
        h.push(&silence(5)).unwrap();
        // On its way to the program.
        std::thread::sleep(Duration::from_millis(500));
    }
    std::fs::write(dir.join("pids"), program.iter().map(|p| format!("{p}\n")).collect::<String>()).unwrap();
    std::process::abort();
}

/// Apps may leave SIGPIPE as it is outside Rust, as OpenIV does: writing to a
/// program that is gone then ends the app, unless that is taken care of.
#[test]
fn a_dead_program_doesnt_take_an_app_with_it() {
    let _one = alone();
    needs!(ZH);
    let dir = folder("pipe");
    let o = run(&mut child("child_with_the_usual_sigpipe", &dir));
    let done = dir.join("done").exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(o.status.success() && done, "{}: {}{}", o.status, text(&o), String::from_utf8_lossy(&o.stderr));
}

#[test]
#[ignore = "a_dead_program_doesnt_take_an_app_with_it runs it"]
fn child_with_the_usual_sigpipe() {
    let Some(dir) = is_child() else { return };
    unsafe extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    // SAFETY: SIGPIPE back to SIG_DFL, before there is another thread that
    // writes to a pipe.
    unsafe { signal(13, 0) };
    let (mut h, program) = open(ZH);
    self::signal("-KILL", &program);
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(2) {
        let _ = h.push(&silence(1));
        h.poll();
        std::thread::sleep(Duration::from_millis(50));
    }
    std::fs::write(dir.join("done"), "").unwrap();
}

/// "聲音只在記憶體，不寫檔": with a home, a temporary and a current folder of its
/// own, a session leaves nothing there, and neither it nor its program has a
/// file open to write to.
#[test]
fn no_sound_is_written_to_a_file() {
    let _one = alone();
    needs!(ZH);
    let dir = folder("files");
    let places = ["home", "tmp", "cwd"].map(|p| dir.join(p));
    places.iter().for_each(|p| std::fs::create_dir(p).unwrap());
    let said = dir.join("out");
    std::fs::create_dir(&said).unwrap();
    let mut app = child("child_that_listens", &said)
        .env("HOME", &places[0])
        .env("CFFIXED_USER_HOME", &places[0])
        .env("TMPDIR", &places[1])
        .current_dir(&places[2])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut open_files = HashSet::new();
    let mut seen = 0;
    let t = Instant::now();
    let status = loop {
        if let Some(s) = app.try_wait().unwrap() {
            break s;
        }
        assert!(t.elapsed() < Duration::from_secs(90), "it never ends");
        let mut pids = children_of(app.id());
        seen = seen.max(pids.len());
        pids.insert(app.id());
        let list = pids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        // Field output: f with the descriptor, a with the access, t, n the name.
        let o = run(Command::new("/usr/sbin/lsof").args(["-n", "-P", "-F", "fatn", "-p", &list]));
        let (mut access, mut kind) = (String::new(), String::new());
        for l in text(&o).lines() {
            match l.split_at(l.len().min(1)) {
                ("f", _) => (access, kind) = (String::new(), String::new()),
                ("a", a) => access = a.trim().into(),
                ("t", t) => kind = t.into(),
                ("n", n) if kind == "REG" && (access == "w" || access == "u") => {
                    open_files.insert(n.to_string());
                }
                _ => {}
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let listened = said.join("done").exists();
    let mut left = vec![];
    let mut look = places.to_vec();
    while let Some(d) = look.pop() {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() { look.push(e.path()) } else { left.push((e.path(), e.metadata().map_or(0, |m| m.len()))) }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(status.success() && listened, "it didn't listen: {status}");
    assert!(seen >= 2, "a program for each side was looked at, not {seen}");
    assert!(left.is_empty(), "written: {left:?}");
    // macOS's own small notes would be elsewhere; a second of sound is 192 KB.
    assert!(open_files.is_empty(), "open to be written: {open_files:?}");
}

#[test]
#[ignore = "no_sound_is_written_to_a_file runs it"]
fn child_that_listens() {
    let Some(dir) = is_child() else { return };
    let mut x = 1u32;
    let noise: Vec<f32> = (0..4 * RATE)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            x as i32 as f32 / i32::MAX as f32 * 0.1
        })
        .collect();
    let s = Session::start(Input::Samples { theirs: noise.clone(), mine: noise, realtime: true }, ZH, apple()).expect("start");
    let (mut ready, t) = (0, Instant::now());
    while (ready < 2 || t.elapsed() < Duration::from_secs(5)) && t.elapsed() < Duration::from_secs(40) {
        ready += matches!(s.events().recv_timeout(Duration::from_millis(100)), Ok(Event::Ready(_))) as usize;
    }
    s.stop();
    if ready == 2 {
        std::fs::write(dir.join("done"), "").unwrap();
    }
}

// ---- by hand, with real devices ----
//
// These listen to the microphone and to what the Mac plays. Nobody but the
// person at the Mac runs them, one at a time:
//
//   AUDIO_DEVICES=yes cargo test --locked --test apple NAME -- --ignored --exact --nocapture
//
// The terminal is what macOS asks to allow (System Settings > Privacy &
// Security: Microphone; Screen & System Audio Recording).

/// Unless the person at the Mac said so, nothing is opened.
fn by_hand() -> bool {
    let yes = std::env::var("AUDIO_DEVICES").is_ok_and(|v| v == "yes");
    if !yes {
        let _ = writeln!(std::io::stderr(), "NOT RUN: it opens the microphone; see the end of tests/apple.rs");
    }
    yes
}

/// Prints the events for `secs`.
fn listen(input: Input, secs: u64) -> Vec<Event> {
    let s = Session::start(input, ZH, apple()).expect("start");
    let (mut got, t) = (vec![], Instant::now());
    while t.elapsed() < Duration::from_secs(secs) {
        if let Ok(e) = s.events().recv_timeout(Duration::from_millis(100)) {
            println!("{:5.1} {e:?}", t.elapsed().as_secs_f64());
            got.push(e);
        }
    }
    let t = Instant::now();
    got.extend(s.stop());
    println!("stopped after {:?}: the mark in the menu bar must be gone within 2 seconds", t.elapsed());
    std::thread::sleep(Duration::from_secs(5));
    got
}

/// 1. Headphones off. Play a Chinese video, and say 「我的聲音在這裡」 twice in
///    its pauses. 2. The mark for the microphone and for the screen shows while
///    it runs, and is gone 2 seconds after "stopped". 3. The video's words are
///    `Theirs`, yours `Mine`; the video's don't show up as `Mine` too after the first
///    seconds. 4. Once more: after 10 seconds lock the screen (Control-Command-Q)
///    for 5 seconds, unlock it and let the video play on. Its words must come
///    again; note it down if `Theirs` is `Lost` instead, and why (`NoPermission`?).
#[test]
#[ignore = "opens the microphone and the Mac's sound: by hand, see above"]
fn device_a_call() {
    if by_hand() {
        let got = listen(Input::Call { mic: None }, 40);
        for side in [Speaker::Theirs, Speaker::Mine] {
            assert!(got.iter().any(|e| matches!(e, Event::Final { speaker, .. } if *speaker == side)), "nothing from {side:?}");
        }
    }
}

/// Say a few sentences. While it runs, plug in headphones with a microphone (or
/// choose another in Sound settings), and go on: the words after it must come,
/// at about their right time. Then the same with `AUDIO_MIC` set to the ID of a
/// microphone, and pull that out: `Lost` with `NoDevice`.
#[test]
#[ignore = "opens the microphone: by hand, see above"]
fn device_a_room_and_another_microphone() {
    if by_hand() {
        let got = listen(Input::Room { mic: std::env::var("AUDIO_MIC").ok() }, 60);
        assert!(got.iter().any(|e| matches!(e, Event::Final { speaker: Speaker::Room, .. } | Event::Lost { speaker: Speaker::Room, .. })));
    }
}

/// First take the microphone away from the terminal in System Settings; give it
/// back afterwards. Then the same with Screen & System Audio Recording, with
/// `AUDIO_DENIED=theirs`: there `Theirs` is lost and the microphone goes on.
#[test]
#[ignore = "opens the Mac's sound: by hand, see above"]
fn device_without_permission() {
    if by_hand() {
        let side = if std::env::var("AUDIO_DENIED").is_ok_and(|v| v == "theirs") { Speaker::Theirs } else { Speaker::Mine };
        let got = listen(Input::Call { mic: None }, 10);
        assert!(got.contains(&Event::Lost { speaker: side, why: Why::NoPermission }), "{got:?}");
        assert_eq!(got.iter().filter(|e| matches!(e, Event::Lost { .. })).count(), 1, "the other side goes on");
    }
}
