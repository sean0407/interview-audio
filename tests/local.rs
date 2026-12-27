//! src/local.rs with made-up models, one for each kind there is: one that
//! writes while it hears, and one that only takes whole sentences. No model,
//! no download, on any computer. The real one is in tests/x_asr.rs.

mod hearing;
#[path = "../src/local.rs"]
mod local;

use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use anyhow::bail;
use hearing::{hearing_contract, hearing_keeps_a_backlog};
use interview_audio::{Engine, Event, Heard, Hearing, Input, Lang, Result, Session, Span, Speaker, Why};
use local::{Local, Model, Stream, Words};

const ZH: Lang = Lang::ZhTw;
const EN: Lang = Lang::EnUs;
const RATE: f64 = 48000.0;
/// So much silence ends a sentence.
const PAUSE: f64 = 0.6;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Says what it has so far with every piece.
    Streams,
    /// Says nothing before the sentence is over.
    Whole,
}

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    Error,
    Panic,
    /// Takes so long for every piece.
    Slow(Duration),
}

struct Made {
    kind: Kind,
    fault: Fault,
    /// Streams that are still there hold this.
    alive: Arc<()>,
}

impl Model for Made {
    fn stream(&self, lang: Lang) -> Result<Box<dyn Stream>> {
        Ok(Box::new(MadeStream { kind: self.kind, fault: self.fault, lang, at: 0, talk: None, _alive: self.alive.clone() }))
    }
}

struct MadeStream {
    kind: Kind,
    fault: Fault,
    lang: Lang,
    /// Samples so far.
    at: usize,
    /// The sentence it is in: from, to, how loud.
    talk: Option<(f64, f64, f32)>,
    _alive: Arc<()>,
}

impl MadeStream {
    /// The words tell the language, whose voice it was and where it began.
    fn words(&self, settled: bool) -> Option<Words> {
        self.talk.map(|(start, end, level)| {
            let text = match (self.lang, level > 0.15) {
                (Lang::ZhTw, true) => format!("請你介紹第{start:.0}個專案"),
                (Lang::ZhTw, false) => format!("我負責後端和資料庫{start:.0}"),
                (Lang::EnUs, true) => format!("tell me about project {start:.0}"),
                (Lang::EnUs, false) => format!("my part was the database {start:.0}"),
            };
            Words { text, span: Span { start, end }, settled }
        })
    }
}

impl Stream for MadeStream {
    fn hear(&mut self, samples: &[f32]) -> Result<Vec<Words>> {
        match self.fault {
            Fault::None => {}
            Fault::Error => bail!("out of memory"),
            Fault::Panic => panic!("as asked for"),
            Fault::Slow(time) => std::thread::sleep(time),
        }
        let mut said = vec![];
        for part in samples.chunks(480) {
            let (from, to) = (self.at as f64 / RATE, (self.at + part.len()) as f64 / RATE);
            self.at += part.len();
            let level = part.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            if level > 0.01 {
                let (start, _, l) = self.talk.unwrap_or((from, to, level));
                self.talk = Some((start, to, l));
            } else if self.talk.is_some_and(|t| to - t.1 >= PAUSE) {
                said.extend(self.words(true));
                self.talk = None;
            }
        }
        if self.kind == Kind::Streams {
            said.extend(self.words(false));
        }
        Ok(said)
    }

    fn end(&mut self) -> Result<Vec<Words>> {
        Ok(self.words(true).into_iter().collect())
    }
}

fn made(kind: Kind, fault: Fault) -> Arc<Local> {
    Local::new(false, move || Ok(Arc::new(Made { kind, fault, alive: Arc::new(()) })))
}

/// `secs` of silence with talk at these seconds.
fn sound(secs: f64, talk: &[(f64, f64)], level: f32) -> Vec<f32> {
    let is_talk = |t: f64| talk.iter().any(|(a, b)| (*a..*b).contains(&t));
    (0..(secs * RATE) as usize).map(|i| if is_talk(i as f64 / RATE) { level * if i % 200 < 100 { 1.0 } else { -1.0 } } else { 0.0 }).collect()
}

fn until(h: &mut dyn Hearing, what: impl Fn(&Heard) -> bool) -> Vec<Heard> {
    let (mut heard, t) = (vec![], Instant::now());
    while !heard.iter().any(&what) {
        assert!(t.elapsed() < Duration::from_secs(10), "didn't come: {heard:?}");
        heard.extend(h.poll());
        std::thread::sleep(Duration::from_millis(5));
    }
    heard
}

// ---- what every engine has to do ----

#[test]
fn one_that_streams_keeps_to_the_contract() {
    hearing_contract(made(Kind::Streams, Fault::None));
}

#[test]
fn one_that_takes_whole_sentences_keeps_to_the_contract() {
    hearing_contract(made(Kind::Whole, Fault::None));
}

#[test]
fn both_keep_a_backlog() {
    let talk: Vec<(f64, f64)> = (0..12).map(|i| (i as f64 * 10.0 + 1.0, i as f64 * 10.0 + 7.0)).collect();
    for kind in [Kind::Streams, Kind::Whole] {
        hearing_keeps_a_backlog(made(kind, Fault::None), ZH, &sound(120.0, &talk, 0.2));
    }
}

// ---- its own ----

#[test]
fn words_come_while_they_are_said_and_are_settled_once() {
    let mut h = made(Kind::Streams, Fault::None).open(ZH).unwrap();
    h.push(&sound(5.0, &[(1.0, 3.0)], 0.2)).unwrap();
    let heard = until(&mut *h, |h| matches!(h, Heard::Final(..)));
    assert_eq!(heard[0], Heard::Ready);
    assert!(matches!(&heard[1], Heard::Partial(t, s) if t == "請你介紹第1個專案" && s.start == 1.0), "{heard:?}");
    let finals = [heard, h.finish()].concat().into_iter().filter(|h| matches!(h, Heard::Final(..))).count();
    assert_eq!(finals, 1);
}

#[test]
fn the_last_words_come_at_the_end() {
    for kind in [Kind::Streams, Kind::Whole] {
        let mut h = made(kind, Fault::None).open(EN).unwrap();
        h.push(&sound(3.0, &[(1.0, 3.0)], 0.2)).unwrap();
        let heard = h.finish();
        assert!(matches!(heard.last(), Some(Heard::Final(t, s)) if t == "tell me about project 1" && (s.end - 3.0).abs() < 0.02), "{heard:?}");
    }
}

/// It takes much memory: one for both sides and both languages.
#[test]
fn the_model_is_loaded_once() {
    let loads = Arc::new(AtomicUsize::new(0));
    let count = loads.clone();
    let engine = Local::new(false, move || {
        count.fetch_add(1, SeqCst);
        std::thread::sleep(Duration::from_secs(2));
        Ok(Arc::new(Made { kind: Kind::Streams, fault: Fault::None, alive: Arc::new(()) }))
    });
    let t = Instant::now();
    let mut ears: Vec<_> = [ZH, ZH, EN].map(|l| engine.open(l).unwrap()).into();
    assert!(t.elapsed() < Duration::from_secs(1), "open waited");
    ears.iter_mut().for_each(|h| drop(until(&mut **h, |h| *h == Heard::Ready)));
    assert_eq!(loads.load(SeqCst), 1);
}

#[test]
fn a_missing_model_is_told_and_looked_for_again() {
    let tries = AtomicUsize::new(0);
    let engine = Local::new(false, move || match tries.fetch_add(1, SeqCst) {
        0 => Err(Why::NoModel),
        _ => Ok(Arc::new(Made { kind: Kind::Streams, fault: Fault::None, alive: Arc::new(()) })),
    });
    assert_eq!(until(&mut *engine.open(ZH).unwrap(), |h| matches!(h, Heard::Failed(_))), [Heard::Failed(Why::NoModel)]);
    until(&mut *engine.open(ZH).unwrap(), |h| *h == Heard::Ready);
}

#[test]
fn a_model_that_fails_or_breaks_is_told() {
    for (fault, why) in [(Fault::Error, "out of memory"), (Fault::Panic, "broke down")] {
        let mut h = made(Kind::Streams, fault).open(ZH).unwrap();
        h.push(&[0.0; 4800]).unwrap();
        let heard = until(&mut *h, |h| matches!(h, Heard::Failed(_)));
        assert!(matches!(heard.last(), Some(Heard::Failed(Why::Failed(w))) if w.contains(why)), "{heard:?}");
        let t = Instant::now();
        while h.push(&[0.0; 4800]).is_ok() {
            assert!(t.elapsed() < Duration::from_secs(5), "it still takes sound");
        }
    }
}

/// Sound that it didn't get to isn't silence.
#[test]
fn one_too_slow_for_the_end_is_told() {
    let mut h = made(Kind::Streams, Fault::Slow(Duration::from_millis(500))).open(ZH).unwrap();
    h.push(&sound(10.0, &[(0.0, 10.0)], 0.2)).unwrap();
    let t = Instant::now();
    let heard = h.finish();
    assert!(t.elapsed() < Duration::from_secs(5), "finish took {:?}", t.elapsed());
    assert!(matches!(&heard[heard.len() - 2..], [Heard::Final(..), Heard::Failed(Why::Failed(w))] if w.contains("too long")), "{heard:?}");
}

#[test]
fn one_that_doesnt_keep_up_is_told() {
    let mut h = made(Kind::Streams, Fault::Slow(Duration::from_secs(1))).open(ZH).unwrap();
    let ten_seconds = vec![0.0; 480_000];
    let taken = (0..100).take_while(|_| h.push(&ten_seconds).is_ok()).count();
    assert!((12..=19).contains(&taken), "{taken} times 10 seconds");
}

/// It can't be interrupted, but ends after the piece it is at.
#[test]
fn dropped_it_lets_go_of_everything() {
    let alive = Arc::new(());
    let left: Weak<()> = Arc::downgrade(&alive);
    let engine = Local::new(false, {
        let alive = alive.clone();
        move || Ok(Arc::new(Made { kind: Kind::Streams, fault: Fault::Slow(Duration::from_millis(300)), alive: alive.clone() }))
    });
    let mut h = engine.open(ZH).unwrap();
    until(&mut *h, |h| *h == Heard::Ready);
    let before = left.strong_count();
    h.push(&sound(60.0, &[(0.0, 60.0)], 0.2)).unwrap();
    let t = Instant::now();
    drop(h);
    assert!(t.elapsed() < Duration::from_secs(1), "dropping took {:?}", t.elapsed());
    while left.strong_count() >= before {
        assert!(t.elapsed() < Duration::from_secs(3), "its stream is still there");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ---- in a session, as an app uses it ----

fn finals(events: &[Event], who: Speaker) -> Vec<(String, f64)> {
    let of = |e: &Event| match e {
        Event::Final { speaker, text, span } if *speaker == who => Some((text.clone(), span.start.round())),
        _ => None,
    };
    events.iter().filter_map(of).collect()
}

#[test]
fn a_session_hears_both_sides() {
    for kind in [Kind::Streams, Kind::Whole] {
        let input = Input::Samples { theirs: sound(12.0, &[(1.0, 4.0)], 0.2), mine: sound(12.0, &[(6.0, 9.0)], 0.1), realtime: false };
        let session = Session::start(input, ZH, made(kind, Fault::None)).unwrap();
        let (mut events, t) = (vec![], Instant::now());
        while finals(&events, Speaker::Mine).is_empty() || finals(&events, Speaker::Theirs).is_empty() {
            assert!(t.elapsed() < Duration::from_secs(15), "{events:?}");
            events.extend(session.events().recv_timeout(Duration::from_millis(100)));
        }
        events.extend(session.stop());
        assert_eq!(finals(&events, Speaker::Theirs), [("請你介紹第1個專案".to_string(), 1.0)]);
        assert_eq!(finals(&events, Speaker::Mine), [("我負責後端和資料庫6".to_string(), 6.0)]);
        assert!(!events.iter().any(|e| matches!(e, Event::Lost { .. })), "{events:?}");
        assert_eq!(events.last(), Some(&Event::Stopped));
    }
}

/// The new language takes over, with what was said just before heard again.
#[test]
fn a_session_changes_the_language() {
    for kind in [Kind::Streams, Kind::Whole] {
        let input = Input::Samples { theirs: sound(12.0, &[(1.0, 2.5), (7.0, 8.5)], 0.2), mine: vec![0.0; 576_000], realtime: true };
        let session = Session::start(input, ZH, made(kind, Fault::None)).unwrap();
        let (mut events, t, mut asked) = (vec![], Instant::now(), false);
        while !finals(&events, Speaker::Theirs).iter().any(|f| f.0 == "tell me about project 7" || f.1 == 7.0) {
            assert!(t.elapsed() < Duration::from_secs(20), "{events:?}");
            if !asked && !finals(&events, Speaker::Theirs).is_empty() {
                asked = true;
                session.set_lang(EN);
            }
            events.extend(session.events().recv_timeout(Duration::from_millis(100)));
        }
        events.extend(session.stop());
        let from = events.iter().find_map(|e| match e {
            Event::Lang { speaker: Speaker::Theirs, lang: EN, from } => Some(*from),
            _ => None,
        });
        assert!(from.is_some_and(|f| f <= 1.01), "the last words are heard again: {events:?}");
        let english = finals(&events, Speaker::Theirs).into_iter().filter(|f| f.0.starts_with("tell")).map(|f| f.1).collect::<Vec<_>>();
        assert_eq!(english, [1.0, 7.0], "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::Lost { .. } | Event::LangFailed { .. })), "{events:?}");
    }
}

#[test]
fn a_session_without_a_model_doesnt_start() {
    let input = Input::Samples { theirs: vec![0.0; 48000], mine: vec![0.0; 48000], realtime: false };
    match Session::start(input, ZH, Local::new(false, || Err(Why::NoModel))) {
        Err(_) => {}
        Ok(session) => {
            let events = session.stop();
            assert_eq!(events.iter().filter(|e| matches!(e, Event::Lost { why: Why::NoModel, .. })).count(), 2, "{events:?}");
        }
    }
}

/// Then the microphone waits less for an echo: only a model that is known to
/// never take a word back may say so.
#[test]
fn whether_words_stay_is_said_by_who_makes_it() {
    for words_stay in [false, true] {
        assert_eq!(Local::new(words_stay, || Err(Why::NoModel)).words_stay(), words_stay);
    }
}
