//! Apple's speech recognition (SpeechAnalyzer), which only has a Swift
//! interface: a small program of its own, one for each `Hearing`. What it is
//! told and says is at the top of transcriber.swift.
//!
//! From OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use objc2_foundation::{NSOperatingSystemVersion, NSProcessInfo};

use crate::{Engine, Heard, Hearing, Lang, Result, Span, Why};

/// Samples that may wait for the program: 3 minutes. It has to take 2.
const WAITING: usize = 180 * 48000;
/// `finish` has 4 seconds.
const FINISH: Duration = Duration::from_millis(3850);
/// A program that said its last has this long to end by itself.
const ENDS: Duration = Duration::from_millis(500);

pub struct Apple {}

/// macOS's own speech recognition, on this computer.
pub fn apple() -> Arc<Apple> {
    Arc::new(Apple {})
}

impl Engine for Apple {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        Ok(Box::new(Program::start(match lang {
            Lang::ZhTw => "zh-TW",
            Lang::EnUs => "en-US",
        })?))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Next to the app's own program. A debug build, whose tests and examples are
/// elsewhere, also looks where it was built; a release build doesn't know that
/// path. (The crates it is made of still name theirs, with the user's folder, where
/// they may panic: that is for the app's release settings, `--remap-path-prefix`.)
fn transcriber() -> Result<PathBuf> {
    let beside = std::env::current_exe().ok().and_then(|p| p.canonicalize().ok()).map(|p| p.with_file_name("interview-transcriber"));
    #[cfg(debug_assertions)]
    let built = Some(PathBuf::from(env!("INTERVIEW_TRANSCRIBER")));
    #[cfg(not(debug_assertions))]
    let built = None;
    let missing = format!("interview-transcriber is missing: it belongs beside the app's own program, at {}", beside.as_ref().map_or("an unknown place".into(), |p| p.display().to_string()));
    [beside, built].into_iter().flatten().find(|p| p.exists()).context(missing)
}

/// What the program said.
#[derive(Default)]
struct Said {
    /// Not yet asked for.
    heard: Vec<Heard>,
    /// Text that it hasn't settled.
    open: Option<(String, Span)>,
    /// Any line at all, and any word.
    any: bool,
    words: bool,
    failed: bool,
    /// It was given some.
    sound: bool,
}

impl Said {
    fn take(&mut self, line: &str) {
        self.any = true;
        let (kind, rest) = line.split_once('\t').unwrap_or((line, ""));
        match kind {
            "downloading" => self.heard.push(Heard::Downloading),
            "ready" => self.heard.push(Heard::Ready),
            "partial" | "final" => {
                let mut parts = rest.splitn(3, '\t');
                let mut secs = || parts.next().and_then(|s| s.parse::<f64>().ok()).filter(|s| s.is_finite());
                let (Some(start), Some(end)) = (secs(), secs()) else { return };
                let (mut text, span) = (fix(parts.next().unwrap_or("")), Span { start, end });
                // Out of silence the model makes a full stop. After words it
                // stays, as in OpenIV; before any there is nothing to end.
                self.words |= text.chars().any(char::is_alphanumeric);
                if !self.words {
                    text.clear();
                }
                if kind == "final" {
                    self.open = None;
                    self.heard.push(Heard::Final(text, span));
                } else {
                    self.open = (!text.trim().is_empty()).then(|| (text.clone(), span));
                    self.heard.push(Heard::Partial(text, span));
                }
            }
            "nomodel" => self.fail(Why::NoModel),
            "error" => self.fail(Why::Failed(if rest.trim().is_empty() { "the transcriber failed".into() } else { rest.into() })),
            _ => {}
        }
    }

    /// Nobody will settle the last words any more: they count as they are.
    fn settle(&mut self) {
        self.heard.extend(self.open.take().map(|(text, span)| Heard::Final(text, span)));
    }

    /// Only the first reason counts.
    fn fail(&mut self, why: Why) {
        self.settle();
        if !std::mem::replace(&mut self.failed, true) {
            self.heard.push(Heard::Failed(why));
        }
    }
}

struct Program {
    /// None once there is no more sound.
    sound: Option<Sender<Vec<f32>>>,
    /// Samples on their way to it.
    waiting: Arc<AtomicUsize>,
    child: Arc<Mutex<Child>>,
    /// A thread reads what it says, and cleans up after it.
    read: bool,
    said: Arc<Mutex<Said>>,
    /// Disconnected once the program is gone and all it said is in `said`.
    gone: Receiver<()>,
}

impl Program {
    fn start(locale: &str) -> Result<Program> {
        let mut command = Command::new(transcriber()?);
        command.arg(locale).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = {
            // One at a time: a program that is started just then could get this
            // one's input too, which then never ends.
            static ONE: Mutex<()> = Mutex::new(());
            let _one = lock(&ONE);
            command.spawn().context("starting the transcriber")?
        };
        let (input, output) = (child.stdin.take(), child.stdout.take());
        // From here on, dropping it ends the program.
        let (sound, from) = channel();
        let (working, gone) = channel();
        let mut program = Program { sound: Some(sound), waiting: Arc::default(), child: Arc::new(Mutex::new(child)), read: false, said: Arc::default(), gone };
        let (Some(input), Some(output)) = (input, output) else { bail!("starting the transcriber") };
        // An app may leave SIGPIPE as it is outside Rust: without this, a
        // transcriber that dies would take the app with it. From sys/fcntl.h;
        // the libc crate doesn't have it.
        const F_SETNOSIGPIPE: libc::c_int = 73;
        // SAFETY: a plain call on a file descriptor of ours.
        if unsafe { libc::fcntl(input.as_raw_fd(), F_SETNOSIGPIPE, 1) } == -1 {
            return Err(std::io::Error::last_os_error()).context("starting the transcriber");
        }
        let waiting = program.waiting.clone();
        spawn("sound to text", move || write(input, from, &waiting))?;
        let (said, child) = (program.said.clone(), program.child.clone());
        let reads = move || {
            for line in BufReader::new(output).split(b'\n').map_while(|l| l.ok()) {
                lock(&said).take(&String::from_utf8_lossy(&line));
            }
            let status = reap(&child);
            let mut said = lock(&said);
            if !status.as_ref().is_some_and(|s| s.success()) {
                let why = match status {
                    // It needs macOS 26 to start at all.
                    _ if !said.any && !can_run() => Why::NoModel,
                    Some(s) => Why::Failed(format!("the transcriber stopped ({s})")),
                    None => Why::Failed("the transcriber stopped".into()),
                };
                said.fail(why);
            }
            drop(working);
        };
        spawn("text from sound", reads)?;
        program.read = true;
        Ok(program)
    }

    fn end(&mut self) {
        self.sound = None;
        // This also ends a write that waits. Whoever reads from it cleans up,
        // so that this returns at once.
        let mut child = lock(&self.child);
        let _ = child.kill();
        if !self.read {
            let _ = child.wait();
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> Result<()> {
    std::thread::Builder::new().name(name.into()).spawn(f).map(|_| ()).context("starting a thread")
}

/// Until there is no more sound or the program ends; then its input is closed.
fn write(mut input: ChildStdin, from: Receiver<Vec<f32>>, waiting: &AtomicUsize) {
    while let Ok(samples) = from.recv() {
        for some in samples.chunks(4800) {
            let bytes: Vec<u8> = some.iter().flat_map(|v| v.to_le_bytes()).collect();
            if input.write_all(&bytes).is_err() {
                return;
            }
            waiting.fetch_sub(some.len(), SeqCst);
        }
    }
}

/// Its output is over: so is the program, or soon.
fn reap(child: &Mutex<Child>) -> Option<std::process::ExitStatus> {
    let t = Instant::now();
    loop {
        // Not `wait`: whoever wants to end it needs the lock.
        match lock(child).try_wait() {
            Ok(None) => {}
            r => return r.ok().flatten(),
        }
        if t.elapsed() >= ENDS {
            let _ = lock(child).kill();
        }
        sleep(Duration::from_millis(5));
    }
}

fn can_run() -> bool {
    NSProcessInfo::processInfo().isOperatingSystemAtLeastVersion(NSOperatingSystemVersion { majorVersion: 26, minorVersion: 0, patchVersion: 0 })
}

impl Hearing for Program {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        if self.waiting.load(SeqCst) + samples.len() > WAITING {
            bail!("the transcriber doesn't keep up");
        }
        self.waiting.fetch_add(samples.len(), SeqCst);
        lock(&self.said).sound = true;
        if self.sound.as_ref().is_none_or(|s| s.send(samples.to_vec()).is_err()) {
            bail!("the transcriber stopped");
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        std::mem::take(&mut lock(&self.said).heard)
    }

    fn finish(mut self: Box<Self>) -> Vec<Heard> {
        // It writes the last words and ends.
        self.sound = None;
        let late = self.gone.recv_timeout(FINISH) == Err(RecvTimeoutError::Timeout);
        let mut said = lock(&self.said);
        said.settle();
        // Still loading, or stuck: nobody knows what else was said. Without any sound
        // it may never end by itself.
        if late && said.sound {
            said.fail(Why::Failed("the transcriber took too long to finish".into()));
        }
        std::mem::take(&mut said.heard)
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.end();
    }
}

/// Characters that the model for Taiwan mixes up, as OpenIV puts them right.
const MIXED_UP: [(&str, &str); 5] = [("沖突", "衝突"), ("迴答", "回答"), ("係統", "系統"), ("平臺", "平台"), ("瞭解", "了解")];

fn fix(text: &str) -> String {
    let mut text = text.to_string();
    for (a, b) in MIXED_UP {
        // "關係統計" isn't one of them.
        let at: Vec<usize> = text.match_indices(a).map(|m| m.0).filter(|i| a != "係統" || !text[..*i].ends_with('關')).collect();
        for i in at.into_iter().rev() {
            text.replace_range(i..i + a.len(), b);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(lines: &[&str]) -> Vec<Heard> {
        let mut s = Said::default();
        lines.iter().for_each(|l| s.take(l));
        s.heard
    }

    #[test]
    fn mixed_up_characters_are_put_right_as_in_openiv() {
        assert_eq!(fix("係統的迴答"), "系統的回答");
        assert_eq!(fix("發生沖突時先瞭解平臺，再看係統和係統"), "發生衝突時先了解平台，再看系統和系統");
        for s in ["關係統計", "相關系統", "資料庫的關係統一管理", "你好，沒有英文", "", "GitLab", "回答系統平台"] {
            assert_eq!(fix(s), s);
        }
        assert_eq!(fix("係統的關係統計"), "系統的關係統計");
    }

    #[test]
    fn both_partials_and_finals_are_put_right() {
        let span = Span { start: 0.5, end: 2.0 };
        assert_eq!(said(&["partial\t0.5\t2.0\t係統", "final\t0.5\t2.0\t關係統計的係統"]), [Heard::Partial("系統".into(), span), Heard::Final("關係統計的系統".into(), span)]);
    }

    #[test]
    fn a_full_stop_is_no_word_but_stays_after_some() {
        let span = Span { start: 0.0, end: 1.0 };
        assert_eq!(said(&["partial\t0\t1\t.", "final\t0\t1\t。"]), [Heard::Partial("".into(), span), Heard::Final("".into(), span)]);
        assert_eq!(said(&["final\t0\t1\t好", "final\t0\t1\t。"]), [Heard::Final("好".into(), span), Heard::Final("。".into(), span)]);
    }

    #[test]
    fn no_model_is_told_from_other_failures_and_only_once() {
        assert_eq!(said(&["nomodel", "error\tlater"]), [Heard::Failed(Why::NoModel)]);
        assert_eq!(said(&["ready", "error\tbroken"]), [Heard::Ready, Heard::Failed(Why::Failed("broken".into()))]);
        assert_eq!(said(&["", "partial\tNaN\t1\tx", "final\t1", "what\tis this"]), []);
    }

    #[test]
    fn words_nobody_settles_any_more_are_kept() {
        let span = Span { start: 0.0, end: 1.0 };
        let last = [Heard::Partial("so".into(), span), Heard::Final("so".into(), span), Heard::Failed(Why::NoModel)];
        assert_eq!(said(&["partial\t0\t1\tso", "nomodel"]), last);
        assert_eq!(said(&["partial\t0\t1\tso", "partial\t0\t1\t", "nomodel"]).len(), 3, "it took them back");
    }

    /// The program runs, but its model doesn't: the sound mustn't pile up there
    /// unnoticed. Only a debug build has such a model.
    #[test]
    #[cfg(debug_assertions)]
    fn a_model_that_is_stuck_is_told() {
        if !can_run() {
            return;
        }
        let mut p = Program::start("stuck").unwrap();
        let second = vec![0.1; 48000];
        for i in 0..120 {
            p.push(&second).unwrap_or_else(|e| panic!("2 minutes it must take, not {i} seconds: {e}"));
        }
        let mut told = None;
        for i in 120..600 {
            // As fast as it reads, so that only a stop counts.
            let t = Instant::now();
            while p.waiting.load(SeqCst) > WAITING - 48000 && t.elapsed() < Duration::from_secs(1) {
                sleep(Duration::from_millis(1));
            }
            if let Err(e) = p.push(&second) {
                told = Some((i, e.to_string()));
                break;
            }
        }
        let (secs, why) = told.expect("10 minutes went into a model that hears nothing");
        assert!((180..220).contains(&secs) && why.contains("keep up"), "{secs} seconds: {why}");
    }

    /// Sound of which nothing came in time isn't silence.
    #[test]
    #[cfg(debug_assertions)]
    fn a_model_that_is_stuck_at_the_end_is_told() {
        if !can_run() {
            return;
        }
        let mut p = Program::start("stuck").unwrap();
        p.push(&vec![0.1; 48000]).unwrap();
        let heard = Box::new(p).finish();
        assert!(matches!(heard.last(), Some(Heard::Failed(Why::Failed(why))) if why.contains("too long")), "{heard:?}");
        // Nor is it if something was said before.
        let mut p = Program::start("stuck").unwrap();
        p.push(&vec![0.1; 48000]).unwrap();
        lock(&p.said).take("final\t0\t0.5\t你好");
        let heard = Box::new(p).finish();
        assert!(matches!(heard.last(), Some(Heard::Failed(_))) && heard.iter().any(|h| matches!(h, Heard::Final(..))), "{heard:?}");
        // Without any there is nothing to miss.
        let heard = Box::new(Program::start("stuck").unwrap()).finish();
        assert!(heard.iter().all(|h| !matches!(h, Heard::Failed(_))), "{heard:?}");
    }

    /// Its input is closed, or can't be as nobody takes the sound: it ends by
    /// itself, though the model never answers.
    #[test]
    #[cfg(debug_assertions)]
    fn it_ends_although_its_model_is_stuck() {
        if !can_run() {
            return;
        }
        let ends = |secs: usize| {
            let mut child = Command::new(transcriber().unwrap()).arg("stuck").stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            std::thread::spawn(move || drop(input.write_all(&vec![0; secs * 48000 * 4])));
            (secs, child)
        };
        let mut left = vec![ends(5), ends(30)];
        let t = Instant::now();
        while !left.is_empty() && t.elapsed() < Duration::from_secs(60) {
            left.retain_mut(|(_, child)| child.try_wait().unwrap().is_none());
            sleep(Duration::from_millis(50));
        }
        let stay: Vec<usize> = left.iter().map(|l| l.0).collect();
        left.iter_mut().for_each(|(_, child)| {
            let _ = child.kill();
            let _ = child.wait();
        });
        assert!(stay.is_empty(), "still there after a minute, with so many seconds of sound: {stay:?}");
        assert!(t.elapsed() > Duration::from_secs(10), "a slow model needs a moment");
    }

    /// Also if nothing reads what it says, so that nothing cleans up later.
    #[test]
    fn a_program_that_is_dropped_leaves_nothing_behind() {
        let child = Command::new("/bin/sleep").arg("60").stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let t = Instant::now();
        drop(Program { sound: None, waiting: Arc::default(), child: Arc::new(Mutex::new(child)), read: false, said: Arc::default(), gone: channel().1 });
        assert!(t.elapsed() < Duration::from_millis(500));
        // SAFETY: a plain call that does nothing to it. A zombie still counts.
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "a zombie is left");
    }

    /// Where it was built is nobody's business, and names who built it.
    #[test]
    #[cfg_attr(debug_assertions, ignore = "a debug build looks there: cargo test --release --lib release_build")]
    fn a_release_build_doesnt_say_where_it_was_built() {
        let own = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        // Put together here, or it would find itself.
        let path = ["out", "interview-transcriber"].join("/");
        assert!(!own.windows(path.len()).any(|w| w == path.as_bytes()), "{path} is in it");
    }

    /// The program itself: a language that Apple has no model for.
    #[test]
    #[cfg_attr(not(debug_assertions), ignore = "the program isn't beside a test")]
    fn the_program_says_that_there_is_no_model() {
        let o = Command::new(transcriber().unwrap()).arg("tlh-KX").stdin(Stdio::piped()).output().unwrap();
        assert!(!o.status.success());
        // Before macOS 26 it doesn't even start.
        assert_eq!(String::from_utf8_lossy(&o.stdout), if can_run() { "nomodel\n" } else { "" });
    }
}
