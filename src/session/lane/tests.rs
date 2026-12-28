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
use super::super::live::Live;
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
    /// It fails with a sentence under way.
    Breaks,
    /// Only then it writes down what it heard.
    Says,
}

/// One that opened.
struct Got {
    lang: Lang,
    pieces: Range<usize>,
    /// It ended well: `finish` returned and nothing was wrong.
    through: bool,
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
    /// Chinese is another matter.
    zh: Option<Finish>,
    /// An old language gets no time.
    hurry: bool,
    /// Whatever hangs goes on.
    done: bool,
    words_stay: bool,
}

struct Made(Arc<Mutex<World>>);

struct MadeEar {
    world: Arc<Mutex<World>>,
    id: usize,
    lang: Lang,
    told: bool,
    /// What it has written down.
    said: usize,
}

impl Engine for Made {
    fn load_timeout(&self) -> Duration {
        FOREVER
    }

    fn catch_up_timeout(&self) -> Duration {
        if lock(&self.0).hurry { Duration::ZERO } else { FOREVER }
    }

    fn words_stay(&self) -> bool {
        lock(&self.0).words_stay
    }

    fn open(&self, lang: Lang) -> Result<Box<dyn Hearing>> {
        loop {
            let mut w = lock(&self.0);
            match w.gates[lang as usize] {
                Gate::Opens => {
                    w.got.push(Got { lang, pieces: 0..0, through: false, dies: false });
                    return Ok(Box::new(MadeEar { world: self.0.clone(), id: w.got.len() - 1, lang, told: false, said: 0 }));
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
        let how = |w: &World| w.zh.filter(|_| self.lang == ZhTw).unwrap_or(w.finish);
        while { let w = lock(&self.world); how(&w) == Finish::Hangs && !w.done } {
            sleep(Duration::from_millis(1));
        }
        let mut w = lock(&self.world);
        let how = how(&w);
        let got = &mut w.got[self.id];
        let whole = Span { start: 0.0, end: (got.pieces.len() * PIECE) as f64 / RATE };
        let failed = Heard::Failed(Why::Failed("it can't finish".into()));
        match how {
            Finish::Returns if !got.dies => got.through = true,
            Finish::Says => return vec![Heard::Final("too late".into(), whole)],
            Finish::Breaks => return vec![Heard::Final("under way".into(), whole), failed],
            _ => return vec![failed],
        }
        drop(w);
        self.write()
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
            live: Live::default(),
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
            if !due(&self.lane.first) && !due(&self.lane.next) && self.lane.old.is_none() {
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

    /// It gets all of the sound bit by bit, and has time to write it down.
    fn catches_up(&mut self) {
        self.lane.turn().unwrap();
        while self.lane.now.as_ref().unwrap().fed < self.lane.recent.total {
            self.lane.turn().unwrap();
        }
        self.lane.writes = None;
    }

    /// Another language takes over, without any more sound.
    fn change(&mut self, lang: Lang) {
        let mut w = lock(&self.world);
        (w.gates[lang as usize], w.ready[lang as usize]) = (Gate::Opens, true);
        drop(w);
        let mut want = lock(&self.lane.shared.want);
        *want = (want.0 + 1, lang);
        drop(want);
        let t = Instant::now();
        while self.lane.lang != lang {
            assert!(t.elapsed() < FOREVER);
            self.lane.turn().unwrap();
        }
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

    /// The pieces that nobody got through: the caller hasn't got the words of an
    /// engine that writes down all it hears, or none ended well that has nothing
    /// to say.
    fn missing(&self, got: &[Event]) -> usize {
        let mut missing = vec![true; self.pieces];
        let hears = |r: Range<usize>| missing[r.start.min(self.pieces)..r.end.min(self.pieces)].fill(false);
        let w = lock(&self.world);
        let mut words: Vec<_> = w.got.iter().filter(|g| g.through && !w.speaks).map(|g| g.pieces.clone()).collect();
        let mut lang = ZhTw;
        for e in got {
            match e {
                Event::Final { text, .. } => {
                    let Some((a, b)) = text.split_once('-') else { continue };
                    words.push(a.parse().unwrap()..b.parse().unwrap());
                }
                Event::Lang { lang: new, from, .. } if *new != lang && w.speaks => {
                    // The words from there on are void.
                    let from = (from * RATE / PIECE as f64).round() as usize;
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
        ends.extend([Finish::Fails, Finish::Hangs, Finish::Breaks].map(|finish| End { finish, speaks, ..end }));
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

/// Chinese wrote nothing down of more than what is kept, and English took over.
fn silent_change(how: Finish) -> Side {
    let mut side = Side::new(Speaker::Theirs, World { zh: Some(how), ..World::default() });
    for step in [Step::Gate(ZhTw, Gate::Opens), Step::Ready(ZhTw), Step::Long] {
        side.step(step).unwrap();
    }
    side.catches_up();
    // No sound comes while it opens: that would be faster than anybody talks.
    side.change(EnUs);
    assert!(side.lane.base > 0.0, "English begins at {}", side.lane.base);
    side
}

/// What an old language says only at its end, when its words are known up to 10
/// seconds and count up to 20: whether the caller misses any of it.
#[test]
fn late_words_are_missing_if_they_say_more_than_is_known() {
    for (text, start, end, missing) in [
        ("小明", 12.0, 13.0, true),
        // It goes on where the caller got only the beginning.
        ("我叫小明", 9.0, 11.0, true),
        // The same once more, if not quite as long.
        ("我叫", 9.0, 10.0, false),
        ("我叫", 9.0, 10.3, false),
        // Short, right after it, and new.
        ("好", 10.1, 10.4, true),
        // What the model makes of silence.
        ("。", 12.0, 13.0, false),
        (" ", 12.0, 13.0, false),
        ("7", 12.0, 13.0, true),
        // The new language has that.
        ("小明", 20.0, 21.0, false),
    ] {
        let mut side = Side::new(Speaker::Theirs, World::default());
        let (tx, last) = channel();
        let base = 5.0;
        tx.send(vec![Heard::Final(text.into(), Span { start: start - base, end: end - base })]).unwrap();
        lock(&side.sink.cut.sound).owed = 1;
        side.lane.old = Some(Old { last, since: Instant::now(), base, known: 10.0, to: 20.0 });
        side.lane.see_to_old();
        assert!(side.lane.old.is_none());
        assert_eq!(side.sink.cut.lost().is_some(), missing, "{text} {start}-{end}");
    }
}

/// Chinese wrote down all until English took over: it owes nothing any more, even
/// if it can't finish. Wherever that is, down to the sample.
#[test]
fn an_old_language_that_wrote_all_down_owes_nothing() {
    for pieces in 1..60 {
        let mut side = Side::new(Speaker::Theirs, World { speaks: true, hurry: true, zh: Some(Finish::Fails), ..World::default() });
        side.step(Step::Gate(ZhTw, Gate::Opens)).unwrap();
        side.step(Step::Ready(ZhTw)).unwrap();
        side.give(pieces);
        while side.lane.floor < side.pieces as f64 * PIECE as f64 / RATE - 1e-6 {
            side.lane.turn().unwrap();
        }
        side.lane.writes = None;
        side.change(EnUs);
        side.lane.shared.ending.set((Instant::now() + FOREVER, true)).unwrap();
        side.end().unwrap();
        let got = side.close();
        assert!(!got.iter().any(|e| matches!(e, Event::Lost { .. })), "{pieces}: {got:?}");
    }
}

/// It is still at it when the sound ends: that is waited for. But not if it takes
/// too long, or yet another language took over meanwhile.
#[test]
fn an_old_language_has_some_time_to_end() {
    for (late, again) in [(false, false), (true, false), (false, true)] {
        let mut side = silent_change(Finish::Hangs);
        if late {
            side.lane.old.as_mut().unwrap().since -= LAST_WORDS;
            side.lane.turn().unwrap();
            assert!(side.lane.old.is_none());
        }
        if again {
            side.give(50);
            side.catches_up();
            side.change(ZhTw);
        }
        let world = side.world.clone();
        let ends = std::thread::spawn(move || {
            sleep(Duration::from_millis(100));
            lock(&world).zh = None;
        });
        side.lane.shared.ending.set((Instant::now() + FOREVER, true)).unwrap();
        let last = side.end();
        side.lane.over(last);
        ends.join().unwrap();
        let got = side.close();
        assert_eq!(got.iter().any(|e| matches!(e, Event::Lost { .. })), late || again, "{late} {again}: {got:?}");
    }
}

/// Nobody spoke for longer than what is kept, as far as Chinese wrote down, and
/// English took over from it. How Chinese ends then tells whether that is so.
#[test]
fn an_old_language_has_to_end_well_when_another_takes_over() {
    for how in [Finish::Returns, Finish::Fails, Finish::Hangs, Finish::Breaks, Finish::Says] {
        let mut side = silent_change(how);
        let since = if how == Finish::Hangs { Instant::now() - LAST_WORDS } else { Instant::now() + FOREVER };
        side.lane.shared.ending.set((since, true)).unwrap();
        let last = side.end();
        side.lane.over(last);
        let got = side.close();
        let losts = got.iter().filter(|e| matches!(e, Event::Lost { .. })).count();
        assert_eq!(losts, (how != Finish::Returns) as usize, "{how:?}: {got:?}");
    }
}

/// The sound comes at one rate, less than what is kept, whatever happens
/// meanwhile: Chinese opens and gets ready, English is asked for, opens, gets
/// ready and takes over. Nothing is lost, unless English can't finish.
#[test]
fn sound_goes_on_while_engines_open_and_change() {
    for speaks in [false, true] {
        for finish in [Finish::Returns, Finish::Fails] {
            let mut side = Side::new(Speaker::Theirs, World { speaks, ..World::default() });
            for i in 0..450 {
                match i {
                    50 => lock(&side.world).gates[ZhTw as usize] = Gate::Opens,
                    100 => lock(&side.world).ready[ZhTw as usize] = true,
                    200 => *lock(&side.lane.shared.want) = (1, EnUs),
                    250 => lock(&side.world).gates[EnUs as usize] = Gate::Opens,
                    300 => lock(&side.world).ready[EnUs as usize] = true,
                    // It had time to write down what it got at once.
                    320 => side.lane.writes = None,
                    _ => {}
                }
                side.give(1);
                side.lane.turn().unwrap();
                // Threads take their time, but no sound's time.
                let opens = |c: &Option<Coming>, w: &World| c.as_ref().is_some_and(|c| matches!(c.stage, Stage::Opening(_)) && w.gates[c.lang as usize] != Gate::Shut);
                while { let w = lock(&side.world); opens(&side.lane.first, &w) || opens(&side.lane.next, &w) } {
                    side.lane.turn().unwrap();
                }
            }
            assert_eq!(side.lane.lang, EnUs);
            side.settle().unwrap();
            lock(&side.world).finish = finish;
            side.give(60);
            side.lane.shared.ending.set((Instant::now() + FOREVER, true)).unwrap();
            let last = side.end();
            side.lane.over(last);
            let got = side.close();
            let lost = got.iter().any(|e| matches!(e, Event::Lost { .. }));
            assert_eq!((lost, side.missing(&got) == 0), (finish != Finish::Returns, finish == Finish::Returns), "speaks: {speaks}: {got:?}");
        }
    }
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

/// It broke with a sentence under way: that is handed on, but nobody knows
/// whether it was all.
#[test]
fn a_sentence_that_a_failure_cut_accounts_for_nothing() {
    for speaker in [Speaker::Theirs, Speaker::Mine] {
        let mut side = Side::new(speaker, World::default());
        side.step(Step::Gate(ZhTw, Gate::Opens)).unwrap();
        side.step(Step::Ready(ZhTw)).unwrap();
        let span = Span { start: 0.0, end: side.lane.secs() };
        side.lane.hear(vec![Heard::Final("under way".into(), span), Heard::Failed(Why::Failed("it died".into()))]);
        side.lane.release(true);
        let got = side.close();
        assert!(got.iter().any(|e| matches!(e, Event::Final { .. })) && got.iter().any(|e| matches!(e, Event::Lost { .. })), "{got:?}");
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

/// What the microphone said waits until the loudspeakers' side has got as far,
/// however late that is, a second at most; and no longer than that takes, if
/// the engine never takes a word back.
#[test]
fn the_microphone_waits_for_what_the_loudspeakers_side_has_not_written_yet() {
    const TEXT: &str = "請談談你怎麼處理模型的幻覺";
    // By a clock of the test's own, for a sentence that is written down 1.9
    // seconds after its end: what their side did, all in seconds from that end;
    // and when the sentence is let go, by an engine whose words stay and by any.
    type Loud = &'static [(f64, f64)];
    let all: Loud = &[(-8.0, 1.9)];
    let cases: [(&str, Loud, Option<(bool, f64)>, f64, f64); 10] = [
        ("nothing written down yet", all, None, 1.0, 1.0),
        ("not that far yet", all, Some((false, -1.0)), 1.0, 1.0),
        ("only just that far: the last word may go on", all, Some((false, 0.1)), 1.0, 1.0),
        ("written down beyond it", all, Some((false, 0.5)), 0.0, 1.0),
        ("a sentence settled before, and they go on", all, Some((true, -1.0)), 1.0, 1.0),
        ("a sentence settled before, and silence since", &[(-8.0, -0.7)], Some((true, -1.0)), 0.0, 1.0),
        ("silence until later", &[(-8.0, -5.0), (0.5, 1.9)], None, 0.0, 1.0),
        ("silence, but the last word isn't written down", &[(-8.0, -0.7)], Some((false, -0.4)), 1.0, 1.0),
        ("a sentence still open, and silence until later", &[(-8.0, -5.0), (0.5, 1.9)], Some((false, -4.8)), 0.0, 1.0),
        ("a word in between that isn't written down", &[(-8.0, -5.0), (-1.0, -0.8)], None, 1.0, 1.0),
    ];
    for (what, loud, wrote, stays, any) in cases {
        for (words_stay, gone) in [(true, stays), (false, any)] {
            for echo in [false, true] {
                let mut side = Side::new(Speaker::Mine, World { words_stay, ..World::default() });
                side.step(Step::Gate(ZhTw, Gate::Opens)).unwrap();
                side.step(Step::Ready(ZhTw)).unwrap();
                side.give(1000);
                side.catches_up();
                let end = side.lane.secs() - 1.9;
                let shared = side.lane.shared.clone();
                let mut t = -8.0;
                while t < 1.9 {
                    t += 0.02;
                    let v = if loud.iter().any(|(a, b)| *a < t && t <= *b + 0.001) { 0.1 } else { 0.0 };
                    lock(&shared.theirs).sound(&[v; PIECE], end + t);
                }
                if let Some((settled, to)) = wrote {
                    lock(&shared.theirs).said(&Words::new(settled, "我們先看一下你的履歷", end + to - 2.0, Span { start: 0.0, end: 2.0 }));
                }
                let start = Instant::now();
                side.lane.hear(vec![Heard::Final(TEXT.into(), Span { start: end - 3.0, end })]);
                let after = |secs: f64| start + Duration::from_secs_f64(secs);
                if gone > 0.0 {
                    side.lane.release_at(false, after(0.7));
                    assert_eq!(side.lane.held.len(), 1, "{what}, {words_stay}: it doesn't wait");
                    if echo {
                        // Their words come late.
                        lock(&shared.theirs).said(&Words::new(false, TEXT, end - 3.0, Span { start: 0.0, end: 3.0 }));
                        side.lane.release_at(false, after(0.7));
                    }
                }
                side.lane.release_at(false, after(gone + 0.1));
                assert!(side.lane.held.is_empty(), "{what}, {words_stay}: it waits too long");
                let said = side.close().iter().any(|e| matches!(e, Event::Final { .. }));
                assert_eq!(said, !echo || gone == 0.0, "{what}, {words_stay}");
            }
        }
    }
}
