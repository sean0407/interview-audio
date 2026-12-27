//! The orders in which two languages are asked for, open, fail and get ready
//! until a session is stopped, all short ones and some longer: every stretch of
//! sound is accounted for, or the side is `Lost`.
//!
//! What has to come out is worked out from what the engines themselves got and
//! what the caller was told. The test takes the side's turns itself, so that no
//! time matters.

use std::ops::Range;
use std::sync::mpsc::sync_channel;
use std::sync::{Mutex, OnceLock};

use Lang::{EnUs, ZhTw};

use super::super::Sink;
use super::super::echo::Theirs;
use super::super::outbox::Outbox;
use super::*;

/// Only so that a test that fails ends some time.
const FOREVER: Duration = Duration::from_secs(60);
/// A piece of sound; all of its samples are its number.
const PIECE: usize = 960;
/// A sentence of a new language that ends so many pieces after the last of the
/// old one, or fewer, is taken for the same.
const ALIKE: usize = 25;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Gate {
    #[default]
    Shut,
    Opens,
    Fails,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Finish {
    #[default]
    Returns,
    Fails,
    Hangs,
}

/// One that opened.
struct Got {
    lang: Lang,
    pieces: Range<usize>,
    /// It ended well: `finish` returned and nothing was wrong.
    through: bool,
    /// It was dropped without it, and was well until then.
    let_go: bool,
    dies: bool,
}

#[derive(Default)]
struct World {
    /// By language.
    gates: [Gate; 2],
    ready: [bool; 2],
    got: Vec<Got>,
    /// Each writes down what it hears, piece by piece.
    speaks: bool,
    finish: Finish,
    /// An old language gets no time.
    hurry: bool,
    /// Whatever hangs goes on.
    done: bool,
}

struct Made(Arc<Mutex<World>>);

struct MadeEar {
    world: Arc<Mutex<World>>,
    id: usize,
    lang: Lang,
    told: bool,
    /// What it has written down.
    said: usize,
    ended: bool,
}

impl Engine for Made {
    fn load_timeout(&self) -> Duration {
        FOREVER
    }

    fn catch_up_timeout(&self) -> Duration {
        if lock(&self.0).hurry { Duration::ZERO } else { FOREVER }
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        loop {
            let mut w = lock(&self.0);
            match w.gates[lang as usize] {
                Gate::Opens => {
                    w.got.push(Got { lang, pieces: 0..0, through: false, let_go: false, dies: false });
                    return Ok(Box::new(MadeEar { world: self.0.clone(), id: w.got.len() - 1, lang, told: false, said: 0, ended: false }));
                }
                Gate::Shut if !w.done => {}
                _ => anyhow::bail!("on purpose"),
            }
            drop(w);
            sleep(Duration::from_micros(200));
        }
    }
}

impl MadeEar {
    /// What it hasn't written down yet, as "from-to".
    fn write(&mut self) -> Vec<Heard> {
        let w = lock(&self.world);
        let Range { start, end } = w.got[self.id].pieces;
        let from = self.said.max(start);
        if !w.speaks || from >= end {
            return vec![];
        }
        self.said = end;
        let secs = |i: usize| ((i - start) * PIECE) as f64 / RATE;
        vec![Heard::Final(format!("{from}-{end}"), Span { start: secs(from), end: secs(end) })]
    }
}

impl Hearing for MadeEar {
    fn push(&mut self, samples: &[f32]) -> Result<()> {
        let mut w = lock(&self.world);
        let got = &mut w.got[self.id].pieces;
        let (first, last) = (samples[0] as usize, samples[samples.len() - 1] as usize);
        if got.start == got.end {
            *got = first..first;
        }
        // A new language may begin inside one.
        assert!(got.end == first || got.end == first + 1, "a gap: {got:?}, then {first}");
        got.end = last + 1;
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        let (dies, ready) = { let w = lock(&self.world); (w.got[self.id].dies, w.ready[self.lang as usize]) };
        if dies {
            return vec![Heard::Failed(Why::Failed("it died".into()))];
        }
        let mut heard = self.write();
        if ready && !std::mem::replace(&mut self.told, true) {
            heard.push(Heard::Ready);
        }
        heard
    }

    fn finish(mut self: Box<Self>) -> Vec<Heard> {
        self.ended = true;
        while { let w = lock(&self.world); w.finish == Finish::Hangs && !w.done } {
            sleep(Duration::from_millis(1));
        }
        let well = { let w = lock(&self.world); w.finish == Finish::Returns && !w.got[self.id].dies };
        if !well {
            return vec![Heard::Failed(Why::Failed("it can't finish".into()))];
        }
        lock(&self.world).got[self.id].through = true;
        self.write()
    }
}

impl Drop for MadeEar {
    fn drop(&mut self) {
        let mut w = lock(&self.world);
        let got = &mut w.got[self.id];
        got.let_go = !self.ended && !got.dies;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Step {
    Ask(Lang),
    Gate(Lang, Gate),
    Ready(Lang),
    /// All that are open.
    Dies(Lang),
    /// More than is kept.
    Long,
}

const STEPS: [Step; 11] = [
    Step::Ask(EnUs),
    Step::Ask(ZhTw),
    Step::Gate(ZhTw, Gate::Opens),
    Step::Gate(EnUs, Gate::Opens),
    Step::Gate(ZhTw, Gate::Fails),
    Step::Gate(EnUs, Gate::Fails),
    Step::Ready(ZhTw),
    Step::Ready(EnUs),
    Step::Dies(ZhTw),
    Step::Dies(EnUs),
    Step::Long,
];

/// How it is stopped.
#[derive(Clone, Copy, Debug)]
struct End {
    /// What becomes of the ones that are still opening.
    gates: Gate,
    finish: Finish,
    /// The device is gone before.
    gone: bool,
    /// It hangs in `push` or `poll`, so that only `stop` can tell.
    stuck: bool,
    speaks: bool,
    /// An old language gets no time, and its `finish` is like this.
    hurry: Option<Finish>,
}

struct Side {
    lane: Lane,
    world: Arc<Mutex<World>>,
    sink: Sink,
    pieces: usize,
}

impl Side {
    fn new(speaker: Speaker, world: World) -> Side {
        let world = Arc::new(Mutex::new(world));
        let shared = Arc::new(Shared {
            out: Outbox::default(),
            want: Mutex::new((0, ZhTw)),
            ending: OnceLock::new(),
            theirs: Mutex::new(Theirs::new(ZhTw)),
        });
        let (to, sound) = sync_channel(QUEUE);
        let cut: Arc<Cut> = Arc::default();
        let mut lane = Lane::new(speaker, ZhTw, Arc::new(Made(world.clone())), shared, sound, cut.clone(), false, channel().0);
        lane.first = Some(lane.open(ZhTw));
        Side { lane, world, sink: Sink { speaker, to: Some(to), cut, patient: false }, pieces: 0 }
    }

    fn give(&mut self, pieces: usize) {
        let sound = (self.pieces..self.pieces + pieces).flat_map(|i| [i as f32; PIECE]).collect();
        self.pieces += pieces;
        self.sink.give(sound, &self.lane.shared);
    }

    /// Until it has seen to all that can happen now.
    fn settle(&mut self) -> Result<(), Why> {
        let t = Instant::now();
        let mut some = 1;
        loop {
            // Asks, sees it open, is told that it is ready, and has caught up.
            for _ in 0..4 {
                self.give(some);
                self.lane.turn()?;
            }
            // However long it takes to open, no more sound comes meanwhile.
            some = 0;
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
            Step::Ask(lang) => {
                let mut want = lock(&self.lane.shared.want);
                *want = (want.0 + 1, lang);
            }
            Step::Gate(lang, gate) => lock(&self.world).gates[lang as usize] = gate,
            Step::Ready(lang) => lock(&self.world).ready[lang as usize] = true,
            Step::Dies(lang) => lock(&self.world).got.iter_mut().filter(|g| g.lang == lang).for_each(|g| g.dies = true),
            Step::Long => self.give(600),
        }
        self.settle()
    }

    /// No more sound comes; until the side is through.
    fn end(&mut self) -> Result<(), Why> {
        self.sink.to = None;
        while self.lane.turn()? {}
        Ok(())
    }

    /// As `stop` does it at the end: the events, and what is stuck goes on.
    fn close(&mut self) -> Vec<Event> {
        let out = &self.lane.shared.out;
        if let Some(why) = self.sink.cut.lost() {
            out.send(Event::Lost { speaker: self.lane.speaker, why });
        }
        out.send(Event::Stopped);
        // Too late for these.
        out.send(Event::Lost { speaker: self.lane.speaker, why: too_slow() });
        out.send(Event::Ready(self.lane.speaker));
        let (to, events) = sync_channel(10_000);
        out.pump(to);
        lock(&self.world).done = true;
        events.try_iter().collect()
    }

    /// The pieces that nobody got through: neither an engine that ended well, nor
    /// one that another took over from, as far as its words stay, nor are they
    /// written down.
    fn missing(&self, got: &[Event]) -> usize {
        let mut missing = vec![true; self.pieces];
        let mut hears = |r: Range<usize>| missing[r.start.min(self.pieces)..r.end.min(self.pieces)].fill(false);
        let w = lock(&self.world);
        w.got.iter().filter(|g| g.through).for_each(|g| hears(g.pieces.clone()));
        // Who was heard, one after the other, as the caller was told.
        let (mut lang, mut words, mut after) = (ZhTw, vec![], 0);
        for e in got {
            match e {
                Event::Final { text, .. } => {
                    let (a, b) = text.split_once('-').unwrap();
                    words.push(a.parse::<usize>().unwrap()..b.parse::<usize>().unwrap());
                }
                Event::Lang { lang: new, from, .. } if *new != lang => {
                    let from = (from * RATE / PIECE as f64).round() as usize;
                    // The one before; another of its language may have been given up.
                    let old = w.got.iter().enumerate().skip(after).filter(|(_, g)| g.lang == lang && g.let_go && !g.pieces.is_empty()).map(|g| g.0).next();
                    if let Some(i) = old {
                        hears(w.got[i].pieces.start..w.got[i].pieces.end.min(from));
                        after = i + 1;
                    }
                    words.retain(|r| r.start < from);
                    lang = *new;
                }
                _ => {}
            }
        }
        words.into_iter().for_each(hears);
        missing.iter().filter(|m| **m).count()
    }
}

/// One order of things, checked.
fn one(steps: &[Step], end: End) {
    let mut side = Side::new(Speaker::Theirs, World { speaks: end.speaks, hurry: end.hurry.is_some(), finish: end.hurry.unwrap_or_default(), ..World::default() });
    // Some sound comes in any case.
    let early = side.settle().and_then(|_| steps.iter().try_for_each(|s| side.step(*s)));
    let over = early.is_err();
    if over {
        side.lane.over(early);
    } else {
        lock(&side.world).finish = end.finish;
        if end.finish != Finish::Returns {
            // Nobody has written that down yet.
            side.give(60);
        }
        if end.gone {
            side.sink.cut.set(Some(Why::NoDevice));
        }
        // It would wait for one that never opens, or ends, until it is too late:
        // so it is.
        let waits = end.finish == Finish::Hangs || (side.lane.now.is_none() && end.gates == Gate::Shut && {
            let none = |c: &Option<Coming>| c.as_ref().is_none_or(|c| matches!(c.stage, Stage::Opening(_)));
            end.finish == Finish::Fails || (none(&side.lane.first) && none(&side.lane.next))
        });
        // Else it is never too late, however slow the computer is.
        let since = if waits { Instant::now() - LAST_WORDS } else { Instant::now() + FOREVER };
        side.lane.shared.ending.set((since, true)).unwrap();
        for g in &mut lock(&side.world).gates {
            if *g == Gate::Shut {
                *g = end.gates;
            }
        }
        if end.stuck {
            side.give(60);
        } else {
            let last = side.end();
            side.lane.over(last);
        }
    }
    let got = side.close();
    let missing = side.missing(&got);
    let losts = got.iter().filter(|e| matches!(e, Event::Lost { .. })).count();
    let what = || format!("{steps:?}, then {end:?}: {missing} of {} missing, {got:?}", side.pieces);
    assert!(losts <= 1 && got.last() == Some(&Event::Stopped) && got.iter().filter(|e| **e == Event::Stopped).count() == 1, "{}", what());
    // One that has no engine left, or no device, is lost whatever it heard.
    if over || end.gone || missing > if end.speaks { ALIKE } else { 0 } {
        assert_eq!(losts, 1, "{}", what());
    } else if missing == 0 {
        assert_eq!(losts, 0, "{}", what());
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
        Step::Dies(lang) => before.contains(&Step::Gate(lang, Gate::Opens)) && before.last() != Some(&step),
        Step::Ready(_) | Step::Long => !before.contains(&step),
    }
}

/// Longer ones, the same each time. Half begin with Chinese that works.
fn some_orders(many: usize) -> Vec<Vec<Step>> {
    let mut seed = 20261227u64;
    let mut below = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    let mut order = |i| {
        let mut o = if i % 2 == 0 { vec![Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw)] } else { vec![] };
        let len = o.len() + 4 + below(3);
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
fn every_stretch_of_sound_is_accounted_for_in_every_order() {
    let end = End { gates: Gate::Opens, finish: Finish::Returns, gone: false, stuck: false, speaks: false, hurry: None };
    let mut ends = vec![End { gone: true, ..end }, End { stuck: true, ..end }, End { stuck: true, speaks: true, ..end }];
    for speaks in [false, true] {
        ends.extend([Gate::Shut, Gate::Opens, Gate::Fails].map(|gates| End { gates, speaks, ..end }));
        ends.extend([Finish::Fails, Finish::Hangs].map(|finish| End { finish, speaks, ..end }));
        ends.extend([Finish::Returns, Finish::Fails].map(|finish| End { speaks, hurry: Some(finish), ..end }));
    }
    let orders = [orders(2), some_orders(400)].concat();
    // They mostly wait for other threads.
    std::thread::scope(|s| {
        for some in orders.chunks(orders.len().div_ceil(8)) {
            s.spawn(|| some.iter().for_each(|o| ends.iter().for_each(|e| one(o, *e))));
        }
    });
}

/// Chinese listened to more than is kept, said nothing and broke. English hears
/// the last of it.
#[test]
fn what_is_no_longer_kept_when_another_takes_over_is_lost() {
    let steps = [Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw), Step::Long, Step::Ask(EnUs), Step::Dies(ZhTw), Step::Gate(EnUs, Gate::Opens)];
    one(&steps, End { gates: Gate::Opens, finish: Finish::Returns, gone: false, stuck: false, speaks: false, hurry: None });
}

/// All of it waited for Chinese, which was too slow to write it down and then
/// didn't finish; English hears the last of it.
#[test]
fn what_an_old_language_owes_when_it_cant_finish_is_lost() {
    let steps = [Step::Long, Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw), Step::Ask(EnUs), Step::Gate(EnUs, Gate::Opens), Step::Ready(EnUs)];
    one(&steps, End { gates: Gate::Opens, finish: Finish::Returns, gone: false, stuck: false, speaks: false, hurry: Some(Finish::Fails) });
}

/// It has said much, but nobody knows what the last sound was.
#[test]
fn a_side_that_spoke_is_lost_too_if_it_doesnt_finish() {
    let steps = [Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw)];
    one(&steps, End { gates: Gate::Opens, finish: Finish::Hangs, gone: false, stuck: false, speaks: true, hurry: None });
}

/// Asked for Chinese again right before the end, with both open and none ready:
/// the words are Chinese ones.
#[test]
fn the_language_that_is_wanted_at_the_end_comes_first() {
    let mut side = Side::new(Speaker::Theirs, World { speaks: true, ..World::default() });
    for step in [Step::Ask(EnUs), Step::Gate(EnUs, Gate::Opens), Step::Gate(ZhTw, Gate::Opens)] {
        side.step(step).unwrap();
    }
    *lock(&side.lane.shared.want) = (2, ZhTw);
    side.lane.shared.ending.set((Instant::now() + FOREVER, true)).unwrap();
    side.end().unwrap();
    let got = side.close();
    assert!(side.missing(&got) == 0 && !got.iter().any(|e| matches!(e, Event::Lang { .. } | Event::Lost { .. })), "{got:?}");
}

/// Nobody spoke for longer than what is kept, and another language took over
/// from one that was well: nothing is lost.
#[test]
fn a_change_loses_nothing_where_nobody_spoke() {
    let mut side = Side::new(Speaker::Theirs, World::default());
    for step in [Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw), Step::Long] {
        side.step(step).unwrap();
    }
    // It gets that bit by bit, and has time to write it down.
    while side.lane.now.as_ref().unwrap().fed < side.lane.recent.total {
        side.lane.turn().unwrap();
    }
    side.lane.writes = None;
    // No sound comes while it opens: that would be faster than anybody talks.
    lock(&side.world).gates[EnUs as usize] = Gate::Opens;
    lock(&side.world).ready[EnUs as usize] = true;
    *lock(&side.lane.shared.want) = (1, EnUs);
    let t = Instant::now();
    while side.lane.lang != EnUs {
        assert!(t.elapsed() < FOREVER);
        side.lane.turn().unwrap();
    }
    assert!(side.lane.base > 0.0, "English begins at {}", side.lane.base);
    side.lane.shared.ending.set((Instant::now() + FOREVER, true)).unwrap();
    side.end().unwrap();
    let got = side.close();
    assert!(side.missing(&got) == 0 && !got.iter().any(|e| matches!(e, Event::Lost { .. })), "{got:?}");
}

/// Only what is settled is written down: a partial may still change. And what
/// the side hasn't even taken yet isn't.
#[test]
fn only_settled_words_account_for_sound() {
    for (settled, waits) in [(false, false), (true, false), (true, true)] {
        let mut side = Side::new(Speaker::Theirs, World::default());
        side.step(Step::Gate(ZhTw, Gate::Opens)).unwrap();
        side.step(Step::Ready(ZhTw)).unwrap();
        let span = Span { start: 0.0, end: side.lane.secs() };
        side.lane.hear(vec![if settled { Heard::Final("0-0".into(), span) } else { Heard::Partial("0-0".into(), span) }]);
        if waits {
            side.give(1);
        }
        let lost = side.close().iter().any(|e| matches!(e, Event::Lost { .. }));
        assert_eq!(lost, !settled || waits);
    }
}

/// The microphone's last sentence still waits to be compared when the engine
/// hangs in `poll`: the caller never got it.
#[test]
fn a_sentence_that_still_waits_is_not_accounted_for() {
    let mut side = Side::new(Speaker::Mine, World { speaks: true, ..World::default() });
    // They are talking, and nothing of that is written down yet.
    lock(&side.lane.shared.theirs).sound(&vec![0.1; 480_000], 10.0);
    side.step(Step::Gate(ZhTw, Gate::Opens)).unwrap();
    side.step(Step::Ready(ZhTw)).unwrap();
    side.lane.shared.ending.set((Instant::now(), true)).unwrap();
    assert!(!side.lane.held.is_empty(), "nothing waits");
    let got = side.close();
    assert!(side.missing(&got) > 0 && got.iter().any(|e| matches!(e, Event::Lost { .. })), "{got:?}");
}
