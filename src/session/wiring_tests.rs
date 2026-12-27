//! `Call` and `Room` from the devices to the events, with made-up devices.

use std::sync::atomic::AtomicUsize;

use super::*;
use crate::capture::{Missing, Packet};
use crate::engine::{Fake, Line, Model, Script, What, fake, voice};
use crate::{Heard, Hearing};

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
    /// `listen` takes so long.
    slow: Duration,
    /// And so long until the first sound.
    late: Duration,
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
        slow: Duration::ZERO,
        late: Duration::ZERO,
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
        sleep(self.late);
        // Nothing is heard before that, but what is then said has its time.
        let first = self.now();
        let start = self.t0.get().copied().unwrap_or(first);
        self.listens.fetch_add(1, SeqCst);
        *lock(&self.state.wanted) = Some(wanted.clone());
        sleep(self.slow);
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

/// What comes until `enough`, 10 seconds at most.
fn until(s: &Session, enough: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let (mut got, t) = (vec![], Instant::now());
    while !enough(&got) {
        assert!(t.elapsed() < Duration::from_secs(10), "{got:?}");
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

fn ended_within(devices: &Made, since: Instant, limit: Duration) {
    let t = Instant::now();
    while lock(&devices.state.ended).len() < devices.state.began.load(SeqCst) {
        assert!(t.elapsed() < Duration::from_secs(10), "it never stops listening");
        sleep(Duration::from_millis(5));
    }
    for e in lock(&devices.state.ended).iter() {
        assert!(e.duration_since(since) < limit, "stopped listening after {:?}", e.duration_since(since));
    }
}

#[test]
fn a_call_has_both_sides_apart_and_on_time() {
    call(Duration::ZERO);
}

/// On a slow computer the first sound comes well after the session began.
#[test]
fn a_call_whose_devices_begin_late_is_on_time_too() {
    call(Duration::from_millis(300));
}

fn call(late: Duration) {
    let e = engine(vec![says(Speaker::Theirs, 1.0, "你好"), says(Speaker::Mine, 2.0, "謝謝你今天的時間")]);
    let (s, d) = listen(Input::Call { mic: Some("that one".into()) }, e.clone(), Made { late, ..made() });
    let s = s.unwrap();
    let mut got = until(&s, |g| finals(g).len() == 2);
    got.extend(s.stop());
    assert_eq!(finals(&got), [(Speaker::Theirs, "你好"), (Speaker::Mine, "謝謝你今天的時間")]);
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
    let (s, d) = listen(Input::Room { mic: None }, e.clone(), made());
    let s = s.unwrap();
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
        let d = made();
        lock(&d.then).push((1.5, Caught::Lost(side, Why::NoDevice)));
        let (s, _) = listen(CALL, e, d);
        let s = s.unwrap();
        let mut got = until(&s, |g| finals(g).iter().any(|f| f.0 == stays));
        got.extend(s.stop());
        assert_eq!(lost(&got), [(gone, Why::NoDevice)]);
        let at = |f: &dyn Fn(&Event) -> bool| got.iter().position(f).unwrap_or_else(|| panic!("{got:?}"));
        let last = at(&|e| matches!(e, Event::Final { speaker, .. } if *speaker == gone));
        let lost = at(&|e| matches!(e, Event::Lost { .. }));
        let other = at(&|e| matches!(e, Event::Final { speaker, .. } if *speaker == stays));
        assert!(last < lost && lost < other, "{got:?}");
    }
}

#[test]
fn a_side_that_cant_be_had_is_lost_and_the_other_starts() {
    for (gone, stays, side) in [(Speaker::Mine, Speaker::Theirs, 1), (Speaker::Theirs, Speaker::Mine, 0)] {
        let e = engine(vec![says(stays, 1.0, "這一邊聽得到")]);
        let (s, _) = listen(CALL, e.clone(), Made { missing: vec![(side, Why::NoPermission)], ..made() });
        let s = s.unwrap();
        let mut got = until(&s, |g| !finals(g).is_empty());
        got.extend(s.stop());
        assert_eq!(lost(&got), [(gone, Why::NoPermission)]);
        assert_eq!(finals(&got), [(stays, "這一邊聽得到")]);
        assert_eq!(e.opens(), 1, "nothing to write down for the other");
    }
}

#[test]
fn a_capture_that_goes_away_loses_both() {
    let (s, d) = listen(CALL, engine(vec![]), Made { until: 1.0, ..made() });
    let s = s.unwrap();
    let mut got = until(&s, |g| lost(g).len() == 2);
    // Nobody is left: it doesn't go on listening until someone stops it.
    ended_within(&d, Instant::now(), Duration::from_secs(1));
    got.extend(s.stop());
    assert!(lost(&got).iter().all(|l| matches!(&l.1, Why::Failed(why) if !why.is_empty())), "{got:?}");
    assert_eq!(got.last(), Some(&Event::Stopped));
}

/// Both transcribers are gone: nobody is left to listen for.
#[test]
fn without_engines_it_stops_listening() {
    let fails = |speaker| Line { speaker, lang: Lang::ZhTw, at: 1.0, what: What::Fail(Why::NoModel) };
    let (s, d) = listen(CALL, engine(vec![fails(Speaker::Theirs), fails(Speaker::Mine)]), made());
    let s = s.unwrap();
    let got = until(&s, |g| lost(g).len() == 2);
    assert!(lost(&got).iter().all(|l| l.1 == Why::NoModel), "{got:?}");
    ended_within(&d, Instant::now(), Duration::from_secs(1));
    s.stop();
}

#[test]
fn without_any_device_or_engine_it_doesnt_start() {
    // No device.
    let e = engine(vec![]);
    let missing = vec![(0, Why::NoPermission), (1, Why::NoDevice)];
    for says_ok in [false, true] {
        let t = Instant::now();
        let (s, d) = listen(CALL, e.clone(), Made { missing: missing.clone(), says_ok, ..made() });
        let why = s.err().expect("nothing is there").to_string();
        assert!(why.contains("no device at all") || why.contains("NoPermission"), "it doesn't say why: {why}");
        ended_within(&d, t, Duration::from_secs(1));
    }
    assert!(listen(Input::Room { mic: None }, e.clone(), Made { missing: vec![(0, Why::NoDevice)], ..made() }).0.is_err());
    assert_eq!(e.opens(), 0);
    // No engine, or none for the side that is there: it doesn't go on listening.
    let refuses = || fake(Script { zh: Model { refuses: vec![0, 1], ..Model::default() }, ..Script::default() });
    for missing in [vec![], vec![(0, Why::NoPermission)], vec![(1, Why::NoPermission)]] {
        let (s, d) = listen(CALL, refuses(), Made { missing, ..made() });
        let t = Instant::now();
        assert!(s.is_err());
        assert_eq!(d.state.began.load(SeqCst), 1);
        ended_within(&d, t, Duration::from_secs(2));
    }
}

#[test]
fn devices_that_take_too_long_are_let_go() {
    let e = engine(vec![]);
    let t = Instant::now();
    let (s, d) = listen(CALL, e.clone(), Made { slow: Duration::from_millis(10_500), ..made() });
    assert!(s.is_err() && t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    while d.state.began.load(SeqCst) == 0 {
        assert!(t.elapsed() < Duration::from_secs(20));
        sleep(TICK);
    }
    ended_within(&d, Instant::now(), Duration::from_secs(1));
    assert_eq!(e.opens(), 0);
}

#[test]
fn it_stops_listening_within_2_seconds() {
    for stop in [true, false] {
        // Its last words take longer than that.
        let e = fake(Script { finish_takes: Duration::from_millis(3500), lines: vec![says(Speaker::Theirs, f64::INFINITY, "最後的話")], ..Script::default() });
        let (s, d) = listen(CALL, e, made());
        let s = s.unwrap();
        sleep(Duration::from_millis(1500));
        assert!(lock(&d.state.ended).is_empty(), "it listens until then");
        let t = Instant::now();
        if stop {
            assert_eq!(finals(&s.stop()), [(Speaker::Theirs, "最後的話")]);
        } else {
            drop(s);
        }
        ended_within(&d, t, Duration::from_secs(2));
    }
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
        let e = Arc::new(Recorder::default());
        let d = Made { system: talk, mic: echo, ..made() };
        if changes {
            lock(&d.then).push((5.0, Caught::NewDevice(1)));
        }
        let (s, _) = listen(CALL, e.clone(), d);
        let s = s.unwrap();
        sleep(Duration::from_millis(7000));
        s.stop();
        let tapes: Vec<Vec<f32>> = lock(&e.0).iter().map(|t| lock(t).clone()).collect();
        // The microphone hears less.
        let mic = tapes.iter().min_by(|a, b| loud(a, 0.0, 2.0).total_cmp(&loud(b, 0.0, 2.0))).unwrap();
        assert!(loud(mic, 0.5, 2.5) > 0.01, "nothing is measured yet: {}", loud(mic, 0.5, 2.5));
        assert!(loud(mic, 4.0, 4.9) < 0.001, "the echo is left out: {}", loud(mic, 4.0, 4.9));
        let after = loud(mic, 5.2, 6.8);
        assert!(if changes { after > 0.01 } else { after < 0.001 }, "another device: {changes}, then {after}");
    }
}

/// Devices whose time the test makes, however slow the computer is.
struct Clocked {
    now: Mutex<f64>,
    to: Mutex<Option<SyncSender<Caught>>>,
}

impl Clocked {
    /// Hands over the `nth` packet of a side.
    fn hand_over(&self, side: usize, nth: usize, hears: Hears) {
        let samples = (nth * FRAME..(nth + 1) * FRAME).map(|i| hears(i as f64 / RATE)).collect();
        let to = lock(&self.to).clone().unwrap();
        to.send(Caught::Sound(side, Packet { at: UP + nth as f64 * 0.02, rate: RATE, samples })).unwrap();
    }

    /// It is just after that many packets.
    fn passed(&self, packets: usize) {
        *lock(&self.now) = UP + packets as f64 * 0.02 + 0.001;
    }
}

impl Devices for Clocked {
    fn now(&self) -> f64 {
        *lock(&self.now)
    }

    fn listen(&self, _: Wanted, to: SyncSender<Caught>) -> Result<(Box<dyn Send>, Missing)> {
        *lock(&self.to) = Some(to);
        Ok((Box::new(()), vec![]))
    }
}

fn clocked() -> (Session, Arc<Recorder>, Arc<Clocked>) {
    let e = Arc::new(Recorder::default());
    let d = Arc::new(Clocked { now: Mutex::new(UP), to: Mutex::default() });
    (Session::listen(CALL, Lang::ZhTw, e.clone(), d.clone()).unwrap(), e, d)
}

/// What the engines got, once it is `enough`; or what it is after a minute. A
/// slow computer may still be handing it on when `stop` has to return.
fn tapes(e: &Recorder, enough: impl Fn(&[Vec<f32>]) -> bool) -> Vec<Vec<f32>> {
    let t = Instant::now();
    loop {
        let all: Vec<Vec<f32>> = lock(&e.0).iter().map(|t| lock(t).clone()).collect();
        if enough(&all) || t.elapsed() > Duration::from_secs(60) {
            return all;
        }
        sleep(TICK);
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
        for i in 0..75 {
            d.hand_over(1, i, |_| 0.2);
            d.passed(i + 1);
        }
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
    let d = Arc::new(Stalls(Clocked { now: Mutex::new(UP), to: Mutex::default() }, AtomicUsize::new(0)));
    let s = Session::listen(CALL, Lang::ZhTw, e.clone(), d.clone()).unwrap();
    while d.1.load(SeqCst) < STALLED {
        sleep(TICK);
    }
    tapes(&e, both_began);
    s.stop();
    let all = STALLED * FRAME;
    assert_eq!(voiced(&tapes(&e, |t| voiced(t) >= all)), all, "samples of 3.5 seconds");
}

/// The second `open` returns only after the session was stopped.
struct Late(Arc<Fake>, AtomicUsize, AtomicBool);

impl Engine for Late {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        if self.1.fetch_add(1, SeqCst) == 1 {
            while !self.2.load(SeqCst) {
                sleep(TICK);
            }
            sleep(Duration::from_millis(500));
        }
        self.0.open(lang)
    }
}

/// What was said meanwhile isn't lost with it.
#[test]
fn a_side_that_is_still_opening_when_it_stops_is_written_down() {
    let last = |speaker, text: &str| Line { speaker, lang: Lang::ZhTw, at: f64::INFINITY, what: What::Final(text.into(), Span { start: 0.0, end: 0.4 }) };
    let e = Arc::new(Late(engine(vec![last(Speaker::Theirs, "請自我介紹"), last(Speaker::Mine, "好我叫小明")]), AtomicUsize::new(0), AtomicBool::new(false)));
    let (s, _) = listen(CALL, e.clone(), made());
    let s = s.unwrap();
    sleep(Duration::from_millis(500));
    e.2.store(true, SeqCst);
    let got = s.stop();
    let mut words = finals(&got);
    words.sort_by_key(|w| w.0 == Speaker::Mine);
    assert_eq!(words, [(Speaker::Theirs, "請自我介紹"), (Speaker::Mine, "好我叫小明")], "{got:?}");
}

/// While there is an echo the microphone's last pieces are held back: when it
/// stops they are handed on too.
#[test]
fn what_is_held_back_is_not_lost_at_the_end() {
    let (s, e, d) = clocked();
    for i in 0..250 {
        d.hand_over(0, i, talk);
        d.hand_over(1, i, echo);
        d.passed(i + 1);
        // Not more at once than the queues hold.
        tapes(&e, |t| both_began(t) && t.iter().all(|t| t.len() + 100 * FRAME > i * FRAME) || i < 100);
    }
    s.stop();
    let tapes = tapes(&e, |t| t.iter().all(|t| t.len() == 250 * FRAME));
    let quiet = tapes.iter().map(|t| loud(t, 4.0, 4.8)).fold(f32::MAX, f32::min);
    assert!(quiet < 0.001, "no echo is left out, so nothing is held back: {quiet}");
    assert_eq!([tapes[0].len(), tapes[1].len()], [250 * FRAME; 2], "samples of both sides");
}
