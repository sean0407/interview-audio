//! `Input::Sides`, the levels, sound that the app hands over, and a change of
//! language that takes nothing back. No device is opened, and no time is measured but where it says so: the clock is the test's.

use super::*;
use crate::{AHEAD, Fed, Feeder, LATE, Level, Mic, Refused, Source, fed};

const PIECE: f64 = 0.02;

fn sides(theirs: Source, mic: Mic) -> Input {
    Input::Sides { theirs, mic }
}

fn recorded(input: Input) -> (Session, Arc<Recorder>, Arc<Clocked>) {
    let e = Arc::new(Recorder::default());
    let (s, d) = clocked_with(input, e.clone(), vec![]);
    (s.expect("it starts"), e, d)
}

/// 20 ms of the same sample.
fn piece(v: f32) -> Vec<f32> {
    vec![v; FRAME]
}

/// `secs` of sound in which no two samples are the same.
fn ramp(from: usize, secs: f64) -> Vec<f32> {
    (from..from + (secs * RATE).round() as usize).map(|i| 0.1 + i as f32 * 1e-6).collect()
}

/// The tape on which there is sound this loud.
fn tape(all: &[Vec<f32>], loud: std::ops::Range<f32>) -> Vec<f32> {
    all.iter().find(|t| t.iter().any(|v| loud.contains(v))).cloned().unwrap_or_default()
}

/// The levels, once `enough` have come.
fn levels(s: &Session, enough: impl Fn(&[Level]) -> bool) -> Vec<Level> {
    let (mut all, t) = (vec![], Instant::now());
    while !enough(&all) {
        assert!(t.elapsed() < FOREVER, "{} levels, the last {:?}", all.len(), all.last());
        all.extend(s.levels());
        sleep(Duration::from_millis(1));
    }
    all
}

fn of(all: &[Level], speaker: Speaker) -> Vec<Level> {
    all.iter().copied().filter(|l| l.speaker == speaker).collect()
}

/// Both sides' levels go on until then.
fn up_to(end: f64) -> impl Fn(&[Level]) -> bool {
    move |all| [Speaker::Theirs, Speaker::Mine].iter().all(|s| all.iter().any(|l| l.speaker == *s && l.span.end > end - 0.001))
}

// ---- what there was stays as it is

/// The interviewers' app has such a match, with no other arm: another kind of
/// event would keep it from building.
#[test]
fn no_kind_of_event_is_new() {
    let _ = |e: Event| match e {
        Event::Downloading | Event::Ready(_) | Event::Partial { .. } | Event::Final { .. } => 0,
        Event::Lang { .. } | Event::LangFailed { .. } | Event::Lost { .. } | Event::Stopped => 1,
    };
}

#[test]
fn none_is_still_the_computers_own_microphone() {
    for (input, side) in [(Input::Call { mic: None }, 1), (Input::Room { mic: None }, 0)] {
        let (s, d) = clocked_with(input, engine(vec![]), vec![]);
        s.unwrap().stop();
        assert!(matches!(&lock(&d.state.wanted).as_ref().unwrap().mic, Some((n, None)) if *n == side));
    }
}

// ---- (a) only them

#[test]
fn without_a_microphone_there_is_only_theirs() {
    let e = engine(vec![says(Speaker::Theirs, 1.0, "請自我介紹")]);
    let (s, d) = clocked_with(sides(Source::Computer, Mic::Off), e.clone(), vec![]);
    let s = s.expect("it starts");
    // No microphone was asked for, so none can be opened or need a permission.
    {
        let wanted = lock(&d.state.wanted);
        let wanted = wanted.as_ref().unwrap();
        assert!(wanted.mic.is_none(), "a microphone, though it is off");
        assert_eq!(wanted.system, Some(0));
    }
    d.play(0..75, &[THEIR_VOICE]);
    let mut got = until(&s, |g| !finals(g).is_empty());
    s.set_lang(Lang::ZhTw);
    got.extend(until(&s, |g| g.iter().any(|e| matches!(e, Event::Lang { .. }))));
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Theirs, "請自我介紹")]);
    assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).collect::<Vec<_>>(), [&Event::Ready(Speaker::Theirs)]);
    let mine = |e: &&Event| matches!(e, Event::Partial { speaker: Speaker::Mine, .. } | Event::Lang { speaker: Speaker::Mine, .. } | Event::LangFailed { speaker: Speaker::Mine, .. });
    assert!(lost(&got).is_empty() && !got.iter().any(|e| mine(&e)), "nothing is said of a side that nobody asked for: {got:?}");
    assert_eq!(e.opens(), 1, "one transcriber");
    ended(&d.state);
}

/// Without permission for the computer's sound it doesn't fall back on a
/// microphone.
#[test]
fn without_a_microphone_it_needs_only_the_computers_sound() {
    let (s, d) = clocked_with(sides(Source::Computer, Mic::Off), engine(vec![]), vec![(0, Why::NoPermission)]);
    let why = s.err().expect("there is nothing to listen to").to_string();
    assert!(why.contains("NoPermission"), "it doesn't say why: {why}");
    assert!(lock(&d.state.wanted).as_ref().is_none_or(|w| w.mic.is_none()));
    ended(&d.state);
}

/// The sound goes on at once: there is no other side to wait for.
#[test]
fn without_a_microphone_nothing_waits_for_one() {
    let (s, e, d) = recorded(sides(Source::Computer, Mic::Off));
    // The clock stands still.
    d.hand_over(0, 0, |_| 0.3);
    let all = tapes(&e, |t| t.iter().any(|t| t.len() == FRAME));
    assert_eq!(all, [piece(0.3)]);
    s.stop();
}

#[test]
fn a_microphone_can_be_named() {
    for (mic, id) in [(Mic::Default, None), (Mic::Id("that one".into()), Some("that one"))] {
        let e = engine(vec![says(Speaker::Theirs, 1.0, "你好"), says(Speaker::Mine, 1.0, "謝謝你今天的時間")]);
        let (s, d) = clocked_with(sides(Source::Computer, mic), e, vec![]);
        let s = s.expect("it starts");
        let wanted = lock(&d.state.wanted).clone().unwrap();
        assert_eq!((wanted.system, wanted.mic), (Some(0), Some((1, id.map(String::from)))));
        d.play(0..75, &BOTH);
        until(&s, |g| finals(g).len() == 2);
        s.stop();
    }
}

// ---- (b) how loud

#[test]
fn levels_tell_each_side_and_when() {
    let (s, _, d) = recorded(CALL);
    d.play(0..50, &[(0, |t| if t < 0.5 { 0.3 } else { -0.05 }), MY_VOICE]);
    let all = levels(&s, up_to(1.0));
    for speaker in [Speaker::Theirs, Speaker::Mine] {
        let mut at = 0.0;
        for Level { span, peak, .. } in of(&all, speaker) {
            assert!((span.start - at).abs() < 0.001, "{speaker:?}: a gap or an overlap at {at}: {span:?}");
            assert!(span.end > span.start && span.end - span.start < PIECE + 0.001, "{span:?}");
            at = span.end;
            let meant = if speaker == Speaker::Mine { level(speaker, span.end) } else if span.end < 0.501 { 0.3 } else { 0.05 };
            assert!((peak - meant).abs() < 0.001, "{speaker:?} at {at}: {peak}, not {meant}");
        }
        assert!((at - 1.0).abs() < 0.001);
    }
    assert!(s.levels().is_empty(), "each is told once");
    s.stop();
}

/// The other side sends nothing, the clock stands still and the model isn't
/// ready: the sound itself still waits, but not how loud it is.
#[test]
fn levels_wait_for_nothing() {
    for (side, speaker) in [(0, Speaker::Theirs), (1, Speaker::Mine)] {
        let e = fake(Script { zh: Model { ready_after: FOREVER, ..Model::default() }, ..Script::default() });
        let (s, d) = clocked_with(CALL, e.clone(), vec![]);
        let s = s.unwrap();
        d.hand_over(side, 0, |_| 0.3);
        let all = levels(&s, |l| l.iter().any(|l| l.span.end > PIECE - 0.001));
        assert!(all.iter().all(|l| l.speaker == speaker && l.peak == 0.3), "{all:?}");
        assert!(e.ears().iter().all(|e| e.samples == 0), "this test shows nothing");
        drop(s);
    }
}

/// Of a long packet, and at another rate.
#[test]
fn a_long_packet_has_more_than_one_level() {
    let (s, _, d) = recorded(CALL);
    let mut samples = vec![0.0; 1600];
    // At 0.05 s; what is no number is nothing, and more than all is all.
    (samples[800], samples[100], samples[1500]) = (-0.4, f32::NAN, 1.5);
    d.send(Caught::Sound(0, Packet { at: UP, rate: 16000.0, samples }));
    let all = levels(&s, |l| l.iter().any(|l| l.span.end > 0.099));
    assert!(all.iter().all(|l| l.span.end - l.span.start < PIECE + 0.001), "{all:?}");
    let peak = |at: f64| all.iter().find(|l| l.span.start <= at + 1e-6 && at < l.span.end - 1e-6).map(|l| l.peak);
    assert_eq!([0.001, 0.0065, 0.05, 0.09375].map(peak), [Some(0.0), Some(0.0), Some(0.4), Some(1.0)]);
    s.stop();
}

/// Nobody takes them for half a minute: memory doesn't grow, the last ones stay,
/// and one side doesn't push out the other.
#[test]
fn levels_that_nobody_takes_dont_pile_up() {
    let (s, e, d) = recorded(CALL);
    for i in 0..1500 {
        d.play(i..i + 1, &BOTH);
        keeps_up(&e, i);
    }
    tapes(&e, |t| both_began(t) && t.iter().all(|t| t.len() == 1500 * FRAME));
    let all = s.levels();
    for speaker in [Speaker::Theirs, Speaker::Mine] {
        let l = of(&all, speaker);
        let (first, last) = (l.first().expect("none"), l.last().unwrap());
        assert!((last.span.end - 30.0).abs() < 0.001 && (19.0..21.0).contains(&first.span.start), "{speaker:?}: {first:?} to {last:?}");
    }
    s.stop();
}

/// As the device has it: what is left out as an echo is in the level.
#[test]
fn levels_are_from_before_the_echo_is_left_out() {
    let (s, e, d) = recorded(CALL);
    for i in 0..250 {
        d.play(i..i + 1, &[(0, talk), (1, echo)]);
        keeps_up(&e, i);
    }
    let all = levels(&s, up_to(5.0));
    s.stop();
    let tapes = tapes(&e, |t| t.iter().all(|t| t.len() == 250 * FRAME));
    let mic = tapes.iter().min_by(|a, b| loud(a, 0.0, 2.0).total_cmp(&loud(b, 0.0, 2.0))).unwrap();
    assert!(loud(mic, 4.0, 4.9) < 0.001, "this test shows nothing");
    let most = of(&all, Speaker::Mine).iter().filter(|l| l.span.start > 4.0).map(|l| l.peak).fold(0.0, f32::max);
    assert!(most > 0.03, "{most}");
}

/// How an app knows that they are done: some devices give nothing while it is
/// quiet, so there is no level then, but the time goes on.
#[test]
fn how_long_they_are_quiet_is_known() {
    let (s, _, d) = recorded(CALL);
    d.play(0..50, &BOTH);
    let all = levels(&s, up_to(1.0));
    let last = of(&all, Speaker::Theirs).last().unwrap().span.end;
    assert!((s.now() - 1.001).abs() < 1e-6, "{}", s.now());
    d.passed(65);
    assert!((s.now() - last - 0.301).abs() < 0.001, "quiet for {}", s.now() - last);
    sleep(Duration::from_millis(50));
    assert!(s.levels().is_empty());
    s.stop();
}

/// With samples both are there, too: apps test with them.
#[test]
fn samples_have_levels_and_a_time() {
    let samples = Input::Samples { theirs: voice(Speaker::Theirs, 3.0), mine: voice(Speaker::Mine, 2.0), realtime: false };
    let s = Session::start(samples, Lang::ZhTw, Arc::new(Recorder::default())).unwrap();
    let all = levels(&s, up_to(3.0));
    assert!((s.now() - 3.0).abs() < 0.001, "{}", s.now());
    assert!(of(&all, Speaker::Theirs).iter().all(|l| (l.peak - 0.002).abs() < 0.0001));
    assert!(of(&all, Speaker::Mine).iter().all(|l| (l.peak > 0.1) == (l.span.end < 2.001)));
    s.stop();
}

/// The one measurement: from the device to the app, half of them within 50 ms. A
/// computer that is busy with something else gets three tries.
#[test]
fn levels_are_quick() {
    let mut half = vec![];
    for _ in 0..3 {
        let (s, _) = listen(CALL, engine(vec![]), made());
        let (s, t, mut took) = (s.unwrap(), Instant::now(), vec![]);
        while t.elapsed() < Duration::from_millis(1500) {
            took.extend(s.levels().iter().filter(|l| l.speaker == Speaker::Theirs).map(|l| s.now() - l.span.end));
            sleep(Duration::from_millis(1));
        }
        s.stop();
        took.sort_by(f64::total_cmp);
        assert!(took.len() > 50, "only {} levels", took.len());
        half.push(took[took.len() / 2]);
        if half[half.len() - 1] < 0.05 {
            return;
        }
    }
    panic!("half of them take longer than {half:?} seconds");
}

// ---- (c) their sound from the app

/// Hands over each piece when it begins, with the microphone's.
fn feed(feeder: &Feeder, d: &Clocked, packets: std::ops::Range<usize>, theirs: Hears, mine: Hears) {
    for i in packets {
        let samples: Vec<f32> = (i * FRAME..(i + 1) * FRAME).map(|i| theirs(i as f64 / RATE)).collect();
        feeder.push(&samples).unwrap();
        d.play(i..i + 1, &[(1, mine)]);
    }
}

#[test]
fn the_apps_sound_goes_with_a_real_microphone() {
    let e = engine(vec![says(Speaker::Theirs, 1.0, "請自我介紹"), says(Speaker::Mine, 2.0, "謝謝你今天的時間")]);
    let (feeder, theirs) = fed();
    let (s, d) = clocked_with(sides(Source::Fed(theirs), Mic::Default), e.clone(), vec![]);
    let s = s.expect("it starts");
    let wanted = lock(&d.state.wanted).clone().unwrap();
    assert_eq!((wanted.system, wanted.mic), (None, Some((1, None))), "the computer's sound is nobody's business");
    feed(&feeder, &d, 0..125, THEIR_VOICE.1, MY_VOICE.1);
    let all = levels(&s, up_to(2.5));
    assert!(of(&all, Speaker::Theirs).iter().all(|l| l.peak < 0.01) && of(&all, Speaker::Mine).iter().all(|l| l.peak > 0.1));
    let mut got = until(&s, |g| finals(g).len() == 2);
    got.extend(s.stop());
    for ev in &got {
        if let Event::Final { speaker, span, .. } = ev {
            let at = if *speaker == Speaker::Theirs { 1.0 } else { 2.0 };
            assert!((span.end - at).abs() < 0.05, "{ev:?}");
        }
    }
    assert!(lost(&got).is_empty(), "{got:?}");
    assert!(e.ears().iter().all(|e| !e.altered), "changed, or at another time: {:?}", e.ears());
}

/// The practice plays the question aloud: its echo is left out as in a call.
#[test]
fn the_echo_of_the_apps_sound_is_left_out() {
    let (feeder, theirs) = fed();
    let (s, e, d) = recorded(sides(Source::Fed(theirs), Mic::Default));
    for i in 0..250 {
        feed(&feeder, &d, i..i + 1, talk, echo);
        keeps_up(&e, i);
    }
    s.stop();
    let tapes = tapes(&e, |t| t.iter().all(|t| t.len() == 250 * FRAME));
    let mic = tapes.iter().min_by(|a, b| loud(a, 0.0, 2.0).total_cmp(&loud(b, 0.0, 2.0))).unwrap();
    assert!(loud(mic, 0.5, 2.5) > 0.01 && loud(mic, 4.0, 4.9) < 0.001, "{} and then {}", loud(mic, 0.5, 2.5), loud(mic, 4.0, 4.9));
}

/// Without a microphone, nothing of the computer's is opened at all.
#[test]
fn the_apps_sound_alone_needs_no_device() {
    let (feeder, theirs) = fed();
    let (s, e, d) = recorded(sides(Source::Fed(theirs), Mic::Off));
    feeder.push(&ramp(0, 0.5)).unwrap();
    d.passed(30);
    let all = tapes(&e, |t| t.iter().any(|t| t.len() >= 24000));
    assert!(all.len() == 1 && all[0][..24000] == ramp(0, 0.5), "not as it was handed over");
    s.stop();
    assert!(d.state.began.load(SeqCst) == 0 && lock(&d.state.wanted).is_none(), "a device was opened");
}

/// More than two seconds never wait, whoever is slow; what was taken is all heard.
#[test]
fn too_fast_is_refused_and_nothing_is_lost() {
    let (feeder, theirs) = fed();
    assert_eq!(feeder.push(&ramp(0, AHEAD + 0.1)), Err(Refused::TooFast), "all at once");
    // Before it starts, too.
    (0..4).for_each(|i| feeder.push(&ramp(i * 24000, 0.5)).unwrap());
    assert_eq!(feeder.push(&piece(0.9)), Err(Refused::TooFast));
    let (s, e, d) = recorded(sides(Source::Fed(theirs), Mic::Off));
    assert_eq!(feeder.push(&piece(0.9)), Err(Refused::TooFast), "no time has gone by");
    d.passed(50);
    feeder.push(&ramp(96000, 1.0)).unwrap();
    let t = Instant::now();
    assert_eq!(feeder.push(&piece(0.9)), Err(Refused::TooFast));
    assert!(t.elapsed() < Duration::from_secs(1), "it waited");
    d.passed(151);
    let all = tapes(&e, |t| t.iter().any(|t| t.len() >= 144000));
    assert!(all[0][..144000] == ramp(0, 3.0), "not all of it, or not in order");
    s.stop();
}

/// Sound that is there early is no reason to hear it early: with the microphone
/// gone or off, nothing else would hold it back.
#[test]
fn it_is_heard_when_its_time_has_come() {
    for mic in [Mic::Default, Mic::Off] {
        let (feeder, theirs) = fed();
        let (s, e, d) = recorded(sides(Source::Fed(theirs), mic.clone()));
        if mic != Mic::Off {
            d.send(Caught::Lost(1, Why::NoDevice));
            until(&s, |g| !lost(g).is_empty());
        }
        feeder.push(&vec![0.3; 72000]).unwrap();
        for (packets, secs) in [(0, 0.0), (25, 0.5)] {
            d.passed(packets);
            let far = |t: &[Vec<f32>]| tape(t, 0.2..0.4).len() as f64 / RATE;
            tapes(&e, |t| far(t) >= secs);
            sleep(Duration::from_millis(100));
            let (heard, told) = (far(&tapes(&e, |_| true)), s.levels().last().map_or(0.0, |l| l.span.end));
            assert!(heard <= secs + 0.05 && told <= secs + 0.05, "{mic:?}: {heard} and {told} at {secs}");
        }
        d.passed(76);
        tapes(&e, |t| tape(t, 0.2..0.4).len() >= 72000);
        s.stop();
    }
}

/// An app's timer isn't exact: a piece that is a bit late leaves no gap in a
/// word. After a real pause it goes on at its own time, with silence before.
#[test]
fn a_bit_late_leaves_no_gap_and_a_pause_is_silence() {
    const { assert!(LATE > 0.1 && LATE < 0.4) };
    let (feeder, theirs) = fed();
    let (s, e, d) = recorded(sides(Source::Fed(theirs), Mic::Off));
    let mut now = 0;
    let mut pieces = |n: usize| {
        for _ in 0..n {
            feeder.push(&piece(0.3)).unwrap();
            now += 1;
            d.passed(now);
        }
        now
    };
    pieces(25);
    d.passed(30);
    now = 30;
    // The first of these is 0.1 s late: it goes to 0.5, not to 0.6.
    let mut pieces = |n: usize| {
        for _ in 0..n {
            feeder.push(&piece(0.3)).unwrap();
            now += 1;
            d.passed(now);
        }
    };
    pieces(25);
    d.passed(110);
    feeder.push(&piece(0.6)).unwrap();
    d.passed(112);
    // Later than `LATE` by a tenth of a second is a pause already.
    d.passed(126);
    feeder.push(&piece(0.8)).unwrap();
    d.passed(128);
    let all = tapes(&e, |t| t.iter().any(|t| t.contains(&0.8)));
    let t = &all[0];
    let (first, last) = (t.iter().position(|v| *v == 0.6).unwrap(), t.iter().rposition(|v| *v == 0.3).unwrap());
    assert!(t[..50 * FRAME].iter().all(|v| *v == 0.3), "a gap where it was only late");
    assert_eq!(last + 1, 50 * FRAME);
    assert!((first as f64 / RATE - 2.201).abs() < 0.002, "after the pause at {}", first as f64 / RATE);
    assert!(t[last + 1..first].iter().all(|v| *v == 0.0));
    let next = t.iter().position(|v| *v == 0.8).unwrap() as f64 / RATE;
    assert!((next - 2.521).abs() < 0.002, "after a short pause at {next}");
    let got = s.stop();
    assert!(lost(&got).is_empty(), "a pause is no failure: {got:?}");
}

/// What waits is still heard. Then it is quiet, at once and not half a second
/// late, so that the last words are written down; and the microphone goes on.
#[test]
fn its_end_is_silence_and_the_microphone_goes_on() {
    for dropped in [false, true] {
        for mic in [Mic::Default, Mic::Off] {
            let (feeder, theirs) = fed();
            let (s, e, d) = recorded(sides(Source::Fed(theirs), mic.clone()));
            feeder.push(&vec![0.03; 48000]).unwrap();
            if dropped { drop(feeder) } else { feeder.finish() }
            for i in 0..150 {
                if mic == Mic::Off { d.passed(i + 1) } else { d.play(i..i + 1, &[(1, |_| 0.2)]) }
            }
            let all = tapes(&e, |t| t.len() == if mic == Mic::Off { 1 } else { 2 } && t.iter().all(|t| t.len() >= 147 * FRAME));
            let theirs = tape(&all, 0.02..0.04);
            assert!(theirs.len() >= 147 * FRAME, "{mic:?}: the silence is late: {}", theirs.len() as f64 / RATE);
            assert_eq!((theirs.iter().filter(|v| **v == 0.03).count(), theirs[48000..].iter().any(|v| *v != 0.0)), (48000, false));
            if mic != Mic::Off {
                assert!(voiced(&all) >= 147 * FRAME);
            }
            let got = s.stop();
            assert!(lost(&got).is_empty(), "{got:?}");
        }
    }
}

#[test]
fn after_the_end_nobody_takes_it() {
    let over = |f: &Feeder, when: &str| assert_eq!(f.push(&piece(0.3)), Err(Refused::Over), "{when}");
    for stops in [true, false] {
        let (feeder, theirs) = fed();
        let (s, _, _) = recorded(sides(Source::Fed(theirs), Mic::Default));
        feeder.push(&piece(0.3)).unwrap();
        if stops { drop(s.stop()) } else { drop(s) }
        over(&feeder, "it was stopped, or dropped");
    }
    let (feeder, theirs) = fed();
    feeder.push(&piece(0.3)).unwrap();
    drop::<Fed>(theirs);
    over(&feeder, "it never began");
    let (feeder, theirs) = fed();
    let refuses = fake(Script { zh: Model { refuses: vec![0, 1], ..Model::default() }, ..Script::default() });
    assert!(clocked_with(sides(Source::Fed(theirs), Mic::Off), refuses, vec![]).0.is_err());
    let t = Instant::now();
    // What had begun may take a moment to end.
    while feeder.push(&[]) != Err(Refused::Over) {
        assert!(t.elapsed() < Duration::from_secs(2), "it couldn't start");
        sleep(TICK);
    }
}

/// Without a permission for the microphone the practice still has its questions.
#[test]
fn without_its_microphone_the_apps_sound_goes_on() {
    let e = engine(vec![says(Speaker::Theirs, 1.0, "請自我介紹")]);
    let (feeder, theirs) = fed();
    let (s, d) = clocked_with(sides(Source::Fed(theirs), Mic::Default), e, vec![(1, Why::NoPermission)]);
    let s = s.expect("one side is enough");
    for i in 0..75 {
        feeder.push(&(i * FRAME..(i + 1) * FRAME).map(|i| THEIR_VOICE.1(i as f64 / RATE)).collect::<Vec<_>>()).unwrap();
        d.passed(i + 1);
    }
    let mut got = until(&s, |g| !finals(g).is_empty() && !lost(g).is_empty());
    got.extend(s.stop());
    assert_eq!((finals(&got), lost(&got)), (vec![(Speaker::Theirs, "請自我介紹")], vec![(Speaker::Mine, Why::NoPermission)]));
}

/// Nor does it matter how the microphone goes, or if it is the devices that say
/// there is none.
#[test]
fn a_microphone_that_goes_leaves_the_apps_sound() {
    for how in 0..3 {
        let (feeder, theirs) = fed();
        let (s, e, d) = recorded(sides(Source::Fed(theirs), Mic::Default));
        feed(&feeder, &d, 0..25, |_| 0.3, |_| 0.2);
        match how {
            0 => d.send(Caught::Lost(1, Why::NoDevice)),
            1 => d.go_away(),
            _ => d.send(Caught::NewDevice(1)),
        }
        for i in 25..100 {
            feeder.push(&piece(0.3)).unwrap();
            d.passed(i + 1);
        }
        // A new microphone that says nothing yet is waited for, half a second.
        d.passed(130);
        let all = tapes(&e, |t| tape(t, 0.25..0.35).len() >= 98 * FRAME);
        assert!(tape(&all, 0.25..0.35)[..98 * FRAME].iter().all(|v| *v == 0.3), "{how}: broken off");
        let got = s.stop();
        let gone: Vec<Speaker> = lost(&got).iter().map(|l| l.0).collect();
        assert_eq!(gone, if how == 2 { vec![] } else { vec![Speaker::Mine] }, "{how}: {got:?}");
    }
    // `listen` fails, as it has nothing else to open.
    let (feeder, theirs) = fed();
    let (s, d) = listen(sides(Source::Fed(theirs), Mic::Default), engine(vec![]), Made { missing: vec![(1, Why::NoDevice)], ..made() });
    let s = s.expect("one side is enough");
    feeder.push(&piece(0.3)).unwrap();
    let got = until(&s, |g| !lost(g).is_empty());
    assert_eq!(lost(&got)[0].0, Speaker::Mine);
    s.stop();
    ended(&d.state);
}

// ---- another language from now on

/// How long the new language loads here, in which the test plays on.
const LOADS: Duration = Duration::from_secs(2);

#[test]
fn a_language_from_now_on_takes_nothing_back() {
    let line = |lang, at: f64, what| Line { speaker: Speaker::Theirs, lang, at, what };
    let said = |text: &str, start, end| What::Final(text.into(), Span { start, end });
    let e = fake(Script {
        en: Model { ready_after: LOADS, ..Model::default() },
        lines: vec![
            line(Lang::ZhTw, 1.0, said("第一句", 0.4, 0.9)),
            // Said while the new one loads.
            line(Lang::ZhTw, 2.5, said("第二句", 1.8, 2.4)),
            line(Lang::ZhTw, 2.9, What::Partial("第三句說到".into(), Span { start: 2.6, end: 2.9 })),
            // What it is only sure of at its end.
            line(Lang::ZhTw, f64::INFINITY, said("第三句說到一半", 2.6, 2.95)),
            // None of this is heard again.
            line(Lang::EnUs, 1.0, said("one", 0.4, 0.9)),
            line(Lang::EnUs, 2.5, said("two", 1.8, 2.4)),
            line(Lang::EnUs, 4.0, said("four", 3.4, 3.9)),
        ],
        ..Script::default()
    });
    let (s, d) = clocked_with(CALL, e.clone(), vec![]);
    let s = s.unwrap();
    d.play(0..75, &BOTH);
    let mut got = until(&s, |g| finals(g).len() == 1);
    s.set_lang_from_now(Lang::EnUs);
    d.play(75..150, &BOTH);
    got.extend(until(&s, |g| g.iter().filter(|e| matches!(e, Event::Lang { lang: Lang::EnUs, .. })).count() == 2));
    d.play(150..225, &BOTH);
    got.extend(until(&s, |g| finals(g).iter().any(|f| f.1 == "four")));
    got.extend(s.stop());
    assert_eq!(finals(&got).iter().map(|f| f.1).collect::<Vec<_>>(), ["第一句", "第二句", "第三句說到一半", "four"]);
    let place = |what: &dyn Fn(&Event) -> bool| got.iter().position(what).unwrap();
    let from = got.iter().find_map(|e| if let Event::Lang { speaker: Speaker::Theirs, from, .. } = e { Some(*from) } else { None }).unwrap();
    assert!((from - 3.0).abs() < 0.03, "from {from}");
    let third = place(&|e| matches!(e, Event::Final { text, .. } if text == "第三句說到一半"));
    assert!(third < place(&|e| matches!(e, Event::Lang { speaker: Speaker::Theirs, .. })), "its last words come before the change: {got:?}");
    // The new one goes on where the old one ended: no sound twice, none left out.
    for side in [Speaker::Theirs, Speaker::Mine] {
        let ears = e.ears();
        let ear = |lang| ears.iter().find(|e| e.lang == lang && e.speaker == Some(side)).unwrap();
        let (old, new) = (ear(Lang::ZhTw), ear(Lang::EnUs));
        assert!((new.from - old.to).abs() < 0.001 && old.finished, "{side:?}: {old:?} then {new:?}");
    }
    assert!(lost(&got).is_empty(), "{got:?}");
}

#[test]
fn a_language_from_now_on_that_fails_changes_nothing() {
    let e = fake(Script { en: Model { refuses: vec![0, 1], ..Model::default() }, lines: vec![says(Speaker::Theirs, 2.0, "還是中文")], ..Script::default() });
    let (s, d) = clocked_with(CALL, e.clone(), vec![]);
    let s = s.unwrap();
    d.play(0..50, &BOTH);
    s.set_lang_from_now(Lang::EnUs);
    let mut got = until(&s, |g| g.iter().filter(|e| matches!(e, Event::LangFailed { .. })).count() == 2);
    d.play(50..125, &BOTH);
    got.extend(until(&s, |g| !finals(g).is_empty()));
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Theirs, "還是中文")]);
    assert!(lost(&got).is_empty() && !got.iter().any(|e| matches!(e, Event::Lang { .. })), "{got:?}");
}
