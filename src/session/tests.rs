//! What the contract tests can't see: engines that misbehave.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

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
    /// `finish` never returns, for either.
    Sticks,
    /// Chinese panics once English hears something.
    Breaks,
    /// English says nothing until the test lets it.
    Waits,
    /// Chinese says nothing, not even `Ready`, until the test lets it.
    Loads,
    /// Chinese isn't ready before English is opened for both sides, nor English
    /// before that has failed.
    Fails,
    /// Chinese takes so many seconds to write down what it hears.
    Lags(u64),
    /// `push` waits for the computer's side, though it mustn't.
    Pushes,
    /// It isn't ready before all the sound has come, says nothing more until the
    /// test lets it, and takes no sound once it has to finish.
    Refuses,
}

/// The stand-in engine, but one side does something odd.
struct Engines(Arc<Fake>, Odd, Arc<State>);

/// So that the test decides what comes first, not the speed of the computer.
#[derive(Default)]
struct State {
    opens: AtomicUsize,
    /// English has got sound.
    english: AtomicBool,
    /// It may speak.
    go: AtomicBool,
    /// Sentences and failures that the lanes have been told.
    finals: AtomicUsize,
    failures: AtomicUsize,
}

struct Ear {
    hearing: Box<dyn Hearing>,
    lang: Lang,
    odd: Odd,
    /// It is the computer's side.
    theirs: bool,
    samples: usize,
    polls: usize,
    /// What it doesn't say yet.
    kept: VecDeque<(Instant, Heard)>,
    state: Arc<State>,
}

impl Engine for Engines {
    fn catch_up_timeout(&self) -> Duration {
        self.0.catch_up_timeout()
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        if self.2.opens.fetch_add(1, SeqCst) == 0 && self.1 == Odd::Opens {
            sleep(Duration::from_secs(20));
        }
        Ok(Box::new(Ear { hearing: self.0.open(lang)?, lang, odd: self.1, theirs: false, samples: 0, polls: 0, kept: VecDeque::new(), state: self.2.clone() }))
    }
}

impl Hearing for Ear {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.theirs |= samples.iter().any(|v| *v > 0.0 && *v < 0.05);
        if self.theirs && self.odd == Odd::Pushes {
            sleep(Duration::from_secs(20));
        }
        if self.lang == Lang::EnUs {
            self.state.english.store(true, SeqCst);
        }
        self.samples += samples.len();
        if self.odd == Odd::Refuses && std::thread::current().name() == Some("finishing") {
            bail!("on purpose");
        }
        self.hearing.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        let zh = self.lang == Lang::ZhTw;
        assert!(!(self.theirs && self.odd == Odd::Panics), "on purpose");
        assert!(!(zh && self.odd == Odd::Breaks && self.state.english.load(SeqCst)), "on purpose");
        self.polls += 1;
        if self.odd == Odd::Refuses && self.samples > 0 {
            // The side stands still meanwhile, and gives it no sound.
            let t = Instant::now();
            while !self.state.go.load(SeqCst) && t.elapsed() < Duration::from_secs(20) {
                sleep(Duration::from_millis(1));
            }
        }
        let all = matches!(self.odd, Odd::Loads | Odd::Fails | Odd::Refuses);
        let (words, mut out): (Vec<_>, Vec<_>) = self.hearing.poll().into_iter().partition(|h| all || matches!(h, Heard::Partial(..) | Heard::Final(..)));
        self.kept.extend(words.into_iter().map(|h| (Instant::now(), h)));
        while let Some((t, _)) = self.kept.front()
            && match self.odd {
                Odd::Waits => zh || self.state.go.load(SeqCst),
                Odd::Loads => !zh || self.state.go.load(SeqCst),
                Odd::Fails if zh => self.state.opens.load(SeqCst) == 4,
                Odd::Fails => self.state.failures.load(SeqCst) == 2,
                // Each time it is asked, up to `QUEUE` pieces have come.
                Odd::Refuses => self.polls > 2 * 40 * RATE as usize / FRAME / QUEUE,
                Odd::Lags(secs) => !zh || t.elapsed() >= Duration::from_secs(secs),
                _ => true,
            }
        {
            out.extend(self.kept.pop_front().map(|(_, h)| h));
        }
        self.state.finals.fetch_add(out.iter().filter(|h| matches!(h, Heard::Final(..))).count(), SeqCst);
        self.state.failures.fetch_add(out.iter().filter(|h| zh && matches!(h, Heard::Failed(_))).count(), SeqCst);
        out
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        if self.theirs && self.odd == Odd::Finishes {
            sleep(Duration::from_secs(7));
        }
        if self.odd == Odd::Sticks {
            sleep(Duration::from_secs(20));
        }
        self.kept.into_iter().map(|(_, h)| h).chain(self.hearing.finish()).collect()
    }
}

fn mine(at: f64, text: &str, start: f64, end: f64) -> Line {
    Line { speaker: Speaker::Mine, lang: Lang::ZhTw, at, what: What::Final(text.into(), Span { start, end }) }
}

fn begin(odd: Odd, lines: Vec<Line>) -> Session {
    begin_with(odd, Script { lines, ..Script::default() }).0
}

fn begin_with(odd: Odd, script: Script) -> (Session, Arc<State>) {
    let state = Arc::new(State::default());
    let engine = Engines(fake(script), odd, state.clone());
    (Session::start(a_minute(), Lang::ZhTw, Arc::new(engine)).unwrap(), state)
}

/// Of both sides. A busy computer takes many seconds to make it.
fn a_minute() -> Input {
    Input::Samples { theirs: voice(Speaker::Theirs, 60.0), mine: voice(Speaker::Mine, 60.0), realtime: true }
}

fn count(got: &[Event], f: fn(&Event) -> bool) -> usize {
    got.iter().filter(|e| f(e)).count()
}

fn text(got: &[Event], text: &str) -> bool {
    got.iter().any(|e| matches!(e, Event::Final { text: t, .. } if t == text))
}

/// Adds what comes to `got` until `enough`, or for `secs`.
fn wait(s: &Session, got: &mut Vec<Event>, secs: f64, enough: impl Fn(&[Event]) -> bool) {
    let until = Instant::now() + Duration::from_secs_f64(secs);
    while !enough(got)
        && let Ok(e) = s.events().recv_timeout(until.saturating_duration_since(Instant::now()))
    {
        got.push(e);
    }
}

/// The events for `secs`, and the last ones.
fn events(s: Session, secs: f64) -> Vec<Event> {
    events_until(s, secs, |_| false)
}

/// Not longer than until `enough`. A slow computer has more time than it needs.
fn events_until(s: Session, secs: f64, enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let mut got = vec![];
    wait(&s, &mut got, secs, enough);
    let t = Instant::now();
    got.extend(s.stop());
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    assert_eq!(got.last(), Some(&Event::Stopped));
    got
}

fn one_side_is_lost(s: Session) {
    let fine = |got: &[Event]| got.iter().any(|e| matches!(e, Event::Lost { speaker: Speaker::Theirs, .. })) && text(got, "還在");
    let got = events_until(s, 20.0, fine);
    assert!(fine(&got), "{got:?}");
}

#[test]
fn an_engine_that_panics_loses_one_side() {
    one_side_is_lost(begin(Odd::Panics, vec![mine(1.0, "還在", 0.5, 0.9)]));
}

#[test]
fn a_side_that_hangs_while_opening_holds_nothing_up() {
    let (engine, input) = (Engines(fake(Script::default()), Odd::Opens, Arc::default()), a_minute());
    let t = Instant::now();
    let s = Session::start(input, Lang::ZhTw, Arc::new(engine)).unwrap();
    assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    let got = events_until(s, 10.0, |got| count(got, |e| matches!(e, Event::Ready(_))) == 1);
    assert_eq!(count(&got, |e| matches!(e, Event::Ready(_))), 1, "{got:?}");
}

#[test]
fn a_side_that_waits_in_push_is_lost_and_the_other_goes_on() {
    let after = QUEUE as f64 * 0.02 + 1.0;
    one_side_is_lost(begin(Odd::Pushes, vec![mine(after + 0.5, "還在", after, after + 0.4)]));
}

/// The microphone's last words wait to be compared, but not for too long.
#[test]
fn the_last_words_come_though_the_other_side_is_stuck() {
    let s = begin(Odd::Finishes, vec![mine(f64::INFINITY, "最後", 0.5, 0.9)]);
    while lock(&s.shared.theirs).heard_to() < 1.1 {
        sleep(Duration::from_millis(5));
    }
    let got = events(s, 0.0);
    assert!(text(&got, "最後"), "{got:?}");
}

/// Settled, but not compared yet when it is stopped, and no `finish` returns.
#[test]
fn settled_words_come_though_finish_is_stuck() {
    let script = Script { lines: vec![mine(1.0, "說完了", 0.5, 0.9)], ..Script::default() };
    let (s, state) = begin_with(Odd::Sticks, script);
    while state.finals.load(SeqCst) == 0 {
        sleep(Duration::from_millis(5));
    }
    let got = events(s, 0.0);
    assert!(text(&got, "說完了"), "{got:?}");
}

/// Chinese breaks before English has caught up.
#[test]
fn the_new_language_goes_on_from_a_broken_old_one() {
    let en = |at, text: &str, start, end| Line { lang: Lang::EnUs, ..mine(at, text, start, end) };
    let s = begin(Odd::Breaks, vec![mine(0.6, "一", 0.1, 0.5), en(4.0, "one", 0.1, 0.5), en(5.0, "two", 4.1, 4.9)]);
    let mut got = vec![];
    wait(&s, &mut got, 20.0, |got| text(got, "一"));
    s.set_lang(Lang::EnUs);
    got.extend(events_until(s, 20.0, |got| text(got, "two")));
    assert!(!got.iter().any(|e| matches!(e, Event::Lost { .. } | Event::LangFailed { .. })), "{got:?}");
    let own: Vec<_> = got
        .iter()
        .filter_map(|e| match e {
            Event::Final { text, .. } => Some(text.as_str()),
            Event::Lang { speaker: Speaker::Mine, .. } => Some("->"),
            _ => None,
        })
        .collect();
    assert_eq!(own, ["一", "->", "one", "two"], "{got:?}");
}

/// A side by itself, with 40 seconds of sound that are there at once and a model
/// that takes half a second: most of it still waits when it is `Ready`. Then
/// `on_ready`; the events until `enough`.
fn with_much_waiting(engine: Arc<dyn Engine>, on_ready: impl Fn(&Shared), enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let shared = Arc::new(Shared { out: Outbox::default(), want: Mutex::new((0, Lang::ZhTw)), ending: OnceLock::new(), theirs: Mutex::new(Theirs::new(Lang::ZhTw)), live: Live::default() });
    let (to, sound) = sync_channel(4000);
    let mut to = Some(to);
    voice(Speaker::Theirs, 40.0).chunks(FRAME).for_each(|s| to.as_ref().unwrap().send(s.to_vec()).unwrap());
    let lane = Lane::new(Speaker::Theirs, Lang::ZhTw, engine, shared.clone(), sound, Arc::default(), false, channel().0);
    let (pumped, events) = sync_channel(CHANNEL);
    let s = shared.clone();
    std::thread::spawn(move || s.out.pump(pumped));
    std::thread::spawn(move || lane.live());
    let mut got = vec![];
    while !enough(&got) {
        let e = events.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|_| panic!("{got:?}"));
        if matches!(e, Event::Ready(_)) {
            on_ready(&shared);
            if shared.ending.get().is_some() {
                drop(to.take());
            }
        }
        got.push(e);
    }
    let _ = shared.ending.set((Instant::now(), false));
    shared.out.send(Event::Stopped);
    got
}

fn half_a_second() -> Model {
    Model { ready_after: Duration::from_millis(500), ..Model::default() }
}

/// Another language is asked for: what waited is still heard, and written down
/// by an engine that takes its time, or far too long.
#[test]
fn changing_the_language_leaves_nothing_of_what_waited() {
    for (lag, timeout) in [(2, 15), (3600, 3)] {
        let line = |lang, at, text: &str, start, end| Line { speaker: Speaker::Theirs, lang, ..mine(at, text, start, end) };
        let lines = vec![line(Lang::ZhTw, 2.0, "一", 1.0, 1.9), line(Lang::ZhTw, 16.0, "二", 15.0, 15.9), line(Lang::EnUs, 39.0, "three", 38.0, 38.9)];
        let script = Script { zh: half_a_second(), lines, catch_up_timeout: Some(Duration::from_secs(timeout)), ..Script::default() };
        let engine = Engines(fake(script), Odd::Lags(lag), Arc::default());
        let got = with_much_waiting(Arc::new(engine), |s| *lock(&s.want) = (1, Lang::EnUs), |got| text(got, "three"));
        let own: Vec<_> = got.iter().filter_map(|e| if let Event::Final { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert_eq!(own, ["一", "二", "three"], "{got:?}");
    }
}

/// Once that is written down, a change is as quick as any. The second sentence
/// is after all that waited, even if the engine is ready seconds later than told.
#[test]
fn what_waited_holds_up_no_later_change() {
    let zh = Model { ready_after: Duration::from_millis(1500), ..Model::default() };
    let en = |at, text: &str, start, end| Line { lang: Lang::EnUs, ..mine(at, text, start, end) };
    let lines = vec![mine(1.5, "一", 0.5, 1.4), mine(5.5, "二", 4.5, 5.4), en(1.5, "one", 0.5, 1.4), en(5.5, "two", 4.5, 5.4)];
    let (s, _) = begin_with(Odd::None, Script { zh, lines, ..Script::default() });
    let mut got = vec![];
    wait(&s, &mut got, 20.0, |got| text(got, "二"));
    let t = Instant::now();
    s.set_lang(Lang::EnUs);
    wait(&s, &mut got, 20.0, |got| got.iter().any(|e| matches!(e, Event::Lang { speaker: Speaker::Mine, .. })));
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}: {got:?}", t.elapsed());
}

/// The last seconds begin in the middle of a long sentence that isn't settled:
/// what was said of it before them must not get lost.
#[test]
fn a_long_sentence_under_way_is_kept() {
    let long = Line { speaker: Speaker::Theirs, what: What::Partial("很長的一句".into(), Span { start: 1.0, end: 39.0 }), ..mine(39.5, "", 0.0, 0.0) };
    let end = Line { speaker: Speaker::Theirs, lang: Lang::EnUs, ..mine(39.5, "end", 38.0, 39.0) };
    let engine = fake(Script { zh: half_a_second(), lines: vec![long, end], ..Script::default() });
    let got = with_much_waiting(engine, |s| *lock(&s.want) = (1, Lang::EnUs), |got| got.iter().any(|e| matches!(e, Event::Lang { .. })));
    assert!(text(&got, "很長的一句"), "{got:?}");
}

/// The language is changed in the middle of a long sentence, of which all so far
/// stays: the new one hears no more than the end of that, or it would say the
/// last seconds again.
#[test]
fn what_stays_of_a_long_sentence_is_not_heard_again() {
    let long = Line { speaker: Speaker::Theirs, what: What::Partial("很長的一句".into(), Span { start: 1.0, end: 12.0 }), ..mine(12.0, "", 0.0, 0.0) };
    let engine = fake(Script { lines: vec![long], ..Script::default() });
    let input = Input::Samples { theirs: voice(Speaker::Theirs, 60.0), mine: voice(Speaker::Mine, 60.0), realtime: true };
    let s = Session::start(input, Lang::ZhTw, engine.clone()).unwrap();
    let mut got = vec![];
    wait(&s, &mut got, 30.0, |got| got.iter().any(|e| matches!(e, Event::Partial { .. })));
    s.set_lang(Lang::EnUs);
    wait(&s, &mut got, 20.0, |got| got.iter().any(|e| matches!(e, Event::Lang { speaker: Speaker::Theirs, .. })));
    assert!(text(&got, "很長的一句"), "{got:?}");
    let ears = engine.ears();
    let from = ears.iter().find(|e| e.lang == Lang::EnUs && e.speaker == Some(Speaker::Theirs)).unwrap().from;
    assert!((10.9..11.1).contains(&from), "{from}");
}

/// It is stopped, and the engine doesn't take all the rest at once: what it
/// makes of the sound it has still comes, and then why there is no more.
#[test]
fn the_last_words_come_though_the_rest_is_refused() {
    let last = Line { speaker: Speaker::Theirs, ..mine(f64::INFINITY, "最後", 1.0, 1.9) };
    let state = Arc::new(State::default());
    let engine = Engines(fake(Script { lines: vec![last], ..Script::default() }), Odd::Refuses, state.clone());
    let stop = |s: &Shared| s.ending.set((Instant::now(), true)).unwrap();
    let got = with_much_waiting(Arc::new(engine), stop, |got| {
        // Asked again after `Ready`: now it is stopped and the sound is over.
        state.go.store(!got.is_empty(), SeqCst);
        got.iter().any(|e| matches!(e, Event::Lost { .. }))
    });
    assert!(text(&got, "最後"), "{got:?}");
}

/// Two engines end the same sentence a bit differently: it isn't said twice.
/// One that goes on for longer is, and a short answer right after it is another
/// one. None leaves a partial behind.
#[test]
fn a_sentence_that_ends_a_bit_later_is_the_same_one() {
    for (start, end, own) in [(0.5, 1.85, vec!["一"]), (0.5, 2.0, vec!["一", "one"]), (1.4, 1.8, vec!["一", "one"])] {
        let en = |at, what| Line { speaker: Speaker::Theirs, lang: Lang::EnUs, at, what };
        let span = |end| Span { start, end };
        let lines = vec![
            Line { speaker: Speaker::Theirs, ..mine(1.5, "一", 0.5, 1.4) },
            en(2.5, What::Partial("one and".into(), span(2.4))),
            en(2.6, What::Final("one".into(), span(end))),
        ];
        let (s, state) = begin_with(Odd::Waits, Script { lines, catch_up_timeout: Some(Duration::from_millis(1000)), ..Script::default() });
        let mut got = vec![];
        wait(&s, &mut got, 20.0, |got| text(got, "一"));
        s.set_lang(Lang::EnUs);
        wait(&s, &mut got, 20.0, |got| got.iter().any(|e| matches!(e, Event::Lang { speaker: Speaker::Theirs, .. })));
        state.go.store(true, SeqCst);
        wait(&s, &mut got, 20.0, |got| count(got, |e| matches!(e, Event::Partial { .. })) == 1);
        got.extend(events(s, 1.0));
        let finals: Vec<_> = got.iter().filter_map(|e| if let Event::Final { text, .. } = e { Some(text.as_str()) } else { None }).collect();
        assert_eq!(finals, own, "{got:?}");
        let cleared = got.iter().any(|e| matches!(e, Event::Partial { text, .. } if text.is_empty()));
        assert_eq!(cleared, own.len() == 1, "{got:?}");
    }
}

/// The same when the old words from there on are void: the rest of the sentence
/// that stays isn't said again, but the short answer right after it is.
#[test]
fn a_short_answer_right_after_the_old_words_is_kept() {
    let line = |lang, at, text: &str, start, end| Line { speaker: Speaker::Theirs, lang, ..mine(at, text, start, end) };
    let zh = |at, text, start, end| line(Lang::ZhTw, at, text, start, end);
    let en = |text, start, end| line(Lang::EnUs, 11.5, text, start, end);
    let s = begin(Odd::None, vec![zh(4.5, "舊", 0.4, 4.0), zh(4.6, "對", 4.0, 4.4), zh(6.5, "舊二", 4.6, 6.0), en("old", 0.4, 4.0), en("yes", 4.0, 4.4), en("two", 5.0, 6.2)]);
    let mut got = vec![];
    while lock(&s.shared.theirs).heard_to() < 11.0 {
        sleep(Duration::from_millis(5));
    }
    s.set_lang(Lang::EnUs);
    wait(&s, &mut got, 20.0, |got| text(got, "two"));
    got.extend(events(s, 0.0));
    let new: Vec<_> = got
        .iter()
        .skip_while(|e| !matches!(e, Event::Lang { speaker: Speaker::Theirs, .. }))
        .filter_map(|e| if let Event::Final { speaker: Speaker::Theirs, text, .. } = e { Some(text.as_str()) } else { None })
        .collect();
    assert_eq!(new, ["yes", "two"], "{got:?}");
}

/// Chinese broke, and English hears nothing for so long that the old words are
/// out of reach: it takes over, and what it says of the time between counts.
#[test]
fn words_after_the_old_one_broke_are_not_too_old() {
    let partial = Line { what: What::Partial("二".into(), Span { start: 0.55, end: 0.9 }), ..mine(1.0, "", 0.0, 0.0) };
    let en = |at, text: &str, start, end| Line { lang: Lang::EnUs, ..mine(at, text, start, end) };
    let s = begin(Odd::Breaks, vec![mine(0.6, "一", 0.1, 0.5), partial, en(12.0, "both", 0.1, 0.9), en(12.0, "two", 1.0, 1.5), en(12.0, "three", 11.0, 11.5)]);
    let mut got = vec![];
    wait(&s, &mut got, 20.0, |got| text(got, "一") && count(got, |e| matches!(e, Event::Partial { .. })) == 1);
    s.set_lang(Lang::EnUs);
    got.extend(events_until(s, 20.0, |got| text(got, "three")));
    let own: Vec<_> = got.iter().filter_map(|e| if let Event::Final { text, .. } = e { Some(text.as_str()) } else { None }).collect();
    assert_eq!(own, ["一", "二", "two", "three"], "{got:?}");
}

/// English always has new words, but two seconds late: it takes over in time,
/// and no sentence is missing or there twice.
#[test]
fn a_language_that_is_always_behind_takes_over_after_a_while() {
    let line = |lang, i: usize, late| {
        let at = i as f64 * 0.5;
        Line { speaker: Speaker::Theirs, lang, ..mine(at + 0.5 + late, &i.to_string(), at + 0.05, at + 0.45) }
    };
    let lines = (0..80).flat_map(|i| [line(Lang::ZhTw, i, 0.0), line(Lang::EnUs, i, 2.0)]).collect();
    let engine = fake(Script { lines, catch_up_timeout: Some(Duration::from_millis(1500)), ..Script::default() });
    let input = Input::Samples { theirs: voice(Speaker::Theirs, 60.0), mine: vec![], realtime: true };
    let s = Session::start(input, Lang::ZhTw, engine).unwrap();
    let mut got = vec![];
    wait(&s, &mut got, 20.0, |got| text(got, "1"));
    let t = Instant::now();
    s.set_lang(Lang::EnUs);
    let changed = |got: &[Event]| got.iter().position(|e| matches!(e, Event::Lang { speaker: Speaker::Theirs, .. }));
    wait(&s, &mut got, 20.0, |got| changed(got).is_some());
    assert!(t.elapsed() > Duration::from_millis(1400), "{:?}", t.elapsed());
    let at = changed(&got).expect("it takes over");
    wait(&s, &mut got, 20.0, |got| got[at..].iter().filter(|e| matches!(e, Event::Final { .. })).count() >= 3);
    got.extend(events(s, 0.0));
    let Event::Lang { from, .. } = got[at] else { unreachable!() };
    let mut last = 0.0;
    let mut n = 0;
    for (i, e) in got.iter().enumerate() {
        if let Event::Final { text, span, .. } = e {
            assert_eq!(*text, n.to_string(), "{got:?}");
            assert!(span.start >= last && (i > at || span.start < from), "{got:?}");
            assert!((span.start - (n as f64 * 0.5 + 0.05)).abs() < 0.01, "not when it was said: {got:?}");
            (last, n) = (span.end, n + 1);
        }
    }
}

#[test]
fn what_was_said_before_the_model_was_ready_is_heard() {
    for realtime in [true, false] {
        // More than is kept, unless the sound can wait.
        let secs = if realtime { 4.0 } else { 40.0 };
        let model = Model { ready_after: Duration::from_millis(1500), ..Model::default() };
        let engine = fake(Script { zh: model, lines: vec![mine(1.0, "早說的", 0.2, 0.9)], ..Script::default() });
        let input = Input::Samples { theirs: vec![], mine: voice(Speaker::Mine, secs), realtime };
        let got = events_until(Session::start(input, Lang::ZhTw, engine).unwrap(), 20.0, |got| got.iter().any(|e| matches!(e, Event::Final { .. })));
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
        let answered: fn(&Event) -> bool = if works { |e| matches!(e, Event::Lang { .. }) } else { |e| matches!(e, Event::LangFailed { .. }) };
        let got = events_until(s, 20.0, |got| count(got, |e| matches!(e, Event::Ready(_))) == 2 && count(got, answered) == 2);
        assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).count(), 2, "{got:?}");
        assert_eq!(got.iter().filter(|e| matches!(e, Event::Lang { .. })).count(), if works { 2 } else { 0 }, "{got:?}");
        assert!(!got.iter().any(|e| matches!(e, Event::Lost { .. })), "{got:?}");
    }
}

/// The first language turns out not to be had, but the other one is on its way.
#[test]
fn the_other_language_takes_over_from_a_broken_first_one() {
    for works in [true, false] {
        let zh = Model { broken: Some(Why::NoModel), ..Model::default() };
        let en = Model { broken: (!works).then_some(Why::NoModel), ..Model::default() };
        let (s, _) = begin_with(Odd::Fails, Script { zh, en, ..Script::default() });
        s.set_lang(Lang::EnUs);
        let got = events_until(s, 20.0, |got| count(got, |e| matches!(e, Event::Ready(_) | Event::Lost { .. })) == 2);
        let (langs, failures) = (count(&got, |e| matches!(e, Event::Lang { .. })), count(&got, |e| matches!(e, Event::LangFailed { .. })));
        let (ready, lost) = (count(&got, |e| matches!(e, Event::Ready(_))), count(&got, |e| matches!(e, Event::Lost { .. })));
        assert_eq!((langs, ready, failures, lost), if works { (2, 2, 0, 0) } else { (0, 0, 0, 2) }, "{got:?}");
    }
}

#[test]
fn back_to_the_first_language_before_it_is_ready_opens_nothing_again() {
    let never = Model { ready_after: Duration::from_secs(3600), ..Model::default() };
    let (s, state) = begin_with(Odd::Loads, Script { en: never, ..Script::default() });
    s.set_lang(Lang::EnUs);
    while state.opens.load(SeqCst) < 4 {
        sleep(Duration::from_millis(5));
    }
    s.set_lang(Lang::ZhTw);
    state.go.store(true, SeqCst);
    let got = events_until(s, 20.0, |got| count(got, |e| matches!(e, Event::Ready(_))) == 2 && count(got, |e| matches!(e, Event::Lang { .. })) == 2);
    assert_eq!(state.opens.load(SeqCst), 4, "each language once a side");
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
    assert_eq!(count(&got, |e| matches!(e, Event::LangFailed { .. })), got.len() - 2, "words go before answers");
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
