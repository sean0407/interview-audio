//! What the contract tests can't see: engines that misbehave.

use super::*;
use crate::Heard;
use crate::Hearing;
use crate::engine::{Fake, Line, Model, Script, What, fake, voice};

#[derive(Clone, Copy, PartialEq)]
enum Odd {
    None,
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

/// The first language turns out not to be had, but the other one is on its way.
#[test]
fn the_other_language_takes_over_from_a_broken_first_one() {
    for works in [true, false] {
        let zh = Model { ready_after: Duration::from_millis(300), broken: Some(Why::NoModel), ..Model::default() };
        let en = Model { ready_after: Duration::from_millis(900), broken: (!works).then_some(Why::NoModel), ..Model::default() };
        let input = Input::Samples { theirs: vec![], mine: vec![], realtime: true };
        let s = Session::start(input, Lang::ZhTw, fake(Script { zh, en, ..Script::default() })).unwrap();
        s.set_lang(Lang::EnUs);
        let got = events(s, 1.6);
        let count = |f: fn(&Event) -> bool| got.iter().filter(|e| f(e)).count();
        let (langs, failures) = (count(|e| matches!(e, Event::Lang { .. })), count(|e| matches!(e, Event::LangFailed { .. })));
        let lost = count(|e| matches!(e, Event::Lost { .. }));
        assert_eq!((langs, failures, lost), if works { (2, 0, 0) } else { (0, 2, 2) }, "{got:?}");
    }
}

#[test]
fn back_to_the_first_language_before_it_is_ready_opens_nothing_again() {
    let slow = Model { ready_after: Duration::from_millis(900), ..Model::default() };
    let engine = fake(Script { zh: slow.clone(), en: slow, ..Script::default() });
    let input = Input::Samples { theirs: vec![], mine: vec![], realtime: true };
    let s = Session::start(input, Lang::ZhTw, engine.clone()).unwrap();
    s.set_lang(Lang::EnUs);
    sleep(Duration::from_millis(300));
    s.set_lang(Lang::ZhTw);
    let got = events(s, 1.5);
    assert_eq!(engine.opens(), 4, "each language once a side");
    let answers: Vec<_> = got.iter().filter(|e| matches!(e, Event::Lang { .. } | Event::LangFailed { .. })).collect();
    assert!(answers.len() == 2 && answers.iter().all(|e| matches!(e, Event::Lang { lang: Lang::ZhTw, .. })), "{got:?}");
    assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).count(), 2, "{got:?}");
}

/// Its partial still waited to be compared: nothing was sent, nothing to clear.
#[test]
fn a_blank_final_takes_its_waiting_partial_along() {
    let partial = Line { what: What::Partial("呃".into(), Span { start: 0.3, end: 0.9 }), ..mine(1.0, "", 0.0, 0.0) };
    let s = begin(Odd::None, vec![partial, mine(1.3, " ", 0.3, 1.2)]);
    let got = events(s, 3.0);
    assert!(!got.iter().any(|e| matches!(e, Event::Partial { .. } | Event::Final { .. })), "{got:?}");
}

#[test]
fn answers_are_kept_but_not_without_end() {
    let out = Outbox::default();
    let answer = Event::LangFailed { speaker: Speaker::Mine, lang: Lang::EnUs };
    let word = |i| Event::Final { speaker: Speaker::Mine, text: format!("{i}"), span: Span { start: 0.0, end: 0.0 } };
    out.send(answer.clone());
    (0..20_000).for_each(|i| out.send(word(i)));
    (0..20_000).for_each(|_| out.send(answer.clone()));
    out.send(Event::Lost { speaker: Speaker::Mine, why: Why::NoDevice });
    out.send(Event::Stopped);
    let (to, from) = channel();
    let (tx, rx) = sync_channel(20_000);
    std::thread::spawn(move || {
        out.pump(tx);
        let _ = to.send(());
    });
    from.recv_timeout(Duration::from_secs(5)).expect("it ends");
    let got: Vec<_> = rx.iter().collect();
    assert!(got.len() <= 10_000, "{}", got.len());
    assert!(matches!(got[got.len() - 2..], [Event::Lost { .. }, Event::Stopped]));
}

#[test]
fn what_is_not_there_yet_says_so() {
    let engine = fake(Script::default());
    for input in [Input::Call { mic: None }, Input::Room { mic: None }] {
        assert!(Session::start(input, Lang::ZhTw, engine.clone()).is_err());
    }
    assert_eq!(engine.opens(), 0);
}
