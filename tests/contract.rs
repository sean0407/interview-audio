//! The agreed rules of CONTRACT.md, by section. Time limits are generous, so a
//! busy computer doesn't fail them; what must not happen is checked up to a
//! later event that must.

#![allow(non_snake_case)]

mod hearing;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use hearing::{hearing_contract, hearing_contract_with, hearing_keeps_a_backlog};
use interview_audio::engine::{Ear, Fake, Line, Model, Script, What, fake, voice, voice_loud};
use interview_audio::{Engine, Event, Heard, Hearing, Input, Lang, Session, Span, Speaker, Why};

const THEIRS: Speaker = Speaker::Theirs;
const MINE: Speaker = Speaker::Mine;
const ZH: Lang = Lang::ZhTw;
const EN: Lang = Lang::EnUs;

/// How long to wait for something that must happen.
const PATIENCE: Duration = Duration::from_secs(10);
/// "2 秒內", with room for a busy computer.
const CLOSE: Duration = Duration::from_millis(3000);
/// `stop` 的 "最多 5 秒", likewise.
const STOP: Duration = Duration::from_millis(6500);

// ---- the script ----

fn line(speaker: Speaker, lang: Lang, at: f64, what: What) -> Line {
    Line { speaker, lang, at, what }
}

fn span(start: f64, end: f64) -> Span {
    Span { start, end }
}

fn said(speaker: Speaker, lang: Lang, at: f64, text: &str, start: f64, end: f64) -> Line {
    line(speaker, lang, at, What::Final(text.into(), span(start, end)))
}

fn saying(speaker: Speaker, lang: Lang, at: f64, text: &str, start: f64, end: f64) -> Line {
    line(speaker, lang, at, What::Partial(text.into(), span(start, end)))
}

fn script(lines: Vec<Line>) -> Script {
    Script { lines, ..Script::default() }
}

// ---- the session ----

/// A session and the events it has given so far.
struct Run {
    session: Session,
    got: Vec<Event>,
    /// A change of language here is made because time is up.
    late: bool,
}

fn samples(secs: f64, realtime: bool) -> Input {
    Input::Samples { theirs: voice(THEIRS, secs), mine: voice(MINE, secs), realtime }
}

fn begin(input: Input, engine: Arc<dyn Engine>) -> Run {
    Run { session: Session::start(input, ZH, engine).expect("start"), got: vec![], late: false }
}

/// Both sides, `secs` of sound at the speed of talk.
fn run(engine: &Arc<Fake>, secs: f64) -> Run {
    begin(samples(secs, true), engine.clone())
}

impl Run {
    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&[Event]) -> bool) {
        let deadline = Instant::now() + PATIENCE + Duration::from_secs(8);
        while !done(&self.got) {
            match self.session.events().recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(e) => self.got.push(e),
                Err(RecvTimeoutError::Timeout) => panic!("never came: {what}; got {:?}", self.got),
                Err(RecvTimeoutError::Disconnected) => panic!("the events ended before {what}; got {:?}", self.got),
            }
        }
    }

    #[track_caller]
    fn until_final(&mut self, text: &str) {
        self.until(text, |got| finals(got).iter().any(|f| f.1 == text));
    }

    #[track_caller]
    fn until_ready(&mut self) {
        self.until("Ready on both sides", |got| [THEIRS, MINE].iter().all(|s| got.contains(&Event::Ready(*s))));
    }

    /// Stops; all the events there were, with the rules that always hold.
    #[track_caller]
    fn stop(mut self) -> Vec<Event> {
        let t = Instant::now();
        let rest = self.session.stop();
        let took = t.elapsed();
        assert!(took < STOP, "stop took {took:?}");
        self.got.extend(rest);
        ends_well(&self.got, self.late);
        self.got
    }
}

/// `Stopped` once and last; after `Lost` nothing more from that side; what is
/// left of each side's finals is in order; a change of language cuts no
/// sentence, and the new words come from there on (a `Lang` for the language
/// the side is in already changes nothing); an empty `Partial` only clears one
/// that was sent. Every session here starts in Chinese. With `late`, a change
/// was made because time was up: new words may be from before it, though not
/// before the end of the old ones that stay.
#[track_caller]
fn ends_well(got: &[Event], late: bool) {
    let stops = got.iter().filter(|e| **e == Event::Stopped).count();
    assert!(stops == 1 && got.last() == Some(&Event::Stopped), "Stopped must be once and last: {got:?}");
    for (i, e) in got.iter().enumerate() {
        let Event::Lost { speaker, .. } = e else { continue };
        let after = got[i + 1..].iter().find(|e| of(e) == Some(*speaker));
        assert!(after.is_none(), "after Lost({speaker:?}) came {after:?}");
    }
    for (i, e) in got.iter().enumerate() {
        let Event::Lang { speaker, lang, from } = e else { continue };
        assert!(*from >= 0.0, "{e:?}");
        let was = changed(&got[..i]).iter().rfind(|c| c.0 == *speaker).map_or(ZH, |c| c.1);
        if *lang == was {
            continue;
        }
        for f in all_finals(&got[..i]).iter().filter(|f| f.0 == *speaker) {
            assert!(!(f.2.start + 0.02 < *from && *from < f.2.end - 0.02), "{e:?} cuts {f:?}");
        }
        let next = got[i + 1..].iter().position(|e| matches!(e, Event::Lang { speaker: s, lang: l, .. } if s == speaker && l != lang));
        let until = next.map_or(got.len(), |n| i + 1 + n);
        let kept = finals(&got[..=i]).iter().filter(|f| f.0 == *speaker).fold(0.0, |end, f| f.2.end.max(end));
        let floor = if late { from.min(kept) } else { *from };
        for f in all_finals(&got[i + 1..until]).iter().filter(|f| f.0 == *speaker) {
            assert!(f.2.start >= floor - 0.02, "after {e:?} came {f:?}");
        }
    }
    in_order(&finals(got));
    for (i, e) in got.iter().enumerate() {
        let Event::Partial { speaker, text, .. } = e else { continue };
        if !text.is_empty() {
            assert!(!text.trim().is_empty(), "blank but not empty: {e:?}");
            continue;
        }
        let before = got[..i].iter().rev().find(|b| matches!(b, Event::Partial { .. } | Event::Final { .. }) && of(b) == Some(*speaker));
        let shown = matches!(before, Some(Event::Partial { text, .. }) if !text.is_empty());
        assert!(shown, "nothing to clear for {e:?}: {before:?}");
    }
}

/// A side's words as they came: whether settled, and the text.
fn words(got: &[Event], side: Speaker) -> Vec<(bool, &str)> {
    got.iter()
        .filter_map(|e| match e {
            Event::Partial { speaker, text, .. } if *speaker == side => Some((false, text.as_str())),
            Event::Final { speaker, text, .. } if *speaker == side => Some((true, text.as_str())),
            _ => None,
        })
        .collect()
}

fn changed(got: &[Event]) -> Vec<(Speaker, Lang)> {
    got.iter()
        .filter_map(|e| match e {
            Event::Lang { speaker, lang, .. } => Some((*speaker, *lang)),
            _ => None,
        })
        .collect()
}

fn failed(got: &[Event]) -> Vec<(Speaker, Lang)> {
    let mut f: Vec<_> = got
        .iter()
        .filter_map(|e| match e {
            Event::LangFailed { speaker, lang } => Some((*speaker, *lang)),
            _ => None,
        })
        .collect();
    f.sort_by_key(|f| f.0 != THEIRS);
    f
}

fn of(e: &Event) -> Option<Speaker> {
    match e {
        Event::Ready(s) => Some(*s),
        Event::Lang { speaker, .. } | Event::LangFailed { speaker, .. } => Some(*speaker),
        Event::Partial { speaker, .. } | Event::Final { speaker, .. } | Event::Lost { speaker, .. } => Some(*speaker),
        _ => None,
    }
}

fn finals(got: &[Event]) -> Vec<(Speaker, String, Span)> {
    let mut kept: Vec<(Speaker, String, Span)> = vec![];
    for e in got {
        match e {
            Event::Final { speaker, text, span } => kept.push((*speaker, text.clone(), *span)),
            Event::Lang { speaker, from, .. } => kept.retain(|f| f.0 != *speaker || f.2.start < *from),
            _ => {}
        }
    }
    kept
}

/// Those that a change of language made void too.
fn all_finals(got: &[Event]) -> Vec<(Speaker, String, Span)> {
    got.iter()
        .filter_map(|e| match e {
            Event::Final { speaker, text, span } => Some((*speaker, text.clone(), *span)),
            _ => None,
        })
        .collect()
}

fn texts(got: &[Event], speaker: Speaker) -> Vec<String> {
    finals(got).into_iter().filter(|f| f.0 == speaker).map(|f| f.1).collect()
}

fn lost(got: &[Event]) -> Vec<(Speaker, Why)> {
    got.iter()
        .filter_map(|e| match e {
            Event::Lost { speaker, why } => Some((*speaker, why.clone())),
            _ => None,
        })
        .collect()
}

#[track_caller]
fn at(got: &[Event], text: &str, start: f64, end: f64) {
    let f = finals(got).into_iter().find(|f| f.1 == text).unwrap_or_else(|| panic!("no {text}: {got:?}"));
    assert!((f.2.start - start).abs() < 0.1 && (f.2.end - end).abs() < 0.1, "{text} at {:?}, not {start}..{end}", f.2);
}

/// Each side's finals one after the other.
#[track_caller]
fn in_order(finals: &[(Speaker, String, Span)]) {
    for side in [THEIRS, MINE, Speaker::Room] {
        let own: Vec<_> = finals.iter().filter(|f| f.0 == side).collect();
        for f in &own {
            assert!(f.2.start >= 0.0 && f.2.end >= f.2.start, "{f:?}");
        }
        for pair in own.windows(2) {
            assert!(pair[1].2.start >= pair[0].2.end - 0.02, "out of order or overlapping: {pair:?}");
        }
    }
}

#[track_caller]
fn eventually(what: &str, limit: Duration, done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < limit, "not within {limit:?}: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Nothing of the session is left that uses the engine.
#[track_caller]
fn all_closed(engine: &Arc<Fake>, limit: Duration) {
    let deadline = Instant::now() + limit;
    let left = || deadline.saturating_duration_since(Instant::now());
    eventually("every Hearing dropped", left(), || engine.ears().iter().all(|e| e.dropped));
    eventually("the threads that used the engine ended", left(), || engine.threads() == 0);
    eventually("the engine let go of", left(), || Arc::strong_count(engine) == 1);
}

// ---- what any engine has to do ----

/// Ready on both sides, no words out of silence or noise, and it closes.
fn session_contract(engine: Arc<dyn Engine>) {
    let mut x = 1u32;
    let noise: Vec<f32> = (0..96_000)
        .map(|_| {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            (x as i32 as f32 / i32::MAX as f32) * 0.003
        })
        .collect();
    for (theirs, mine) in [(vec![], vec![]), (vec![0.0; 96_000], vec![0.0; 96_000]), (noise.clone(), noise)] {
        let empty = theirs.is_empty();
        let mut r = begin(Input::Samples { theirs, mine, realtime: false }, engine.clone());
        if !empty {
            r.until_ready();
        }
        let got = r.stop();
        assert!(finals(&got).is_empty(), "words out of nothing: {got:?}");
        assert!(lost(&got).is_empty(), "{got:?}");
    }
}

mod 介面 {
    use super::*;

    #[test]
    fn Hearing_the_fake_engine_keeps_to_it() {
        hearing_contract(fake(Script::default()));
    }

    /// The fake engine with one thing a `Hearing` must not do.
    #[derive(Clone, Copy, PartialEq)]
    enum Flaw {
        WaitsForSound,
        SmallBites,
        SlowDrop,
        QuietDownload,
        RefusesBacklog,
        DropsBacklog,
    }

    struct Flawed(Arc<Fake>, Flaw);

    struct FlawedEar {
        ear: Box<dyn Hearing>,
        flaw: Flaw,
        pushed: bool,
        opened: Instant,
        told: bool,
        samples: usize,
    }

    impl Engine for Flawed {
        fn load_timeout(&self) -> Duration {
            self.0.load_timeout()
        }

        fn open(&self, lang: Lang) -> interview_audio::Result<Box<dyn Hearing>> {
            Ok(Box::new(FlawedEar { ear: self.0.open(lang)?, flaw: self.1, pushed: false, opened: Instant::now(), told: false, samples: 0 }))
        }
    }

    impl Hearing for FlawedEar {
        fn push(&mut self, samples: &[f32]) -> interview_audio::Result<()> {
            self.pushed = true;
            if self.flaw == Flaw::SmallBites && samples.len() > 96_000 {
                return Err(std::io::Error::other("too much at once").into());
            }
            // More than a minute waiting: an error, or worse, none.
            self.samples += samples.len();
            if self.samples > 60 * 48_000 {
                match self.flaw {
                    Flaw::RefusesBacklog => return Err(std::io::Error::other("full").into()),
                    Flaw::DropsBacklog => return Ok(()),
                    _ => {}
                }
            }
            self.ear.push(samples)
        }

        fn poll(&mut self) -> Vec<Heard> {
            match self.flaw {
                Flaw::WaitsForSound if !self.pushed => vec![],
                // Says it once, then nothing for 3 seconds.
                Flaw::QuietDownload if self.opened.elapsed() < Duration::from_secs(3) => {
                    if std::mem::replace(&mut self.told, true) { vec![] } else { vec![Heard::Downloading] }
                }
                _ => self.ear.poll(),
            }
        }

        fn finish(mut self: Box<Self>) -> Vec<Heard> {
            let ear = std::mem::replace(&mut self.ear, fake(Script::default()).open(ZH).expect("open"));
            ear.finish()
        }
    }

    impl Drop for FlawedEar {
        fn drop(&mut self) {
            if self.flaw == Flaw::SlowDrop {
                std::thread::sleep(Duration::from_millis(1500));
            }
        }
    }

    fn flawed(flaw: Flaw) {
        let engine = Flawed(fake(Script { load_timeout: Some(Duration::from_secs(2)), ..Script::default() }), flaw);
        hearing_contract_with(Arc::new(engine), Duration::from_secs(1));
    }

    #[test]
    #[should_panic(expected = "Ready before any sound")]
    fn Hearing_the_check_wants_Ready_without_sound() {
        flawed(Flaw::WaitsForSound);
    }

    #[test]
    #[should_panic(expected = "10 seconds at once")]
    fn Hearing_the_check_pushes_10_seconds_at_once() {
        flawed(Flaw::SmallBites);
    }

    /// A sentence in every 10 seconds of the sound.
    fn talk_of_2_minutes() -> Arc<Fake> {
        let lines = (0..12).map(|i| {
            let a = i as f64 * 10.0;
            said(THEIRS, ZH, a + 9.0, &format!("{i}"), a + 1.0, a + 2.0)
        });
        fake(script(lines.collect()))
    }

    #[test]
    fn Hearing_the_fake_engine_keeps_a_backlog() {
        hearing_keeps_a_backlog(talk_of_2_minutes(), ZH, &voice(THEIRS, 120.0));
    }

    #[test]
    #[should_panic(expected = "2 minutes of backlog")]
    fn Hearing_the_check_wants_2_minutes_taken() {
        flawed(Flaw::RefusesBacklog);
    }

    #[test]
    #[should_panic(expected = "words lost")]
    fn Hearing_the_check_notices_words_lost_from_a_backlog() {
        hearing_keeps_a_backlog(Arc::new(Flawed(talk_of_2_minutes(), Flaw::DropsBacklog)), ZH, &voice(THEIRS, 120.0));
    }

    #[test]
    #[should_panic(expected = "dropping took")]
    fn Hearing_the_check_times_dropping() {
        flawed(Flaw::SlowDrop);
    }

    #[test]
    #[should_panic(expected = "Downloading for")]
    fn Hearing_the_check_wants_Downloading_again_and_again() {
        flawed(Flaw::QuietDownload);
    }

    #[test]
    fn Hearing_the_check_takes_a_download_that_keeps_telling() {
        let model = Model { downloads: true, download_every: Duration::from_millis(300), ready_after: Duration::from_millis(1500), ..Model::default() };
        let engine = fake(Script { zh: model.clone(), en: model, load_timeout: Some(Duration::from_secs(1)), ..Script::default() });
        hearing_contract_with(engine, Duration::from_secs(1));
    }

    #[test]
    fn Session_empty_silent_and_noisy_input() {
        session_contract(fake(Script::default()));
    }

    /// Blank words are not sent on; a `Partial` that was sent and ends in one is
    /// cleared.
    #[test]
    fn Event_a_blank_final_clears_the_partial() {
        let engine = fake(script(vec![
            // Nothing to clear yet.
            said(THEIRS, ZH, 0.4, "", 0.1, 0.2),
            said(MINE, ZH, 0.4, "  \n", 0.1, 0.2),
            saying(THEIRS, ZH, 0.8, "嗯那個", 0.3, 0.7),
            said(THEIRS, ZH, 1.5, "  ", 0.3, 1.4),
            saying(MINE, ZH, 0.8, "呃", 0.3, 0.7),
            said(MINE, ZH, 3.0, "", 0.3, 1.4),
            said(THEIRS, ZH, 4.0, "完", 3.5, 3.9),
            said(MINE, ZH, 4.0, "好", 3.5, 3.9),
        ]));
        let mut r = run(&engine, 6.0);
        r.until_final("完");
        r.until_final("好");
        let got = r.stop();
        assert_eq!(words(&got, THEIRS), [(false, "嗯那個"), (false, ""), (true, "完")]);
        assert_eq!(words(&got, MINE), [(false, "呃"), (false, ""), (true, "好")]);
    }

    #[test]
    fn Event_downloading_then_ready_only_when_the_engine_is() {
        let model = Model { ready_after: Duration::from_millis(1200), downloads: true, ..Model::default() };
        let engine = fake(Script { zh: model, ..Script::default() });
        let t = Instant::now();
        let mut r = run(&engine, 3.0);
        r.until("Downloading", |g| g.contains(&Event::Downloading));
        assert!(!r.got.iter().any(|e| matches!(e, Event::Ready(_))), "{:?}", r.got);
        r.until_ready();
        assert!(t.elapsed() >= Duration::from_millis(1150), "Ready before the engine was");
        r.stop();
    }

    #[test]
    fn Span_both_sides_share_one_timeline() {
        let engine = fake(script(vec![
            said(THEIRS, ZH, 0.8, "一", 0.2, 0.7),
            said(MINE, ZH, 1.6, "二", 1.0, 1.5),
            said(THEIRS, ZH, 2.4, "三", 1.8, 2.3),
            said(MINE, ZH, 3.2, "四", 2.6, 3.1),
        ]));
        let mut r = run(&engine, 4.0);
        r.until_final("四");
        r.until_final("三");
        let got = r.stop();
        for (text, a, b) in [("一", 0.2, 0.7), ("二", 1.0, 1.5), ("三", 1.8, 2.3), ("四", 2.6, 3.1)] {
            at(&got, text, a, b);
        }
        assert_eq!(texts(&got, THEIRS), ["一", "三"]);
        assert_eq!(texts(&got, MINE), ["二", "四"]);
    }

    #[test]
    fn Event_finals_of_a_side_come_in_order_and_do_not_overlap() {
        let mut lines = vec![];
        for i in 0..20 {
            let a = i as f64 * 0.15;
            lines.push(said(THEIRS, ZH, a + 0.15, &format!("甲{i}"), a, a + 0.14));
            lines.push(said(MINE, ZH, a + 0.15, &format!("乙{i}"), a, a + 0.14));
        }
        // Different words at the same time are not an echo.
        let engine = fake(script(lines));
        let mut r = run(&engine, 4.0);
        r.until_final("甲19");
        r.until_final("乙19");
        let got = r.stop();
        for (side, c) in [(THEIRS, "甲"), (MINE, "乙")] {
            assert_eq!(texts(&got, side), (0..20).map(|i| format!("{c}{i}")).collect::<Vec<_>>());
        }
    }

    #[test]
    fn Event_partials_come_before_the_final_that_replaces_them() {
        let engine = fake(script(vec![
            saying(THEIRS, ZH, 0.5, "請", 0.1, 0.4),
            saying(THEIRS, ZH, 1.0, "請自我", 0.1, 0.9),
            said(THEIRS, ZH, 1.5, "請自我介紹", 0.1, 1.4),
            said(THEIRS, ZH, 2.0, "謝謝", 1.6, 1.9),
        ]));
        let mut r = run(&engine, 3.0);
        r.until_final("謝謝");
        let got = r.stop();
        assert_eq!(words(&got, THEIRS), [(false, "請"), (false, "請自我"), (true, "請自我介紹"), (true, "謝謝")]);
    }

    #[test]
    fn Input_samples_at_the_speed_of_talk() {
        let engine = fake(script(vec![said(THEIRS, ZH, 2.0, "二秒", 1.0, 1.9)]));
        let t = Instant::now();
        let mut r = run(&engine, 3.0);
        r.until_final("二秒");
        assert!(t.elapsed() >= Duration::from_millis(1800), "came after {:?}: faster than talk", t.elapsed());
        r.stop();
    }

    #[test]
    fn Input_samples_as_fast_as_they_go() {
        let engine = fake(script(vec![said(THEIRS, ZH, 59.0, "末", 58.0, 58.9)]));
        let t = Instant::now();
        let mut r = begin(samples(60.0, false), engine.clone());
        r.until_final("末");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
        at(&r.stop(), "末", 58.0, 58.9);
    }

    // ---- set_lang ----

    fn languages(en: Model, lines: Vec<Line>) -> Arc<Fake> {
        fake(Script { en, lines, ..Script::default() })
    }

    fn slow(secs: f64) -> Model {
        Model { ready_after: Duration::from_secs_f64(secs), ..Model::default() }
    }

    /// Where `side` changed, not earlier than 10 seconds before it did, and
    /// all from there on went to the new language's Hearing.
    #[track_caller]
    fn changed_from(got: &[Event], engine: &Fake, side: Speaker) -> f64 {
        let from = got
            .iter()
            .find_map(|e| match e {
                Event::Lang { speaker, from, .. } if *speaker == side => Some(*from),
                _ => None,
            })
            .expect("no change");
        let ears = engine.ears();
        let ear = |lang| ears.iter().find(|e| e.lang == lang && e.speaker == Some(side)).expect("no Hearing");
        let (old, new) = (ear(ZH), ear(EN));
        assert!(from >= old.to - 10.5 && from <= old.to + 0.1, "from {from} when at {}", old.to);
        assert!(new.from <= from + 0.05, "from {from}, but heard again only from {}", new.from);
        from
    }

    fn both_in(got: &[Event], lang: Lang) -> bool {
        [THEIRS, MINE].iter().all(|s| changed(got).iter().rfind(|c| c.0 == *s).is_some_and(|c| c.1 == lang))
    }

    #[test]
    fn set_lang_hands_over_when_ready_and_hears_the_last_10_seconds_again() {
        let engine = languages(
            slow(2.0),
            vec![
                said(THEIRS, ZH, 1.0, "舊一", 0.4, 0.9),
                said(THEIRS, ZH, 2.0, "舊二", 1.4, 1.9),
                // Not settled when it hands over: void.
                saying(THEIRS, ZH, 2.6, "半句", 2.0, 2.5),
                // Nor does the old one get a last word.
                said(THEIRS, ZH, f64::INFINITY, "舊的尾巴", 2.0, 2.5),
                said(THEIRS, ZH, 6.0, "舊的不算了", 5.4, 5.9),
                said(THEIRS, EN, 1.0, "one", 0.4, 0.9),
                said(THEIRS, EN, 2.0, "two", 1.4, 1.9),
                said(THEIRS, EN, 2.6, "half", 2.0, 2.5),
                said(MINE, EN, 1.3, "my words", 1.0, 1.2),
                said(THEIRS, EN, 6.0, "three", 5.4, 5.9),
            ],
        );
        let mut r = run(&engine, 8.0);
        r.until_final("舊一");
        let asked = Instant::now();
        r.session.set_lang(EN);
        // The old language goes on until the new one is ready.
        r.until_final("舊二");
        assert!(changed(&r.got).is_empty(), "{:?}", r.got);
        r.until("the change", |g| both_in(g, EN));
        assert!(asked.elapsed() >= Duration::from_millis(1800), "changed before it was ready");
        r.until_final("three");
        let got = r.stop();
        assert_eq!(changed(&got).len(), 2, "one change a side: {got:?}");
        assert!(lost(&got).is_empty());
        // The old words from the last 10 seconds are void, and came again.
        assert_eq!(texts(&got, THEIRS), ["one", "two", "half", "three"], "{got:?}");
        assert_eq!(texts(&got, MINE), ["my words"]);
        for (text, a, b) in [("one", 0.4, 0.9), ("two", 1.4, 1.9), ("my words", 1.0, 1.2), ("three", 5.4, 5.9)] {
            at(&got, text, a, b);
        }
        assert!(changed_from(&got, &engine, THEIRS) <= 0.42, "{got:?}");
        assert!(changed_from(&got, &engine, MINE) <= 1.02, "{got:?}");
        assert!(engine.ears().iter().all(|e| !e.altered), "{:?}", engine.ears());
        for side in [THEIRS, MINE] {
            let change = got.iter().position(|e| matches!(e, Event::Lang { speaker, .. } if *speaker == side)).unwrap();
            let early = got[..change].iter().find(|e| matches!(e, Event::Final { speaker, text, .. } if *speaker == side && text.is_ascii()));
            assert!(early.is_none(), "new words before the change: {early:?}");
        }
    }

    /// 10 seconds back is in the middle of a sentence: it stays as it was.
    #[test]
    fn set_lang_does_not_hear_again_what_is_older_than_10_seconds() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 4.6, "跨線的話", 2.0, 4.5),
                said(THEIRS, ZH, 10.0, "近的舊文", 9.0, 9.9),
                said(THEIRS, ZH, 13.0, "換吧", 12.4, 12.9),
                said(THEIRS, EN, 1.5, "ancient", 0.5, 1.4),
                said(THEIRS, EN, 4.6, "straddling", 2.0, 4.5),
                said(THEIRS, EN, 10.0, "recent", 9.0, 9.9),
                said(THEIRS, EN, 13.0, "switch", 12.4, 12.9),
                said(THEIRS, EN, 14.5, "new", 14.0, 14.4),
            ],
        );
        let mut r = run(&engine, 16.0);
        r.until_final("換吧");
        r.session.set_lang(EN);
        r.until_final("new");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["跨線的話", "recent", "switch", "new"], "{got:?}");
        at(&got, "recent", 9.0, 9.9);
        let from = changed_from(&got, &engine, THEIRS);
        assert!((4.48..=9.02).contains(&from), "from {from}");
        assert!(engine.ears().iter().all(|e| !e.altered), "{:?}", engine.ears());
    }

    /// One side gets the new language, the other can't: each goes its own way.
    #[test]
    fn set_lang_changes_one_side_when_the_other_cannot() {
        for refused in [0, 1] {
            let engine = languages(
                Model { refuses: vec![refused], ..Model::default() },
                vec![
                    said(THEIRS, ZH, 4.0, "他說中文", 3.0, 3.5),
                    said(THEIRS, EN, 4.0, "their English", 3.0, 3.5),
                    said(MINE, ZH, 4.0, "我講中文", 3.0, 3.5),
                    said(MINE, EN, 4.0, "my English", 3.0, 3.5),
                ],
            );
            let mut r = run(&engine, 6.0);
            r.until_ready();
            r.session.set_lang(EN);
            r.until("one change and one failure", |g| !changed(g).is_empty() && !failed(g).is_empty());
            r.until("both sides' words", |g| [THEIRS, MINE].iter().all(|s| !texts(g, *s).is_empty()));
            let got = r.stop();
            assert!(lost(&got).is_empty(), "{got:?}");
            let changes = changed(&got);
            assert!(changes.len() == 1 && changes[0].1 == EN, "{got:?}");
            let other = if changes[0].0 == THEIRS { MINE } else { THEIRS };
            assert_eq!(failed(&got), [(other, EN)], "{got:?}");
            let (theirs, mine) = if changes[0].0 == THEIRS { ("their English", "我講中文") } else { ("他說中文", "my English") };
            assert_eq!((texts(&got, THEIRS), texts(&got, MINE)), (vec![theirs.to_string()], vec![mine.to_string()]));
        }
    }

    /// The change to English fails as `en` and `lines` say; both sides say so,
    /// and Chinese goes on.
    fn stays(en: Model, mut lines: Vec<Line>) {
        lines.push(said(THEIRS, ZH, 3.0, "照舊", 2.0, 2.9));
        lines.push(said(MINE, ZH, 3.5, "我也是", 3.0, 3.4));
        let engine = languages(en, lines);
        let mut r = run(&engine, 5.0);
        r.until_ready();
        r.session.set_lang(EN);
        r.until("LangFailed on both sides", |g| failed(g).len() >= 2);
        r.until_final("照舊");
        r.until_final("我也是");
        assert!(engine.opens() > 2, "the new language was never tried");
        let got = r.stop();
        assert_eq!(failed(&got), [(THEIRS, EN), (MINE, EN)], "{got:?}");
        assert!(changed(&got).is_empty() && lost(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_that_cannot_open_leaves_the_old_one() {
        stays(Model { refuses: (0..100).collect(), ..Model::default() }, vec![]);
    }

    #[test]
    fn set_lang_without_a_model_leaves_the_old_one() {
        stays(Model { ready_after: Duration::from_millis(500), broken: Some(Why::NoModel), ..Model::default() }, vec![]);
    }

    /// The new one opens and is ready, but can't take the sound to hear again.
    #[test]
    fn set_lang_that_cannot_hear_again_leaves_the_old_one() {
        stays(Model::default(), vec![line(THEIRS, EN, 0.0, What::Overrun), line(MINE, EN, 0.0, What::Overrun)]);
    }

    #[test]
    fn set_lang_again_after_a_failure() {
        let lines = vec![said(THEIRS, EN, 3.0, "their English", 2.0, 2.9), said(MINE, EN, 3.0, "my English", 2.0, 2.9)];
        let engine = languages(Model { refuses: vec![0, 1], ..Model::default() }, lines);
        let mut r = run(&engine, 5.0);
        r.until_ready();
        r.session.set_lang(EN);
        r.until("LangFailed on both sides", |g| failed(g).len() >= 2);
        // The one in use is answered too.
        r.session.set_lang(ZH);
        r.until("Chinese on both sides", |g| both_in(g, ZH));
        assert_eq!(engine.opens(), 4, "nothing to open for the language in use");
        r.session.set_lang(EN);
        r.until("English on both sides", |g| both_in(g, EN));
        r.until_final("their English");
        r.until_final("my English");
        let got = r.stop();
        assert_eq!((failed(&got).len(), changed(&got).len()), (2, 4), "{got:?}");
    }

    /// Asked for while the first model is still loading: an answer all the same.
    #[test]
    fn set_lang_before_the_first_is_ready() {
        for works in [true, false] {
            let en = Model { refuses: if works { vec![] } else { (0..100).collect() }, ..Model::default() };
            let engine = fake(Script {
                zh: slow(1.5),
                en,
                lines: vec![said(THEIRS, ZH, 4.0, "中文", 3.0, 3.5), said(THEIRS, EN, 4.0, "English", 3.0, 3.5)],
                ..Script::default()
            });
            let mut r = run(&engine, 6.0);
            r.session.set_lang(EN);
            r.until("an answer on both sides", |g| changed(g).len() + failed(g).len() >= 2);
            r.until_final(if works { "English" } else { "中文" });
            let got = r.stop();
            if works {
                assert!(both_in(&got, EN) && failed(&got).is_empty(), "{got:?}");
            } else {
                assert!(changed(&got).is_empty(), "{got:?}");
                assert_eq!(failed(&got), [(THEIRS, EN), (MINE, EN)], "{got:?}");
            }
        }
    }

    /// A lost side gets neither; the other one does.
    #[test]
    fn set_lang_after_a_side_is_lost() {
        for works in [true, false] {
            let en = Model { refuses: if works { vec![] } else { (0..100).collect() }, ..Model::default() };
            let engine = languages(en, vec![line(MINE, ZH, 0.5, What::Fail(Why::NoDevice))]);
            let mut r = run(&engine, 60.0);
            r.until("Lost", |g| !lost(g).is_empty());
            r.session.set_lang(EN);
            r.until("an answer", |g| changed(g).len() + failed(g).len() >= 1);
            let got = r.stop();
            let want = if works { (vec![(THEIRS, EN)], vec![]) } else { (vec![], vec![(THEIRS, EN)]) };
            assert_eq!((changed(&got), failed(&got)), want, "{got:?}");
        }
    }

    #[test]
    fn set_lang_back_before_ready_is_answered_at_once() {
        let engine = languages(slow(1.0), vec![said(THEIRS, EN, 0.5, "en", 0.1, 0.4), said(THEIRS, ZH, 3.0, "中", 2.0, 2.9)]);
        let mut r = run(&engine, 5.0);
        r.until_ready();
        r.session.set_lang(EN);
        // By both sides, or one may never have seen the wish.
        eventually("English opened", PATIENCE, || engine.opens() == 4);
        answered_at_once(&mut r, &engine, ZH);
        r.until_final("中");
        let got = r.stop();
        assert_eq!((changed(&got).len(), both_in(&got, ZH), failed(&got).len()), (2, true, 0), "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["中"]);
        assert_eq!(engine.opens(), 4, "the one in use was opened again");
        all_closed(&engine, Duration::from_secs(5));
    }

    #[test]
    fn set_lang_many_times_only_the_last_counts() {
        let engine = languages(slow(0.8), vec![said(THEIRS, EN, 4.0, "last", 3.0, 3.9), said(THEIRS, ZH, 4.0, "不要", 3.0, 3.9)]);
        let mut r = run(&engine, 6.0);
        r.until_ready();
        r.session.set_lang(EN);
        eventually("English opened", PATIENCE, || engine.opens() > 2);
        for _ in 0..20 {
            r.session.set_lang(EN);
            r.session.set_lang(ZH);
        }
        r.session.set_lang(EN);
        r.until("English on both sides", |g| both_in(g, EN));
        r.until_final("last");
        let got = r.stop();
        assert!(both_in(&got, EN) && failed(&got).is_empty(), "{got:?}");
        let english = changed(&got).iter().filter(|c| c.1 == EN).count();
        assert_eq!(english, 2, "one a side, none for those replaced: {got:?}");
        assert_eq!(texts(&got, THEIRS), ["last"]);
        all_closed(&engine, Duration::from_secs(5));
    }

    #[test]
    fn set_lang_there_and_back() {
        let lines = vec![
            said(THEIRS, EN, 2.0, "english", 1.5, 1.9),
            said(THEIRS, ZH, 2.0, "中文版", 1.5, 1.9),
            said(THEIRS, ZH, 6.0, "回來了", 5.0, 5.9),
        ];
        let engine = languages(Model::default(), lines);
        let mut r = run(&engine, 8.0);
        r.until_ready();
        r.session.set_lang(EN);
        r.until_final("english");
        r.until("English on both sides", |g| both_in(g, EN));
        r.session.set_lang(ZH);
        r.until("Chinese again", |g| both_in(g, ZH));
        r.until_final("回來了");
        let got = r.stop();
        at(&got, "回來了", 5.0, 5.9);
        assert_eq!(texts(&got, THEIRS), ["中文版", "回來了"], "{got:?}");
    }

    /// Asks for `lang`, which both sides are in: a `Lang` each, at once, with
    /// `from` as the time it is now.
    #[track_caller]
    fn answered_at_once(r: &mut Run, engine: &Fake, lang: Lang) {
        let now = || {
            let ears = engine.ears();
            [THEIRS, MINE].map(|s| ears.iter().filter(|e| e.speaker == Some(s)).map(|e| e.to).fold(0.0, f64::max))
        };
        let had = r.got.len();
        let before = now();
        let t = Instant::now();
        r.session.set_lang(lang);
        r.until("an answer on both sides", |g| changed(&g[had..]).len() >= 2);
        assert!(t.elapsed() < Duration::from_millis(1500), "answered after {:?}", t.elapsed());
        let after = now();
        for (side, i) in [(THEIRS, 0), (MINE, 1)] {
            let from = r.got[had..]
                .iter()
                .find_map(|e| match e {
                    Event::Lang { speaker, lang: l, from } if *speaker == side && *l == lang => Some(*from),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("no Lang for {side:?}: {:?}", r.got));
            assert!(from >= before[i] - 0.3 && from <= after[i] + 0.3, "from {from}, asked between {} and {}", before[i], after[i]);
        }
    }

    /// Nothing is opened again or made void, not even what is being said.
    #[test]
    fn set_lang_to_the_language_in_use_is_answered_at_once() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 0.8, "早的", 0.2, 0.4),
                saying(THEIRS, ZH, 1.5, "進行中", 0.5, 1.4),
                said(THEIRS, ZH, 4.0, "進行中的一句", 0.5, 3.9),
                said(MINE, ZH, 4.0, "我也在說", 1.0, 3.8),
                // Caught up with what was said in Chinese.
                said(THEIRS, EN, 4.5, "the sentence", 0.5, 3.9),
                said(MINE, EN, 4.5, "me too", 1.0, 3.8),
                said(THEIRS, EN, 6.0, "English", 5.0, 5.9),
            ],
        );
        let mut r = run(&engine, 9.0);
        r.until("being said", |g| words(g, THEIRS).contains(&(false, "進行中")));
        answered_at_once(&mut r, &engine, ZH);
        r.until_final("進行中的一句");
        r.until_final("我也在說");
        assert_eq!(engine.opens(), 2);
        assert_eq!(words(&r.got, THEIRS), [(true, "早的"), (false, "進行中"), (true, "進行中的一句")]);
        r.session.set_lang(EN);
        r.until("English on both sides", |g| both_in(g, EN));
        r.until_final("English");
        // The same after a change.
        answered_at_once(&mut r, &engine, EN);
        assert_eq!(engine.opens(), 4);
        let got = r.stop();
        assert_eq!((changed(&got).len(), failed(&got).len()), (6, 0), "{got:?}");
    }

    #[test]
    fn set_lang_to_the_language_in_use_does_not_wait_for_the_model() {
        let engine = fake(Script { zh: slow(3.0), ..Script::default() });
        let mut r = run(&engine, 60.0);
        answered_at_once(&mut r, &engine, ZH);
        assert!(!r.got.iter().any(|e| matches!(e, Event::Ready(_))), "{:?}", r.got);
        r.until_ready();
        assert_eq!(engine.opens(), 2);
        r.stop();
    }

    /// Asked again before it is done: one answer a side, for the last time.
    #[test]
    fn set_lang_replaced_by_the_same_wish_is_answered_once() {
        for works in [true, false] {
            let en = Model { broken: (!works).then_some(Why::NoModel), ..slow(1.0) };
            // In whichever language the side ends up.
            let engine = languages(en, vec![said(THEIRS, ZH, 4.0, "完", 3.0, 3.9), said(THEIRS, EN, 4.0, "完", 3.0, 3.9)]);
            let mut r = run(&engine, 6.0);
            r.until_ready();
            r.session.set_lang(EN);
            eventually("English opened", PATIENCE, || engine.opens() > 2);
            r.session.set_lang(EN);
            r.session.set_lang(EN);
            r.until("an answer on both sides", |g| changed(g).len() + failed(g).len() >= 2);
            // Past when any other answer would have come.
            r.until_final("完");
            let got = r.stop();
            assert_eq!(changed(&got).len() + failed(&got).len(), 2, "{got:?}");
        }
    }

    /// A change that was given up before it failed or worked says nothing:
    /// while it is opening, or while its model loads.
    #[test]
    fn set_lang_that_was_replaced_is_not_answered() {
        let slow_to_open = Model { open_takes: Duration::from_secs(1), ..Model::default() };
        let cases = [
            slow(1.0),
            Model { broken: Some(Why::NoModel), ..slow(1.0) },
            slow_to_open.clone(),
            Model { refuses: vec![0, 1], ..slow_to_open },
        ];
        for en in cases {
            let engine = languages(en, vec![said(THEIRS, ZH, 3.0, "完", 2.0, 2.9)]);
            let mut r = run(&engine, 6.0);
            r.until_ready();
            r.session.set_lang(EN);
            eventually("English being opened", PATIENCE, || engine.opens() > 2);
            r.session.set_lang(ZH);
            r.until_final("完");
            let got = r.stop();
            assert!(changed(&got).iter().all(|c| c.1 == ZH) && failed(&got).is_empty(), "{got:?}");
        }
    }

    // ---- set_lang: no words lost on the way ----

    /// The `Hearing` of `side` in `lang`.
    fn ear(engine: &Fake, lang: Lang, side: Speaker) -> Option<Ear> {
        engine.ears().into_iter().find(|e| e.lang == lang && e.speaker == Some(side))
    }

    fn heard_to(engine: &Fake, lang: Lang, side: Speaker) -> f64 {
        ear(engine, lang, side).map_or(0.0, |e| e.to)
    }

    fn lang_of(got: &[Event], side: Speaker) -> Option<usize> {
        got.iter().position(|e| matches!(e, Event::Lang { speaker, .. } if *speaker == side))
    }

    fn final_of(got: &[Event], text: &str) -> usize {
        got.iter().position(|e| matches!(e, Event::Final { text: t, .. } if t == text)).unwrap_or_else(|| panic!("no {text}: {got:?}"))
    }

    /// The new language is slow: the old one goes on until the new one got to
    /// the end of its last words, give or take half a second.
    #[test]
    fn set_lang_keeps_the_old_one_until_the_new_one_has_caught_up() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                said(THEIRS, ZH, 2.5, "舊二", 1.6, 2.4),
                said(THEIRS, ZH, 4.5, "舊三", 3.8, 4.4),
                said(THEIRS, EN, 3.5, "one", 0.4, 1.4),
                said(THEIRS, EN, 5.0, "two", 1.6, 2.4),
                // Ends 0.4 before the old words do.
                saying(THEIRS, EN, 6.5, "thr", 3.6, 4.0),
                said(THEIRS, EN, 10.5, "four", 9.4, 10.4),
            ],
        );
        let mut r = run(&engine, 12.0);
        r.until_final("舊二");
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        let at_change = heard_to(&engine, EN, THEIRS);
        assert!(at_change >= 6.45, "changed before it had caught up: {:?}", r.got);
        // "thr" was near enough: no waiting for the words after it.
        assert!(at_change < 10.45, "changed only at {at_change}: {:?}", r.got);
        r.until_final("four");
        let got = r.stop();
        let change = lang_of(&got, THEIRS).unwrap();
        assert!(final_of(&got, "舊三") < change, "the old one must go on: {got:?}");
        // Nothing was said on this side: nothing to catch up with.
        assert!(lang_of(&got, MINE).expect("Lang for me") < final_of(&got, "舊三"), "{got:?}");
        assert_eq!(words(&got[change..], THEIRS), [(true, "one"), (true, "two"), (false, "thr"), (true, "four")], "{got:?}");
        assert!(words(&got[..change], THEIRS).iter().all(|w| !w.1.is_ascii()), "new words before Lang: {got:?}");
        assert_eq!(texts(&got, THEIRS), ["one", "two", "four"], "{got:?}");
        assert!(changed_from(&got, &engine, THEIRS) <= 0.42, "{got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_stopped_before_it_caught_up_keeps_the_old_words() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                said(THEIRS, ZH, 3.0, "舊二", 1.6, 2.9),
                said(THEIRS, EN, 2.5, "one", 0.4, 0.7),
                // Only as the last word: too late.
                said(THEIRS, EN, f64::INFINITY, "late", 0.8, 2.9),
            ],
        );
        let mut r = run(&engine, 9.0);
        r.until_final("舊一");
        r.session.set_lang(EN);
        r.until_final("舊二");
        eventually("heard again", PATIENCE, || heard_to(&engine, EN, THEIRS) > 3.2);
        let got = r.stop();
        assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["舊一", "舊二"], "{got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// The new language hasn't caught up in time, having said `early` or
    /// nothing: it takes over from now.
    fn takes_over_after_a_while(early: Option<Line>) {
        let mut lines = vec![
            said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
            said(THEIRS, ZH, 2.5, "舊二", 1.6, 2.4),
            said(THEIRS, EN, 8.0, "new", 7.0, 7.9),
        ];
        lines.extend(early);
        let engine = fake(Script { lines, catch_up_timeout: Some(Duration::from_millis(1500)), ..Script::default() });
        let mut r = run(&engine, 9.0);
        r.late = true;
        r.until_final("舊一");
        let asked_at = heard_to(&engine, ZH, THEIRS);
        let t = Instant::now();
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(1400) && took < Duration::from_secs(6), "after {took:?}");
        let Event::Lang { from, .. } = r.got[lang_of(&r.got, THEIRS).unwrap()] else { unreachable!() };
        let now = heard_to(&engine, EN, THEIRS);
        assert!(from >= asked_at + 1.2 && from <= now + 0.3, "from {from}, asked at {asked_at}, now {now}");
        r.until_final("new");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["舊一", "舊二", "new"], "nothing is void: {got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_with_no_words_in_the_new_one_takes_over_after_a_while() {
        takes_over_after_a_while(None);
    }

    /// Words, but not up to the end of the old ones: the same.
    #[test]
    fn set_lang_that_never_quite_catches_up_takes_over_after_a_while() {
        takes_over_after_a_while(Some(said(THEIRS, EN, 2.0, "one", 0.4, 0.7)));
    }

    /// Taking over because time is up, what the old one had not settled is
    /// settled as it was: those words are not said again.
    #[test]
    fn set_lang_that_takes_over_late_keeps_the_words_under_way() {
        let engine = fake(Script {
            lines: vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                saying(THEIRS, ZH, 3.0, "正在說的", 1.6, 2.9),
                // Not up to their end, and no longer wanted.
                said(THEIRS, EN, 3.2, "fragment", 1.6, 2.2),
                said(THEIRS, EN, 8.0, "new", 7.0, 7.9),
            ],
            catch_up_timeout: Some(Duration::from_millis(2500)),
            ..Script::default()
        });
        let mut r = run(&engine, 9.0);
        r.late = true;
        r.until_final("舊一");
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        r.until_final("new");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["舊一", "正在說的", "new"], "{got:?}");
        at(&got, "正在說的", 1.6, 2.9);
        let change = lang_of(&got, THEIRS).unwrap();
        assert!(final_of(&got, "正在說的") < change, "{got:?}");
        let Event::Lang { from, .. } = got[change] else { unreachable!() };
        assert!(from >= 2.89, "from {from} voids them: {got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_whose_new_one_breaks_before_it_caught_up_fails() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                said(THEIRS, ZH, 4.0, "舊二", 3.0, 3.9),
                line(THEIRS, EN, 3.0, What::Fail(Why::Failed("壞了".into()))),
            ],
        );
        let mut r = run(&engine, 6.0);
        r.until_final("舊一");
        r.session.set_lang(EN);
        r.until("LangFailed for them", |g| failed(g).contains(&(THEIRS, EN)));
        r.until_final("舊二");
        let got = r.stop();
        assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["舊一", "舊二"], "{got:?}");
        assert!(lost(&got).is_empty(), "{got:?}");
    }

    /// The old one breaks while the new one is catching up.
    #[test]
    fn set_lang_takes_over_from_an_old_one_that_breaks() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                // Well after the wish for English, however slow the computer.
                line(THEIRS, ZH, 5.0, What::Fail(Why::NoDevice)),
                said(THEIRS, EN, 7.0, "one", 0.4, 1.4),
                said(THEIRS, EN, 8.0, "two", 7.0, 7.9),
            ],
        );
        let mut r = run(&engine, 9.0);
        r.until_final("舊一");
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        assert!(heard_to(&engine, EN, THEIRS) >= 6.95, "changed before it had caught up: {:?}", r.got);
        r.until_final("two");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["one", "two"], "{got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_loses_a_side_only_when_the_new_one_breaks_too() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                line(THEIRS, ZH, 5.0, What::Fail(Why::NoDevice)),
                line(THEIRS, EN, 7.0, What::Fail(Why::NoDevice)),
            ],
        );
        let mut r = run(&engine, 9.0);
        r.until_final("舊一");
        r.session.set_lang(EN);
        r.until("Lost", |g| !lost(g).is_empty());
        assert!(heard_to(&engine, EN, THEIRS) >= 6.95, "lost while the new one still might work: {:?}", r.got);
        let got = r.stop();
        assert_eq!(lost(&got), [(THEIRS, Why::NoDevice)], "{got:?}");
        assert!(failed(&got).is_empty(), "`Lost` says it all: {got:?}");
        assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["舊一"], "{got:?}");
    }

    /// What the new language took back, or shortened, in the same breath is
    /// not heard: the old words stay.
    #[test]
    fn set_lang_counts_only_words_that_still_stand() {
        // A blank final takes the partial back; a shorter partial does too.
        for after in [What::Final("".into(), span(1.6, 4.0)), What::Partial("x".into(), span(1.6, 2.0))] {
            let engine = languages(
                Model::default(),
                vec![
                    said(THEIRS, ZH, 1.5, "舊一", 0.4, 1.4),
                    said(THEIRS, ZH, 4.1, "舊二", 1.6, 4.0),
                    saying(THEIRS, EN, 5.0, "far", 1.6, 4.0),
                    line(THEIRS, EN, 5.0, after),
                ],
            );
            let mut r = run(&engine, 9.0);
            r.until_final("舊二");
            r.session.set_lang(EN);
            eventually("past what it took back", PATIENCE, || heard_to(&engine, EN, THEIRS) > 6.0);
            let got = r.stop();
            assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
            assert_eq!(texts(&got, THEIRS), ["舊一", "舊二"], "{got:?}");
        }
    }

    /// Catching up took long: only the 10 seconds before it takes over are done
    /// again, older words stay.
    #[test]
    fn set_lang_that_is_slow_voids_no_more_than_10_seconds() {
        let mut lines = vec![];
        for (zh, en, a) in [("甲", "a", 0.2), ("乙", "b", 1.2), ("丙", "c", 5.0), ("丁", "d", 10.0)] {
            lines.push(said(THEIRS, ZH, a + 1.1, zh, a, a + 1.0));
            lines.push(said(THEIRS, EN, 12.5, en, a, a + 1.0));
        }
        let engine = languages(Model::default(), lines);
        let mut r = run(&engine, 14.0);
        r.until_final("甲");
        r.session.set_lang(EN);
        r.until_final("d");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["甲", "乙", "c", "d"], "{got:?}");
        let Event::Lang { from, .. } = got[lang_of(&got, THEIRS).unwrap()] else { unreachable!() };
        assert!((2.3..=5.02).contains(&from), "from {from}");
    }

    /// Words that only come after it took over, though of the time before.
    #[test]
    fn set_lang_that_takes_over_late_puts_later_words_where_they_were_said() {
        // The old words end at 1.4. A sentence that goes on for only 0.3
        // seconds after that is the same one; one that goes on for 0.8 is not.
        for (across, sent) in [(1.7, false), (2.2, true)] {
            let engine = fake(Script {
                lines: vec![
                    said(THEIRS, ZH, 1.5, "old", 0.4, 1.4),
                    // All of it before the old words end.
                    said(THEIRS, EN, 7.0, "gone", 0.4, 1.0),
                    said(THEIRS, EN, 7.0, "over", 1.1, across),
                    said(THEIRS, EN, 7.0, "a", 2.3, 2.8),
                    said(THEIRS, EN, 7.0, "b", 3.0, 3.5),
                    said(THEIRS, EN, 7.0, "c", 5.0, 5.5),
                ],
                catch_up_timeout: Some(Duration::from_millis(2500)),
                ..Script::default()
            });
            let mut r = run(&engine, 9.0);
            r.late = true;
            r.until_final("old");
            r.session.set_lang(EN);
            r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
            r.until_final("c");
            let got = r.stop();
            let mut want = vec!["old", "a", "b", "c"];
            if sent {
                want.insert(1, "over");
                // It starts where the old words end.
                at(&got, "over", 1.4, across);
            }
            assert_eq!(texts(&got, THEIRS), want, "{got:?}");
            for (text, a, b) in [("a", 2.3, 2.8), ("b", 3.0, 3.5), ("c", 5.0, 5.5)] {
                at(&got, text, a, b);
            }
        }
    }

    /// The old one broke and the new one hasn't got there when it is stopped:
    /// the old words stay, and what the new one has to say goes after them.
    #[test]
    fn set_lang_stopped_with_a_broken_old_one_keeps_its_words() {
        let engine = languages(
            Model::default(),
            vec![
                said(THEIRS, ZH, 3.1, "舊的", 0.4, 3.0),
                line(THEIRS, ZH, 6.0, What::Fail(Why::NoDevice)),
                said(THEIRS, EN, f64::INFINITY, "before", 0.4, 2.0),
                said(THEIRS, EN, f64::INFINITY, "after", 2.8, 3.8),
            ],
        );
        let mut r = run(&engine, 9.0);
        r.late = true;
        r.until_final("舊的");
        r.session.set_lang(EN);
        eventually("the old one is gone", PATIENCE, || ear(&engine, ZH, THEIRS).is_some_and(|e| e.dropped) && heard_to(&engine, EN, THEIRS) > 6.5);
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["舊的", "after"], "{got:?}");
        at(&got, "舊的", 0.4, 3.0);
        at(&got, "after", 3.0, 3.8);
    }

    /// The other side.s finals when the new language.s
    /// sentence ends `over` seconds after the old one that stays.
    fn same_sentence_ends_later(over: f64) -> Vec<String> {
        let engine = languages(
            Model::default(),
            vec![
                // 10 seconds before the change is in the middle of this one.
                said(THEIRS, ZH, 4.5, "舊", 0.4, 4.0),
                said(THEIRS, ZH, 6.5, "舊二", 4.2, 6.0),
                said(THEIRS, EN, 11.5, "same", 1.5, 4.0 + over),
                said(THEIRS, EN, 11.5, "two", 5.0, 6.2),
            ],
        );
        let mut r = run(&engine, 14.0);
        r.until_final("舊二");
        eventually("11 seconds of sound", PATIENCE + PATIENCE, || heard_to(&engine, ZH, THEIRS) >= 11.0);
        r.session.set_lang(EN);
        r.until_final("two");
        let got = r.stop();
        let Event::Lang { from, .. } = got[lang_of(&got, THEIRS).unwrap()] else { unreachable!() };
        assert!((from - 4.0).abs() < 0.1, "from {from}, not where the old sentence ends: {got:?}");
        texts(&got, THEIRS)
    }

    #[test]
    fn set_lang_does_not_say_a_sentence_twice_that_ends_a_little_later_in_the_new_one() {
        assert_eq!(same_sentence_ends_later(0.3), ["舊", "two"]);
    }

    #[test]
    fn set_lang_keeps_a_sentence_that_goes_on_well_past_the_old_one() {
        assert_eq!(same_sentence_ends_later(0.8), ["舊", "same", "two"]);
    }

    // ---- set_lang in the middle of a long sentence ----

    /// One sentence as it is written down: more of it every second from `start`
    /// on, up to `to`, where nothing has settled it yet.
    fn talk(speaker: Speaker, lang: Lang, text: &str, start: f64, to: f64) -> Vec<Line> {
        let mut lines: Vec<_> = (1..).map(|i| start + i as f64).take_while(|t| *t < to - 0.1).map(|t| saying(speaker, lang, t + 0.1, text, start, t)).collect();
        lines.push(saying(speaker, lang, to, text, start, to - 0.1));
        lines
    }

    /// `secs` of sound, not at the speed of talk, that Chinese has all heard. No
    /// more comes: the time stays `secs`.
    fn all_heard(engine: Arc<dyn Engine>, fake: &Fake, secs: f64) -> Run {
        let r = begin(samples(secs, false), engine);
        eventually("all of the sound heard", PATIENCE, || [THEIRS, MINE].iter().all(|s| heard_to(fake, ZH, *s) >= secs - 0.01));
        r
    }

    /// The same, and English is asked for and takes over; all the events.
    fn changed_at(secs: f64, lines: Vec<Line>) -> (Vec<Event>, Arc<Fake>) {
        let engine = languages(Model::default(), lines);
        let mut r = all_heard(engine.clone(), &engine, secs);
        r.session.set_lang(EN);
        r.until("English on both sides", |g| both_in(g, EN));
        (r.stop(), engine)
    }

    fn from_of(got: &[Event], side: Speaker) -> f64 {
        let Event::Lang { from, .. } = got[lang_of(got, side).expect("no change")] else { unreachable!() };
        from
    }

    /// It began 18 or nearly 30 seconds ago: all of it comes in the new language
    /// and nothing of it in the old one. The sentences before it stay.
    #[test]
    fn set_lang_hears_a_long_sentence_again_from_its_beginning() {
        for (start, secs) in [(8.0, 26.0), (8.0, 37.5)] {
            let mut lines = vec![
                said(THEIRS, ZH, 4.1, "先前", 3.0, 4.0),
                said(THEIRS, ZH, 7.6, "上一句", 6.0, 7.5),
                said(THEIRS, EN, 4.1, "earlier", 3.0, 4.0),
                said(THEIRS, EN, 7.6, "previous", 6.0, 7.5),
                said(THEIRS, EN, secs, "all of the long sentence", start, secs - 0.1),
            ];
            lines.extend(talk(THEIRS, ZH, "很長的一句", start, secs));
            let (got, engine) = changed_at(secs, lines);
            assert_eq!(texts(&got, THEIRS), ["先前", "上一句", "all of the long sentence"], "{secs}: {got:?}");
            assert!(!all_finals(&got).iter().any(|f| f.1 == "很長的一句"), "{secs}: {got:?}");
            at(&got, "all of the long sentence", start, secs - 0.1);
            let from = from_of(&got, THEIRS);
            assert!((from - start).abs() < 0.05, "{secs}: from {from}");
            // From a second before it, if that isn't more than 30 seconds.
            let heard = ear(&engine, EN, THEIRS).unwrap();
            let earliest = (start - 1.0).max(secs - 30.0);
            assert!(heard.from >= earliest - 0.05 && heard.from <= start, "{secs}: heard again from {}", heard.from);
            // Nobody spoke on the other side: 10 seconds as ever.
            let mine = ear(&engine, EN, MINE).unwrap();
            assert!((mine.from - (secs - 10.0)).abs() < 0.05, "{secs}: heard again from {}", mine.from);
            assert!(engine.ears().iter().all(|e| !e.altered), "{:?}", engine.ears());
            assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
        }
    }

    /// Only an open sentence counts, and only one that began longer ago: else the
    /// new language gets 10 seconds, no more and no less.
    #[test]
    fn set_lang_without_a_long_open_sentence_hears_10_seconds_again() {
        // How the Chinese goes, and where the English takes over from it.
        let cases: [(&str, Vec<Line>, f64); 4] = [
            ("nothing said", vec![], 16.0),
            ("open for 9 seconds", talk(THEIRS, ZH, "開著", 17.0, 26.0), 16.0),
            ("a long one, settled just before", [talk(THEIRS, ZH, "長的", 4.0, 25.0), vec![said(THEIRS, ZH, 25.5, "長的", 4.0, 25.0)]].concat(), 25.0),
            ("a long one, settled long ago", [talk(THEIRS, ZH, "長的", 1.0, 14.0), vec![said(THEIRS, ZH, 14.5, "長的", 1.0, 14.0)]].concat(), 16.0),
        ];
        for (what, mut lines, takes_over) in cases {
            lines.push(said(THEIRS, EN, 25.95, "open", 17.0, 25.9));
            let settled = lines.iter().any(|l| l.lang == ZH && matches!(l.what, What::Final(..)));
            let (got, engine) = changed_at(26.0, lines);
            let from = from_of(&got, THEIRS);
            assert!((from - takes_over).abs() < 0.05, "{what}: from {from}: {got:?}");
            let heard = ear(&engine, EN, THEIRS).unwrap().from;
            let want = 16.0_f64.max(takes_over - 1.0);
            assert!((heard - want).abs() < 0.05, "{what}: heard again from {heard}");
            assert_eq!(all_finals(&got).iter().filter(|f| !f.1.is_ascii()).count(), settled as usize, "{what}: {got:?}");
            assert_eq!(texts(&got, THEIRS).contains(&"長的".to_string()), settled, "{what}: {got:?}");
        }
    }

    /// It can't be heard again as a whole: what the old language made of it
    /// stays, and the new one goes on after that. No word is missing.
    #[test]
    fn set_lang_in_a_sentence_of_more_than_30_seconds_keeps_the_old_words() {
        let lines = vec![
            said(THEIRS, EN, 35.9, "end of it", 34.0, 35.9),
            said(THEIRS, EN, 37.0, "and the rest", 36.0, 36.9),
        ];
        let (got, engine) = changed_at(37.0, [talk(THEIRS, ZH, "太長的一句", 2.0, 36.0), lines].concat());
        assert_eq!(texts(&got, THEIRS), ["太長的一句", "and the rest"], "{got:?}");
        at(&got, "太長的一句", 2.0, 35.9);
        let from = from_of(&got, THEIRS);
        assert!((from - 35.9).abs() < 0.05, "from {from}");
        assert!((ear(&engine, EN, THEIRS).unwrap().from - 34.9).abs() < 0.05, "{:?}", engine.ears());
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// The old language first wrote it down when its beginning was no longer
    /// kept: the same.
    #[test]
    fn set_lang_in_a_sentence_that_was_written_down_too_late_keeps_the_old_words() {
        let lines = vec![saying(THEIRS, ZH, 26.0, "晚寫的一句", 4.0, 25.5), said(THEIRS, EN, 26.0, "more", 25.4, 26.0)];
        let (got, _) = changed_at(26.0, lines);
        assert_eq!(all_finals(&got).iter().map(|f| f.1.as_str()).collect::<Vec<_>>()[..1], ["晚寫的一句"], "{got:?}");
        assert_eq!(texts(&got, THEIRS)[0], "晚寫的一句", "{got:?}");
        at(&got, "晚寫的一句", 4.0, 25.5);
        let from = from_of(&got, THEIRS);
        assert!((from - 25.5).abs() < 0.05, "from {from}");
    }

    #[test]
    fn set_lang_from_now_hears_nothing_of_a_long_sentence_again() {
        let mut lines = talk(THEIRS, ZH, "很長的一句", 8.0, 26.0);
        lines.push(said(THEIRS, EN, 26.0, "again", 8.0, 25.9));
        let engine = languages(Model::default(), lines);
        let mut r = all_heard(engine.clone(), &engine, 26.0);
        r.session.set_lang_from_now(EN);
        r.until("English on both sides", |g| both_in(g, EN));
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["很長的一句"], "{got:?}");
        at(&got, "很長的一句", 8.0, 25.9);
        let from = from_of(&got, THEIRS);
        assert!((from - 26.0).abs() < 0.05, "from {from}");
        assert!(engine.ears().iter().filter(|e| e.lang == EN).all(|e| e.samples == 0), "{:?}", engine.ears());
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// At the speed of talk: while the new one hears it again, the old one
    /// settles their sentence and mine goes on. Both come whole.
    #[test]
    fn set_lang_hears_a_long_sentence_again_that_ends_or_goes_on_meanwhile() {
        let mut lines = vec![
            said(THEIRS, ZH, 12.8, "他說完了", 0.5, 12.6),
            saying(THEIRS, EN, 12.9, "their long", 0.5, 8.0),
            said(THEIRS, EN, 14.0, "their long sentence is over", 0.5, 12.5),
            saying(MINE, EN, 12.9, "my own", 0.9, 9.0),
            saying(MINE, EN, 14.0, "my own answer goes", 0.9, 13.9),
            said(MINE, EN, 15.5, "my own answer goes on until here", 0.9, 15.4),
        ];
        lines.extend(talk(THEIRS, ZH, "他說", 0.5, 11.5));
        lines.extend(talk(MINE, ZH, "我還在回答", 0.9, 13.8));
        let engine = languages(Model::default(), lines);
        let mut r = run(&engine, 40.0);
        eventually("more than 10 seconds of both", PATIENCE + PATIENCE, || [THEIRS, MINE].iter().all(|s| heard_to(&engine, ZH, *s) >= 11.6));
        r.session.set_lang(EN);
        r.until_final("their long sentence is over");
        r.until_final("my own answer goes on until here");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["their long sentence is over"], "{got:?}");
        assert_eq!(texts(&got, MINE), ["my own answer goes on until here"], "{got:?}");
        assert!(final_of(&got, "他說完了") < lang_of(&got, THEIRS).unwrap(), "the old one must go on: {got:?}");
        for (side, start) in [(THEIRS, 0.5), (MINE, 0.9)] {
            let from = from_of(&got, side);
            assert!((from - start).abs() < 0.05, "{side:?} from {from}");
        }
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// The stand-in engine, but what happens while English hears the sound again
    /// comes when the test says so: Chinese breaks, or English says its words.
    struct Cued {
        engine: Arc<Fake>,
        breaks: AtomicBool,
        speaks: AtomicBool,
    }

    struct CuedEar(Box<dyn Hearing>, Lang, Arc<Cued>, Vec<Heard>);

    struct OnCue(Arc<Cued>);

    impl Engine for OnCue {
        fn open(&self, lang: Lang) -> interview_audio::Result<Box<dyn Hearing>> {
            Ok(Box::new(CuedEar(self.0.engine.open(lang)?, lang, self.0.clone(), vec![])))
        }
    }

    impl Hearing for CuedEar {
        fn push(&mut self, samples: &[f32]) -> interview_audio::Result<()> {
            self.0.push(samples)
        }

        fn poll(&mut self) -> Vec<Heard> {
            let (words, mut out): (Vec<_>, Vec<_>) = self.0.poll().into_iter().partition(|h| matches!(h, Heard::Partial(..) | Heard::Final(..)));
            self.3.extend(words);
            if self.1 == ZH || self.2.speaks.load(SeqCst) {
                out.append(&mut self.3);
            }
            if self.1 == ZH && self.2.breaks.load(SeqCst) {
                out.push(Heard::Failed(Why::NoDevice));
            }
            out
        }

        fn finish(self: Box<Self>) -> Vec<Heard> {
            [self.3, self.0.finish()].concat()
        }
    }

    /// They say a sentence, and then one for 18 seconds that isn't over; English
    /// was asked for and has heard that, but says nothing yet.
    fn heard_again_on_cue() -> (Run, Arc<Cued>) {
        let mut lines = vec![
            said(THEIRS, ZH, 7.6, "前一句", 5.0, 7.5),
            said(THEIRS, ZH, f64::INFINITY, "很長的一句說完了", 8.0, 25.95),
            said(THEIRS, EN, f64::INFINITY, "the long sentence is over", 8.0, 25.95),
        ];
        lines.extend(talk(THEIRS, ZH, "很長的一句", 8.0, 26.0));
        lines.extend(talk(THEIRS, EN, "the long sentence", 8.0, 26.0));
        let cued = Arc::new(Cued { engine: languages(Model::default(), lines), breaks: false.into(), speaks: false.into() });
        let mut r = all_heard(Arc::new(OnCue(cued.clone())), &cued.engine, 26.0);
        r.session.set_lang(EN);
        hears_it_again(&mut r, &cued, 1);
        (r, cued)
    }

    /// Their `nth` English `Hearing` has all of the sound; they are still in
    /// Chinese.
    #[track_caller]
    fn hears_it_again(r: &mut Run, cued: &Cued, nth: usize) {
        let theirs = || cued.engine.ears().into_iter().filter(|e| e.lang == EN && e.speaker == Some(THEIRS)).collect::<Vec<_>>();
        eventually("heard again", PATIENCE, || theirs().get(nth - 1).is_some_and(|e| e.to >= 25.99));
        // Nobody spoke on the other side: it changes at once, after a few turns.
        r.until("the other side's change", |g| lang_of(g, MINE).is_some());
        std::thread::sleep(Duration::from_millis(200));
        r.got.extend(r.session.events().try_iter());
        assert!(!changed(&r.got).contains(&(THEIRS, EN)), "changed before it had caught up: {:?}", r.got);
        let from = theirs()[nth - 1].from;
        assert!((from - 7.0).abs() < 0.05, "heard again from {from}");
    }

    #[test]
    fn set_lang_in_a_long_sentence_takes_over_from_an_old_one_that_breaks() {
        let (mut r, cued) = heard_again_on_cue();
        cued.breaks.store(true, SeqCst);
        eventually("the old one is gone", PATIENCE, || ear(&cued.engine, ZH, THEIRS).unwrap().dropped);
        cued.speaks.store(true, SeqCst);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["前一句", "the long sentence is over"], "{got:?}");
        assert!((from_of(&got, THEIRS) - 8.0).abs() < 0.05, "{got:?}");
        assert!(lost(&got).iter().all(|l| l.0 != THEIRS) && failed(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_in_a_long_sentence_stopped_before_it_caught_up_keeps_the_old_words() {
        let (r, _) = heard_again_on_cue();
        let got = r.stop();
        assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["前一句", "很長的一句說完了"], "{got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// Back while the new one hears it again: the sentence goes on. And to the new
    /// one once more: that hears all of it, too.
    #[test]
    fn set_lang_back_and_forth_in_a_long_sentence() {
        let (mut r, cued) = heard_again_on_cue();
        r.session.set_lang(ZH);
        r.until("Chinese for them", |g| changed(g).contains(&(THEIRS, ZH)));
        assert!(words(&r.got, THEIRS)[1..].iter().all(|w| *w == (false, "很長的一句")), "{:?}", r.got);
        r.until("Chinese for me", |g| changed(g).contains(&(MINE, ZH)));
        r.session.set_lang(EN);
        hears_it_again(&mut r, &cued, 2);
        cued.speaks.store(true, SeqCst);
        r.until("English for them", |g| changed(g).contains(&(THEIRS, EN)));
        let from = r.got.iter().find_map(|e| if let Event::Lang { speaker: THEIRS, lang: EN, from } = e { Some(*from) } else { None });
        assert!((from.unwrap() - 8.0).abs() < 0.05, "from {from:?}");
        // It is still open: the next language hears it whole as well.
        let had = r.got.len();
        r.session.set_lang(ZH);
        r.until("Chinese again", |g| changed(&g[had..]).contains(&(THEIRS, ZH)));
        let got = r.stop();
        assert!((from_of(&got[had..], THEIRS) - 8.0).abs() < 0.05, "{got:?}");
        assert_eq!(texts(&got, THEIRS), ["前一句", "很長的一句說完了"], "{got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// English fails, as `en` and `line` say, in a long sentence: that goes on
    /// as if nothing had been.
    fn long_sentence_stays(en: Model, line: Option<Line>) {
        let mut lines = talk(THEIRS, ZH, "很長的一句", 8.0, 26.0);
        lines.push(said(THEIRS, ZH, f64::INFINITY, "很長的一句說完了", 8.0, 25.95));
        lines.extend(line);
        let engine = languages(en, lines);
        let mut r = all_heard(engine.clone(), &engine, 26.0);
        r.session.set_lang(EN);
        r.until("LangFailed for them", |g| failed(g).contains(&(THEIRS, EN)));
        let got = r.stop();
        assert_eq!(lang_of(&got, THEIRS), None, "{got:?}");
        let (last, before) = words(&got, THEIRS).split_last().map(|(l, b)| (*l, b.to_vec())).unwrap();
        assert!(last == (true, "很長的一句說完了") && before.iter().all(|w| *w == (false, "很長的一句")), "{got:?}");
        at(&got, "很長的一句說完了", 8.0, 25.95);
        assert!(lost(&got).is_empty(), "{got:?}");
    }

    #[test]
    fn set_lang_that_cannot_open_leaves_a_long_sentence_alone() {
        long_sentence_stays(Model { refuses: (0..100).collect(), ..Model::default() }, None);
        long_sentence_stays(Model { broken: Some(Why::NoModel), ..slow(0.3) }, None);
    }

    /// It breaks, or can't keep up, in the middle of what it hears again.
    #[test]
    fn set_lang_that_fails_while_it_hears_a_long_sentence_again_leaves_it_alone() {
        for what in [What::Fail(Why::Failed("壞了".into())), What::Overrun] {
            long_sentence_stays(Model::default(), Some(line(THEIRS, EN, 20.0, what)));
        }
    }

    /// Time is up before the new one has said anything: it takes over from now,
    /// and the old words are settled as they are.
    #[test]
    fn set_lang_that_takes_over_late_keeps_a_long_sentence_under_way() {
        let engine = fake(Script { lines: talk(THEIRS, ZH, "很長的一句", 8.0, 26.0), catch_up_timeout: Some(Duration::from_millis(1500)), ..Script::default() });
        let mut r = all_heard(engine.clone(), &engine, 26.0);
        r.late = true;
        let t = Instant::now();
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(1400), "it didn't wait to hear it again: {took:?}: {:?}", r.got);
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["很長的一句"], "{got:?}");
        at(&got, "很長的一句", 8.0, 25.9);
        assert!(final_of(&got, "很長的一句") < lang_of(&got, THEIRS).unwrap(), "{got:?}");
        let from = from_of(&got, THEIRS);
        assert!((from - 26.0).abs() < 0.05, "from {from}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    // ---- set_lang while the first model has a backlog ----

    /// The stand-in engine, but Chinese words come this long after it has them.
    struct Lags(Arc<Fake>, Duration);

    struct LagsEar(Box<dyn Hearing>, Option<Duration>, Vec<(Instant, Heard)>);

    impl Engine for Lags {
        fn open(&self, lang: Lang) -> interview_audio::Result<Box<dyn Hearing>> {
            Ok(Box::new(LagsEar(self.0.open(lang)?, (lang == ZH).then_some(self.1), vec![])))
        }
    }

    impl Hearing for LagsEar {
        fn push(&mut self, samples: &[f32]) -> interview_audio::Result<()> {
            self.0.push(samples)
        }

        fn poll(&mut self) -> Vec<Heard> {
            let mut out = vec![];
            for h in self.0.poll() {
                match h {
                    Heard::Final(..) | Heard::Partial(..) if self.1.is_some() => self.2.push((Instant::now(), h)),
                    h => out.push(h),
                }
            }
            while self.2.first().is_some_and(|(t, _)| Some(t.elapsed()) >= self.1) {
                out.push(self.2.remove(0).1);
            }
            out
        }

        fn finish(self: Box<Self>) -> Vec<Heard> {
            let mut out: Vec<_> = self.2.into_iter().map(|w| w.1).collect();
            out.extend(self.0.finish());
            out
        }
    }

    /// The first model took so long that the opening words are more than 10
    /// seconds old, and it writes them down slowly: they are not lost.
    #[test]
    fn set_lang_right_after_a_slow_load_keeps_the_opening_words() {
        let engine = fake(Script {
            zh: slow(10.5),
            lines: vec![said(THEIRS, ZH, 1.0, "開場白", 0.3, 0.9), said(THEIRS, EN, 14.0, "new", 13.0, 13.9)],
            ..Script::default()
        });
        let mut r = begin(samples(30.0, true), Arc::new(Lags(engine, Duration::from_millis(2500))));
        r.until("Ready", |g| g.contains(&Event::Ready(THEIRS)));
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        r.until_final("new");
        let got = r.stop();
        assert_eq!(texts(&got, THEIRS), ["開場白", "new"], "{got:?}");
        assert!(final_of(&got, "開場白") < lang_of(&got, THEIRS).unwrap(), "{got:?}");
    }

    /// Changes the language as soon as the first model, which took 3 seconds,
    /// is ready; the events, and how long the change then took.
    fn change_when_ready(lines: Vec<Line>, catch_up: Option<Duration>) -> (Vec<Event>, Duration) {
        let engine = fake(Script { zh: slow(3.0), lines, catch_up_timeout: catch_up, ..Script::default() });
        let mut r = run(&engine, 40.0);
        r.late = true;
        r.until("Ready", |g| g.contains(&Event::Ready(THEIRS)));
        let t = Instant::now();
        r.session.set_lang(EN);
        r.until("Lang for them", |g| lang_of(g, THEIRS).is_some());
        let took = t.elapsed();
        (r.stop(), took)
    }

    /// Nothing was said: the old one is done after 4 quiet seconds.
    #[test]
    fn set_lang_after_a_load_does_not_wait_for_words_that_never_come() {
        let (got, took) = change_when_ready(vec![], None);
        assert!(took < Duration::from_secs(9), "after {took:?}: {got:?}");
        assert!(lost(&got).is_empty() && failed(&got).is_empty(), "{got:?}");
    }

    /// Time is up before the old one is done: its `finish` gives the rest.
    #[test]
    fn set_lang_after_a_load_takes_the_rest_from_finish_when_time_is_up() {
        let lines = vec![said(THEIRS, ZH, 1.0, "開場", 0.2, 0.9), said(THEIRS, ZH, f64::INFINITY, "剩下的", 1.5, 2.8)];
        let (got, took) = change_when_ready(lines, Some(Duration::from_millis(1500)));
        assert_eq!(texts(&got, THEIRS), ["開場", "剩下的"], "{got:?}");
        assert!(final_of(&got, "剩下的") < lang_of(&got, THEIRS).unwrap(), "{got:?}");
        assert!(took < Duration::from_secs(7), "after {took:?}");
    }

    /// The new language is there first: it hears it all.
    #[test]
    fn set_lang_before_ready_hears_from_the_start_when_the_new_one_is_first() {
        let engine = fake(Script { zh: slow(3600.0), en: slow(11.0), lines: vec![said(THEIRS, EN, 1.0, "opening", 0.3, 0.9)], ..Script::default() });
        let mut r = run(&engine, 30.0);
        // Its words may be from before `from`.
        r.late = true;
        r.session.set_lang(EN);
        r.until_final("opening");
        at(&r.stop(), "opening", 0.3, 0.9);
    }

    // ---- loading ----

    /// More than is heard again in another language: all of it waits.
    #[test]
    fn nothing_said_while_the_first_model_loads_is_lost() {
        let engine = fake(Script {
            zh: slow(11.5),
            lines: vec![said(THEIRS, ZH, 1.0, "開頭", 0.2, 0.9), said(MINE, ZH, 2.0, "我的開頭", 1.0, 1.9)],
            ..Script::default()
        });
        let mut r = run(&engine, 14.0);
        r.until_ready();
        r.until_final("開頭");
        r.until_final("我的開頭");
        let got = r.stop();
        at(&got, "開頭", 0.2, 0.9);
        at(&got, "我的開頭", 1.0, 1.9);
        assert!(lost(&got).is_empty(), "{got:?}");
    }

    /// But not without end: then the side is lost, not the words quietly.
    #[test]
    fn a_first_model_that_loads_longer_than_sound_is_kept_loses_the_side() {
        let engine = fake(Script { zh: slow(3600.0), load_buffer: Some(Duration::from_secs(2)), ..Script::default() });
        let t = Instant::now();
        let mut r = run(&engine, 60.0);
        r.until("both Lost", |g| lost(g).len() == 2);
        let took = t.elapsed();
        assert!(took >= Duration::from_millis(1900) && took < Duration::from_secs(8), "after {took:?}");
        r.stop();
        all_closed(&engine, CLOSE);
    }

    // ---- start ----

    /// Both sides' `open` takes `secs`; then it works, or not, as `refuses` says.
    fn opens_after(secs: f64, refuses: Vec<usize>) -> (Arc<Fake>, interview_audio::Result<Session>, Duration) {
        let zh = Model { open_takes: Duration::from_secs_f64(secs), refuses, ..Model::default() };
        let engine = fake(Script { zh, ..Script::default() });
        let t = Instant::now();
        let session = Session::start(samples(20.0, true), ZH, engine.clone());
        (engine, session, t.elapsed())
    }

    #[test]
    fn Session_start_fails_when_both_sides_fail_late() {
        let (engine, session, took) = opens_after(6.0, vec![0, 1]);
        assert!(session.is_err(), "Ok after {took:?}");
        all_closed(&engine, CLOSE);
    }

    #[test]
    fn Session_start_succeeds_when_one_side_opens_late() {
        let (_, session, took) = opens_after(6.0, vec![0]);
        assert!(session.is_ok(), "after {took:?}");
    }

    #[test]
    fn Session_start_gives_up_after_10_seconds() {
        let (engine, session, took) = opens_after(13.0, vec![]);
        assert!(session.is_err(), "Ok after {took:?}");
        assert!(took >= Duration::from_millis(9500) && took < Duration::from_millis(12_500), "after {took:?}");
        // What opens after that is let go of.
        all_closed(&engine, Duration::from_secs(6));
    }

    // ---- a side that doesn't keep up ----

    /// The microphone's Hearing, after it has said something, is busy in one
    /// `push` while more sound comes than can queue up (512 pieces of 20 ms).
    /// The other side's Hearing tells how far the sound has got, so a slow
    /// computer only takes longer.
    struct Busy(Arc<Fake>);

    struct BusyEar(Box<dyn Hearing>, bool, Arc<Fake>);

    impl Engine for Busy {
        fn open(&self, lang: Lang) -> interview_audio::Result<Box<dyn Hearing>> {
            Ok(Box::new(BusyEar(self.0.open(lang)?, false, self.0.clone())))
        }
    }

    impl Hearing for BusyEar {
        fn push(&mut self, samples: &[f32]) -> interview_audio::Result<()> {
            if std::mem::take(&mut self.1) {
                let full = heard_to(&self.2, ZH, MINE) + samples.len() as f64 / 48_000.0 + 10.6;
                let t = Instant::now();
                while heard_to(&self.2, ZH, THEIRS) < full && t.elapsed() < Duration::from_secs(25) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            self.0.push(samples)
        }

        fn poll(&mut self) -> Vec<Heard> {
            let heard = self.0.poll();
            self.1 |= heard.iter().any(|h| matches!(h, Heard::Final(t, _) if t == "先說的"));
            heard
        }

        fn finish(self: Box<Self>) -> Vec<Heard> {
            self.0.finish()
        }
    }

    #[test]
    fn a_side_that_is_lost_for_not_keeping_up_sends_its_words_first() {
        let engine = fake(script(vec![said(MINE, ZH, 1.0, "先說的", 0.3, 0.9)]));
        let mut r = begin(samples(30.0, true), Arc::new(Busy(engine)));
        r.until("Lost", |g| !lost(g).is_empty());
        let got = r.stop();
        assert_eq!(lost(&got)[0].0, MINE, "{got:?}");
        assert_eq!(texts(&got, MINE), ["先說的"], "{got:?}");
    }

    // ---- loading that gives up ----

    fn never() -> Model {
        slow(3600.0)
    }

    #[test]
    fn a_model_that_never_loads_is_given_up() {
        let engine = fake(Script { zh: never(), load_timeout: Some(Duration::from_millis(1500)), ..Script::default() });
        let t = Instant::now();
        let mut r = run(&engine, 60.0);
        r.until("both Lost", |g| lost(g).len() == 2);
        assert!(t.elapsed() >= Duration::from_millis(1400), "given up after {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(8), "given up after {:?}", t.elapsed());
        r.stop();
        all_closed(&engine, CLOSE);
    }

    #[test]
    fn each_Downloading_gives_the_model_more_time() {
        let model = Model { downloads: true, download_every: Duration::from_millis(700), ..slow(4.0) };
        let engine = fake(Script { zh: model, load_timeout: Some(Duration::from_secs(2)), ..Script::default() });
        let mut r = run(&engine, 60.0);
        r.until("Ready or Lost", |g| g.iter().filter(|e| matches!(e, Event::Ready(_) | Event::Lost { .. })).count() == 2);
        let got = r.stop();
        assert!(lost(&got).is_empty(), "{got:?}");
    }

    /// And the same language asked for again is opened anew.
    #[test]
    fn set_lang_to_a_model_that_never_loads_fails() {
        let engine = fake(Script { en: never(), load_timeout: Some(Duration::from_millis(1500)), ..Script::default() });
        let mut r = run(&engine, 60.0);
        r.until_ready();
        let t = Instant::now();
        r.session.set_lang(EN);
        r.until("LangFailed on both sides", |g| failed(g).len() == 2);
        assert!(t.elapsed() >= Duration::from_millis(1400), "given up after {:?}", t.elapsed());
        assert_eq!(engine.opens(), 4);
        r.session.set_lang(EN);
        eventually("opened again", PATIENCE, || engine.opens() == 6);
        r.until("LangFailed again", |g| failed(g).len() == 4);
        let got = r.stop();
        assert!(lost(&got).is_empty() && changed(&got).is_empty(), "{got:?}");
        all_closed(&engine, CLOSE);
    }

    // ---- stop ----

    /// `finish` takes this long: the last words come all the same, and so does
    /// what of mine was still waiting to be compared.
    fn last_words_after(finish: Duration) {
        let engine = fake(Script {
            lines: vec![
                said(MINE, ZH, 2.0, "還在比對", 0.9, 1.2),
                said(THEIRS, ZH, f64::INFINITY, "最後一句", 0.2, 0.8),
                said(MINE, ZH, f64::INFINITY, "我說完了", 1.4, 1.8),
            ],
            finish_takes: finish,
            ..Script::default()
        });
        let t = Instant::now();
        let mut r = run(&engine, 60.0);
        r.until_ready();
        eventually("sound up to 2.2 s", PATIENCE, || engine.ears().iter().filter(|e| e.to > 2.2).count() == 2);
        let asked = t.elapsed().as_secs_f64();
        let got = r.stop();
        at(&got, "還在比對", 0.9, 1.2);
        at(&got, "最後一句", 0.2, 0.8);
        at(&got, "我說完了", 1.4, 1.8);
        // No more sound was taken than what came until 2 seconds after.
        assert!(engine.ears().iter().all(|e| e.to <= asked + 2.5), "stopped at {asked}: {:?}", engine.ears());
    }

    #[test]
    fn stop_brings_the_last_words_of_both_sides() {
        last_words_after(Duration::from_millis(2500));
    }

    /// Nearly all of the 4 seconds, on both sides: one after the other would be
    /// too long.
    #[test]
    fn stop_waits_for_a_finish_of_nearly_4_seconds() {
        last_words_after(Duration::from_millis(3700));
    }

    #[test]
    fn stop_before_the_model_is_there() {
        let never = Model { ready_after: Duration::from_secs(3600), downloads: true, ..Model::default() };
        let engine = fake(Script { zh: never, ..Script::default() });
        let mut r = run(&engine, 60.0);
        r.until("Downloading", |g| g.contains(&Event::Downloading));
        r.stop();
        all_closed(&engine, CLOSE);
    }

    #[test]
    fn stop_while_another_language_is_loading() {
        let engine = languages(slow(3600.0), vec![]);
        let mut r = run(&engine, 60.0);
        r.until_ready();
        r.session.set_lang(EN);
        eventually("English opened", PATIENCE, || engine.opens() > 2);
        r.stop();
        all_closed(&engine, CLOSE);
    }
}

mod 不變的規則 {
    use super::*;

    // ---- 1: sound stays in memory ----

    fn sources(dir: &std::path::Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                sources(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push((p.to_string_lossy().replace('\\', "/"), std::fs::read_to_string(&p).unwrap()));
            }
        }
    }

    fn src() -> Vec<(String, String)> {
        let mut out = vec![];
        sources(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut out);
        assert!(out.iter().any(|f| f.0.ends_with("src/lib.rs")));
        out
    }

    /// The lines with one of `words`, comments apart.
    fn with_words(code: &str, words: &[&str]) -> Vec<String> {
        code.lines().map(|l| l.split("//").next().unwrap()).filter(|l| words.iter().any(|w| l.contains(w))).map(String::from).collect()
    }

    #[test]
    fn rule1_no_file_is_written_and_no_network_used() {
        let words = ["std::net", "TcpStream", "TcpListener", "UdpSocket", "File::create", "fs::write", "OpenOptions", "URLSession"];
        for (path, code) in src() {
            let found = with_words(&code, &words);
            assert!(found.is_empty(), "{path}: {found:?}");
        }
    }

    // ---- 2: only between start and stop ----

    #[test]
    fn rule2_nothing_is_opened_before_start() {
        let engine = fake(Script::default());
        let input = samples(1.0, true);
        assert_eq!((engine.opens(), engine.threads(), Arc::strong_count(&engine)), (0, 0, 1));
        let mut r = begin(input, engine.clone());
        r.until_ready();
        assert!(engine.opens() >= 2);
        r.stop();
    }

    #[test]
    fn rule2_after_stop_everything_is_closed() {
        let engine = fake(Script::default());
        let mut r = run(&engine, 60.0);
        r.until_ready();
        r.stop();
        all_closed(&engine, CLOSE);
        let had: usize = engine.ears().iter().map(|e| e.samples).sum();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(had, engine.ears().iter().map(|e| e.samples).sum::<usize>(), "still listening");
    }

    #[test]
    fn rule2_dropping_closes_everything() {
        let engine = fake(Script::default());
        let mut r = run(&engine, 60.0);
        r.until_ready();
        let t = Instant::now();
        drop(r);
        assert!(t.elapsed() < CLOSE, "drop took {:?}", t.elapsed());
        all_closed(&engine, CLOSE);
    }

    /// A `finish` that takes longer than it may doesn't hold up `stop`; it
    /// ends by itself.
    #[test]
    fn rule2_a_stuck_finish_does_not_hold_up_stop() {
        let engine = fake(Script { finish_takes: Duration::from_secs(7), ..Script::default() });
        let mut r = run(&engine, 60.0);
        r.until_ready();
        let t = Instant::now();
        r.stop();
        // 5 seconds with all that comes after, and a little for a busy computer.
        assert!(t.elapsed() < Duration::from_millis(5600), "stop took {:?}", t.elapsed());
        // Gone within 8 seconds of the call, by one clock.
        all_closed(&engine, Duration::from_millis(8500).saturating_sub(t.elapsed()));
    }

    #[test]
    fn rule2_a_stuck_finish_does_not_hold_up_drop() {
        let engine = fake(Script { finish_takes: Duration::from_secs(7), ..Script::default() });
        let mut r = run(&engine, 60.0);
        r.until_ready();
        let t = Instant::now();
        drop(r);
        assert!(t.elapsed() < CLOSE, "drop took {:?}", t.elapsed());
        all_closed(&engine, Duration::from_secs(8));
    }

    #[cfg(target_os = "macos")]
    fn process_threads() -> usize {
        let out = std::process::Command::new("/bin/ps").args(["-M", "-p", &std::process::id().to_string()]).output().expect("ps");
        assert!(out.status.success(), "ps: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).lines().count() - 1
    }

    /// Run by `rule2_no_thread_stays`, alone in its process.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "counts the process's threads: rule2_no_thread_stays runs it by itself"]
    fn threads_counted_alone() {
        let before = process_threads();
        for stop in [true, false] {
            let mut r = begin(samples(60.0, true), fake(Script::default()));
            r.until_ready();
            if stop {
                r.stop();
            } else {
                drop(r);
            }
            eventually("as many threads as before", CLOSE, || process_threads() <= before);
        }
        // A `finish` that returns after `stop` has: nothing is left 8 seconds
        // after the call.
        let mut r = begin(samples(60.0, true), fake(Script { finish_takes: Duration::from_secs(7), ..Script::default() }));
        r.until_ready();
        let t = Instant::now();
        r.stop();
        eventually("the stuck threads ended", Duration::from_millis(8500).saturating_sub(t.elapsed()), || process_threads() <= before);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rule2_no_thread_stays() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "不變的規則::threads_counted_alone", "--ignored", "--test-threads=1"])
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }

    // ---- 3: failures are events ----

    fn one_side_fails(failing: Speaker, what: What, why: Option<Why>) {
        let other = if failing == THEIRS { MINE } else { THEIRS };
        let engine = fake(script(vec![
            line(failing, ZH, 1.0, what),
            said(failing, ZH, 2.0, "不該出現", 1.5, 1.9),
            said(other, ZH, 2.5, "還在", 2.0, 2.4),
            said(other, ZH, f64::INFINITY, "到最後", 2.6, 2.8),
        ]));
        let mut r = run(&engine, 4.0);
        r.until("Lost", |g| !lost(g).is_empty());
        r.until_final("還在");
        eventually("sound past 3 s", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(other) && e.to > 3.0));
        let got = r.stop();
        let lost = lost(&got);
        assert!(lost.len() == 1 && lost[0].0 == failing, "{got:?}");
        if let Some(why) = why {
            assert_eq!(lost[0].1, why);
        }
        assert!(texts(&got, failing).is_empty(), "{got:?}");
        assert_eq!(texts(&got, other), ["還在", "到最後"]);
    }

    #[test]
    fn rule3_theirs_fails_mine_goes_on() {
        one_side_fails(THEIRS, What::Fail(Why::NoDevice), Some(Why::NoDevice));
    }

    #[test]
    fn rule3_mine_fails_theirs_goes_on() {
        one_side_fails(MINE, What::Fail(Why::NoPermission), Some(Why::NoPermission));
    }

    #[test]
    fn rule3_a_side_that_cannot_keep_up_is_lost() {
        one_side_fails(MINE, What::Overrun, None);
        one_side_fails(THEIRS, What::Overrun, None);
    }

    #[test]
    fn rule3_one_side_that_cannot_open() {
        for refused in [0, 1] {
            let engine = fake(Script {
                zh: Model { refuses: vec![refused], ..Model::default() },
                lines: vec![said(THEIRS, ZH, 1.0, "他", 0.2, 0.9), said(MINE, ZH, 1.0, "我", 0.2, 0.9)],
                ..Script::default()
            });
            let mut r = run(&engine, 2.0);
            r.until("Lost and the other's words", |g| !lost(g).is_empty() && !finals(g).is_empty());
            let got = r.stop();
            assert_eq!(lost(&got).len(), 1, "{got:?}");
            let left = if lost(&got)[0].0 == THEIRS { MINE } else { THEIRS };
            assert!(got.contains(&Event::Ready(left)), "{got:?}");
            assert_eq!(finals(&got).iter().map(|f| f.0).collect::<Vec<_>>(), [left]);
        }
    }

    #[test]
    fn rule3_both_sides_fail() {
        let engine = fake(script(vec![line(THEIRS, ZH, 0.5, What::Fail(Why::NoModel)), line(MINE, ZH, 1.0, What::Fail(Why::Failed("壞了".into())))]));
        let mut r = run(&engine, 3.0);
        r.until("both Lost", |g| lost(g).len() == 2);
        let mut l = lost(&r.stop());
        l.sort_by_key(|l| l.0 != THEIRS);
        assert_eq!(l, [(THEIRS, Why::NoModel), (MINE, Why::Failed("壞了".into()))]);
    }

    #[test]
    fn rule3_start_fails_when_neither_side_can_open() {
        let engine = fake(Script { zh: Model { refuses: (0..100).collect(), ..Model::default() }, ..Script::default() });
        assert!(Session::start(samples(2.0, true), ZH, engine.clone()).is_err());
        all_closed(&engine, CLOSE);
    }

    /// Nobody takes the events while there are 50 000 of them.
    #[test]
    fn rule3_events_that_nobody_takes_do_not_pile_up_or_block() {
        let engine = fake(script(vec![
            line(THEIRS, ZH, 0.5, What::Flood(50_000)),
            line(MINE, ZH, 1.5, What::Fail(Why::NoDevice)),
        ]));
        let r = run(&engine, 60.0);
        eventually("listening goes on, and my side failed", PATIENCE, || {
            let ears = engine.ears();
            ears.iter().any(|e| e.speaker == Some(THEIRS) && e.to > 3.0) && ears.iter().any(|e| e.speaker == Some(MINE) && e.dropped)
        });
        let t = Instant::now();
        r.session.set_lang(EN);
        r.session.set_lang(ZH);
        assert!(t.elapsed() < Duration::from_secs(1), "set_lang waited {:?}", t.elapsed());
        let got = r.stop();
        assert!(got.len() <= 10_000, "{} events were kept", got.len());
        assert_eq!(lost(&got), [(MINE, Why::NoDevice)], "a failure must not be thrown away");
        all_closed(&engine, CLOSE);
    }

    /// 9 000 finals with a partial before each, then 50 000 partials: the
    /// partials make room.
    #[test]
    fn rule3_partials_are_thrown_away_first() {
        let engine = fake(script(vec![line(THEIRS, ZH, 0.5, What::Turns(9_000)), line(THEIRS, ZH, 1.0, What::Flood(50_000))]));
        let r = run(&engine, 60.0);
        eventually("flooded", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(THEIRS) && e.to > 2.0));
        let got = r.stop();
        assert!(got.len() <= 10_000, "{} events were kept", got.len());
        assert_eq!(texts(&got, THEIRS).len(), 9_000, "finals thrown away while there were partials");
        let newest = got.iter().any(|e| matches!(e, Event::Partial { text, .. } if text == "flood 49999"));
        assert!(newest, "the newest partial is the one to keep");
    }

    /// More finals than are kept: old ones go, never a `Lost` or `Stopped`.
    #[test]
    fn rule3_Lost_and_Stopped_are_never_thrown_away() {
        // With words before the failure, so that it isn't simply the first.
        let engine = fake(script(vec![
            line(THEIRS, ZH, 0.4, What::Finals(9_000)),
            line(MINE, ZH, 0.6, What::Fail(Why::NoDevice)),
            line(THEIRS, ZH, 1.0, What::Finals(30_000)),
        ]));
        let r = run(&engine, 60.0);
        eventually("flooded, and my side failed", PATIENCE, || {
            let ears = engine.ears();
            ears.iter().any(|e| e.speaker == Some(THEIRS) && e.to > 2.0) && ears.iter().any(|e| e.speaker == Some(MINE) && e.dropped)
        });
        let got = r.stop();
        assert!(got.len() <= 10_000, "{} events were kept", got.len());
        assert_eq!(lost(&got), [(MINE, Why::NoDevice)]);
        assert!(texts(&got, THEIRS).iter().any(|t| t == "final 29999"), "the newest words were thrown away");
    }

    /// Nor a `Lang` or `LangFailed`: one side changes, the other can't, and
    /// then come more finals than are kept.
    #[test]
    fn rule3_Lang_and_LangFailed_are_never_thrown_away() {
        for refused in [0, 1] {
            let engine = fake(Script {
                en: Model { refuses: vec![refused], ..Model::default() },
                lines: vec![
                    line(THEIRS, ZH, 0.4, What::Finals(5_000)),
                    line(THEIRS, ZH, 2.0, What::Finals(30_000)),
                    line(THEIRS, EN, 2.0, What::Finals(30_000)),
                ],
                ..Script::default()
            });
            let r = run(&engine, 60.0);
            eventually("the first words", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(THEIRS) && e.to > 0.6));
            r.session.set_lang(EN);
            eventually("flooded", PATIENCE, || {
                let ears = engine.ears();
                // One side has changed over: the other was refused at once.
                engine.opens() == 4 && ears.iter().any(|e| e.speaker == Some(THEIRS) && e.to > 3.0) && ears.iter().any(|e| e.lang == ZH && e.dropped)
            });
            let got = r.stop();
            assert!(got.len() <= 10_000, "{} events were kept", got.len());
            assert_eq!((changed(&got).len(), failed(&got).len()), (1, 1), "thrown away");
        }
    }

    #[test]
    fn rule3_dropping_with_events_nobody_took() {
        let engine = fake(script(vec![line(THEIRS, ZH, 0.5, What::Flood(50_000))]));
        let r = run(&engine, 60.0);
        eventually("flooded", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(THEIRS) && e.to > 1.0));
        let t = Instant::now();
        drop(r);
        assert!(t.elapsed() < CLOSE, "drop took {:?}", t.elapsed());
        all_closed(&engine, CLOSE);
    }
}

/// `Input::Call`: 過濾喇叭回音. `Samples` has the same two sides.
mod 介面_Input_喇叭回音 {
    use super::*;

    #[test]
    fn what_the_loudspeakers_said_is_not_mine() {
        let engine = fake(script(vec![
            saying(THEIRS, ZH, 2.0, "請談談你怎麼處理模型的", 1.0, 2.0),
            said(THEIRS, ZH, 3.3, "請談談你怎麼處理模型的幻覺", 1.0, 3.0),
            saying(MINE, ZH, 3.4, "談談你怎麼處理模型的換覺", 1.2, 3.2),
            // A little later and a little misheard.
            said(MINE, ZH, 3.5, "談談你怎麼處理模型的換覺", 1.2, 3.2),
            // The microphone's words are settled first.
            said(MINE, ZH, 5.85, "那下一題請介紹成本優化。", 4.6, 5.6),
            said(THEIRS, ZH, 6.0, "那下一題，請介紹成本優化", 4.5, 5.5),
            said(MINE, ZH, 7.0, "完", 6.6, 6.9),
        ]));
        let mut r = run(&engine, 9.0);
        r.until_final("完");
        r.until_final("那下一題，請介紹成本優化");
        let got = r.stop();
        assert_eq!(texts(&got, MINE), ["完"], "{got:?}");
        let partial = got.iter().find(|e| matches!(e, Event::Partial { speaker: Speaker::Mine, .. }));
        assert!(partial.is_none(), "{partial:?}");
        assert_eq!(texts(&got, THEIRS), ["請談談你怎麼處理模型的幻覺", "那下一題，請介紹成本優化"]);
    }

    /// Nothing says it is an echo: it may wait 1 second for that, not for them
    /// to finish their sentence or to say something.
    #[test]
    fn my_words_wait_at_most_a_second() {
        let engine = fake(script(vec![
            saying(THEIRS, ZH, 1.0, "他還在說很長的一句", 0.3, 1.0),
            said(MINE, ZH, 1.0, "我插一句話", 0.5, 0.9),
            // What is still being said waits no longer.
            saying(MINE, ZH, 3.0, "我正在", 2.5, 2.9),
            said(MINE, ZH, 4.0, "我正在說", 2.5, 3.9),
            said(THEIRS, ZH, 6.0, "他說完了很長的一句", 0.3, 5.9),
            // Nothing more from them.
            said(MINE, ZH, 7.0, "只有我在說", 6.2, 6.9),
        ]));
        let mut r = run(&engine, 60.0);
        for (text, at_secs) in [("我插一句話", 1.0), ("我正在", 3.0), ("只有我在說", 7.0)] {
            // When the sound got there, by the Hearing's own count.
            eventually("sound", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(MINE) && e.to >= at_secs));
            let t = Instant::now();
            r.until(text, |g| words(g, MINE).iter().any(|w| w.1 == text));
            assert!(t.elapsed() < Duration::from_millis(2500), "{text} waited {:?}", t.elapsed());
        }
        let got = r.stop();
        assert!(words(&got, MINE).iter().all(|w| !w.1.is_empty()), "nothing to clear: {got:?}");
    }

    /// They have been silent for more than a second: no echo to wait for. The
    /// fastest of four counts, as a busy computer may hold up one.
    #[test]
    fn my_partials_do_not_wait_while_they_are_silent() {
        let mut theirs = voice(THEIRS, 1.0);
        theirs.resize(48_000 * 9, 0.0);
        let mut lines = vec![said(THEIRS, ZH, 0.8, "好", 0.2, 0.7)];
        let parts = [(3.0, "一"), (4.0, "二"), (5.0, "三"), (6.0, "四")];
        lines.extend(parts.map(|(at, text)| saying(MINE, ZH, at, text, at - 0.5, at - 0.1)));
        let engine = fake(script(lines));
        let mut r = begin(Input::Samples { theirs, mine: voice(MINE, 9.0), realtime: true }, engine.clone());
        let fastest = parts
            .map(|(at, text)| {
                eventually("sound", PATIENCE, || engine.ears().iter().any(|e| e.speaker == Some(MINE) && e.to >= at));
                let t = Instant::now();
                r.until(text, |g| words(g, MINE).contains(&(false, text)));
                t.elapsed()
            })
            .into_iter()
            .min()
            .unwrap();
        assert!(fastest < Duration::from_millis(500), "waited at least {fastest:?}");
        r.stop();
    }

    /// Sent before it was clear that it is what the loudspeakers said: cleared.
    #[test]
    fn a_partial_that_was_an_echo_is_cleared() {
        let engine = fake(script(vec![
            // Their words are written down late.
            saying(MINE, ZH, 1.5, "請談談你怎麼處理模型的換覺", 0.5, 1.4),
            said(THEIRS, ZH, 3.5, "請談談你怎麼處理模型的幻覺", 0.4, 1.4),
            said(MINE, ZH, 4.0, "請談談你怎麼處理模型的換覺", 0.5, 1.4),
            said(MINE, ZH, 5.5, "完", 5.0, 5.4),
        ]));
        let mut r = run(&engine, 7.0);
        r.until_final("完");
        let got = r.stop();
        assert_eq!(words(&got, MINE), [(false, "請談談你怎麼處理模型的換覺"), (false, ""), (true, "完")], "{got:?}");
    }

    /// The next partial turns out to be an echo, and so does its final: the one
    /// on the screen is cleared, once.
    #[test]
    fn a_partial_replaced_by_an_echo_is_cleared() {
        let engine = fake(script(vec![
            saying(MINE, ZH, 1.0, "好的我想想", 0.3, 0.9),
            said(THEIRS, ZH, 3.6, "那下一題請介紹成本優化", 2.0, 3.5),
            saying(MINE, ZH, 4.0, "那下一題請介紹成本優化", 2.1, 3.5),
            said(MINE, ZH, 5.0, "那下一題請介紹成本優化", 2.1, 3.5),
            said(MINE, ZH, 6.5, "完", 6.0, 6.4),
        ]));
        let mut r = run(&engine, 8.0);
        r.until_final("完");
        let got = r.stop();
        assert_eq!(words(&got, MINE), [(false, "好的我想想"), (false, ""), (true, "完")], "{got:?}");
    }

    /// Talk with pauses, as loud as `level` of it.
    fn talking(mut sound: Vec<f32>, level: f32) -> Vec<f32> {
        for (i, v) in sound.iter_mut().enumerate() {
            *v = if i % 48_000 < 38_400 { *v * level } else { 0.0 };
        }
        sound
    }

    /// The loudspeakers are loud and the microphone hears them; the person says
    /// something of their own in `voice`, from and to.
    fn through_loudspeakers(secs: f64, voice_at: &[(f64, f64)]) -> (Vec<f32>, Vec<f32>) {
        let theirs = talking(voice_loud(secs), 1.0);
        let mut mine = talking(voice_loud(secs), 0.2);
        let own = voice(MINE, secs);
        for (a, b) in voice_at {
            let range = (a * 48_000.0) as usize..(b * 48_000.0) as usize;
            mine[range.clone()].copy_from_slice(&own[range]);
        }
        (theirs, mine)
    }

    const RATE: usize = 48_000;

    fn seconds(from: f64, to: f64) -> std::ops::Range<usize> {
        (from * RATE as f64).round() as usize..(to * RATE as f64).round() as usize
    }

    /// What the engine gets of the microphone, all of the sound at once.
    #[track_caller]
    fn engine_gets(theirs: Vec<f32>, mine: Vec<f32>) -> Vec<f32> {
        let engine = fake(Script { keeps_sound: true, ..Script::default() });
        let len = mine.len();
        let r = begin(Input::Samples { theirs, mine, realtime: false }, engine.clone());
        eventually("all the sound", PATIENCE, || [THEIRS, MINE].iter().all(|s| engine.ears().iter().any(|e| e.speaker == Some(*s) && e.samples >= len)));
        r.stop();
        assert!(engine.ears().iter().all(|e| e.speaker != Some(THEIRS) || !e.altered), "{:?}", engine.ears());
        engine.sound(MINE)
    }

    #[track_caller]
    fn untouched(got: &[f32], mine: &[f32], range: std::ops::Range<usize>) {
        let changed = range.clone().find(|&i| got[i] != mine[i]);
        assert_eq!(changed.map(|i| i as f64 / RATE as f64), None, "the voice was changed in {range:?}, first at (seconds)");
    }

    /// Once the echo has had time to be measured, it is silent to the engine,
    /// and a voice over it comes through whole.
    #[test]
    fn the_loudspeakers_echo_is_silent_to_the_engine() {
        let theirs = talking(voice_loud(8.0), 1.0);
        // The room hands it to the microphone 100 ms later, much quieter.
        let mut mine = vec![0.0; theirs.len()];
        for i in RATE / 10..mine.len() {
            mine[i] = theirs[i - RATE / 10] * 0.2;
        }
        let own = voice(MINE, 8.0);
        let words = [seconds(0.0, 0.2), seconds(5.2, 5.6), seconds(6.3, 6.7)];
        for w in &words {
            mine[w.clone()].copy_from_slice(&own[w.clone()]);
        }
        let got = engine_gets(theirs, mine.clone());
        for w in &words {
            untouched(&got, &mine, w.clone());
        }
        // The gate may stay open for half a second after the voice.
        let echo_alone = [seconds(4.0, 5.2), seconds(6.1, 6.3), seconds(7.2, 8.0)];
        for range in echo_alone {
            assert!(mine[range.clone()].iter().any(|v| *v != 0.0), "no echo to leave out in {range:?}");
            let heard = got[range.clone()].iter().filter(|v| **v != 0.0).count();
            assert_eq!(heard, 0, "samples of echo in {range:?}");
        }
    }

    /// With headphones the microphone hears none of them: both talking at the
    /// same time changes nothing, however softly the person speaks.
    #[test]
    fn without_an_echo_the_engine_gets_the_microphone_as_it_is() {
        let theirs = talking(voice_loud(12.0), 1.0);
        let own = voice(MINE, 12.0);
        // Half a second of talk in every 0.7, out of step with theirs; after 2
        // seconds every other one softly.
        let mine: Vec<f32> = own
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let (nth, at) = (i / 33_600, i % 33_600);
                let soft = i >= 2 * RATE && nth % 2 == 1;
                if at >= 24_000 { 0.0 } else if soft { v * 0.1 } else { *v }
            })
            .collect();
        let got = engine_gets(theirs, mine.clone());
        untouched(&got, &mine, 0..mine.len());
    }

    /// No echo has been heard in this session (headphones): short answers that
    /// are part of the question stay.
    #[test]
    fn my_short_answers_stay_without_an_echo() {
        let mut lines = vec![];
        let turns = [("這樣做對不對", "對"), ("好的那我們繼續", "好的"), ("你有沒有經驗", "有"), ("do you know Rust", "no")];
        for (i, (question, answer)) in turns.into_iter().enumerate() {
            let a = 0.3 + 1.3 * i as f64;
            lines.push(said(THEIRS, ZH, a + 1.0, question, a, a + 1.0));
            lines.push(said(MINE, ZH, a + 1.1, answer, a + 0.4, a + 0.9));
        }
        lines.push(said(MINE, ZH, 6.0, "完", 5.6, 5.9));
        let engine = fake(script(lines));
        let mut r = run(&engine, 7.0);
        r.until_final("完");
        let got = r.stop();
        assert_eq!(texts(&got, MINE), ["對", "好的", "有", "no", "完"], "{got:?}");
    }

    /// With an echo heard, a few words of theirs that slip through are dropped,
    /// by whole words: "no" is not in "know".
    #[test]
    fn short_echoes_are_left_out_once_there_is_an_echo() {
        let (theirs, mine) = through_loudspeakers(7.5, &[(0.0, 0.2)]);
        let engine = fake(script(vec![
            said(THEIRS, ZH, 2.1, "請談談你怎麼處理模型的幻覺", 0.5, 2.0),
            said(MINE, ZH, 2.2, "請談談你怎麼處理模型的幻覺", 0.6, 2.1),
            said(THEIRS, ZH, 4.1, "好的那我們繼續", 3.0, 4.0),
            said(MINE, ZH, 4.2, "好的", 3.3, 3.9),
            said(THEIRS, ZH, 5.6, "do you know Rust", 4.5, 5.5),
            said(MINE, ZH, 5.7, "no", 4.8, 5.3),
            said(MINE, ZH, 6.8, "完", 6.2, 6.6),
        ]));
        let mut r = begin(Input::Samples { theirs, mine, realtime: true }, engine.clone());
        r.until_final("完");
        let got = r.stop();
        assert_eq!(texts(&got, MINE), ["no", "完"], "{got:?}");
    }

    const ASKED: [(&str, &str); 4] = [
        ("Have you used Kubernetes?", "I have used"),
        ("I do agree", "I do not agree"),
        ("We can do it", "We cannot do it"),
        ("You are ready", "Are you ready"),
    ];

    /// Theirs and mine at the same time, one pair after the other from `a`.
    fn pairs(a: f64, turns: &[(&str, &str)], lines: &mut Vec<Line>) {
        for (i, (theirs, mine)) in turns.iter().enumerate() {
            let a = a + 1.2 * i as f64;
            lines.push(said(THEIRS, ZH, a + 1.0, theirs, a, a + 1.0));
            lines.push(said(MINE, ZH, a + 1.1, mine, a + 0.1, a + 0.95));
        }
    }

    /// What of mine comes through when these turns are said.
    fn mine_of(mut lines: Vec<Line>, secs: f64) -> Vec<String> {
        lines.push(said(MINE, ZH, secs - 0.5, "完", secs - 0.9, secs - 0.6));
        let engine = fake(script(lines));
        let mut r = run(&engine, secs);
        r.until_final("完");
        let got = r.stop();
        texts(&got, MINE)
    }

    /// Words in another order, or with one that changes the meaning, are an
    /// answer, with headphones.
    #[test]
    fn an_answer_in_their_words_is_kept() {
        let mut lines = vec![];
        pairs(0.3, &ASKED, &mut lines);
        pairs(5.1, &[("have you used Kubernetes", "Kubernetes")], &mut lines);
        assert_eq!(mine_of(lines, 7.5), ["I have used", "I do not agree", "We cannot do it", "Are you ready", "Kubernetes", "完"]);
    }

    /// Also when the loudspeakers have been found to get to the microphone.
    /// Then one long word said exactly is an echo, and so is a long sentence
    /// with a word or two heard differently.
    #[test]
    fn an_answer_in_their_words_is_kept_with_an_echo_too() {
        let mut lines = vec![];
        let echo = "請談談你怎麼處理模型的幻覺";
        pairs(0.3, &[(echo, echo)], &mut lines);
        pairs(1.5, &ASKED, &mut lines);
        let long = ("so how would you handle the retries in your payment service", "so how would you handle the retry in your payment service");
        pairs(6.3, &[("have you used Kubernetes", "Kubernetes"), long, ("那下一題請介紹成本優化", "那下一題請介召成本優化")], &mut lines);
        assert_eq!(mine_of(lines, 11.0), ["I have used", "I do not agree", "We cannot do it", "Are you ready", "完"]);
    }

    /// Once an echo was found, a small word more or less is how it was heard.
    /// A "not", or a word that says something, is the person's own.
    #[test]
    fn a_small_word_more_or_less_is_still_an_echo() {
        let echo = "請談談你怎麼處理模型的幻覺";
        let with = "how would you handle the retries in our payment service";
        let without = "how would you handle retries in our payment service";
        let ship = "we can ship the new model to them this week";
        let turns = [
            (echo, echo),
            (echo, "請談談你怎麼處理模型幻覺"),
            ("請談談你怎麼處理模型幻覺", echo),
            (without, with),
            (with, without),
            ("我們已經把這個模型上線給客戶", "我們已經把這個模型上線給客戶了"),
            ("我們下週會把模型上線給客戶", "我們下週不會把模型上線給客戶"),
            (echo, "請談談你怎麼處理模型的偏見幻覺"),
            (ship, "we can not ship the new model to them this week"),
            (ship, "we can ship the new pricing model to them this week"),
        ];
        let mut lines = vec![];
        pairs(0.3, &turns, &mut lines);
        let own: Vec<_> = turns[6..].iter().map(|t| t.1).chain(["完"]).collect();
        assert_eq!(mine_of(lines, 14.0), own);
    }

    /// The loudspeakers found by their sound alone, with no sentence to tell.
    #[test]
    fn an_echo_found_by_sound_alone_leaves_out_short_echoes() {
        let (theirs, mine) = through_loudspeakers(8.0, &[(0.0, 0.2)]);
        let engine = fake(script(vec![
            said(THEIRS, ZH, 6.1, "好的那我們繼續", 5.0, 6.0),
            said(MINE, ZH, 6.2, "好的", 5.2, 5.9),
            said(MINE, ZH, 7.5, "完", 7.0, 7.4),
        ]));
        let mut r = begin(Input::Samples { theirs, mine, realtime: true }, engine.clone());
        r.until_final("完");
        let got = r.stop();
        assert_eq!(texts(&got, MINE), ["完"], "{got:?}");
    }

    /// Loudspeakers first, then headphones: after a few seconds of both talking
    /// nothing is silenced any more, and a few words of theirs may be said.
    #[test]
    fn after_putting_on_headphones_nothing_is_left_out() {
        let theirs = talking(voice_loud(17.0), 1.0);
        let own = voice(MINE, 17.0);
        // The echo until 8 s; from then on the person's own talk, out of step
        // with theirs and softer than the echo's measure would let through.
        let mine: Vec<f32> = (0..theirs.len())
            .map(|i| {
                if i < RATE / 5 {
                    own[i]
                } else if i < 8 * RATE {
                    theirs[i] * 0.2
                } else if i % 33_600 < 24_000 {
                    own[i] * 0.04
                } else {
                    0.0
                }
            })
            .collect();
        let engine = fake(Script {
            keeps_sound: true,
            lines: vec![
                said(THEIRS, ZH, 15.1, "好的那我們繼續", 14.0, 15.0),
                said(MINE, ZH, 15.2, "好的", 14.2, 14.9),
                said(MINE, ZH, 16.5, "完", 16.0, 16.4),
            ],
            ..Script::default()
        });
        let mut r = begin(Input::Samples { theirs, mine: mine.clone(), realtime: true }, engine.clone());
        r.until_final("完");
        let got = r.stop();
        let heard = engine.sound(MINE);
        let echo = seconds(5.0, 8.0);
        assert!(heard[echo].iter().all(|v| *v == 0.0), "the echo was never left out: nothing to get over");
        untouched(&heard, &mine, seconds(13.0, 16.0));
        assert_eq!(texts(&got, MINE), ["好的", "完"], "{got:?}");
    }

    #[test]
    fn my_own_words_stay() {
        let engine = fake(script(vec![
            // Saying their words back, after them.
            said(THEIRS, ZH, 1.6, "你用過 Kubernetes 嗎", 0.2, 1.5),
            said(MINE, ZH, 2.8, "你用過 Kubernetes 嗎", 1.9, 2.7),
            // And before them.
            said(MINE, ZH, 3.8, "成本要怎麼算", 3.0, 3.7),
            said(THEIRS, ZH, 5.2, "成本要怎麼算", 4.2, 5.0),
            // Something else at the same time.
            said(THEIRS, ZH, 6.6, "好的請繼續說", 5.5, 6.5),
            said(MINE, ZH, 6.6, "我想先補充一點背景", 5.5, 6.5),
            said(MINE, ZH, 7.2, "完", 6.8, 7.1),
        ]));
        let mut r = run(&engine, 9.0);
        r.until_final("完");
        let got = r.stop();
        assert_eq!(texts(&got, MINE), ["你用過 Kubernetes 嗎", "成本要怎麼算", "我想先補充一點背景", "完"]);
        assert_eq!(texts(&got, THEIRS).len(), 3);
    }
}

/// Mac 特有的 API 只能出現在 `src/mac/`.
mod 介面_跨平台 {
    /// Names that only build on a Mac (or not on Windows).
    const IN_CODE: &[&str] = &[
        "objc", "core_foundation", "core_audio", "core_media", "core_graphics", "screen_capture", "dispatch2", "block2", "libc::",
        "std::os::macos", "std::os::unix", "std::os::fd", "#[link(", "AudioToolbox", "AVFoundation",
    ];
    const CRATES: &[&str] = &["objc", "core-", "coreaudio", "screencapturekit", "screen-capture", "dispatch", "block2", "libc", "mach", "apple", "cocoa", "metal"];

    fn code_that_is_mac_only(code: &str) -> Vec<&str> {
        code.lines().map(|l| l.split("//").next().unwrap()).filter(|l| IN_CODE.iter().any(|w| l.contains(w))).collect()
    }

    /// Mac crates in a manifest outside a section for a target that isn't
    /// Windows.
    fn mac_crates_for_all(manifest: &str) -> Vec<String> {
        let mut section = String::new();
        let mut found = vec![];
        for l in manifest.lines().map(|l| l.split('#').next().unwrap().trim()) {
            let name = if l.starts_with('[') {
                section = l.trim_matches(['[', ']']).to_string();
                // `[dependencies.name]`
                section.rsplit_once("dependencies.").map(|s| s.1)
            } else {
                section.ends_with("dependencies").then(|| l.split(['=', '.', ' ']).next().unwrap())
            };
            let macs = section.starts_with("target.") && ["macos", "apple"].iter().any(|t| section.contains(t)) && !section.contains("not(");
            if let Some(n) = name.map(|n| n.trim_matches('"'))
                && !macs
                && CRATES.iter().any(|c| n.starts_with(c))
            {
                found.push(n.to_string());
            }
        }
        found
    }

    #[test]
    fn only_src_mac_is_mac_only() {
        fn walk(dir: &std::path::Path, mac: &std::path::Path) {
            for e in std::fs::read_dir(dir).unwrap() {
                let p = e.unwrap().path();
                if p == mac {
                    continue;
                }
                if p.is_dir() {
                    walk(&p, mac);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let code = std::fs::read_to_string(&p).unwrap();
                    let found = code_that_is_mac_only(&code);
                    assert!(found.is_empty(), "{}: {found:?}", p.display());
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        walk(&root.join("src"), &root.join("src").join("mac"));
        let manifest = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
        assert_eq!(mac_crates_for_all(&manifest), Vec::<String>::new());
    }

    #[test]
    fn the_check_finds_them() {
        assert_eq!(code_that_is_mac_only("use objc2::rc::Retained;\n// objc is fine here\nuse std::sync::Arc;").len(), 1);
        let manifest = "[dependencies]\nanyhow = \"1\"\nobjc2 = \"0.6\"\n[dependencies.core-foundation]\nversion = \"1\"\n\
            [target.'cfg(target_os = \"macos\")'.dependencies]\nblock2 = \"0.6\"\n\
            [target.'cfg(windows)'.dependencies]\nlibc = \"0.2\"\n\
            [dev-dependencies]\ndispatch2 = \"0.3\"\n";
        assert_eq!(mac_crates_for_all(manifest), ["objc2", "core-foundation", "libc", "dispatch2"]);
    }
}
