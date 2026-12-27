//! No device is opened here: the computer is made up, and its time too, but for
//! the tests of the threads.

use std::collections::HashMap;
use std::sync::mpsc::sync_channel;

use super::*;
use crate::capture::{FRAME, RATE, Timeline};

/// As long as the computer has been on.
const UP: f64 = 54321.0;
const MUSIC: &str = "loudspeakers";
const CALLS: &str = "headset";
const MIC: &str = "microphone";
const OTHER: &str = "another microphone";
const USUAL: What = What::Microphone(None);

struct Made(Mutex<State>);

struct State {
    now: f64,
    /// Time goes on by itself since then: for the tests of the threads.
    runs: Option<Instant>,
    may: Access,
    usual: HashMap<Usual, &'static str>,
    devices: HashMap<&'static str, Device>,
    /// Opening one of these takes until it isn't here any more.
    stuck: Vec<&'static str>,
    /// Reading it is a mistake in the program.
    panics: Option<&'static str>,
}

impl State {
    fn clock(&self) -> f64 {
        self.now + self.runs.map_or(0.0, |t| t.elapsed().as_secs_f64())
    }
}

struct Device {
    wave: Wave,
    /// It can't be opened.
    refuses: Option<Fault>,
    /// What it hands over, and then that it broke, if it did.
    has: VecDeque<Piece>,
    broke: Option<Fault>,
    opened: usize,
    open: usize,
}

struct Open(Arc<Made>, String);

fn floats(rate: u32, channels: u16) -> Wave {
    Wave { kind: FLOAT, bits: 32, channels, rate, frame: 4 * channels }
}

fn made() -> Arc<Made> {
    let device = |wave| Device { wave, refuses: None, has: VecDeque::new(), broke: None, opened: 0, open: 0 };
    let devices = HashMap::from([(MUSIC, device(floats(48000, 2))), (CALLS, device(floats(16000, 1))), (MIC, device(floats(48000, 1))), (OTHER, device(floats(44100, 1)))]);
    let usual = HashMap::from([(Usual::Microphone, MIC), (Usual::Calls, MUSIC), (Usual::Sound, MUSIC)]);
    Arc::new(Made(Mutex::new(State { now: UP, runs: None, may: Access::Granted, usual, devices, stuck: vec![], panics: None })))
}

impl Made {
    fn set<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    fn device<T>(&self, id: &str, f: impl FnOnce(&mut Device) -> T) -> T {
        self.set(|s| f(s.devices.get_mut(id).expect("a device")))
    }

    /// It is unplugged, by which it breaks, or plugged in.
    fn plug(&self, id: &str, there: bool) {
        self.device(id, |d| {
            d.refuses = (!there).then_some(Fault::Gone);
            d.broke = d.refuses.clone();
        });
    }

    /// It hands over the 10 ms before now, all at this level.
    fn hears(&self, id: &str, level: f32) {
        let now = self.set(|s| s.clock());
        self.device(id, |d| {
            let frames = d.wave.rate as usize / 100;
            let bytes = level.to_le_bytes().repeat(frames * d.wave.channels as usize);
            d.has.push_back(Piece { frames, bytes: Some(bytes), at: Some(now - 0.01) });
        });
    }

    fn open(&self) -> usize {
        self.set(|s| s.devices.values().map(|d| d.open).sum())
    }
}

/// `Computer` is for what is shared.
struct Shared(Arc<Made>);

impl Computer for Shared {
    type Listening = Open;

    fn clock(&self) -> f64 {
        self.0.set(|s| s.clock())
    }

    fn may(&self) -> Access {
        self.0.set(|s| s.may)
    }

    fn usual(&self, which: Usual) -> Result<String, Fault> {
        self.0.set(|s| {
            let id = *s.usual.get(&which).ok_or(Fault::Gone)?;
            Ok(id.to_string())
        })
    }

    fn open(&self, kind: Kind, id: &str) -> Result<Open, Fault> {
        while self.0.set(|s| s.stuck.contains(&id)) {
            sleep(TICK);
        }
        assert_eq!(kind == Kind::Microphone, [MIC, OTHER].contains(&id), "{id} is no {kind:?}");
        self.0.device(id, |d| {
            if let Some(fault) = &d.refuses {
                return Err(fault.clone());
            }
            d.opened += 1;
            d.open += 1;
            d.broke = None;
            Ok(())
        })?;
        Ok(Open(self.0.clone(), id.into()))
    }
}

impl Listening for Open {
    fn wave(&self) -> Wave {
        self.0.device(&self.1, |d| d.wave)
    }

    fn read(&mut self) -> Result<Option<Piece>, Fault> {
        assert_ne!(self.0.set(|s| s.panics), Some(&*self.1), "as the test wants it");
        self.0.device(&self.1, |d| match (d.has.pop_front(), &d.broke) {
            (None, Some(fault)) => Err(fault.clone()),
            (piece, _) => Ok(piece),
        })
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.device(&self.1, |d| d.open -= 1);
    }
}

/// One side in the test's own time.
struct Run {
    made: Arc<Made>,
    side: Side<Shared>,
    from: Receiver<Caught>,
    /// Seconds since it began.
    t: f64,
}

fn run(made: &Arc<Made>, what: What) -> Result<Run, Why> {
    run_with(made, what, 100_000)
}

fn run_with(made: &Arc<Made>, what: What, room: usize) -> Result<Run, Why> {
    let (to, from) = sync_channel(room);
    let side = Side::begin(Arc::new(Shared(made.clone())), Arc::default(), 7, what, to)?;
    Ok(Run { made: made.clone(), side, from, t: 0.0 })
}

impl Run {
    /// Goes on for so long; `each` 10 ms the devices do something. When it was
    /// lost, and why.
    fn on(&mut self, secs: f64, each: impl Fn(&Made, f64)) -> Option<(f64, Why)> {
        for _ in 0..(secs * 100.0).round() as usize {
            self.t += 0.01;
            self.made.set(|s| s.now += 0.01);
            each(&self.made, self.t);
            if let Some(why) = self.side.step() {
                return Some((self.t, why));
            }
        }
        None
    }

    fn got(&self) -> Vec<Caught> {
        self.from.try_iter().collect()
    }
}

fn packets(got: &[Caught]) -> Vec<&Packet> {
    got.iter().filter_map(|c| if let Caught::Sound(7, p) = c { Some(p) } else { None }).collect()
}

fn renewed(got: &[Caught]) -> usize {
    got.iter().filter(|c| matches!(c, Caught::NewDevice(7))).count()
}

fn levels(got: &[Caught]) -> Vec<f32> {
    packets(got).iter().map(|p| p.samples[0]).collect()
}

fn says(why: &Why, what: &str) -> bool {
    matches!(why, Why::Failed(text) if text.contains(what))
}

fn talks(made: &Made, _: f64) {
    made.hears(MIC, 0.5);
}

// ---- the sound ----

#[test]
fn every_format_comes_out_as_mono() {
    let shorts: Vec<u8> = [16384i16, 0, -32768, -16384].iter().flat_map(|v| v.to_le_bytes()).collect();
    // 24 bits in the upper part of 32.
    let ints: Vec<u8> = [1i32 << 30, i32::MIN].iter().flat_map(|v| v.to_le_bytes()).collect();
    let packed = vec![0, 0, 0x40, 0, 0, 0x80];
    let six: Vec<u8> = [0.5f32, 0.25, 0.9, 0.9, 0.9, 0.9].iter().flat_map(|v| v.to_le_bytes()).collect();
    for (kind, bits, channels, rate, bytes, want) in [
        (PCM, 16, 2, 44100, shorts, vec![0.25, -0.75]),
        (PCM, 32, 1, 96000, ints, vec![0.5, -1.0]),
        (PCM, 24, 1, 16000, packed, vec![0.5, -1.0]),
        (FLOAT, 32, 6, 48000, six, vec![0.375]),
    ] {
        let made = made();
        let piece = Piece { frames: want.len(), bytes: Some(bytes), at: Some(UP) };
        made.device(MIC, |d| {
            d.wave = Wave { kind, bits, channels, rate, frame: channels * bits / 8 };
            d.has.push_back(piece);
        });
        let mut r = run(&made, USUAL).unwrap();
        r.on(0.01, |_, _| {});
        let got = r.got();
        let p = packets(&got)[0];
        assert_eq!((p.rate, &p.samples), (rate as f64, &want), "{kind} {bits} {channels}");
    }
}

#[test]
fn a_format_that_cant_be_read_is_told_at_once() {
    let good = floats(48000, 2);
    for wave in [
        Wave { kind: 6, ..good },
        Wave { kind: PCM, bits: 8, frame: 2, ..good },
        Wave { frame: 12, ..good },
        Wave { channels: 0, frame: 0, ..good },
        Wave { rate: 0, ..good },
        Wave { rate: 1_000_000, ..good },
    ] {
        let made = made();
        made.device(MIC, |d| d.wave = wave);
        let why = run(&made, USUAL).err().expect("it can't be read");
        assert!(says(&why, "can't be read"), "{wave:?}: {why:?}");
        assert_eq!(made.open(), 0, "it is kept open");
    }
}

/// What Windows calls silent may have anything in its buffer.
#[test]
fn silence_is_silence() {
    let made = made();
    made.device(MIC, |d| d.has.push_back(Piece { frames: 480, bytes: None, at: Some(UP) }));
    let mut r = run(&made, USUAL).unwrap();
    r.on(0.01, |_, _| {});
    let got = r.got();
    assert_eq!(packets(&got)[0].samples, vec![0.0; 480]);
}

/// The same moment in devices with other rates is the same place in the end.
#[test]
fn both_sides_are_on_one_timeline() {
    let made = made();
    let (to, from) = sync_channel(1000);
    let awake: Arc<Awake> = Arc::default();
    let mut sides = [(0, What::Playing), (1, What::Microphone(Some(OTHER.into())))].map(|(side, what)| Side::begin(Arc::new(Shared(made.clone())), awake.clone(), side, what, to.clone()).unwrap());
    let mut line = Timeline::new(UP, 2);
    let mut out = [vec![], vec![]];
    for i in 1..=200 {
        made.set(|s| s.now += 0.01);
        // From 1 s on; what is read comes late now and then.
        let level = if i > 100 { 0.5 } else { 0.0 };
        made.hears(MUSIC, level);
        made.hears(OTHER, level);
        if i % 7 == 0 || i == 200 {
            sides.iter_mut().for_each(|s| assert_eq!(s.step(), None));
        }
        for c in from.try_iter() {
            let Caught::Sound(side, packet) = c else { panic!("{c:?}") };
            line.push(side, packet);
        }
        while let Some(frame) = line.pull(made.set(|s| s.now)) {
            out.iter_mut().zip(frame).for_each(|(o, f)| o.extend(f));
        }
    }
    let begins = out.map(|o| o.iter().position(|v| *v > 0.25).expect("sound") as f64 / RATE);
    assert!(begins.iter().all(|b| (b - 1.0).abs() < 0.002), "{begins:?}");
}

#[test]
fn a_time_that_cant_be_right_is_not_used() {
    let mut times = Times::default();
    assert_eq!(times.place(Some(99.5), 0.01, 100.0), 99.5, "it was read late");
    for wrong in [None, Some(-100.0), Some(-3.0), Some(1.0), Some(f64::NAN), Some(f64::INFINITY)] {
        let mut times = Times::default();
        let mut placed = |now: f64| times.place(wrong.map(|w| now + w), 0.01, now);
        assert!((placed(100.0) - 99.99).abs() < 1e-9, "{wrong:?}");
        // The next follows, though it is read a bit later.
        assert!((placed(100.05) - 100.0).abs() < 1e-9, "{wrong:?}");
        // After a pause it doesn't.
        assert!((placed(103.0) - 102.99).abs() < 1e-9, "{wrong:?}");
    }
}

#[test]
fn sleep_takes_no_time() {
    let awake = Awake::default();
    let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-6, "{a} is not {b}");
    assert_eq!((awake.now(100.0), awake.now(109.0)), (100.0, 109.0), "opening may take that long");
    near(awake.now(3709.0), 109.0);
    near(awake.now(3710.0), 110.0);
    near(awake.of(3709.5), 109.5);
    // Another thread looked a moment before.
    near(awake.now(3709.9), 109.9);
    near(awake.now(3710.1), 110.1);
    // It slept again.
    near(awake.now(7310.1), 110.1);
}

/// After an hour the sound goes on where it was, without an hour of silence.
#[test]
fn it_goes_on_after_sleep() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    assert_eq!(r.on(1.0, talks), None);
    made.set(|s| s.now += 3600.0);
    // The microphone needs three seconds.
    made.plug(MIC, false);
    assert_eq!(r.on(3.0, |_, _| {}), None);
    made.plug(MIC, true);
    assert_eq!(r.on(2.0, talks), None);
    let got = r.got();
    let last = packets(&got).last().unwrap().at - UP;
    assert_eq!(renewed(&got), 1);
    assert!((1.9..6.1).contains(&last), "at {last}");
}

/// It sleeps, wakes, and needs a moment: that hour was no silence.
#[test]
fn a_microphone_isnt_quiet_because_the_computer_slept() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    assert_eq!(r.on(1.0, talks), None);
    made.set(|s| s.now += 3600.0);
    assert_eq!(r.on(3.0, |_, _| {}), None);
    assert_eq!(r.on(1.0, talks), None);
    assert_eq!((renewed(&r.got()), made.device(MIC, |d| d.opened)), (0, 1));
}

/// It was gone already when the computer went to sleep.
#[test]
fn what_was_gone_before_sleep_has_all_its_time_after() {
    for back in [true, false] {
        let made = made();
        let mut r = run(&made, USUAL).unwrap();
        assert_eq!(r.on(1.0, talks), None);
        made.plug(MIC, false);
        assert_eq!(r.on(8.0, |_, _| {}), None);
        made.set(|s| s.now += 3600.0);
        assert_eq!(r.on(9.0, |_, _| {}), None, "it had no time to come back");
        made.plug(MIC, back);
        let lost = r.on(3.0, talks);
        if back {
            assert_eq!(lost, None);
            assert!(packets(&r.got()).len() > 300);
        } else {
            let (at, why) = lost.expect("it is silent for ever");
            assert!((18.9..20.0).contains(&at) && why == Why::NoDevice, "{at}: {why:?}");
        }
    }
}

// ---- the devices ----

#[test]
fn an_unplugged_microphone_may_come_back() {
    let made = made();
    let mut r = run(&made, What::Microphone(Some(OTHER.into()))).unwrap();
    let talk = |made: &Made, _: f64| made.hears(OTHER, 0.5);
    assert_eq!(r.on(1.0, talk), None);
    made.plug(OTHER, false);
    assert_eq!(r.on(8.0, |_, _| {}), None, "it waits for it");
    assert_eq!(renewed(&r.got()), 1, "told once");
    made.plug(OTHER, true);
    assert_eq!(r.on(20.0, talk), None);
    assert!(packets(&r.got()).len() > 1900);
    // Not again.
    made.plug(OTHER, false);
    let (at, why) = r.on(60.0, |_, _| {}).expect("it is silent for ever");
    assert!((38.9..40.0).contains(&at), "after {at}");
    assert_eq!((why, made.open()), (Why::NoDevice, 0));
    assert_eq!(made.device(MIC, |d| d.opened), 0, "the person chose another");
}

/// What was read before it broke counts, and comes before the news.
#[test]
fn the_last_sound_comes_before_the_news() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    made.hears(MIC, 0.1);
    made.hears(MIC, 0.2);
    made.device(MIC, |d| d.broke = Some(Fault::Gone));
    r.on(0.2, |_, _| {});
    let got = r.got();
    assert!(matches!(&got[..], [Caught::Sound(..), Caught::Sound(..), Caught::NewDevice(7)]), "{got:?}");
}

#[test]
fn another_default_is_taken_at_once() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    assert_eq!(r.on(1.0, talks), None);
    made.set(|s| s.usual.insert(Usual::Microphone, OTHER));
    assert_eq!(r.on(1.0, |made, _| (made.hears(MIC, 0.5), made.hears(OTHER, 0.25)).0), None);
    let got = r.got();
    assert_eq!((renewed(&got), made.open()), (1, 1), "the old one is let go");
    let other = levels(&got).iter().filter(|l| **l == 0.25).count();
    assert!(other >= 85, "{other} of 100");
    // The computer's sound too, if either of the two is another.
    for which in [Usual::Calls, Usual::Sound] {
        let made = self::made();
        let mut r = run(&made, What::Playing).unwrap();
        assert_eq!(r.on(1.0, |_, _| {}), None);
        made.set(|s| s.usual.insert(which, CALLS));
        assert_eq!(r.on(1.0, |made, _| made.hears(CALLS, 0.25)), None);
        assert!(levels(&r.got()).len() >= 85, "{which:?}");
        assert_eq!(made.open(), 2, "{which:?}");
    }
}

/// A headset is another device for calls than for music.
#[test]
fn a_call_is_heard_wherever_it_is_played() {
    let made = made();
    made.set(|s| s.usual.insert(Usual::Calls, CALLS));
    let mut r = run(&made, What::Playing).unwrap();
    // Only the one for everything, while the other plays silence.
    r.on(1.0, |made, _| (made.hears(MUSIC, 0.1), made.hears(CALLS, 0.0)).0);
    assert_eq!(levels(&r.got()), vec![0.1; 100]);
    // A call: only that, also in a pause of it.
    r.on(1.0, |made, _| (made.hears(MUSIC, 0.1), made.hears(CALLS, 0.2)).0);
    assert_eq!(levels(&r.got()), vec![0.2; 100]);
    r.on(0.5, |made, _| (made.hears(MUSIC, 0.1), made.hears(CALLS, 0.0)).0);
    assert_eq!(levels(&r.got()), vec![0.0; 50]);
    // It is over.
    r.on(2.0, |made, _| (made.hears(MUSIC, 0.1), made.hears(CALLS, 0.0)).0);
    let got = levels(&r.got());
    assert!((145..=155).contains(&got.iter().filter(|l| **l == 0.1).count()), "{got:?}");
}

/// Calls are played on one and all else on another.
fn two() -> Arc<Made> {
    let made = made();
    made.set(|s| s.usual.insert(Usual::Calls, CALLS));
    made
}

fn both(made: &Made, _: f64) {
    made.hears(MUSIC, 0.1);
    made.hears(CALLS, 0.2);
}

#[test]
fn one_loudspeaker_that_cant_be_opened_leaves_the_other() {
    for (id, other, level) in [(CALLS, MUSIC, 0.1), (MUSIC, CALLS, 0.2)] {
        for fault in [Fault::InUse, Fault::Gone, Fault::Other("no".into())] {
            let made = two();
            made.device(id, |d| d.refuses = Some(fault));
            let mut r = run(&made, What::Playing).expect("the other can be heard");
            assert_eq!(r.on(30.0, |made, _| made.hears(other, level)), None);
            let got = r.got();
            assert_eq!((levels(&got), renewed(&got)), (vec![level; 3000], 0), "without {id}");
            // It can be had again: the call is what is heard.
            made.plug(id, true);
            assert_eq!(r.on(11.0, |_, _| {}), None);
            r.on(1.0, both);
            assert_eq!((levels(&r.got()), made.open()), (vec![0.2; 100], 2), "with {id}");
        }
    }
    // Windows knows of only one.
    for which in [Usual::Calls, Usual::Sound] {
        let made = made();
        made.set(|s| s.usual.remove(&which));
        assert_eq!(run(&made, What::Playing).expect("one is there").on(20.0, |_, _| {}), None, "{which:?}");
    }
    // With none there is nothing.
    let made = two();
    [MUSIC, CALLS].iter().for_each(|id| made.device(id, |d| d.refuses = Some(Fault::InUse)));
    assert!(says(&run(&made, What::Playing).err().unwrap(), "another program"));
}

#[test]
fn one_loudspeaker_that_breaks_leaves_the_other() {
    for (id, other, level) in [(CALLS, MUSIC, 0.1), (MUSIC, CALLS, 0.2)] {
        let made = two();
        let mut r = run(&made, What::Playing).unwrap();
        r.on(1.0, both);
        assert_eq!(levels(&r.got()), vec![0.2; 100]);
        made.plug(id, false);
        assert_eq!(r.on(60.0, |made, _| made.hears(other, level)), None);
        let got = r.got();
        assert_eq!((levels(&got), renewed(&got)), (vec![level; 6000], 0), "without {id}");
        // Tried now and then, not all the time.
        made.plug(id, true);
        assert_eq!(r.on(11.0, |_, _| {}), None);
        assert_eq!((made.open(), made.device(id, |d| d.opened)), (2, 2));
        // Both.
        [MUSIC, CALLS].iter().for_each(|id| made.plug(id, false));
        let (at, why) = r.on(60.0, |_, _| {}).expect("it is silent for ever");
        assert!((82.0..83.5).contains(&at) && why == Why::NoDevice, "{at}: {why:?}");
        assert_eq!(made.open(), 0);
    }
}

/// It opens each time and breaks at once: that takes time from the other.
#[test]
fn a_loudspeaker_that_breaks_each_time_is_tried_less_often() {
    let made = two();
    let mut r = run(&made, What::Playing).unwrap();
    let lost = r.on(60.0, |made, _| {
        made.device(CALLS, |d| d.broke = Some(Fault::Gone));
        made.hears(MUSIC, 0.1);
    });
    assert_eq!((lost, renewed(&r.got())), (None, 0));
    let opened = made.device(CALLS, |d| d.opened);
    assert!((5..=12).contains(&opened), "{opened} times");
}

#[test]
fn another_program_with_the_device_to_itself_is_told() {
    let in_use = |d: &mut Device| (d.refuses, d.broke) = (Some(Fault::InUse), Some(Fault::Gone));
    for (id, what) in [(MIC, USUAL), (MUSIC, What::Playing)] {
        let made = made();
        let mut r = run(&made, what.clone()).unwrap();
        assert_eq!(r.on(1.0, |_, _| {}), None);
        made.device(id, in_use);
        let (at, why) = r.on(60.0, |_, _| {}).expect("it is silent for ever");
        assert!((11.0..12.0).contains(&at) && says(&why, "another program"), "{at}: {why:?}");
        // And if it has it from the beginning.
        assert!(says(&run(&made, what).err().unwrap(), "another program"));
    }
}

#[test]
fn permission_that_is_taken_back_is_told_soon() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    assert_eq!(r.on(1.0, talks), None);
    made.set(|s| s.may = Access::Denied);
    // Windows goes on, with silence.
    let (at, why) = r.on(60.0, |made, _| made.hears(MIC, 0.0)).expect("nobody says so");
    assert!(at < 1.7 && why == Why::NoPermission, "{at}: {why:?}");
    // What the computer plays needs none.
    let mut r = run(&made, What::Playing).unwrap();
    assert_eq!(r.on(1.0, |_, _| {}), None);
    // Windows refuses, whatever it said before.
    made.device(MUSIC, |d| d.broke = Some(Fault::Denied));
    assert_eq!(r.on(1.0, |_, _| {}).map(|l| l.1), Some(Why::NoPermission));
}

/// Windows was seen to give a wrong answer now and then.
#[test]
fn one_wrong_answer_doesnt_lose_the_microphone() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    for _ in 0..5 {
        made.set(|s| s.may = Access::NotAsked);
        assert_eq!(r.on(0.3, talks), None);
        made.set(|s| s.may = Access::Granted);
        assert_eq!(r.on(0.3, talks), None);
    }
    let got = r.got();
    assert_eq!((packets(&got).len(), renewed(&got)), (300, 0));
    let answers = |says: &[i32]| {
        let mut left = says.iter();
        (sure(|| *left.next().expect("asked too often"), || {}), left.len())
    };
    assert_eq!(answers(&[4, 3]), (Access::Granted, 1), "that is believed");
    assert_eq!(answers(&[3, 3, 4, 3]), (Access::Granted, 1));
    assert_eq!(answers(&[3, 2, 3]), (Access::Denied, 1));
    assert_eq!(answers(&[3; 5]), (Access::NotAsked, 0));
}

/// Opening it could make Windows ask the person.
#[test]
fn a_microphone_is_not_opened_without_permission() {
    for may in [Access::Denied, Access::NotAsked] {
        let made = made();
        made.set(|s| s.may = may);
        assert_eq!(run(&made, USUAL).err(), Some(Why::NoPermission));
        assert_eq!(made.device(MIC, |d| d.opened), 0, "{may:?}");
    }
}

#[test]
fn a_microphone_that_sends_nothing_is_begun_anew_and_then_lost() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    assert_eq!(r.on(1.0, talks), None);
    let (at, why) = r.on(60.0, |_, _| {}).expect("it is silent for ever");
    assert!((10.5..12.5).contains(&at) && says(&why, "no sound"), "{at}: {why:?}");
    assert_eq!(made.device(MIC, |d| d.opened), 2);
}

/// Nothing comes from it while nothing is played.
#[test]
fn a_quiet_loudspeaker_is_fine() {
    let made = made();
    let mut r = run(&made, What::Playing).unwrap();
    assert_eq!(r.on(600.0, |_, _| {}), None);
    assert_eq!((renewed(&r.got()), made.device(MUSIC, |d| d.opened)), (0, 1));
}

#[test]
fn a_device_that_breaks_again_and_again_is_lost() {
    let made = made();
    let mut r = run(&made, USUAL).unwrap();
    let (at, why) = r.on(60.0, |made, _| made.device(MIC, |d| d.broke = Some(Fault::Gone))).expect("for ever");
    assert!(at < 10.0 && says(&why, "again and again"), "{at}: {why:?}");
}

#[test]
fn the_last_device_that_goes_is_told() {
    for what in [USUAL, What::Playing] {
        let made = made();
        let mut r = run(&made, what).unwrap();
        // It doesn't even say that it broke.
        made.set(|s| s.usual.clear());
        let (at, why) = r.on(60.0, |_, _| {}).expect("it is silent for ever");
        assert!((10.0..11.0).contains(&at) && why == Why::NoDevice, "{at}: {why:?}");
    }
}

#[test]
fn what_windows_says_is_understood() {
    for (code, want) in [
        (0x88890004, Why::NoDevice),
        (0x88890026, Why::NoDevice),
        (0x80070490, Why::NoDevice),
        (0x80070005, Why::NoPermission),
        (0x8889000A, failed("another program has the device to itself")),
        (0x88890010, failed("Windows' sound service doesn't run")),
        (0x88890008, failed("Windows says 88890008: so")),
    ] {
        assert_eq!(why(fault(code, "so")), want, "{code:x}");
    }
    // 1 is `NotDeclaredByApp`: nothing is known.
    let all = [Access::Denied, Access::Granted, Access::Denied, Access::NotAsked, Access::Granted, Access::Denied];
    assert_eq!([0, 1, 2, 3, 4, 5].map(may), all);
}

// ---- nobody takes it ----

#[test]
fn what_isnt_taken_for_a_while_is_kept_in_order() {
    let made = made();
    let mut r = run_with(&made, USUAL, 100).unwrap();
    assert_eq!(r.on(5.0, talks), None);
    let mut got = r.got();
    while got.len() < 500 {
        r.on(0.01, |_, _| {});
        let more = r.got();
        assert!(!more.is_empty(), "only {}", got.len());
        got.extend(more);
    }
    let times: Vec<f64> = packets(&got).iter().map(|p| p.at - UP).collect();
    assert!(times.iter().enumerate().all(|(i, at)| (at - i as f64 * 0.01).abs() < 1e-6), "{times:?}");
}

#[test]
fn what_is_never_taken_loses_the_side() {
    let made = made();
    let mut r = run_with(&made, USUAL, 100).unwrap();
    let (at, why) = r.on(60.0, talks).expect("it is kept for ever");
    assert!((6.0..6.1).contains(&at) && says(&why, "taken"), "{at}: {why:?}");
    // It is told once there is room, after the sound, with the device let go.
    let (side, from) = (r.side, r.from);
    let t = std::thread::spawn(move || {
        let got: Vec<Caught> = from.iter().collect();
        got
    });
    side.lose(why.clone(), || false);
    let got = t.join().unwrap();
    assert_eq!((packets(&got).len(), made.open()), (601, 0));
    assert!(matches!(got.last(), Some(Caught::Lost(7, w)) if *w == why));
}

// ---- the threads ----

/// Only so that a test that fails ends.
const FOREVER: Duration = Duration::from_secs(60);

fn eventually(what: &str, done: impl Fn() -> bool) {
    let t = Instant::now();
    while !done() {
        assert!(t.elapsed() < FOREVER, "never: {what}");
        sleep(Duration::from_millis(5));
    }
}

fn begin(made: &Arc<Made>, system: bool, mic: bool, wait: Duration) -> (Result<(Box<dyn Send>, Missing)>, Receiver<Caught>) {
    made.set(|s| s.runs = Some(Instant::now()));
    let (to, from) = sync_channel(1000);
    let wanted = Wanted { system: system.then_some(0), mic: mic.then_some((1, None)) };
    (listen_for(Arc::new(Shared(made.clone())), Arc::default(), wanted, to, wait), from)
}

#[test]
fn a_computer_without_devices_says_so() {
    let made = made();
    made.set(|s| s.usual.clear());
    let e = begin(&made, true, true, FOREVER).0.err().expect("there is nothing");
    assert_eq!(e.to_string(), "nothing to listen to: NoDevice, NoDevice");
    assert!(begin(&made, false, true, FOREVER).0.is_err());
}

#[test]
fn one_side_without_a_device_leaves_the_other() {
    let made = made();
    made.set(|s| s.usual.remove(&Usual::Microphone));
    let (listening, from) = begin(&made, true, true, FOREVER);
    let (capture, missing) = listening.unwrap();
    assert_eq!(missing, vec![(1, Why::NoDevice)]);
    made.hears(MUSIC, 0.5);
    assert!(matches!(from.recv_timeout(FOREVER), Ok(Caught::Sound(0, _))));
    drop(capture);
}

#[test]
fn dropping_it_lets_all_devices_go() {
    let made = made();
    let (listening, from) = begin(&made, true, true, FOREVER);
    let (capture, missing) = listening.unwrap();
    assert_eq!((missing.len(), made.open()), (0, 2));
    let t = Instant::now();
    drop(capture);
    assert_eq!(made.open(), 0);
    assert!(t.elapsed() < Duration::from_secs(2));
    assert!(matches!(from.recv_timeout(FOREVER), Err(std::sync::mpsc::RecvTimeoutError::Disconnected)), "nothing more can come");
}

/// It is lost on its own thread, and the other goes on.
#[test]
fn a_lost_side_is_told_and_let_go() {
    let made = made();
    let (listening, from) = begin(&made, true, true, FOREVER);
    let _capture = listening.unwrap();
    made.set(|s| s.may = Access::Denied);
    assert!(matches!(from.recv_timeout(FOREVER), Ok(Caught::Lost(1, Why::NoPermission))));
    assert_eq!(made.open(), 1);
    made.hears(MUSIC, 0.5);
    assert!(matches!(from.recv_timeout(FOREVER), Ok(Caught::Sound(0, _))));
}

/// A mistake in the program ends one thread: that side isn't just silent.
#[test]
fn a_thread_that_ends_by_itself_is_told() {
    let made = made();
    let (listening, from) = begin(&made, true, true, FOREVER);
    let capture = listening.unwrap();
    made.set(|s| s.panics = Some(MIC));
    match from.recv_timeout(FOREVER) {
        Ok(Caught::Lost(1, why)) => assert!(says(&why, "mistake"), "{why:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(made.open(), 1, "the microphone is let go");
    made.hears(MUSIC, 0.5);
    assert!(matches!(from.recv_timeout(FOREVER), Ok(Caught::Sound(0, _))));
    drop(capture);
    // One that ends as it should says nothing.
    assert!(!from.iter().any(|c| matches!(c, Caught::Lost(..))));
}

#[test]
fn a_computer_that_doesnt_answer_is_given_up() {
    let made = made();
    made.set(|s| s.stuck = vec![MUSIC, MIC]);
    let t = Instant::now();
    let e = begin(&made, true, true, Duration::from_millis(100)).0.err().expect("it is stuck");
    assert!(e.to_string().contains("doesn't answer"), "{e}");
    assert!(t.elapsed() < Duration::from_secs(5));
    // What begins after all ends at once.
    made.set(|s| s.stuck.clear());
    eventually("both opened", || made.set(|s| s.devices[MUSIC].opened + s.devices[MIC].opened) == 2);
    eventually("let go", || made.open() == 0);
}

/// The other side listens; the microphone opens when nobody wants it any more.
#[test]
fn one_side_that_doesnt_answer_leaves_the_other() {
    let made = made();
    made.set(|s| s.stuck = vec![MIC]);
    let (listening, from) = begin(&made, true, true, Duration::from_millis(500));
    let (_capture, missing) = listening.unwrap();
    assert!(matches!(&missing[..], [(1, why)] if says(why, "doesn't answer")), "{missing:?}");
    made.set(|s| s.stuck.clear());
    eventually("it opened", || made.device(MIC, |d| d.opened) == 1);
    eventually("let go", || made.device(MIC, |d| d.open) == 0);
    made.hears(MUSIC, 0.5);
    assert!(matches!(from.recv_timeout(FOREVER), Ok(Caught::Sound(0, _))));
}

/// A frame is as long as `Session` wants it, whatever Windows hands over.
#[test]
fn the_pieces_are_as_the_session_wants_them() {
    let made = made();
    let mut r = run(&made, What::Microphone(Some(OTHER.into()))).unwrap();
    r.on(1.0, |made, _| made.hears(OTHER, 0.5));
    let mut line = Timeline::new(UP, 1);
    for c in r.got() {
        let Caught::Sound(_, packet) = c else { panic!("{c:?}") };
        line.push(0, packet);
    }
    let frame = line.pull(UP + 1.0).expect("a frame");
    assert_eq!((frame.len(), frame[0].len()), (1, FRAME));
}
