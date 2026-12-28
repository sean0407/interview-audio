//! What `sides` leaves open: a microphone that fails beside the app's sound, and
//! a change of language that takes nothing back while others are under way.

use super::*;
use crate::capture::Nothing;
use crate::{Feeder, Mic, Refused, Source, fed};

/// `listen` fails with this, or never answers.
struct Fails(Clocked, Option<fn() -> anyhow::Error>, Arc<AtomicBool>);

impl Devices for Fails {
    fn now(&self) -> f64 {
        self.0.now()
    }

    fn listen(&self, _: Wanted, _: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        match self.1 {
            Some(error) => Err(error()),
            None => {
                while !self.2.load(SeqCst) {
                    sleep(TICK);
                }
                bail!("much too late")
            }
        }
    }
}

fn question(feeder: &Feeder, passed: impl Fn(usize), pieces: std::ops::Range<usize>) {
    for i in pieces {
        feeder.push(&(i * FRAME..(i + 1) * FRAME).map(|i| THEIR_VOICE.1(i as f64 / RATE)).collect::<Vec<_>>()).unwrap();
        passed(i + 1);
    }
}

/// The systems' own `listen` returns an error if there is no microphone, as there
/// is nothing else to open: the questions go on, and the app learns why.
#[test]
fn a_microphone_that_cant_be_opened_leaves_the_apps_sound() {
    let whys: [(Option<fn() -> anyhow::Error>, fn(&Why) -> bool); 4] = [
        (Some(|| Nothing(vec![(1, Why::NoPermission)]).into()), |w| *w == Why::NoPermission),
        (Some(|| Nothing(vec![(1, Why::NoDevice)]).into()), |w| *w == Why::NoDevice),
        (Some(|| anyhow::anyhow!("no thread")), |w| *w == Why::Failed("no thread".into())),
        (None, |w| matches!(w, Why::Failed(w) if w.contains("too long"))),
    ];
    for (error, meant) in whys {
        let (feeder, theirs) = fed();
        let (d, over) = (Arc::new(Fails(Clocked::new(vec![]), error, Arc::default())), engine(vec![says(Speaker::Theirs, 1.0, "請自我介紹")]));
        let s = Session::listen(Input::Sides { theirs: Source::Fed(theirs), mic: Mic::Default }, Lang::ZhTw, over, d.clone()).expect("one side is enough");
        question(&feeder, |n| d.0.passed(n), 0..75);
        let mut got = until(&s, |g| !finals(g).is_empty() && !lost(g).is_empty());
        d.2.store(true, SeqCst);
        got.extend(s.stop());
        let lost = lost(&got);
        assert_eq!(finals(&got), [(Speaker::Theirs, "請自我介紹")]);
        assert!(lost.len() == 1 && lost[0].0 == Speaker::Mine && meant(&lost[0].1), "{lost:?}");
        assert_eq!(feeder.push(&[0.1]), Err(Refused::Over));
    }
}

/// One that breaks later keeps its reason, too, and its last words.
#[test]
fn a_microphone_that_breaks_tells_why() {
    let e = engine(vec![says(Speaker::Mine, f64::INFINITY, "還有最後一句話"), says(Speaker::Theirs, 3.0, "下一題")]);
    let (feeder, theirs) = fed();
    let (s, d) = clocked_with(Input::Sides { theirs: Source::Fed(theirs), mic: Mic::Default }, e, vec![]);
    let s = s.unwrap();
    until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
    for i in 0..75 {
        d.hand_over(1, i, MY_VOICE.1);
        question(&feeder, |n| d.passed(n), i..i + 1);
    }
    d.send(Caught::Lost(1, Why::NoPermission));
    let mut got = until(&s, |g| !lost(g).is_empty());
    question(&feeder, |n| d.passed(n), 75..175);
    got.extend(until(&s, |g| !finals(g).is_empty()));
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Mine, "還有最後一句話"), (Speaker::Theirs, "下一題")]);
    assert_eq!(lost(&got), [(Speaker::Mine, Why::NoPermission)]);
}

/// Between two questions the microphone's sound doesn't wait half a second.
#[test]
fn the_microphone_hardly_waits_for_an_app_that_is_quiet() {
    let (_feeder, theirs) = fed();
    let e = Arc::new(Recorder::default());
    let (s, d) = clocked_with(Input::Sides { theirs: Source::Fed(theirs), mic: Mic::Default }, e.clone(), vec![]);
    let s = s.unwrap();
    d.play(0..50, &[MY_VOICE]);
    // The clock stands still now.
    let mic = |t: &[Vec<f32>]| t.iter().any(|t| t.len() >= 49 * FRAME && t.contains(&MY_VOICE.1(0.5)));
    assert!(mic(&tapes(&e, mic)), "it waits");
    s.stop();
}

const EN: Lang = Lang::EnUs;

fn changed(got: &[Event]) -> usize {
    got.iter().filter(|e| matches!(e, Event::Lang { lang: EN, .. })).count()
}

/// The stand-in goes by the sound, which is `Mine` in these.
fn line(lang: Lang, at: f64, text: &str, start: f64, end: f64) -> Line {
    Line { speaker: Speaker::Mine, lang, at, what: What::Final(text.into(), Span { start, end }) }
}

/// Nothing was written yet: what was said until then only the new one can tell.
#[test]
fn from_now_on_before_the_first_is_ready_loses_nothing() {
    let lines = vec![line(EN, 0.9, "one", 0.4, 0.9)];
    let e = fake(Script { zh: Model { ready_after: FOREVER, ..Model::default() }, en: Model { ready_after: Duration::from_millis(500), ..Model::default() }, lines, ..Script::default() });
    let (s, d) = clocked_with(Input::Room { mic: None }, e, vec![]);
    let s = s.unwrap();
    s.set_lang_from_now(EN);
    d.play(0..100, &[(0, MY_VOICE.1)]);
    let mut got = until(&s, |g| !finals(g).is_empty());
    got.extend(s.stop());
    assert_eq!((finals(&got), changed(&got), lost(&got)), (vec![(Speaker::Room, "one")], 1, vec![]));
}

/// First with the last seconds again, then from now on: the later wish counts,
/// though the first has begun to hear them.
#[test]
fn from_now_on_counts_though_the_last_seconds_are_being_heard_again() {
    let e = fake(Script {
        // It hasn't caught up: it says nothing of the last sentence.
        lines: vec![line(Lang::ZhTw, 1.0, "第一句", 0.4, 0.9), line(EN, 3.0, "three", 2.4, 2.9)],
        ..Script::default()
    });
    let (s, d) = clocked_with(Input::Room { mic: None }, e.clone(), vec![]);
    let s = s.unwrap();
    d.play(0..75, &[(0, MY_VOICE.1)]);
    let mut got = until(&s, |g| !finals(g).is_empty());
    s.set_lang(EN);
    let t = Instant::now();
    while !e.ears().iter().any(|e| e.lang == EN && e.samples > 0) {
        assert!(t.elapsed() < FOREVER);
        sleep(TICK);
    }
    assert_eq!(changed(&got), 0, "this test shows nothing");
    s.set_lang_from_now(EN);
    got.extend(until(&s, |g| changed(g) == 1));
    d.play(75..175, &[(0, MY_VOICE.1)]);
    got.extend(until(&s, |g| !finals(g).is_empty()));
    got.extend(s.stop());
    assert_eq!(finals(&got).iter().map(|f| f.1).collect::<Vec<_>>(), ["第一句", "three"]);
    let from = got.iter().find_map(|e| if let Event::Lang { from, .. } = e { Some(*from) } else { None }).unwrap();
    assert!(from > 1.4, "from {from}: the first sentence is void");
    let ears = e.ears();
    assert!((ears.last().unwrap().from - from).abs() < 0.001, "it heard more than what comes after: {ears:?}");
    assert!(lost(&got).is_empty(), "{got:?}");
}

/// The old one breaks while the new one loads: what it said stays all the same.
#[test]
fn from_now_on_keeps_what_one_that_broke_had_said() {
    let fails = Line { speaker: Speaker::Mine, lang: Lang::ZhTw, at: 1.2, what: What::Fail(Why::Failed("on purpose".into())) };
    let e = fake(Script {
        en: Model { ready_after: Duration::from_secs(1), ..Model::default() },
        lines: vec![line(Lang::ZhTw, 1.0, "第一句", 0.4, 0.9), fails, line(EN, 1.0, "one", 0.4, 0.9), line(EN, 2.0, "two", 1.4, 1.9)],
        ..Script::default()
    });
    let (s, d) = clocked_with(Input::Room { mic: None }, e, vec![]);
    let s = s.unwrap();
    until(&s, |g| !g.is_empty());
    s.set_lang_from_now(EN);
    d.play(0..125, &[(0, MY_VOICE.1)]);
    let mut got = until(&s, |g| finals(g).iter().any(|f| f.1 == "two"));
    got.extend(s.stop());
    assert_eq!(finals(&got).iter().map(|f| f.1).collect::<Vec<_>>(), ["第一句", "two"]);
    let from = got.iter().find_map(|e| if let Event::Lang { from, .. } = e { Some(*from) } else { None }).unwrap();
    assert!(from > 0.9, "from {from}: the first sentence is void");
}
