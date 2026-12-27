//! The orders in which two languages are asked for, open, fail and get ready
//! until a session is stopped, all short ones and some longer: a side whose sound came to nothing says so. The
//! test takes the side's turns itself, so that no time matters.

use std::sync::{Mutex, OnceLock};
use std::sync::mpsc::{SyncSender, sync_channel};

use Lang::{EnUs, ZhTw};

use super::super::echo::Theirs;
use super::super::outbox::Outbox;
use super::*;

/// Only so that a test that fails ends some time.
const FOREVER: Duration = Duration::from_secs(60);
const PIECE: usize = 960;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Gate {
    #[default]
    Shut,
    Opens,
    Fails,
}

/// What one that opened got, and whether its `finish` returned.
struct Got {
    lang: Lang,
    samples: usize,
    through: bool,
}

#[derive(Default)]
struct World {
    /// By language.
    gates: [Gate; 2],
    ready: [bool; 2],
    got: Vec<Got>,
    speaks: bool,
    hangs: bool,
    /// Whatever hangs goes on.
    done: bool,
}

struct Made(Arc<Mutex<World>>);

struct MadeEar {
    world: Arc<Mutex<World>>,
    id: usize,
    lang: Lang,
    told: bool,
}

impl Engine for Made {
    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        loop {
            let mut w = lock(&self.0);
            match w.gates[lang as usize] {
                Gate::Opens => {
                    w.got.push(Got { lang, samples: 0, through: false });
                    return Ok(Box::new(MadeEar { world: self.0.clone(), id: w.got.len() - 1, lang, told: false }));
                }
                Gate::Shut if !w.done => {}
                _ => anyhow::bail!("on purpose"),
            }
            drop(w);
            sleep(Duration::from_micros(200));
        }
    }
}

impl Hearing for MadeEar {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        lock(&self.world).got[self.id].samples += samples.len();
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        let ready = lock(&self.world).ready[self.lang as usize] && !std::mem::replace(&mut self.told, true);
        if ready { vec![Heard::Ready] } else { vec![] }
    }

    fn finish(self: Box<Self>) -> Vec<Heard> {
        while { let w = lock(&self.world); w.hangs && !w.done } {
            sleep(Duration::from_millis(1));
        }
        let mut w = lock(&self.world);
        w.got[self.id].through = true;
        let secs = w.got[self.id].samples as f64 / RATE;
        if w.speaks { vec![Heard::Final("你好".into(), Span { start: 0.0, end: secs })] } else { vec![] }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Ask(Lang),
    Gate(Lang, Gate),
    Ready(Lang),
}

const STEPS: [Step; 8] = [
    Step::Ask(EnUs),
    Step::Ask(ZhTw),
    Step::Gate(ZhTw, Gate::Opens),
    Step::Gate(EnUs, Gate::Opens),
    Step::Gate(ZhTw, Gate::Fails),
    Step::Gate(EnUs, Gate::Fails),
    Step::Ready(ZhTw),
    Step::Ready(EnUs),
];

/// How it is stopped.
#[derive(Clone, Copy, Debug)]
struct End {
    /// A language that is asked for just before, unseen.
    asks: Option<Lang>,
    /// What becomes of the ones that are still opening.
    gates: Gate,
    hangs: bool,
    speaks: bool,
}

struct Side {
    lane: Lane,
    world: Arc<Mutex<World>>,
    to: SyncSender<Vec<f32>>,
    pieces: usize,
}

impl Side {
    fn new(speaks: bool) -> Side {
        let world = Arc::new(Mutex::new(World { speaks, ..World::default() }));
        let shared = Arc::new(Shared {
            out: Outbox::default(),
            want: Mutex::new((0, ZhTw)),
            ending: OnceLock::new(),
            theirs: Mutex::new(Theirs::new(ZhTw)),
        });
        let (to, sound) = sync_channel(QUEUE);
        let mut lane = Lane::new(Speaker::Theirs, ZhTw, Arc::new(Made(world.clone())), shared, sound, Arc::default(), false, channel().0);
        lane.first = Some(lane.open(ZhTw));
        Side { lane, world, to, pieces: 0 }
    }

    fn ask(&self, lang: Lang) {
        let mut want = lock(&self.lane.shared.want);
        *want = (want.0 + 1, lang);
    }

    /// One turn, with a piece of sound so that it needn't wait for any.
    fn turn(&mut self) -> Result<bool, Why> {
        self.to.send(vec![0.1; PIECE]).unwrap();
        self.pieces += 1;
        self.lane.turn()
    }

    /// Until it has seen to all that can happen now.
    fn settle(&mut self) -> Result<(), Why> {
        let t = Instant::now();
        loop {
            // Asks, sees it open, is told that it is ready, and has caught up.
            for _ in 0..4 {
                self.turn()?;
            }
            let gates = lock(&self.world).gates;
            let due = |c: &Option<Coming>| c.as_ref().is_some_and(|c| matches!(c.stage, Stage::Opening(_)) && gates[c.lang as usize] != Gate::Shut);
            if !due(&self.lane.first) && !due(&self.lane.next) {
                return Ok(());
            }
            assert!(t.elapsed() < FOREVER);
            sleep(Duration::from_micros(100));
        }
    }

    fn step(&mut self, step: Step) -> Result<(), Why> {
        match step {
            Step::Ask(lang) => self.ask(lang),
            Step::Gate(lang, gate) => lock(&self.world).gates[lang as usize] = gate,
            Step::Ready(lang) => lock(&self.world).ready[lang as usize] = true,
        }
        self.settle()
    }
}

/// The events of one order of things, checked.
fn one(steps: &[Step], end: End) {
    let what = || format!("{steps:?}, then {end:?}");
    let mut side = Side::new(end.speaks);
    // Some sound comes in any case.
    let mut early = side.settle();
    for s in steps {
        early = side.step(*s);
        if early.is_err() {
            break;
        }
    }
    let stopped = early.is_ok();
    if stopped {
        if let Some(lang) = end.asks {
            side.ask(lang);
        }
        let (now, wanted) = (side.lane.lang, lock(&side.lane.shared.want).1);
        let counts = |lang: Lang| lang == now || lang == wanted;
        // Whether one is there, or will be, that settles it. Else it would wait
        // until it is too late, so it is.
        let settles = {
            let mut w = lock(&side.world);
            w.hangs = end.hangs;
            let l = &side.lane;
            let lane = [&l.first, &l.next].into_iter().flatten();
            let opens = |c: &Coming| !matches!(c.stage, Stage::Opening(_)) || end.gates == Gate::Opens;
            !end.hangs && (l.now.is_some() || lane.into_iter().any(|c| opens(c) && (end.speaks || counts(c.lang))))
        };
        let since = if settles { Instant::now() } else { Instant::now() - LAST_WORDS };
        side.lane.shared.ending.set((since, true)).unwrap();
        if settles || end.gates == Gate::Fails {
            for g in &mut lock(&side.world).gates {
                if *g == Gate::Shut {
                    *g = end.gates;
                }
            }
        }
        side.to = sync_channel(1).0;
        let last = loop {
            match side.lane.turn() {
                Ok(true) => {}
                Ok(false) => break Ok(()),
                Err(why) => break Err(why),
            }
        };
        // `stop` says the same if the side is too late to say it.
        assert_eq!(last.is_err(), side.lane.cut.lost().is_some(), "{}", what());
        side.lane.over(last);
        let w = lock(&side.world);
        let all = side.pieces * PIECE;
        let through = |g: &Got| g.through && counts(g.lang) && g.samples == all;
        let silent = !end.speaks && !w.got.iter().any(through);
        drop(w);
        check(&side, &what, (!end.speaks).then_some(silent));
    } else {
        side.lane.over(early);
        check(&side, &what, Some(true));
    }
    lock(&side.world).done = true;
}

/// Words or `Lost`; if nothing was said, `lost` says whether it has to be.
fn check(side: &Side, what: &dyn Fn() -> String, lost: Option<bool>) {
    let out = &side.lane.shared.out;
    out.send(Event::Stopped);
    // Too late for these.
    out.send(Event::Lost { speaker: Speaker::Theirs, why: too_slow() });
    out.send(Event::Ready(Speaker::Theirs));
    let (to, events) = sync_channel(1000);
    out.pump(to);
    let got: Vec<Event> = events.try_iter().collect();
    let count = |f: fn(&Event) -> bool| got.iter().filter(|e| f(e)).count();
    let (words, losts) = (count(|e| matches!(e, Event::Final { .. })), count(|e| matches!(e, Event::Lost { .. })));
    assert!(losts <= 1 && got.last() == Some(&Event::Stopped) && count(|e| *e == Event::Stopped) == 1, "{}: {got:?}", what());
    match lost {
        Some(lost) => assert_eq!(losts == 1, lost, "{}: {got:?}", what()),
        // One or the other: these engines never fail after words.
        None => assert_eq!(words == 0, losts == 1, "{}: {got:?}", what()),
    }
}

/// All orders of at most `most` steps that each change something.
fn orders(most: usize) -> Vec<Vec<Step>> {
    let mut all = vec![vec![]];
    let mut last = all.clone();
    for _ in 0..most {
        let longer = |o: &Vec<Step>| STEPS.iter().filter(|s| changes(o, **s)).map(|s| [o.clone(), vec![*s]].concat()).collect::<Vec<_>>();
        last = last.iter().flat_map(longer).collect();
        all.extend(last.clone());
    }
    all
}

fn changes(before: &[Step], step: Step) -> bool {
    match step {
        Step::Ask(_) => before.iter().rfind(|s| matches!(s, Step::Ask(_))).unwrap_or(&Step::Ask(ZhTw)) != &step,
        Step::Gate(lang, _) => before.iter().rfind(|s| matches!(s, Step::Gate(l, _) if *l == lang)) != Some(&step),
        Step::Ready(_) => !before.contains(&step),
    }
}

/// Longer ones, the same each time.
fn some_orders(many: usize) -> Vec<Vec<Step>> {
    let mut seed = 20261227u64;
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut order = |_| {
        let (len, mut o) = (4 + below(4), vec![]);
        while o.len() < len {
            let step = STEPS[below(STEPS.len())];
            if changes(&o, step) {
                o.push(step);
            }
        }
        o
    };
    (0..many).map(&mut order).collect()
}

#[test]
fn a_side_whose_sound_came_to_nothing_says_so_in_every_order() {
    let mut ends = vec![];
    for asks in [None, Some(ZhTw), Some(EnUs)] {
        for gates in [Gate::Shut, Gate::Opens, Gate::Fails] {
            for speaks in [false, true] {
                ends.push(End { asks, gates, hangs: false, speaks });
            }
        }
        // Each takes a moment, and whether someone speaks makes no difference.
        ends.push(End { asks, gates: Gate::Opens, hangs: true, speaks: true });
    }
    let orders = [orders(3), some_orders(400)].concat();
    // They mostly wait for other threads.
    std::thread::scope(|s| {
        for some in orders.chunks(orders.len().div_ceil(8)) {
            s.spawn(|| some.iter().for_each(|o| ends.iter().for_each(|e| one(o, *e))));
        }
    });
}
