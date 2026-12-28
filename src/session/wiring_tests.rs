//! `Call` and `Room` from the devices to the events, with made-up devices.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::capture::{Missing, Packet};
use crate::engine::{Fake, Line, Model, Script, What, fake, voice};
use crate::{Heard, Hearing};

/// What OpenWhy needs: one side alone, how loud it is, sound of its own.
mod sides;
mod gaps;

/// As long as the computer has been on.
const UP: f64 = 54321.0;
const CALL: Input = Input::Call { mic: None };

/// What a side hears, by the seconds of the session.
type Hears = fn(f64) -> f32;

struct Made {
    born: Instant,
    /// When the session asked for the time first: it begins there.
    t0: OnceLock<f64>,
    system: Hears,
    mic: Hears,
    /// What else happens, and when.
    then: Mutex<Vec<(f64, Caught)>>,
    /// It goes away then, without a word.
    until: f64,
    missing: Missing,
    /// `listen` takes until then.
    slow: Option<Arc<AtomicBool>>,
    /// It says `Ok` whatever is missing.
    says_ok: bool,
    listens: AtomicUsize,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    wanted: Mutex<Option<Wanted>>,
    began: AtomicUsize,
    ended: Mutex<Vec<Instant>>,
}

/// Ends the thread that sends.
struct Listening(Arc<State>, Option<std::sync::mpsc::Sender<()>>);

impl Drop for Listening {
    fn drop(&mut self) {
        self.1 = None;
        lock(&self.0.ended).push(Instant::now());
    }
}

fn level(speaker: Speaker, secs: f64) -> f32 {
    // As `voice` has it.
    (if speaker == Speaker::Theirs { 0.002 } else { 0.2 } * (1.0 + (secs * RATE).round() / RATE / 1000.0)) as f32
}

fn made() -> Made {
    Made {
        born: Instant::now(),
        t0: OnceLock::new(),
        system: |t| level(Speaker::Theirs, t),
        mic: |t| level(Speaker::Mine, t),
        then: Mutex::default(),
        until: f64::INFINITY,
        missing: vec![],
        slow: None,
        says_ok: false,
        listens: AtomicUsize::new(0),
        state: Arc::default(),
    }
}

impl Devices for Made {
    fn now(&self) -> f64 {
        let now = UP + self.born.elapsed().as_secs_f64();
        self.t0.get_or_init(|| now);
        now
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        // Nothing is heard before that, but what is then said has its time.
        let first = self.now();
        let start = self.t0.get().copied().unwrap_or(first);
        self.listens.fetch_add(1, SeqCst);
        *lock(&self.state.wanted) = Some(wanted.clone());
        while self.slow.as_ref().is_some_and(|s| !s.load(SeqCst)) {
            sleep(TICK);
        }
        let sides: Vec<(usize, Hears)> = wanted.system.map(|s| (s, self.system)).into_iter().chain(wanted.mic.map(|m| (m.0, self.mic))).collect();
        if self.missing.len() == sides.len() && !self.says_ok {
            bail!("no device at all");
        }
        let missing = self.missing.clone();
        let mut sides: Vec<_> = sides.into_iter().filter(|s| missing.iter().all(|m| m.0 != s.0)).collect();
        self.state.began.fetch_add(1, SeqCst);
        let (stop, stopped) = channel::<()>();
        let mut then = std::mem::take(&mut *lock(&self.then));
        let (born, until) = (self.born, self.until);
        std::thread::spawn(move || {
            let mut sent = ((first - start) * RATE) as usize;
            while stopped.recv_timeout(Duration::from_millis(10)) == Err(RecvTimeoutError::Timeout) {
                let now = UP + born.elapsed().as_secs_f64() - start;
                if now >= until {
                    return;
                }
                let ready = (now * RATE) as usize;
                for (side, hears) in &sides {
                    let samples: Vec<f32> = (sent..ready).map(|i| hears(i as f64 / RATE)).collect();
                    if samples.iter().any(|v| v.is_nan()) {
                        // Some devices hand over nothing while it is quiet.
                        continue;
                    }
                    let _ = to.try_send(Caught::Sound(*side, Packet { at: start + sent as f64 / RATE, rate: RATE, samples }));
                }
                sent = ready;
                while let Some(i) = then.iter().position(|t| t.0 <= now) {
                    let what = then.remove(i).1;
                    if let Caught::Lost(side, _) = &what {
                        sides.retain(|s| s.0 != *side);
                    }
                    let _ = to.try_send(what);
                }
            }
        });
        Ok((Box::new(Listening(self.state.clone(), Some(stop))), missing))
    }
}

/// Devices whose time the test makes, however slow the computer is.
struct Clocked {
    now: Mutex<f64>,
    to: Mutex<Option<SyncSender<Caught>>>,
    missing: Missing,
    state: Arc<State>,
}

impl Clocked {
    fn new(missing: Missing) -> Clocked {
        Clocked { now: Mutex::new(UP), to: Mutex::default(), missing, state: Arc::default() }
    }

    fn send(&self, what: Caught) {
        let to = lock(&self.to).clone().unwrap();
        // The one who listens may have ended.
        let _ = to.send(what);
    }

    /// Hands over the `nth` packet of a side.
    fn hand_over(&self, side: usize, nth: usize, hears: Hears) {
        let samples = (nth * FRAME..(nth + 1) * FRAME).map(|i| hears(i as f64 / RATE)).collect();
        self.send(Caught::Sound(side, Packet { at: UP + nth as f64 * 0.02, rate: RATE, samples }));
    }

    /// It is just after that many packets.
    fn passed(&self, packets: usize) {
        *lock(&self.now) = UP + packets as f64 * 0.02 + 0.001;
    }

    /// The packets of these sides go by, of a second fifty.
    fn play(&self, packets: std::ops::Range<usize>, sides: &[(usize, Hears)]) {
        for i in packets {
            sides.iter().for_each(|s| self.hand_over(s.0, i, s.1));
            self.passed(i + 1);
        }
    }

    /// The capture ends by itself.
    fn go_away(&self) {
        *lock(&self.to) = None;
    }
}

impl Devices for Clocked {
    fn now(&self) -> f64 {
        *lock(&self.now)
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        *lock(&self.state.wanted) = Some(wanted);
        *lock(&self.to) = Some(to);
        self.state.began.fetch_add(1, SeqCst);
        Ok((Box::new(Listening(self.state.clone(), None)), self.missing.clone()))
    }
}

const THEIR_VOICE: (usize, Hears) = (0, |t| level(Speaker::Theirs, t));
const MY_VOICE: (usize, Hears) = (1, |t| level(Speaker::Mine, t));
const BOTH: [(usize, Hears); 2] = [THEIR_VOICE, MY_VOICE];

fn clocked_with(input: Input, engine: Arc<dyn Engine>, missing: Missing) -> (Result<Session>, Arc<Clocked>) {
    let d = Arc::new(Clocked::new(missing));
    (Session::listen(input, Lang::ZhTw, engine, d.clone()), d)
}

fn clocked() -> (Session, Arc<Recorder>, Arc<Clocked>) {
    let e = Arc::new(Recorder::default());
    let (s, d) = clocked_with(CALL, e.clone(), vec![]);
    (s.unwrap(), e, d)
}

fn says(speaker: Speaker, at: f64, text: &str) -> Line {
    let end = if at.is_finite() { at } else { 1.0 };
    Line { speaker, lang: Lang::ZhTw, at, what: What::Final(text.into(), Span { start: end - 0.4, end }) }
}

fn engine(lines: Vec<Line>) -> Arc<Fake> {
    fake(Script { lines, ..Script::default() })
}

fn listen(input: Input, engine: Arc<dyn Engine>, devices: Made) -> (Result<Session>, Arc<Made>) {
    let devices = Arc::new(devices);
    (Session::listen(input, Lang::ZhTw, engine, devices.clone()), devices)
}

/// Only so that a test that fails ends some time: nothing here is measured by it.
const FOREVER: Duration = Duration::from_secs(60);

/// What comes until `enough`.
fn until(s: &Session, enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let (mut got, t) = (vec![], Instant::now());
    while !enough(&got) {
        assert!(t.elapsed() < FOREVER, "{got:?}");
        got.extend(s.events().recv_timeout(Duration::from_millis(50)));
    }
    got
}

fn finals(got: &[Event]) -> Vec<(Speaker, &str)> {
    got.iter().filter_map(|e| if let Event::Final { speaker, text, .. } = e { Some((*speaker, text.as_str())) } else { None }).collect()
}

fn lost(got: &[Event]) -> Vec<(Speaker, Why)> {
    got.iter().filter_map(|e| if let Event::Lost { speaker, why } = e { Some((*speaker, why.clone())) } else { None }).collect()
}

/// Waits until every capture that began has ended: that it does is all.
fn ended(state: &State) {
    let t = Instant::now();
    while lock(&state.ended).len() < state.began.load(SeqCst) {
        assert!(t.elapsed() < FOREVER, "it never stops listening");
        sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_call_has_both_sides_apart_and_on_time() {
    call(0);
}

/// On a slow computer the first sound comes well after the session began.
#[test]
fn a_call_whose_devices_begin_late_is_on_time_too() {
    call(15);
}

/// The devices say nothing before their packet `first`.
fn call(first: usize) {
    let e = engine(vec![says(Speaker::Theirs, 1.0, "你好"), says(Speaker::Mine, 2.0, "謝謝你今天的時間")]);
    let (s, d) = clocked_with(Input::Call { mic: Some("that one".into()) }, e.clone(), vec![]);
    let s = s.unwrap();
    d.passed(first);
    d.play(first..125, &BOTH);
    let mut got = until(&s, |g| finals(g).len() == 2);
    got.extend(s.stop());
    // Which side's thread is first is not for the session to say.
    let mut words = finals(&got);
    words.sort_by_key(|w| w.0 == Speaker::Mine);
    assert_eq!(words, [(Speaker::Theirs, "你好"), (Speaker::Mine, "謝謝你今天的時間")]);
    for ev in &got {
        if let Event::Final { speaker, span, .. } = ev {
            let at = if *speaker == Speaker::Theirs { 1.0 } else { 2.0 };
            assert!((span.end - at).abs() < 0.05, "{ev:?}");
        }
    }
    assert_eq!(got.last(), Some(&Event::Stopped));
    assert!(lost(&got).is_empty(), "{got:?}");
    let ears = e.ears();
    assert_eq!(ears.len(), 2);
    for side in [Speaker::Theirs, Speaker::Mine] {
        let ear = ears.iter().find(|e| e.speaker == Some(side)).expect("one for each");
        assert!(!ear.altered, "another's sound, or changed: {ear:?}");
    }
    let wanted = lock(&d.state.wanted).clone().unwrap();
    assert!(wanted.system.is_some() && wanted.mic.is_some_and(|m| m.1.as_deref() == Some("that one")));
}

#[test]
fn a_room_is_one_microphone() {
    let e = engine(vec![says(Speaker::Mine, 1.0, "大家好")]);
    let (s, d) = clocked_with(Input::Room { mic: None }, e.clone(), vec![]);
    let s = s.unwrap();
    d.play(0..75, &[(0, MY_VOICE.1)]);
    let mut got = until(&s, |g| !finals(g).is_empty());
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Room, "大家好")]);
    assert_eq!(got.iter().filter(|e| matches!(e, Event::Ready(_))).collect::<Vec<_>>(), [&Event::Ready(Speaker::Room)]);
    assert_eq!(e.ears().len(), 1);
    assert!(lock(&d.state.wanted).as_ref().unwrap().system.is_none(), "the computer's sound is nobody's business");
}

/// Its last words come first, then why; the other side goes on.
#[test]
fn a_device_that_goes_away_loses_its_side_only() {
    for (gone, stays, side) in [(Speaker::Mine, Speaker::Theirs, 1), (Speaker::Theirs, Speaker::Mine, 0)] {
        let e = engine(vec![says(gone, f64::INFINITY, "還有最後一句話"), says(stays, 3.0, "我們繼續談下一題")]);
        let (s, d) = clocked_with(CALL, e, vec![]);
        let s = s.unwrap();
        d.play(0..75, &BOTH);
        until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
        d.send(Caught::Lost(side, Why::NoDevice));
        let got = until(&s, |g| !lost(g).is_empty());
        assert_eq!((finals(&got), lost(&got)), (vec![(gone, "還有最後一句話")], vec![(gone, Why::NoDevice)]));
        assert!(matches!(got.last(), Some(Event::Lost { .. })), "{got:?}");
        // Only now does the other say something.
        d.play(75..175, &[BOTH[1 - side]]);
        let mut got = until(&s, |g| !finals(g).is_empty());
        got.extend(s.stop());
        assert_eq!((finals(&got), lost(&got)), (vec![(stays, "我們繼續談下一題")], vec![]));
    }
}

#[test]
fn a_side_that_cant_be_had_is_lost_and_the_other_starts() {
    for (gone, stays, side) in [(Speaker::Mine, Speaker::Theirs, 1), (Speaker::Theirs, Speaker::Mine, 0)] {
        let e = engine(vec![says(stays, 1.0, "這一邊聽得到")]);
        let (s, d) = clocked_with(CALL, e.clone(), vec![(side, Why::NoPermission)]);
        let s = s.unwrap();
        d.play(0..75, &[BOTH[1 - side]]);
        let mut got = until(&s, |g| !finals(g).is_empty() && !lost(g).is_empty());
        got.extend(s.stop());
        assert_eq!(lost(&got), [(gone, Why::NoPermission)]);
        assert_eq!(finals(&got), [(stays, "這一邊聽得到")]);
        assert_eq!(e.opens(), 1, "nothing to write down for the other");
    }
}

#[test]
fn a_capture_that_goes_away_loses_both() {
    let (s, d) = clocked_with(CALL, engine(vec![]), vec![]);
    let s = s.unwrap();
    until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
    d.go_away();
    let mut got = until(&s, |g| lost(g).len() == 2);
    // Nobody is left: it doesn't go on listening until someone stops it.
    ended(&d.state);
    got.extend(s.stop());
    assert!(lost(&got).iter().all(|l| matches!(&l.1, Why::Failed(why) if !why.is_empty())), "{got:?}");
    assert_eq!(got.last(), Some(&Event::Stopped));
}

/// `open` returns once the last one says so, by how many were asked for before.
struct Gated<F>(Arc<Fake>, AtomicUsize, F);

impl<F: Fn(usize) -> Option<bool> + Send + Sync> Engine for Gated<F> {
    /// None: not yet; false: it fails.
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        let (nth, t) = (self.1.fetch_add(1, SeqCst), Instant::now());
        while t.elapsed() < FOREVER {
            match (self.2)(nth) {
                Some(true) => return self.0.open(lang),
                Some(false) => bail!("no such model"),
                None => sleep(Duration::from_millis(5)),
            }
        }
        bail!("the test never let it open")
    }
}

/// A slow computer: a device is gone before `start` is through. With another
/// side that can be used it starts; with none it doesn't.
#[test]
fn a_device_that_goes_away_during_start_counts_as_missing() {
    for (all, starts) in [(false, true), (true, false)] {
        let d = Arc::new(Clocked::new(vec![]));
        let gone = Arc::new(AtomicBool::new(false));
        let g = gone.clone();
        let words = vec![says(Speaker::Mine, f64::INFINITY, "還有最後一句話")];
        // Both open only after that.
        let e = Arc::new(Gated(engine(words), AtomicUsize::new(0), move |_| g.load(SeqCst).then_some(true)));
        let (d2, e2) = (d.clone(), e.clone());
        let goes = std::thread::spawn(move || {
            while e2.1.load(SeqCst) < 2 {
                sleep(TICK);
            }
            d2.play(0..75, &BOTH);
            if all {
                d2.go_away();
                ended(&d2.state);
            } else {
                d2.send(Caught::Lost(1, Why::NoDevice));
            }
            gone.store(true, SeqCst);
        });
        let s = Session::listen(CALL, Lang::ZhTw, e, d.clone());
        goes.join().unwrap();
        assert_eq!(s.is_ok(), starts, "{:?}", s.err());
        if let Ok(s) = s {
            let mut got = until(&s, |g| !lost(g).is_empty());
            assert_eq!((finals(&got), lost(&got)), (vec![(Speaker::Mine, "還有最後一句話")], vec![(Speaker::Mine, Why::NoDevice)]));
            got.extend(s.stop());
            assert_eq!(lost(&got).len(), 1, "{got:?}");
        }
        ended(&d.state);
    }
}

/// Both transcribers are gone: nobody is left to listen for.
#[test]
fn without_engines_it_stops_listening() {
    let fails = |speaker| Line { speaker, lang: Lang::ZhTw, at: 1.0, what: What::Fail(Why::NoModel) };
    let (s, d) = clocked_with(CALL, engine(vec![fails(Speaker::Theirs), fails(Speaker::Mine)]), vec![]);
    let s = s.unwrap();
    d.play(0..75, &BOTH);
    let got = until(&s, |g| lost(g).len() == 2);
    assert!(lost(&got).iter().all(|l| l.1 == Why::NoModel), "{got:?}");
    // It finds out when it has something for them.
    // `Lost` is said shortly before the side is gone: like a device, it goes on.
    let t = Instant::now();
    for i in 75.. {
        if !lock(&d.state.ended).is_empty() {
            break;
        }
        assert!(t.elapsed() < FOREVER, "it never stops listening");
        d.play(i..i + 1, &BOTH);
        sleep(Duration::from_millis(5));
    }
    s.stop();
}

#[test]
fn without_any_device_or_engine_it_doesnt_start() {
    // No device.
    let e = engine(vec![]);
    let missing = vec![(0, Why::NoPermission), (1, Why::NoDevice)];
    for says_ok in [false, true] {
        let (s, d) = listen(CALL, e.clone(), Made { missing: missing.clone(), says_ok, ..made() });
        let why = s.err().expect("nothing is there").to_string();
        assert!(why.contains("no device at all") || why.contains("NoPermission"), "it doesn't say why: {why}");
        ended(&d.state);
    }
    assert!(listen(Input::Room { mic: None }, e.clone(), Made { missing: vec![(0, Why::NoDevice)], ..made() }).0.is_err());
    assert_eq!(e.opens(), 0);
    // No engine, or none for the side that is there: it doesn't go on listening.
    let refuses = || fake(Script { zh: Model { refuses: vec![0, 1], ..Model::default() }, ..Script::default() });
    for missing in [vec![], vec![(0, Why::NoPermission)], vec![(1, Why::NoPermission)]] {
        let (s, d) = listen(CALL, refuses(), Made { missing, ..made() });
        assert!(s.is_err());
        assert_eq!(d.state.began.load(SeqCst), 1);
        ended(&d.state);
    }
}

/// `listen` returns only once the session has given up.
#[test]
fn devices_that_take_too_long_are_let_go() {
    const { assert!(OPEN.as_millis() < 10_000) };
    let e = engine(vec![]);
    let given_up = Arc::new(AtomicBool::new(false));
    let (s, d) = listen(CALL, e.clone(), Made { slow: Some(given_up.clone()), ..made() });
    let why = s.err().expect("no devices yet").to_string();
    assert!(why.contains("too long"), "{why}");
    assert_eq!(d.state.began.load(SeqCst), 0);
    given_up.store(true, SeqCst);
    let t = Instant::now();
    while d.state.began.load(SeqCst) == 0 {
        assert!(t.elapsed() < FOREVER);
        sleep(TICK);
    }
    ended(&d.state);
    assert_eq!(e.opens(), 0);
}

/// Writes its last words only once nothing is listened to any more.
struct Waits(Arc<Fake>, Arc<OnceLock<Arc<Clocked>>>);

struct WaitsEar(Box<dyn Hearing>, Arc<OnceLock<Arc<Clocked>>>);

impl Engine for Waits {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        Ok(Box::new(WaitsEar(self.0.open(lang)?, self.1.clone())))
    }
}

impl Hearing for WaitsEar {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.0.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        self.0.poll()
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        ended(&self.1.get().unwrap().state);
        self.0.finish()
    }
}

/// The devices are let go first, whatever the last words take: `stop` has until
/// 5 seconds for those, the mark that it listens is gone within 2.
#[test]
fn it_stops_listening_before_the_last_words() {
    // A busy computer may be late once, not always.
    let mut took = [Duration::MAX; 2];
    for stop in [true, false].into_iter().cycle().take(10) {
        if took[stop as usize] < Duration::from_secs(2) {
            continue;
        }
        let its = Arc::new(OnceLock::new());
        let e = Waits(engine(vec![says(Speaker::Theirs, f64::INFINITY, "最後的話")]), its.clone());
        let (s, d) = clocked_with(CALL, Arc::new(e), vec![]);
        let _ = its.set(d.clone());
        let s = s.unwrap();
        d.play(0..75, &BOTH);
        until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
        assert!(lock(&d.state.ended).is_empty(), "it listens until then");
        let t = Instant::now();
        if stop {
            assert_eq!(finals(&s.stop()), [(Speaker::Theirs, "最後的話")]);
        } else {
            drop(s);
        }
        ended(&d.state);
        took[stop as usize] = lock(&d.state.ended)[0].duration_since(t);
    }
    assert!(took.iter().all(|t| *t < Duration::from_secs(2)), "stopped listening after {took:?}");
}

/// By what an app calls, with these devices in the place of the computer's.
#[test]
fn nothing_is_opened_before_start() {
    let (e, d) = (engine(vec![]), Arc::new(made()));
    MADE_UP.set(Some(d.clone()));
    let opened = || (d.listens.load(SeqCst), e.opens());
    // What an app does before.
    let _ = (crate::access(crate::Device::Microphone), crate::access(crate::Device::SystemSound), crate::microphones());
    let inputs = [CALL, Input::Room { mic: None }];
    sleep(Duration::from_millis(300));
    assert_eq!(opened(), (0, 0));
    // Samples come from no device.
    let samples = Input::Samples { theirs: voice(Speaker::Theirs, 0.5), mine: vec![], realtime: true };
    crate::Session::start(samples, Lang::ZhTw, e.clone()).unwrap().stop();
    assert_eq!(opened(), (0, 2));
    for (i, input) in inputs.into_iter().enumerate() {
        let s = crate::Session::start(input, Lang::ZhTw, e.clone()).unwrap();
        assert_eq!(d.listens.load(SeqCst), i + 1, "that opens them, once");
        s.stop();
        assert_eq!(d.listens.load(SeqCst), i + 1);
    }
    MADE_UP.set(None);
}

// ---- the sound itself ----

/// Keeps what each side hears.
#[derive(Default)]
struct Recorder(Mutex<Vec<Arc<Mutex<Vec<f32>>>>>);

struct Tape(Arc<Mutex<Vec<f32>>>, bool);

impl Engine for Recorder {
    fn open(&self, _: Lang) -> Result<Box<dyn Hearing>> {
        let tape = Arc::default();
        lock(&self.0).push(Arc::clone(&tape));
        Ok(Box::new(Tape(tape, false)))
    }
}

impl Hearing for Tape {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        lock(&self.0).extend(samples);
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        if std::mem::replace(&mut self.1, true) { vec![] } else { vec![Heard::Ready] }
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        vec![]
    }
}

/// Talk: five syllables a second, each as loud as it happens to be.
fn talk(t: f64) -> f32 {
    let (nth, part) = ((t * 5.0).floor(), (t * 5.0).fract());
    let loud = 0.6 + 0.4 * (nth * nth * 1.7).sin();
    (0.2 * loud * (part * std::f64::consts::PI).sin() * (t * 1300.0).sin()) as f32
}

/// The loudspeakers in the microphone.
fn echo(t: f64) -> f32 {
    0.4 * talk((t - 0.04).max(0.0))
}

fn loud(s: &[f32], from: f64, to: f64) -> f32 {
    let s = &s[(from * RATE) as usize..(to * RATE) as usize];
    (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt()
}

/// With another microphone, or headphones, what was measured is worth nothing.
#[test]
fn another_device_has_its_echo_measured_anew() {
    for changes in [true, false] {
        let (s, e, d) = clocked();
        for i in 0..350 {
            if changes && i == 250 {
                d.send(Caught::NewDevice(1));
            }
            d.play(i..i + 1, &[(0, talk), (1, echo)]);
            keeps_up(&e, i);
        }
        s.stop();
        let tapes = tapes(&e, |t| t.iter().all(|t| t.len() == 350 * FRAME));
        // The microphone hears less.
        let mic = tapes.iter().min_by(|a, b| loud(a, 0.0, 2.0).total_cmp(&loud(b, 0.0, 2.0))).unwrap();
        assert!(loud(mic, 0.5, 2.5) > 0.01, "nothing is measured yet: {}", loud(mic, 0.5, 2.5));
        assert!(loud(mic, 4.0, 4.9) < 0.001, "the echo is left out: {}", loud(mic, 4.0, 4.9));
        let after = loud(mic, 5.2, 6.8);
        assert!(if changes { after > 0.01 } else { after < 0.001 }, "another device: {changes}, then {after}");
    }
}

/// What the engines got, once it is `enough`; or what it is after a minute. A
/// slow computer may still be handing it on when `stop` has to return.
fn tapes(e: &Recorder, enough: impl Fn(&[Vec<f32>]) -> bool) -> Vec<Vec<f32>> {
    let t = Instant::now();
    loop {
        let all: Vec<Vec<f32>> = lock(&e.0).iter().map(|t| lock(t).clone()).collect();
        if enough(&all) || t.elapsed() > FOREVER {
            return all;
        }
        sleep(TICK);
    }
}

/// Not more is on its way at once than the queues hold.
fn keeps_up(e: &Recorder, packets: usize) {
    if packets >= 100 {
        tapes(e, |t| both_began(t) && t.iter().all(|t| t.len() + 100 * FRAME > packets * FRAME));
    }
}

fn both_began(all: &[Vec<f32>]) -> bool {
    all.len() == 2 && all.iter().all(|t| !t.is_empty())
}

/// How many samples of the microphone's voice there are.
fn voiced(all: &[Vec<f32>]) -> usize {
    all.iter().map(|t| t.iter().filter(|v| **v > 0.1).count()).max().unwrap_or(0)
}

/// What was said just before `stop` is not left behind. The other side sends
/// nothing, so that the last half a second still waits for it.
#[test]
fn the_last_moment_is_heard_too() {
    for _ in 0..20 {
        let (s, e, d) = clocked();
        d.play(0..75, &[(1, |_| 0.2)]);
        tapes(&e, both_began);
        s.stop();
        let all = 75 * FRAME;
        assert_eq!(voiced(&tapes(&e, |t| voiced(t) >= all)), all, "samples of 1.5 seconds");
    }
}

/// Each time someone looks at the clock, 0.7 seconds have gone by, and the
/// microphone's packets of that time have been handed over: a computer that
/// lets the one who looks wait just then.
struct Stalls(Clocked, AtomicUsize);

impl Devices for Stalls {
    fn now(&self) -> f64 {
        let n = self.1.load(SeqCst);
        if lock(&self.0.to).is_some() && n < STALLED {
            (n..n + 35).for_each(|i| self.0.hand_over(1, i, |_| 0.2));
            self.1.store(n + 35, SeqCst);
            self.0.passed(n + 35);
        }
        self.0.now()
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        self.0.listen(wanted, to)
    }
}

/// Packets, fewer than a side's queue holds.
const STALLED: usize = 5 * 35;

/// What came in time isn't taken for late because it was looked at late.
#[test]
fn a_computer_that_stalls_loses_nothing_that_was_there() {
    let e = Arc::new(Recorder::default());
    let d = Arc::new(Stalls(Clocked::new(vec![]), AtomicUsize::new(0)));
    let s = Session::listen(CALL, Lang::ZhTw, e.clone(), d.clone()).unwrap();
    while d.1.load(SeqCst) < STALLED {
        sleep(TICK);
    }
    tapes(&e, both_began);
    s.stop();
    let all = STALLED * FRAME;
    assert_eq!(voiced(&tapes(&e, |t| voiced(t) >= all)), all, "samples of 3.5 seconds");
}

/// A call whose second side has something said to it but is still opening when
/// it is stopped. It then opens or it fails.
fn stopped_while_opening(opens: bool) -> Vec<Event> {
    let last = |speaker, text: &str| Line { speaker, lang: Lang::ZhTw, at: f64::INFINITY, what: What::Final(text.into(), Span { start: 0.0, end: 0.4 }) };
    let words = vec![last(Speaker::Theirs, "請自我介紹"), last(Speaker::Mine, "好我叫小明")];
    let d = Arc::new(Clocked::new(vec![]));
    let state = d.state.clone();
    // The sound of every side has ended once the devices are let go.
    let e = Gated(engine(words), AtomicUsize::new(0), move |nth| if nth == 0 { Some(true) } else { (!lock(&state.ended).is_empty()).then_some(opens) });
    let s = Session::listen(CALL, Lang::ZhTw, Arc::new(e), d.clone()).unwrap();
    d.play(0..50, &BOTH);
    s.stop()
}

/// What was said meanwhile isn't lost with it.
#[test]
fn a_side_that_is_still_opening_when_it_stops_is_written_down() {
    let got = stopped_while_opening(true);
    let mut words = finals(&got);
    words.sort_by_key(|w| w.0 == Speaker::Mine);
    assert_eq!(words, [(Speaker::Theirs, "請自我介紹"), (Speaker::Mine, "好我叫小明")], "{got:?}");
    assert!(lost(&got).is_empty(), "{got:?}");
}

/// Or it is said that it is lost, and why.
#[test]
fn a_side_that_fails_to_open_after_it_stops_is_lost() {
    let got = stopped_while_opening(false);
    assert_eq!(finals(&got).len(), 1, "{got:?}");
    let lost = lost(&got);
    assert!(matches!(&lost[..], [(speaker, Why::Failed(why))] if *speaker != finals(&got)[0].0 && why.contains("no such model")), "{got:?}");
    assert_eq!(got.last(), Some(&Event::Stopped));
}

/// It hasn't opened when `stop` has to return: that is said too, and one that
/// opens later is let go without a word.
#[test]
fn a_side_that_never_opens_after_it_stops_is_lost() {
    let returned = Arc::new(AtomicBool::new(false));
    let r = returned.clone();
    let fake = engine(vec![says(Speaker::Theirs, f64::INFINITY, "請自我介紹"), says(Speaker::Mine, f64::INFINITY, "好我叫小明")]);
    let e = Gated(fake.clone(), AtomicUsize::new(0), move |nth| (nth == 0 || r.load(SeqCst)).then_some(true));
    let (s, d) = clocked_with(CALL, Arc::new(e), vec![]);
    let s = s.unwrap();
    let shared = s.shared.clone();
    d.play(0..50, &BOTH);
    let got = s.stop();
    let (words, lost) = (finals(&got), lost(&got));
    assert_eq!(words.len(), 1, "{got:?}");
    assert!(matches!(&lost[..], [(speaker, Why::Failed(why))] if *speaker != words[0].0 && why.contains("never written down")), "{got:?}");
    assert_eq!(got.last(), Some(&Event::Stopped));
    // Only now does it open.
    returned.store(true, SeqCst);
    let t = Instant::now();
    while fake.ears().len() < 2 || fake.ears().iter().any(|e| !e.dropped) {
        assert!(t.elapsed() < FOREVER, "it is kept: {:?}", fake.ears());
        sleep(TICK);
    }
    assert_eq!(fake.ears()[1].samples, 0);
    let (to, late) = sync_channel(CHANNEL);
    shared.out.pump(to);
    assert_eq!(late.try_iter().count(), 0, "nothing comes after `Stopped`");
}

/// An engine per language, for the side whose Chinese never opens; `finish` of
/// the ones that `hang` never returns.
struct Changing {
    fake: Arc<Fake>,
    opens: AtomicUsize,
    hang: Vec<Lang>,
    over: Arc<AtomicBool>,
}

struct Hangs(Box<dyn Hearing>, Arc<AtomicBool>);

impl Hearing for Hangs {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        self.0.push(samples)
    }

    fn poll(&mut self) -> Vec<Heard> {
        self.0.poll()
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        let t = Instant::now();
        while !self.1.load(SeqCst) && t.elapsed() < FOREVER {
            sleep(Duration::from_millis(5));
        }
        self.0.finish()
    }
}

impl Engine for Changing {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        // The second one for Chinese, of either side: the other side may be
        // at English by then.
        let never = lang == Lang::ZhTw && self.opens.fetch_add(1, SeqCst) == 1;
        let t = Instant::now();
        while never && !self.over.load(SeqCst) && t.elapsed() < FOREVER {
            sleep(Duration::from_millis(5));
        }
        let h = self.fake.open(lang)?;
        Ok(if self.hang.contains(&lang) { Box::new(Hangs(h, self.over.clone())) } else { h })
    }
}

/// A call with one side whose Chinese never opens; English opens but isn't
/// ready. The languages that are asked for, each once the one before was seen
/// to; then it is stopped. What it said, with what comes after `Stopped`.
fn changed_while_opening(langs: &[Lang], hang: Vec<Lang>) -> Vec<Event> {
    let slow = Model { ready_after: Duration::from_secs(3600), ..Model::default() };
    let fake = fake(Script { en: slow, ..Script::default() });
    let over = Arc::new(AtomicBool::new(false));
    let e = Changing { fake: fake.clone(), opens: AtomicUsize::new(0), hang, over: over.clone() };
    let (s, d) = clocked_with(CALL, Arc::new(e), vec![]);
    let s = s.unwrap();
    let shared = s.shared.clone();
    d.play(0..50, &BOTH);
    let mut got = until(&s, |g| g.iter().any(|e| matches!(e, Event::Ready(_))));
    let english = || fake.ears().iter().filter(|e| e.lang == Lang::EnUs).cloned().collect::<Vec<_>>();
    let t = Instant::now();
    for lang in langs {
        s.set_lang(*lang);
        // Back to Chinese, both sides let the English ones go.
        while english().len() < 2 || (*lang == Lang::ZhTw && english().iter().any(|e| !e.dropped)) {
            assert!(t.elapsed() < FOREVER, "{:?}", fake.ears());
            sleep(Duration::from_millis(5));
        }
    }
    let t = Instant::now();
    got.extend(s.stop());
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    assert_eq!(got.last(), Some(&Event::Stopped));
    // What was stuck goes on now, and says nothing.
    over.store(true, SeqCst);
    while fake.ears().iter().any(|e| !e.dropped) {
        assert!(t.elapsed() < FOREVER, "it is kept: {:?}", fake.ears());
        sleep(TICK);
    }
    let (to, late) = sync_channel(CHANNEL);
    shared.out.pump(to);
    got.extend(late.try_iter());
    assert_eq!(got.iter().filter(|e| **e == Event::Stopped).count(), 1);
    assert_eq!(got.last(), Some(&Event::Stopped), "nothing comes after it");
    got
}

/// The thread that hands the events on doesn't get its turn before `stop` has to
/// return: they are not left behind.
#[test]
fn stop_brings_what_nobody_handed_on() {
    let shared = Arc::new(Shared {
        out: Outbox::default(),
        want: Mutex::new((0, Lang::ZhTw)),
        ending: OnceLock::new(),
        theirs: Mutex::new(Theirs::new(Lang::ZhTw)),
        live: Live::default(),
    });
    let (to_caller, events) = sync_channel(CHANNEL);
    let said = |text: &str| Event::Final { speaker: Speaker::Mine, text: text.into(), span: Span { start: 0.0, end: 1.0 } };
    to_caller.send(said("第一句")).unwrap();
    shared.out.send(said("第二句"));
    shared.ending.set((Instant::now() - CLOSE, true)).unwrap();
    let cut = Arc::new(Cut::default());
    lock(&cut.sound).got = FRAME;
    let got = Session { shared, events, done: channel().1, sides: vec![(Speaker::Mine, cut)] }.stop();
    assert_eq!(got, [said("第一句"), said("第二句"), Event::Lost { speaker: Speaker::Mine, why: Why::Failed("some of the sound was never written down".into()) }, Event::Stopped]);
    drop(to_caller);
}

/// One that the caller has no room for yet isn't in nobody's hands.
#[test]
fn an_event_is_with_the_caller_or_still_there() {
    let out = Arc::new(Outbox::default());
    let (to_caller, events) = sync_channel(0);
    let o = out.clone();
    let pump = std::thread::spawn(move || o.pump(to_caller));
    out.send(Event::Downloading);
    // Time to take it.
    sleep(Duration::from_millis(100));
    out.send(Event::Stopped);
    assert_eq!(out.rest(), [Event::Downloading, Event::Stopped]);
    assert_eq!(events.iter().count(), 0, "and not twice");
    pump.join().unwrap();
}

/// English had opened, but was given up before it heard anything.
#[test]
fn a_side_that_only_opened_for_another_language_is_lost() {
    let got = changed_while_opening(&[Lang::EnUs, Lang::ZhTw], vec![]);
    assert!(matches!(&lost(&got)[..], [(_, Why::Failed(why))] if why.contains("never written down")), "{got:?}");
}

/// English gets all of the sound at the end: that nothing was said is no loss.
/// If it doesn't get through it, nobody knows.
#[test]
fn a_side_that_changed_is_lost_only_if_nothing_got_through_its_sound() {
    let got = changed_while_opening(&[Lang::EnUs], vec![]);
    assert_eq!(lost(&got), [], "{got:?}");
    let got = changed_while_opening(&[Lang::EnUs], vec![Lang::EnUs]);
    assert_eq!(lost(&got).len(), 1, "{got:?}");
}

/// The old language broke, its last sentence still waits to be compared with
/// what the loudspeakers said, and the new one never opens.
#[test]
fn what_waits_to_be_compared_goes_on_while_a_language_opens() {
    let fails = Line { speaker: Speaker::Mine, lang: Lang::ZhTw, at: 1.02, what: What::Fail(Why::Failed("on purpose".into())) };
    let fake = engine(vec![says(Speaker::Mine, 1.0, "這是我的最後一句話"), fails]);
    // The two for Chinese open, those for English don't.
    let e = Gated(fake.clone(), AtomicUsize::new(0), |nth| (nth < 2).then_some(true));
    let (s, d) = clocked_with(CALL, Arc::new(e), vec![]);
    let s = s.unwrap();
    until(&s, |g| g.iter().filter(|e| matches!(e, Event::Ready(_))).count() == 2);
    s.set_lang(Lang::EnUs);
    d.play(0..52, &BOTH);
    let t = Instant::now();
    while !fake.ears().iter().any(|e| e.speaker == Some(Speaker::Mine) && e.dropped) {
        assert!(t.elapsed() < FOREVER, "it never broke");
        sleep(Duration::from_millis(1));
    }
    s.shared.ending.set((Instant::now(), true)).unwrap();
    let got = until(&s, |g| !finals(g).is_empty());
    let after = s.shared.ending.get().unwrap().0.elapsed();
    assert_eq!(finals(&got), [(Speaker::Mine, "這是我的最後一句話")]);
    assert!(after < LAST_WORDS, "it waited for the language: {after:?}");
}

/// Takes no more sound once the test says so; `finish` says one thing more.
struct Full(Arc<AtomicBool>, Arc<AtomicUsize>);

struct FullEar(Arc<AtomicBool>, bool, Arc<AtomicUsize>);

impl Engine for Full {
    fn open(&self, _: Lang) -> Result<Box<dyn Hearing>> {
        Ok(Box::new(FullEar(self.0.clone(), false, self.1.clone())))
    }
}

impl Hearing for FullEar {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        if self.0.load(SeqCst) {
            bail!("no more");
        }
        self.2.fetch_add(samples.len(), SeqCst);
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        if std::mem::replace(&mut self.1, true) { vec![] } else { vec![Heard::Ready] }
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        // It has heard something.
        if self.2.load(SeqCst) > 0 { vec![Heard::Final("最後的話".into(), Span { start: 0.2, end: 0.8 })] } else { vec![] }
    }
}

/// The last sound comes only with the end, and is refused: what was understood
/// before still comes, then why there is no more.
#[test]
fn the_last_words_come_though_the_last_sound_is_refused() {
    let (full, got_it) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
    let (s, d) = clocked_with(Input::Room { mic: None }, Arc::new(Full(full.clone(), got_it.clone())), vec![]);
    let s = s.unwrap();
    let mut got = until(&s, |g| !g.is_empty());
    d.play(0..50, &[(0, MY_VOICE.1)]);
    let t = Instant::now();
    while got_it.load(SeqCst) < 50 * FRAME {
        assert!(t.elapsed() < FOREVER);
        sleep(TICK);
    }
    // So that it may be given more at once.
    sleep(Duration::from_millis(200));
    full.store(true, SeqCst);
    // Half a packet: it waits for the rest.
    d.send(Caught::Sound(0, Packet { at: UP + 1.0, rate: RATE, samples: vec![0.2; FRAME / 2] }));
    d.passed(51);
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Room, "最後的話")], "{got:?}");
    assert_eq!(lost(&got), [(Speaker::Room, Why::Failed("no more".into()))]);
    assert_eq!(got.last(), Some(&Event::Stopped));
}

/// Takes a part of the first sound it gets, and no more. It is ready only
/// once the session is stopped, or not at all.
struct Part {
    ready: bool,
    shared: OnceLock<Arc<Shared>>,
    /// The side has seen that it is ready, and gone on.
    seen: AtomicBool,
}

impl Part {
    fn stopped(&self) -> bool {
        self.shared.get().is_some_and(|s| s.ending.get().is_some())
    }
}

struct PartEar(Arc<Part>, bool, bool);

struct Parts(Arc<Part>);

impl Engine for Parts {
    fn open(&self, _: Lang) -> Result<Box<dyn Hearing>> {
        Ok(Box::new(PartEar(self.0.clone(), false, false)))
    }
}

impl Hearing for PartEar {
    fn push(&mut self, _: &[f32]) -> Result<()> {
        self.2 = true;
        bail!("no more")
    }

    fn poll(&mut self) -> Vec<Heard> {
        if self.1 {
            self.0.seen.store(true, SeqCst);
        } else if self.0.ready && self.0.stopped() {
            self.1 = true;
            return vec![Heard::Ready];
        }
        vec![]
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        if self.2 { vec![Heard::Final("最後的話".into(), Span { start: 0.2, end: 0.8 })] } else { vec![] }
    }
}

impl Drop for PartEar {
    fn drop(&mut self) {
        self.0.seen.store(true, SeqCst);
    }
}

/// The sound isn't over before the side has seen that the engine is ready.
struct Holds(Clocked, Arc<Part>);

impl Devices for Holds {
    fn now(&self) -> f64 {
        let t = Instant::now();
        while self.1.ready && self.1.stopped() && !self.1.seen.load(SeqCst) && t.elapsed() < FOREVER {
            sleep(Duration::from_millis(1));
        }
        self.0.now()
    }

    fn listen(&self, wanted: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        self.0.listen(wanted, to)
    }
}

/// The same with an engine that has just loaded, or hasn't quite: it gets all
/// that has waited only at the end.
#[test]
fn the_last_words_come_though_an_engine_just_loaded_refuses() {
    for ready in [true, false] {
        let part = Arc::new(Part { ready, shared: OnceLock::new(), seen: AtomicBool::new(false) });
        let d = Arc::new(Holds(Clocked::new(vec![]), part.clone()));
        let s = Session::listen(Input::Room { mic: None }, Lang::ZhTw, Arc::new(Parts(part.clone())), d.clone()).unwrap();
        let _ = part.shared.set(s.shared.clone());
        d.0.play(0..50, &[(0, MY_VOICE.1)]);
        // So that the side has it before the end.
        sleep(Duration::from_millis(200));
        let got = s.stop();
        assert_eq!(finals(&got), [(Speaker::Room, "最後的話")], "ready: {ready}, {got:?}");
        assert_eq!(lost(&got), [(Speaker::Room, Why::Failed("no more".into()))], "ready: {ready}");
        assert_eq!(got.last(), Some(&Event::Stopped));
    }
}

/// While there is an echo the microphone's last pieces are held back: when it
/// stops they are handed on too.
#[test]
fn what_is_held_back_is_not_lost_at_the_end() {
    let (s, e, d) = clocked();
    for i in 0..250 {
        d.play(i..i + 1, &[(0, talk), (1, echo)]);
        keeps_up(&e, i);
    }
    s.stop();
    let tapes = tapes(&e, |t| t.iter().all(|t| t.len() == 250 * FRAME));
    let quiet = tapes.iter().map(|t| loud(t, 4.0, 4.8)).fold(f32::MAX, f32::min);
    assert!(quiet < 0.001, "no echo is left out, so nothing is held back: {quiet}");
    assert_eq!([tapes[0].len(), tapes[1].len()], [250 * FRAME; 2], "samples of both sides");
}
