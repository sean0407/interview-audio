//! What the contract tests can't see: engines that misbehave.

use super::*;
use crate::Heard;
use crate::Hearing;
use crate::engine::{Fake, Line, Model, Script, What, fake, voice};

#[derive(Clone, Copy, PartialEq)]
enum Odd {
    /// The first `open` never returns (as far as the test lasts).
    Opens,
    /// `poll` panics for the computer's side.
    Panics,
    /// `finish` takes long for the computer's side.
    Finishes,
    /// `push` waits for the computer's side, though it mustn't.
    Pushes,
}

/// The stand-in engine, but one side does something odd.
struct Engines(Arc<Fake>, Odd, Mutex<usize>);

struct Ear(Box<dyn Hearing>, Odd, bool);

impl Engine for Engines {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        let n = std::mem::replace(&mut *lock(&self.2), 1);
        if self.1 == Odd::Opens && n == 0 {
            sleep(Duration::from_secs(20));
        }
        Ok(Box::new(Ear(self.0.open(lang)?, self.1, false)))
    }
}

impl Hearing for Ear {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.2 |= samples.iter().any(|v| *v > 0.0 && *v < 0.05);
        if self.2 && self.1 == Odd::Pushes {
            sleep(Duration::from_secs(20));
        }
        self.0.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        assert!(!(self.2 && self.1 == Odd::Panics), "on purpose");
        self.0.poll()
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        if self.2 && self.1 == Odd::Finishes {
            sleep(Duration::from_secs(4));
        }
        self.0.finish()
    }
}

fn mine(at: f64, text: &str, start: f64, end: f64) -> Line {
    Line { speaker: Speaker::Mine, lang: Lang::ZhTw, at, what: What::Final(text.into(), Span { start, end }) }
}

fn begin(odd: Odd, lines: Vec<Line>) -> Session {
    let engine = Engines(fake(Script { lines, ..Script::default() }), odd, Mutex::new(0));
    let input = Input::Samples { theirs: voice(Speaker::Theirs, 60.0), mine: voice(Speaker::Mine, 60.0), realtime: true };
    Session::start(input, Lang::ZhTw, Arc::new(engine)).unwrap()
}

fn text(got: &[Event], text: &str) -> bool {
    got.iter().any(|e| matches!(e, Event::Final { text: t, .. } if t == text))
}

/// The events for `secs`, and the last ones.
fn events(s: Session, secs: f64) -> Vec<Event> {
    let until = Instant::now() + Duration::from_secs_f64(secs);
    let mut got = vec![];
    while let Ok(e) = s.events().recv_timeout(until.saturating_duration_since(Instant::now())) {
        got.push(e);
    }
    let t = Instant::now();
    got.extend(s.stop());
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    assert_eq!(got.last(), Some(&Event::Stopped));
    got
}

#[test]
fn an_engine_that_panics_loses_one_side() {
    let got = events(begin(Odd::Panics, vec![mine(1.0, "還在", 0.5, 0.9)]), 2.5);
    assert!(got.iter().any(|e| matches!(e, Event::Lost { speaker: Speaker::Theirs, .. })) && text(&got, "還在"), "{got:?}");
}

#[test]
fn a_side_that_hangs_while_opening_holds_nothing_up() {
    let t = Instant::now();
    let s = begin(Odd::Opens, vec![]);
    assert!(t.elapsed() < Duration::from_secs(3));
    let got = events(s, 0.5);
    assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).count(), 1, "{got:?}");
}

#[test]
fn a_side_that_waits_in_push_is_lost_and_the_other_goes_on() {
    let got = events(begin(Odd::Pushes, vec![mine(11.5, "還在", 11.0, 11.4)]), 13.0);
    assert!(got.iter().any(|e| matches!(e, Event::Lost { speaker: Speaker::Theirs, .. })) && text(&got, "還在"), "{got:?}");
}

/// The microphone's last words wait to be compared, but not for too long.
#[test]
fn the_last_words_come_though_the_other_side_is_stuck() {
    let got = events(begin(Odd::Finishes, vec![mine(f64::INFINITY, "最後", 0.5, 0.9)]), 1.2);
    assert!(text(&got, "最後"), "{got:?}");
}

#[test]
fn what_was_said_before_the_model_was_ready_is_heard() {
    for realtime in [true, false] {
        // More than is kept, unless the sound can wait.
        let secs = if realtime { 4.0 } else { 40.0 };
        let model = Model { ready_after: Duration::from_millis(1500), ..Model::default() };
        let engine = fake(Script { zh: model, lines: vec![mine(1.0, "早說的", 0.2, 0.9)], ..Script::default() });
        let input = Input::Samples { theirs: vec![], mine: voice(Speaker::Mine, secs), realtime };
        let got = events(Session::start(input, Lang::ZhTw, engine).unwrap(), 2.5);
        let Some(Event::Final { span, .. }) = got.iter().find(|e| matches!(e, Event::Final { .. })) else { panic!("{got:?}") };
        assert!((span.start - 0.2).abs() < 0.01 && (span.end - 0.9).abs() < 0.01, "{span:?}");
    }
}

#[test]
fn a_language_asked_for_before_the_first_is_ready() {
    let never = Model { ready_after: Duration::from_secs(3600), ..Model::default() };
    for refuses in [vec![], (0..9).collect()] {
        let works = refuses.is_empty();
        let engine = fake(Script { zh: if works { never.clone() } else { Model { ready_after: Duration::from_millis(500), ..Model::default() } }, en: Model { refuses, ..Model::default() }, ..Script::default() });
        let input = Input::Samples { theirs: vec![], mine: vec![], realtime: true };
        let s = Session::start(input, Lang::ZhTw, engine).unwrap();
        s.set_lang(Lang::EnUs);
        let got = events(s, 1.5);
        assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).count(), 2, "{got:?}");
        assert_eq!(got.iter().filter(|e| matches!(e, Event::Lang { .. })).count(), if works { 2 } else { 0 }, "{got:?}");
        assert!(!got.iter().any(|e| matches!(e, Event::Lost { .. })), "{got:?}");
    }
}

#[test]
fn what_is_not_there_yet_says_so() {
    let engine = fake(Script::default());
    for input in [Input::Call { mic: None }, Input::Room { mic: None }] {
        assert!(Session::start(input, Lang::ZhTw, engine.clone()).is_err());
    }
    assert_eq!(engine.opens(), 0);
}
