//! Another project can use the crate as it is: tests/consumer is one. And what
//! an app relies on when it stops: a side is `Lost` if no engine got through
//! some of its sound, whatever it said before; if nobody spoke it isn't.

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use interview_audio::engine::voice;
use interview_audio::{Engine, Event, Heard, Hearing, Input, Lang, Result, Session, Span, Speaker, Why};

#[test]
fn another_project_builds_with_it_and_runs_a_session() {
    let here = Path::new(env!("CARGO_MANIFEST_DIR"));
    let project = here.join("tests/consumer");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("consumer");
    // The same versions as here, which are on this computer already.
    std::fs::copy(here.join("Cargo.lock"), project.join("Cargo.lock")).unwrap();
    let o = Command::new(env!("CARGO"))
        .args(["build", "--offline", "--manifest-path"])
        .arg(project.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_BUILD_TARGET")
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let built = target.join("debug");
    let o = Command::new(built.join(format!("consumer{}", std::env::consts::EXE_SUFFIX))).output().unwrap();
    let said = String::from_utf8_lossy(&o.stdout).replace('\r', "");
    assert!(o.status.success(), "{}{said}{}", o.status, String::from_utf8_lossy(&o.stderr));
    let mut lines: Vec<&str> = said.lines().collect();
    assert_eq!(lines.pop(), Some("stopped"));
    lines.sort();
    assert_eq!(lines, ["Mine: I write software", "Theirs: tell me about yourself"]);
    // The app has to put the recognition's program into its bundle: the build
    // leaves it beside the app's own.
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::PermissionsExt;
        let helper = built.join("interview-transcriber");
        let mode = std::fs::metadata(&helper).unwrap_or_else(|e| panic!("{}: {e}", helper.display())).permissions().mode();
        assert!(mode & 0o111 != 0, "not a program: {mode:o}");
    }
}

/// Only so that a test that fails ends: nothing that is right comes near it.
const FOREVER: Duration = Duration::from_secs(60);

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < FOREVER, "never came: {what}");
        sleep(Duration::from_millis(2));
    }
}

/// An engine that does what the test wants. What is stuck stays so until `over`.
#[derive(Default)]
struct Odd {
    /// The second Chinese `open`, of whichever side, doesn't return.
    opens: bool,
    finish: Finish,
    /// Chinese says a sentence once it has heard half a second.
    speaks: bool,
    /// English gets ready; else it loads for as long as the test takes.
    english: bool,
    /// From now on Chinese is broken.
    broken: AtomicBool,
    /// From now on English is stuck there.
    push: AtomicBool,
    poll: AtomicBool,
    chinese: AtomicUsize,
    /// Those that opened.
    ears: Mutex<Vec<Arc<Ear>>>,
    over: AtomicBool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Finish {
    /// With nothing more to say.
    #[default]
    Returns,
    Sticks,
    Fails,
}

struct Ear {
    lang: Lang,
    samples: AtomicUsize,
    /// Its side knows that it is open.
    asked: AtomicBool,
    stuck: AtomicBool,
    dropped: AtomicBool,
}

struct Handle(Arc<Odd>);

struct Listening {
    engine: Arc<Odd>,
    ear: Arc<Ear>,
    /// What it says to half a second of sound of its side.
    text: Option<&'static str>,
    ready: bool,
}

const THEIRS: &str = "請你自我介紹";
const MINE: &str = "我叫小明";

impl Engine for Handle {
    fn load_timeout(&self) -> Duration {
        FOREVER
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        let e = &self.0;
        let chinese = lang == Lang::ZhTw;
        if chinese && e.chinese.fetch_add(1, SeqCst) == 1 && e.opens {
            wait_for("the end of the test", || e.over.load(SeqCst));
        }
        let no = || AtomicBool::new(false);
        let ear = Arc::new(Ear { lang, samples: AtomicUsize::new(0), asked: no(), stuck: no(), dropped: no() });
        e.ears.lock().unwrap().push(ear.clone());
        Ok(Box::new(Listening { engine: e.clone(), ear, text: None, ready: chinese || e.english }))
    }
}

impl Listening {
    fn stuck(&self, here: &AtomicBool) {
        if self.ear.lang == Lang::EnUs && here.load(SeqCst) {
            self.ear.stuck.store(true, SeqCst);
            wait_for("the end of the test", || self.engine.over.load(SeqCst));
        }
    }
}

impl Hearing for Listening {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.stuck(&self.engine.push);
        let before = self.ear.samples.fetch_add(samples.len(), SeqCst);
        if before == 0 && self.engine.speaks && self.ear.lang == Lang::ZhTw {
            self.text = samples.first().map(|v| if *v < 0.05 { THEIRS } else { MINE });
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        self.ear.asked.store(true, SeqCst);
        self.stuck(&self.engine.poll);
        if self.ear.lang == Lang::ZhTw && self.engine.broken.load(SeqCst) {
            return vec![Heard::Failed(Why::Failed("on purpose".into()))];
        }
        let mut said = vec![];
        if std::mem::take(&mut self.ready) {
            said.push(Heard::Ready);
        }
        if self.ear.samples.load(SeqCst) >= RATE / 2
            && let Some(text) = self.text.take()
        {
            said.push(Heard::Final(text.into(), Span { start: 0.1, end: 0.4 }));
        }
        said
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        match self.engine.finish {
            Finish::Returns => vec![],
            Finish::Sticks => {
                wait_for("the end of the test", || self.engine.over.load(SeqCst));
                vec![]
            }
            Finish::Fails => vec![Heard::Failed(Why::Failed("on purpose".into()))],
        }
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.ear.dropped.store(true, SeqCst);
    }
}

const RATE: usize = 48000;
/// The sides are `Lost`, whichever comes first.
const BOTH: [Speaker; 2] = [Speaker::Theirs, Speaker::Mine];

struct App {
    engine: Arc<Odd>,
    session: Session,
    got: Vec<Event>,
}

impl App {
    /// Both sides have `secs` of sound; at the speed of talk, or all at once.
    fn start(engine: Odd, secs: usize, realtime: bool) -> App {
        let engine = Arc::new(engine);
        let input = Input::Samples { theirs: voice(Speaker::Theirs, secs as f64), mine: voice(Speaker::Mine, secs as f64), realtime };
        let session = Session::start(input, Lang::ZhTw, Arc::new(Handle(engine.clone()))).unwrap();
        App { engine, session, got: vec![] }
    }

    fn until(&mut self, what: &str, done: impl Fn(&[Event]) -> bool) {
        let t = Instant::now();
        while !done(&self.got) {
            let e = self.session.events().recv_timeout(FOREVER.saturating_sub(t.elapsed()));
            self.got.push(e.unwrap_or_else(|_| panic!("never came: {what}; {:?}", self.got)));
        }
    }

    /// Both sides have one in `lang` that is as `is` says.
    fn both(&self, what: &str, lang: Lang, is: impl Fn(&Ear) -> bool) {
        wait_for(what, || self.engine.ears.lock().unwrap().iter().filter(|e| e.lang == lang && is(e)).count() == 2);
    }

    fn changes_to(&mut self, lang: Lang) {
        self.until("the language on both sides", |got| got.iter().filter(|e| matches!(e, Event::Lang { lang: l, .. } if *l == lang)).count() == 2);
    }

    /// All events, and the sides that are `Lost`, each once. What is stuck stays
    /// so until `stop` has returned: it can't have waited for that. It has 5
    /// seconds, and as many again on a slow computer.
    fn stop(self) -> (Vec<Event>, Vec<Speaker>) {
        let App { engine, session, mut got } = self;
        let (tell, told) = channel();
        std::thread::spawn(move || tell.send(session.stop()));
        let rest = told.recv_timeout(Duration::from_secs(10));
        engine.over.store(true, SeqCst);
        got.extend(rest.expect("`stop` returns though the engine is stuck"));
        assert_eq!(got.iter().filter(|e| **e == Event::Stopped).count(), 1, "{got:?}");
        assert_eq!(got.last(), Some(&Event::Stopped), "nothing comes after it: {got:?}");
        let mut lost: Vec<_> = got.iter().filter_map(|e| if let Event::Lost { speaker, .. } = e { Some(*speaker) } else { None }).collect();
        lost.sort_by_key(|s| *s != Speaker::Theirs);
        (got, lost)
    }
}

fn texts(got: &[Event]) -> Vec<&str> {
    let mut texts: Vec<_> = got.iter().filter_map(|e| if let Event::Final { text, .. } = e { Some(text.as_str()) } else { None }).collect();
    texts.sort_by_key(|t| *t != THEIRS);
    texts
}

/// One side's Chinese never opens. English is asked for, opens on both sides and
/// is given no sound as it isn't ready; then Chinese again, and it is stopped.
fn there_and_back(secs: usize) -> (Vec<Event>, Vec<Speaker>) {
    let mut app = App::start(Odd { opens: true, speaks: true, ..Odd::default() }, secs, true);
    app.until("the side that opens", |got| got.iter().any(|e| matches!(e, Event::Ready(_))));
    if secs > 0 {
        // Both sides get their sound together.
        app.until("its words", |got| got.iter().any(|e| matches!(e, Event::Final { .. })));
    }
    app.session.set_lang(Lang::EnUs);
    app.both("English", Lang::EnUs, |e| e.asked.load(SeqCst));
    app.session.set_lang(Lang::ZhTw);
    app.changes_to(Lang::ZhTw);
    app.both("no sound for English", Lang::EnUs, |e| e.samples.load(SeqCst) == 0);
    app.stop()
}

#[test]
fn a_side_is_lost_if_only_a_language_that_was_given_up_opened() {
    let (got, lost) = there_and_back(3);
    let ready: Vec<_> = got.iter().filter_map(|e| if let Event::Ready(s) = e { Some(*s) } else { None }).collect();
    assert_eq!(ready.len(), 1, "{got:?}");
    let other = if ready[0] == Speaker::Mine { Speaker::Theirs } else { Speaker::Mine };
    assert_eq!(lost, [other], "its sound is gone without a word: {got:?}");
}

#[test]
fn a_side_without_any_sound_is_not_lost_when_it_stops() {
    let (got, lost) = there_and_back(0);
    assert_eq!(lost, [], "there was nothing to lose: {got:?}");
}

/// Nobody knows whether there was anything to say.
#[test]
fn a_side_without_a_word_is_lost_if_finish_never_returns() {
    let app = App::start(Odd { finish: Finish::Sticks, ..Odd::default() }, 3, true);
    app.both("sound", Lang::ZhTw, |e| e.samples.load(SeqCst) > 0);
    let (got, lost) = app.stop();
    assert_eq!(texts(&got), [""; 0]);
    assert_eq!(lost, BOTH, "{got:?}");
}

/// Half a minute of Chinese came to nothing, then it broke. English isn't ready
/// when it is stopped, and gets through what is still kept: the last seconds.
#[test]
fn a_side_is_lost_if_the_next_language_gets_only_the_end_of_its_sound() {
    let app = App::start(Odd::default(), 30, false);
    app.both("all of the sound", Lang::ZhTw, |e| e.samples.load(SeqCst) == 30 * RATE);
    app.session.set_lang(Lang::EnUs);
    app.both("English", Lang::EnUs, |e| e.asked.load(SeqCst));
    app.engine.broken.store(true, SeqCst);
    app.both("the end of Chinese", Lang::ZhTw, |e| e.dropped.load(SeqCst));
    let engine = app.engine.clone();
    let (got, lost) = app.stop();
    let english: Vec<_> = engine.ears.lock().unwrap().iter().filter(|e| e.lang == Lang::EnUs).map(|e| e.samples.load(SeqCst)).collect();
    assert!(english.len() == 2 && english.iter().all(|n| *n > 0 && *n < 30 * RATE), "English got {english:?} samples");
    assert_eq!(lost, BOTH, "nobody got through the first seconds: {got:?}");
}

/// Both sides said something, and then `finish` is as it is told.
fn after_words(finish: Finish) {
    let mut app = App::start(Odd { finish, speaks: true, ..Odd::default() }, 3, true);
    app.until("words on both sides", |got| texts(got).len() == 2);
    let (got, lost) = app.stop();
    assert_eq!(texts(&got), [THEIRS, MINE], "{got:?}");
    assert_eq!(lost, BOTH, "the end is gone: {got:?}");
}

#[test]
fn a_side_that_spoke_is_lost_too_if_finish_never_returns() {
    after_words(Finish::Sticks);
}

#[test]
fn a_side_that_spoke_is_lost_too_if_finish_fails() {
    after_words(Finish::Fails);
}

/// English has taken over and is then stuck with the sound.
fn stuck_after_the_change(place: fn(&Odd) -> &AtomicBool) {
    let mut app = App::start(Odd { english: true, ..Odd::default() }, 60, true);
    app.both("sound", Lang::ZhTw, |e| e.samples.load(SeqCst) > 0);
    app.session.set_lang(Lang::EnUs);
    app.changes_to(Lang::EnUs);
    place(&app.engine).store(true, SeqCst);
    app.both("stuck", Lang::EnUs, |e| e.stuck.load(SeqCst));
    let (got, lost) = app.stop();
    assert_eq!(lost, BOTH, "{got:?}");
}

#[test]
fn a_side_whose_engine_is_stuck_in_push_is_lost() {
    stuck_after_the_change(|e| &e.push);
}

#[test]
fn a_side_whose_engine_is_stuck_in_poll_is_lost() {
    stuck_after_the_change(|e| &e.poll);
}

/// Every engine got through all it was given and had nothing to say, with a
/// change of language or without.
#[test]
fn a_side_where_nobody_spoke_is_not_lost() {
    for changes in [false, true] {
        let mut app = App::start(Odd { english: true, ..Odd::default() }, 3, true);
        app.both("sound", Lang::ZhTw, |e| e.samples.load(SeqCst) > 0);
        if changes {
            app.session.set_lang(Lang::EnUs);
            app.changes_to(Lang::EnUs);
        }
        let (got, lost) = app.stop();
        assert_eq!(texts(&got), [""; 0]);
        assert_eq!(lost, [], "changes: {changes}: {got:?}");
    }
}
