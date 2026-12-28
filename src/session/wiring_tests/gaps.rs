//! What `sides` leaves open: a microphone that fails beside the app's sound, and
//! a change of language that takes nothing back while others are under way.

use super::*;
use crate::capture::Nothing;
use crate::{Feeder, Level, Mic, Refused, Source, fed};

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

// ---- an hour and a half of the app's sound, whose clock isn't quite right

/// Something else to hear every 50 ms, of how loud it is alone.
fn murmur(secs: f64) -> f32 {
    let nth = (secs.max(0.0) * 20.0) as u64;
    // Mixed up, but the same each time.
    let mixed = (nth + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    0.02 + 0.2 * ((mixed ^ (mixed >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9) >> 40) as f32 / (1u64 << 24) as f32
}

/// 90 minutes, as fast as it goes: the app hands over 20 ms as they are made, by
/// a clock that is off by `ppm`, and the microphone hears them. What both sides
/// get is looked at piece by piece.
fn ninety_minutes(ppm: f64) {
    const SECS: f64 = 5400.0;
    // The person says something now and then.
    let mine = |t: f64| t > 60.0 && t % 300.0 < 1.0;
    let fast = 1.0 + ppm * 1e-6;
    let shared = Shared {
        out: Outbox::default(),
        want: Mutex::new((0, Lang::ZhTw)),
        ending: OnceLock::new(),
        theirs: Mutex::new(Theirs::new(Lang::ZhTw)),
        live: Live::default(),
    };
    let (sinks, from): (Vec<_>, Vec<_>) = [Speaker::Theirs, Speaker::Mine]
        .into_iter()
        .map(|speaker| {
            let (to, from) = sync_channel(10_000);
            (Sink { speaker, to: Some(to), cut: Arc::default(), patient: false }, from)
        })
        .unzip();
    let (feeder, theirs) = fed();
    let clock = Arc::new(Mutex::new(0.0));
    let c = clock.clone();
    theirs.begins(move || *lock(&c));
    let (to, packets) = sync_channel(10);
    let (made, played) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
    // Each time it is asked whether to end, 20 ms go by.
    let ending = || {
        let i = played.replace(played.get() + 1);
        let now = (i + 1) as f64 * 0.02;
        // The timer is up to 4 ms late.
        while made.get() as f64 * 0.02 / fast + (made.get() * 7 % 5) as f64 * 0.001 <= now {
            let k = made.replace(made.get() + 1);
            *lock(&clock) = k as f64 * 0.02 / fast + (k * 7 % 5) as f64 * 0.001;
            let piece: Vec<f32> = (k * FRAME..(k + 1) * FRAME).map(|i| murmur(i as f64 / RATE)).collect();
            feeder.push(&piece).unwrap();
        }
        *lock(&clock) = now;
        let samples = (i * FRAME..(i + 1) * FRAME)
            .map(|i| i as f64 / RATE)
            .map(|t| if mine(t) { 0.9 } else { 0.4 * murmur((t - 0.04) * fast) })
            .collect();
        to.try_send(Caught::Sound(1, Packet { at: i as f64 * 0.02, rate: RATE, samples })).unwrap();
        now >= SECS
    };
    let mut feed = Feed::new(&shared, sinks);
    let (mut at, mut leaked, mut said, mut wrong, mut silent) = ([0usize; 2], 0, 0, 0, 0);
    capture::run(Timeline::new(0.0, 2).feed(0, theirs), 2, &packets, || *lock(&clock), ending, |out| {
        let Out::Frame(frame) = out else { return };
        feed.give([Speaker::Theirs, Speaker::Mine].into_iter().zip(frame).collect());
        for (side, from) in from.iter().enumerate() {
            for piece in from.try_iter() {
                let t = at[side] as f64 / RATE;
                at[side] += piece.len();
                let (first, last) = (piece[0], piece[piece.len() - 1]);
                if side == 0 {
                    // What is made at the very end isn't there yet.
                    silent += piece.iter().filter(|v| **v == 0.0 && t < SECS - 1.0).count();
                    // In the middle of a murmur it is that one, up to 20 ms aside.
                    let middle = (t * fast * 20.0).fract();
                    if (0.45..0.55).contains(&middle) && t < SECS - 1.0 {
                        wrong += usize::from((first - murmur(t * fast)).abs() > 0.002);
                    }
                } else if mine(t) && mine(t + 0.019) {
                    said += usize::from(first == 0.9 && last == 0.9);
                } else if t > 20.0 && !(0.0..1.5).contains(&(t % 300.0)) {
                    // After the voice it stays open for a moment.
                    leaked += usize::from(piece.iter().any(|v| *v != 0.0));
                }
            }
        }
    });
    assert!(at.iter().all(|n| *n as f64 / RATE > SECS - 1.0), "this test shows nothing: {at:?}");
    assert_eq!((leaked, silent, wrong), (0, 0, 0), "at {ppm} ppm: pieces of echo in the microphone, samples of silence in their talk, places with other sound than was played");
    // The first and last piece of each second may be cut by the measure.
    assert!(said >= 17 * 48, "at {ppm} ppm: the person's own words are missing: {said}");
}

#[test]
fn a_clock_that_is_a_bit_fast_or_slow_stays_with_the_loudspeakers() {
    // One is right, to see what the test itself does.
    for ppm in [0.0, 100.0, -100.0, 300.0, -300.0] {
        ninety_minutes(ppm);
    }
}

/// A sentence that is there at once isn't made as it is said: in long pieces or
/// short ones, as many as are taken, it stays as it is.
#[test]
fn what_is_handed_over_ahead_stays_as_it_is() {
    for piece in [FRAME, 5 * FRAME, 40 * FRAME] {
        let (feeder, theirs) = fed();
        let clock = Arc::new(Mutex::new(0.0));
        let c = clock.clone();
        theirs.begins(move || *lock(&c));
        let sound: Vec<f32> = (0..90 * RATE as usize).map(|i| 0.1 + (i % 100_000) as f32 * 1e-6).collect();
        let (mut pieces, mut got) = (sound.chunks(piece).peekable(), vec![]);
        // The app looks every 50 ms and a bit whether there is room.
        for i in 0..1900 {
            *lock(&clock) = i as f64 * 0.0503;
            while pieces.peek().is_some_and(|p| feeder.push(p).is_ok()) {
                pieces.next();
            }
            got.extend(theirs.take(i as f64 * 0.0503).0.into_iter().flat_map(|p| p.1));
        }
        assert!(got == sound, "{piece}: {} samples of {}", got.len(), sound.len());
    }
}

// ---- both sides change at once

/// English opens once the test says so.
struct Held(Arc<Fake>, Arc<AtomicBool>);

impl Engine for Held {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        while lang == EN && !self.1.load(SeqCst) {
            sleep(Duration::from_millis(1));
        }
        self.0.open(lang)
    }
}

/// With loudspeakers, their sentence comes back in the microphone just before the
/// change. The old engine writes theirs only with its last words, which take
/// long; the microphone's waits for that, and the sound goes on meanwhile.
#[test]
fn an_echo_at_the_change_is_still_left_out() {
    let text = "請你介紹一下你最近做過的專案";
    let e = fake(Script {
        lines: vec![
            Line { speaker: Speaker::Mine, lang: Lang::ZhTw, at: 2.9, what: What::Final(text.into(), Span { start: 0.9, end: 2.9 }) },
            Line { speaker: Speaker::Theirs, lang: Lang::ZhTw, at: f64::INFINITY, what: What::Final(text.into(), Span { start: 0.9, end: 2.9 }) },
        ],
        finish_takes: Duration::from_millis(2500),
        ..Script::default()
    });
    let opens = Arc::new(AtomicBool::new(false));
    let (s, d) = clocked_with(CALL, Arc::new(Held(e.clone(), opens.clone())), vec![]);
    let s = s.unwrap();
    until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
    s.set_lang_from_now(EN);
    d.play(0..150, &BOTH);
    let t = Instant::now();
    while e.ears().iter().filter(|e| e.to > 2.99).count() < 2 {
        assert!(t.elapsed() < FOREVER);
        sleep(Duration::from_millis(1));
    }
    // Well within the second that the microphone's words wait anyway, both say
    // their last words.
    opens.store(true, SeqCst);
    let t = Instant::now();
    while !lock(&s.shared.theirs).settles {
        assert!(t.elapsed() < FOREVER, "it never changes");
        sleep(Duration::from_millis(1));
    }
    d.play(150..200, &BOTH);
    let t = Instant::now();
    while lock(&s.shared.theirs).heard_to() < 3.99 {
        assert!(lock(&s.shared.theirs).settles && t.elapsed() < Duration::from_secs(2), "nothing is known of their sound meanwhile");
        sleep(Duration::from_millis(5));
    }
    let mut got = until(&s, |g| changed(g) == 2);
    d.play(200..250, &BOTH);
    let t = Instant::now();
    while e.ears().iter().filter(|e| e.lang == EN && e.to > 4.99).count() < 2 {
        assert!(t.elapsed() < FOREVER);
        sleep(TICK);
    }
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Theirs, text)], "{got:?}");
    // What came meanwhile is the new one's, all of it.
    for side in [Speaker::Theirs, Speaker::Mine] {
        let ears = e.ears();
        let ear = |lang| ears.iter().find(|e| e.lang == lang && e.speaker == Some(side)).unwrap();
        assert!((ear(EN).from - ear(Lang::ZhTw).to).abs() < 0.001 && !ear(EN).altered, "{side:?}: {ears:?}");
    }
    assert!(lost(&got).is_empty(), "{got:?}");
}

// ---- a microphone that takes its time

/// `listen` says so only once the test does, or after so long.
struct Slow(Clocked, Duration);

impl Devices for Slow {
    fn now(&self) -> f64 {
        self.0.now()
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        sleep(self.1);
        self.0.listen(wanted, to)
    }
}

fn slow(mic: Duration, model: Duration) -> (Result<Session>, Feeder, Arc<Slow>, Duration) {
    let (feeder, theirs) = fed();
    let d = Arc::new(Slow(Clocked::new(vec![]), mic));
    let e = fake(Script { zh: Model { open_takes: model, ..Model::default() }, ..Script::default() });
    let t = Instant::now();
    let s = Session::listen(Input::Sides { theirs: Source::Fed(theirs), mic: Mic::Default }, Lang::ZhTw, e, d.clone());
    (s, feeder, d, t.elapsed())
}

/// The model has its own time: a microphone that never answers takes little of it.
#[test]
fn a_slow_microphone_leaves_time_for_a_slow_model() {
    let (s, _feeder, _, took) = slow(Duration::from_secs(20), Duration::from_millis(7800));
    let s = s.expect("there is time for both");
    assert!(took < Duration::from_secs(10), "{took:?}");
    let got = until(&s, |g| !lost(g).is_empty());
    assert!(matches!(&lost(&got)[..], [(Speaker::Mine, Why::Failed(w))] if w.contains("too long")), "{got:?}");
}

/// Later than it is waited for, but not too late: it is heard.
#[test]
fn a_microphone_that_takes_a_moment_is_still_heard() {
    let (s, _feeder, d, took) = slow(Duration::from_millis(1400), Duration::ZERO);
    let s = s.unwrap();
    assert!(took < Duration::from_millis(1390), "it waited for the microphone: {took:?}");
    let t = Instant::now();
    while lock(&d.0.to).is_none() {
        assert!(t.elapsed() < FOREVER);
        sleep(TICK);
    }
    d.0.play(0..50, &[MY_VOICE]);
    let (mut all, t) = (vec![], Instant::now());
    while !all.iter().any(|l: &Level| l.speaker == Speaker::Mine && l.peak > 0.1) {
        assert!(t.elapsed() < FOREVER);
        all.extend(s.levels());
        sleep(TICK);
    }
    assert!(lost(&s.stop()).is_empty());
    ended(&d.0.state);
}

/// It is `Lost` by then, so it mustn't stay open, though the model still opens.
#[test]
fn a_microphone_that_is_too_late_is_closed_at_once() {
    let d = std::thread::spawn(|| slow(Duration::from_millis(2300), Duration::from_secs(5)));
    let (s, _feeder, d, _) = d.join().unwrap();
    let ended = lock(&d.0.state.ended).first().copied().expect("it is still open");
    let open = Instant::now().duration_since(ended);
    // The model took 2.7 seconds more after that.
    assert!(open > Duration::from_millis(1500), "it was closed only {open:?} ago");
    let got = s.unwrap().stop();
    assert_eq!(lost(&got).iter().map(|l| l.0).collect::<Vec<_>>(), [Speaker::Mine]);
}

// ---- a device whose time jumps

/// One packet has a wrong time, or the next device another clock: how loud it is
/// is told all the same, so an app doesn't take it for silence.
#[test]
fn levels_go_on_though_a_time_jumps() {
    for (jump, new) in [(5.0, false), (0.8, false), (0.8, true)] {
        let (s, _, d) = clocked();
        d.play(0..50, &BOTH);
        d.send(Caught::Sound(0, Packet { at: UP + 1.0 + jump, rate: RATE, samples: vec![0.3; FRAME] }));
        if new {
            d.send(Caught::NewDevice(0));
        }
        d.play(50..75, &BOTH);
        let (mut all, t) = (vec![], Instant::now());
        while !all.iter().any(|l: &Level| l.speaker == Speaker::Mine && l.span.end > 1.499) {
            assert!(t.elapsed() < FOREVER);
            all.extend(s.levels());
            sleep(Duration::from_millis(1));
        }
        let told = all.iter().filter(|l| l.speaker == Speaker::Theirs && l.peak < 0.1 && l.span.start > 0.999 && l.span.end < 1.501).count();
        assert_eq!(told, 25, "{jump}: half a second of levels");
        s.stop();
    }
}
