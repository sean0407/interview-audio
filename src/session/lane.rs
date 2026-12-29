//! One side: its sound goes to the engine, the words come back on the shared
//! timeline, and another language takes over once it has caught up.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::echo::Theirs;
use super::{Cut, LAST_WORDS, QUEUE, RATE, Shared, TICK, Words, lock, spawn, too_slow};
use crate::{Engine, Event, Heard, Hearing, Lang, Result, Span, Speaker, Why};

/// Seconds that are heard again in a new language, and that a `Hearing` takes
/// at once.
const AGAIN: f64 = 10.0;
/// And at most, if a sentence that isn't settled began before that: it is heard
/// again from its beginning. Counted from when that starts, however long it takes.
const LONG: f64 = 30.0;
/// What was kept for an engine goes to it so many times as fast as it was said.
const FAST: f64 = 20.0;
/// A new language has caught up if it is this close to the end of the old text.
const CLOSE_TO: f64 = 0.5;
/// Its sentence is the same as the last that was kept if it goes on only so much
/// longer: two engines don't quite agree where it ends.
const SAME: f64 = 0.5;
/// And times are off by so much anyway.
const EDGE: f64 = 0.05;
/// So much of the last sentence that stays is heard again.
const TAIL: f64 = 1.0;
/// An engine that had to catch up has written it all down after so long without
/// a new word.
const QUIET: Duration = Duration::from_secs(4);
/// How long the microphone's words wait for what the loudspeakers said.
const WAIT: Duration = Duration::from_secs(1);
/// And how many of them at most.
const HELD: usize = 1000;

/// The sentences that didn't have to wait until then as `Theirs::told`.
#[cfg(test)]
pub(super) static SOONER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The last seconds of sound.
#[derive(Default)]
struct Recent {
    samples: VecDeque<f32>,
    /// All that ever came.
    total: usize,
    /// So many of them are kept only for a long sentence.
    long: usize,
}

impl Recent {
    fn add(&mut self, s: &[f32]) {
        self.samples.extend(s);
        self.total += s.len();
    }

    /// Keeps the last 10 seconds, and what comes after `sample`; and what comes
    /// after `sentence`, but of that no more than the last 30.
    fn forget(&mut self, sample: usize, sentence: usize) {
        let before = self.total.saturating_sub((AGAIN * RATE) as usize).min(sample);
        let sentence = sentence.max(self.total.saturating_sub((LONG * RATE) as usize));
        self.samples.drain(..before.min(sentence).saturating_sub(self.first()));
        self.long = before.saturating_sub(self.first());
        // After a long sentence, or minutes of waiting. As it doubles, 10 seconds
        // never need more than what is left.
        if self.samples.capacity() > 3 * self.samples.len().max((AGAIN * RATE) as usize) {
            self.samples.shrink_to((2.0 * AGAIN * RATE) as usize);
        }
    }

    /// The first one that is kept.
    fn first(&self) -> usize {
        self.total - self.samples.len()
    }
}

/// A `Hearing` whose panics are failures like any other.
struct Ear {
    hearing: Box<dyn Hearing>,
    /// How far it has got the sound, and when it takes more.
    fed: usize,
    rests: Instant,
}

fn crashed() -> Why {
    Why::Failed("the transcriber crashed".into())
}

fn failed(e: anyhow::Error) -> Why {
    Why::Failed(format!("{e:#}"))
}

impl Ear {
    fn new(hearing: Box<dyn Hearing>) -> Ear {
        Ear { hearing, fed: 0, rests: Instant::now() }
    }

    /// The next of what it hasn't got.
    fn next(&mut self, recent: &Recent) -> Option<Vec<f32>> {
        let from = self.fed - recent.first();
        let some = (recent.total - self.fed).min((AGAIN * RATE) as usize);
        self.fed += some;
        (some > 0).then(|| recent.samples.range(from..from + some).copied().collect())
    }

    /// Gives it that; `slowly`: not faster than it can take it.
    fn feed(&mut self, recent: &Recent, slowly: bool) -> Result<(), Why> {
        while !(slowly && Instant::now() < self.rests)
            && let Some(sound) = self.next(recent)
        {
            catch_unwind(AssertUnwindSafe(|| self.hearing.push(&sound).map_err(failed))).unwrap_or_else(|_| Err(crashed()))?;
            self.rests = Instant::now() + Duration::from_secs_f64(sound.len() as f64 / RATE / FAST);
        }
        Ok(())
    }

    fn poll(&mut self) -> Vec<Heard> {
        catch_unwind(AssertUnwindSafe(|| self.hearing.poll())).unwrap_or_else(|_| vec![Heard::Failed(crashed())])
    }

    /// With the sound it hasn't got; by itself, as it may take long.
    /// Disconnected if it crashes.
    fn finish(mut self, recent: &Recent) -> Receiver<Vec<Heard>> {
        let rest: Vec<_> = std::iter::from_fn(|| self.next(recent)).collect();
        let (tx, last) = channel();
        let _ = spawn("finishing", move || {
            let refused = rest.into_iter().find_map(|s| self.hearing.push(&s).err());
            let mut heard = self.hearing.finish();
            heard.extend(refused.map(|e| Heard::Failed(failed(e))));
            let _ = tx.send(heard);
        });
        last
    }
}

/// An engine that is to take over.
struct Coming {
    lang: Lang,
    stage: Stage,
    /// When it was asked to open, or last said that it is downloading.
    alive: Instant,
}

enum Stage {
    Opening(Receiver<Result<Box<dyn Hearing>>>),
    Loading(Ear),
    CatchingUp(Ear, Trial),
    Broken(Why),
}

/// What a new language makes of the last seconds, while the old one goes on.
struct Trial {
    /// Where its sound begins, and from where on its words may count.
    base: f64,
    from: f64,
    since: Instant,
    /// Its words, and when they came. Of the partials only the last.
    words: Vec<(Instant, Words)>,
}

/// An engine that another took over from.
struct Old {
    last: Receiver<Vec<Heard>>,
    since: Instant,
    base: f64,
    /// Its words are known up to there, and count up to there.
    known: f64,
    to: f64,
}

/// Where a new language takes over.
enum Over {
    /// The old words from there on are void.
    From(f64),
    /// All of the old words stay: they are of the sound up to there.
    At(f64),
}

impl Trial {
    fn hear(&mut self, settled: bool, text: &str, span: Span) {
        let words = Words::new(settled, text, self.base, span);
        while self.words.last().is_some_and(|(_, w)| !w.settled) {
            self.words.pop();
        }
        if !words.text.is_empty() {
            self.words.push((Instant::now(), words));
        }
    }

    /// Whether what it still says gets as far as `end`.
    fn heard(&self, end: f64) -> bool {
        self.words.iter().any(|(_, w)| w.span.end >= end - CLOSE_TO)
    }
}

pub(super) struct Lane {
    speaker: Speaker,
    engine: Arc<dyn Engine>,
    shared: Arc<Shared>,
    sound: Receiver<Vec<f32>>,
    /// Set once it gets no more sound although the session goes on.
    cut: Arc<Cut>,
    /// The sound can wait until the engine is ready.
    patient: bool,
    /// Tells `start` how the first `open` went.
    opened: Option<Sender<Result<(), String>>>,

    /// The language it is in, and the one it should be in.
    lang: Lang,
    target: Lang,
    /// The last wish that was seen.
    asked: u64,
    /// It takes nothing back: `target` hears only what comes after the old words.
    from_now: bool,
    /// None until one is ready, or if it broke; its first sample is at `base`
    /// seconds, and its words count from `from` on.
    now: Option<Ear>,
    base: f64,
    from: f64,
    /// One that begins no later than `from` has to end after this.
    had: f64,
    /// It got the sound until then all at once and may still be writing; and
    /// when the last of that sound or a new word came.
    writes: Option<(f64, Instant)>,
    /// `Ready` was said.
    ready: bool,
    /// The one for `lang` until the first is ready.
    first: Option<Coming>,
    /// Why there is none for `lang`. Another language may still work.
    broken: Option<Why>,
    /// The one for another language.
    next: Option<Coming>,
    /// The last one that another took over from, until it has ended.
    old: Option<Old>,

    recent: Recent,
    /// The settled sentences of the last seconds, and what isn't settled. The
    /// next words are not before `floor`.
    said: VecDeque<Span>,
    partial: Option<Words>,
    floor: f64,
    /// The sentence that wasn't settled when `target` was first asked for, or the
    /// one that `next` hears whole, as it was then. If the engine broke, only a
    /// long one: nobody settles a short one any more, and its words stay.
    open: Option<Span>,
    /// The microphone's words that may be an echo, and until when they wait.
    held: VecDeque<(Instant, Words)>,
    /// The caller has a partial that nothing has replaced yet.
    shown: bool,
}

impl Lane {
    pub fn new(speaker: Speaker, lang: Lang, engine: Arc<dyn Engine>, shared: Arc<Shared>, sound: Receiver<Vec<f32>>, cut: Arc<Cut>, patient: bool, opened: Sender<Result<(), String>>) -> Lane {
        Lane {
            speaker,
            engine,
            shared,
            sound,
            cut,
            patient,
            opened: Some(opened),
            lang,
            target: lang,
            asked: 0,
            from_now: false,
            now: None,
            base: 0.0,
            from: 0.0,
            had: 0.0,
            writes: None,
            ready: false,
            first: None,
            broken: None,
            next: None,
            old: None,
            recent: Recent::default(),
            said: VecDeque::new(),
            partial: None,
            floor: 0.0,
            open: None,
            held: VecDeque::new(),
            shown: false,
        }
    }

    /// Until the sound ends or no engine is left.
    pub fn live(mut self) {
        let end = catch_unwind(AssertUnwindSafe(|| {
            self.first = Some(self.open(self.lang));
            while self.turn()? {}
            Ok(())
        }));
        self.over(end.unwrap_or_else(|_| Err(crashed())));
    }

    fn over(&mut self, end: Result<(), Why>) {
        if let Err(why) = end {
            self.release(true);
            if let Some(opened) = self.opened.take() {
                let _ = opened.send(Err(format!("{why:?}")));
            }
            self.shared.out.send(Event::Lost { speaker: self.speaker, why });
        }
        if self.speaker == Speaker::Theirs {
            let mut theirs = lock(&self.shared.theirs);
            (theirs.over, theirs.settles) = (true, false);
        }
    }

    /// Whether it goes on.
    fn turn(&mut self) -> Result<bool, Why> {
        let more = self.take_sound();
        if self.shared.ending.get().is_some_and(|e| !e.1) {
            // Dropped: nobody waits for the last words.
            return Ok(false);
        }
        if let Some(now) = &mut self.now {
            let heard = now.poll();
            self.hear(heard);
        }
        if self.cut.get().is_some_and(|c| c.1.is_none()) {
            return Err(too_slow());
        }
        if !more {
            self.finish();
            // With its device gone it is lost, but not its last words.
            return self.cut.lost().map_or(Ok(false), Err);
        }
        self.change()?;
        self.see_to_old();
        self.release(false);
        Ok(true)
    }

    fn secs(&self) -> f64 {
        self.recent.total as f64 / RATE
    }

    /// What has come, or a moment's wait; false once the sound is over.
    fn take_sound(&mut self) -> bool {
        let coming = matches!(self.next, Some(Coming { stage: Stage::CatchingUp(..), .. }));
        if self.patient && self.now.is_none() && !coming && self.shared.ending.get().is_none() {
            sleep(TICK);
            return true;
        }
        self.forget();
        let mut more = true;
        match self.sound.recv_timeout(TICK) {
            Ok(first) => {
                self.get(first);
                for _ in 0..QUEUE {
                    let Ok(s) = self.sound.try_recv() else { break };
                    self.get(s);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => more = false,
        }
        self.cut.got(self.recent.total);
        // At the end `finish` gets the rest: if that is refused, what was
        // understood before still comes.
        if more && !self.ends() {
            self.feed();
        }
        more
    }

    /// The sound that nobody needs any more. Without an engine all of it waits
    /// for one.
    fn forget(&mut self) {
        if self.next.is_none() {
            self.open = None;
        }
        let Some(now) = &self.now else { return };
        let fed = match &self.next {
            Some(Coming { stage: Stage::CatchingUp(ear, _), .. }) => now.fed.min(ear.fed),
            _ => now.fed,
        };
        let sentence = self.whole(self.secs() - LONG).or(self.unsettled()).map_or(f64::INFINITY, |s| s.start - TAIL);
        self.recent.forget(fed, (sentence * RATE) as usize);
    }

    fn get(&mut self, sound: Vec<f32>) {
        self.recent.add(&sound);
        if self.speaker == Speaker::Theirs {
            lock(&self.shared.theirs).sound(&sound, self.recent.total as f64 / RATE);
        }
    }

    /// No more sound comes than what is on its way.
    fn ends(&self) -> bool {
        self.shared.ending.get().is_some() || self.cut.get().is_some()
    }

    fn feed(&mut self) {
        let slowly = !self.patient;
        if let Some(now) = &mut self.now
            && let Err(why) = now.feed(&self.recent, slowly)
        {
            // What it understood until then still counts.
            let heard = now.poll();
            self.hear(heard);
            self.breaks(why);
        }
        if let Some(next) = &mut self.next
            && let Stage::CatchingUp(ear, _) = &mut next.stage
            && let Err(why) = ear.feed(&self.recent, slowly)
        {
            next.stage = Stage::Broken(why);
        }
    }

    /// The first reason counts. Whether the side is lost shows in `change`.
    fn breaks(&mut self, why: Why) {
        // The next one hears all that is kept: not a long sentence just settled.
        self.forget();
        self.open = self.whole(self.reach()).or(self.unsettled()).filter(|s| s.start < self.secs() - AGAIN);
        self.now = None;
        lock(&self.cut.sound).why = Some(self.broken.get_or_insert(why).clone());
    }

    fn hear(&mut self, heard: Vec<Heard>) {
        let mut heard = heard.into_iter().peekable();
        while let Some(h) = heard.next() {
            match h {
                Heard::Downloading => self.shared.out.send(Event::Downloading),
                // It was, before it got here.
                Heard::Ready => {}
                Heard::Partial(text, span) => self.words(Instant::now() + WAIT, Words::new(false, &text, self.base, span)),
                Heard::Final(text, span) => {
                    // One right before it fails may have been under way.
                    let sure = !matches!(heard.peek(), Some(Heard::Failed(_)));
                    self.words(Instant::now() + WAIT, Words { sure, ..Words::new(true, &text, self.base, span) });
                }
                Heard::Failed(why) => return self.breaks(why),
            }
        }
    }

    /// They wait `until` then if they may be an echo.
    fn words(&mut self, until: Instant, mut words: Words) {
        let Span { start, end } = words.span;
        // One that only starts there is another one, however short.
        let had = if start < self.from - EDGE { self.had } else { self.from + EDGE };
        if start < self.from + EDGE && end <= had {
            // The language before has it. A longer partial of it may be shown.
            words.text.clear();
        }
        if let Some((_, last)) = &mut self.writes
            && !words.text.is_empty()
        {
            *last = Instant::now();
        }
        if words.text.is_empty() {
            // It came to nothing: its partials that still wait go too.
            while self.held.back().is_some_and(|(_, w)| !w.settled) {
                self.held.pop_back();
            }
        }
        // Whatever the engine says: in order, and not later than the sound.
        let now = self.secs();
        let start = start.max(self.floor).min(now);
        words.span = Span { start, end: end.max(start).min(now) };
        self.partial = (!words.settled && !words.text.is_empty()).then(|| words.clone());
        if words.settled && !words.text.is_empty() {
            self.floor = words.span.end;
            self.said.push_back(words.span);
            // One that catches up is compared with them, and always the last.
            while self.next.is_none() && self.said.len() > 1 && self.said.front().is_some_and(|s| s.end < now - AGAIN) {
                self.said.pop_front();
            }
        }
        if self.speaker == Speaker::Mine {
            self.held.push_back((until, words));
        } else {
            self.send(words);
        }
    }

    /// An empty text only clears the partial that the caller still has.
    fn send(&mut self, words: Words) {
        if self.speaker == Speaker::Theirs {
            lock(&self.shared.theirs).said(&words);
        }
        let Words { settled, sure, text, span } = words;
        let speaker = self.speaker;
        if sure {
            self.cut.heard(self.base, span.end);
        }
        if text.is_empty() {
            if std::mem::take(&mut self.shown) {
                self.shared.out.send(Event::Partial { speaker, text, span });
            }
            return;
        }
        self.shown = !settled;
        self.shared.out.send(if settled { Event::Final { speaker, text, span } } else { Event::Partial { speaker, text, span } });
    }

    /// Sends the held words on that are no echo, as far as that is clear or
    /// they have waited long enough; or `all` of them.
    fn release(&mut self, all: bool) {
        self.release_at(all, Instant::now());
    }

    fn release_at(&mut self, all: bool, now: Instant) {
        let last = all || self.shared.ending.get().is_some_and(|e| e.0.elapsed() >= LAST_WORDS);
        while let Some((until, words)) = self.held.front() {
            let clear = if words.text.is_empty() {
                Some(false)
            } else {
                let mut theirs = lock(&self.shared.theirs);
                let told = |t: &Theirs| self.engine.words_stay() && t.told(words, self.lang);
                let echo = theirs.echo(words, self.lang);
                #[cfg(test)]
                if echo.is_none() && words.settled && now < *until && told(&theirs) {
                    SOONER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
                echo.or_else(|| told(&theirs).then_some(false))
            };
            let late = last || (now >= *until && !lock(&self.shared.theirs).settles) || self.held.len() > HELD;
            let Some(echo) = clear.or(late.then_some(false)) else { return };
            if let Some((_, mut words)) = self.held.pop_front() {
                if echo {
                    words.text.clear();
                }
                self.send(words);
            }
        }
    }

    /// One step towards the language it should be in.
    fn change(&mut self) -> Result<(), Why> {
        let want = lock(&self.shared.want);
        let ((asked, lang), from_now) = (*want, self.shared.live.takes_nothing_back(want.0));
        drop(want);
        let new = asked != self.asked;
        if new {
            if from_now || lang == self.lang {
                self.open = None;
            } else if self.now.is_some() {
                // Asked for once more, it is still the one from the first time.
                self.open = self.open.filter(|_| lang == self.target);
                self.open = self.whole(self.reach()).or(self.unsettled());
            }
            (self.asked, self.target, self.from_now) = (asked, lang, from_now);
            // One that hears the last seconds again would say them twice.
            self.next.take_if(|c| from_now && matches!(c.stage, Stage::CatchingUp(..)));
        }
        if self.target == self.lang
            && let Some(why) = self.broken.take()
        {
            return Err(why);
        }
        let coming = matches!(self.next, Some(Coming { stage: Stage::CatchingUp(..), .. }));
        if self.now.is_none() && !coming && (self.recent.samples.len() - self.recent.long) as f64 > self.engine.load_buffer().as_secs_f64() * RATE {
            // Rather than lose what was said without a word.
            return Err(self.broken.take().unwrap_or_else(|| Why::Failed("the model took too long to load".into())));
        }
        if new && lang == self.lang {
            self.shared.out.send(Event::Lang { speaker: self.speaker, lang, from: self.secs() });
        }

        self.check_writing();
        if let Some(first) = self.first.take() {
            match self.step(first) {
                Ok(c) => self.first = c,
                Err(why) => self.breaks(why),
            }
        }

        let next = match self.next.take() {
            // `open` can't be called off, and may still be of use.
            Some(c) if c.lang == self.target || matches!(c.stage, Stage::Opening(_)) => c,
            _ if self.target == self.lang => return Ok(()),
            _ => self.open(self.target),
        };
        let lang = next.lang;
        match self.step(next) {
            Ok(c) => self.next = c,
            Err(_) if lang == self.target => {
                self.target = self.lang;
                // Else the side is lost, which says it all.
                if self.broken.is_none() {
                    self.shared.out.send(Event::LangFailed { speaker: self.speaker, lang });
                }
            }
            Err(_) => {}
        }
        Ok(())
    }

    fn open(&self, lang: Lang) -> Coming {
        let (tx, opening) = channel();
        let engine = self.engine.clone();
        // If it can't start, `opening` is disconnected.
        let _ = spawn("opening", move || {
            let _ = tx.send(engine.open(lang));
        });
        Coming { lang, stage: Stage::Opening(opening), alive: Instant::now() }
    }

    /// Gets `c` further, if it can; None once it has taken over.
    fn step(&mut self, mut c: Coming) -> Result<Option<Coming>, Why> {
        c.stage = match c.stage {
            Stage::Opening(opening) => match opening.try_recv() {
                Err(TryRecvError::Empty) => Stage::Opening(opening),
                Err(TryRecvError::Disconnected) => return Err(crashed()),
                Ok(Err(e)) => return Err(failed(e)),
                Ok(Ok(h)) => {
                    // With its device gone it is no use to `start`.
                    if self.cut.get().is_none()
                        && let Some(opened) = self.opened.take()
                    {
                        let _ = opened.send(Ok(()));
                    }
                    Stage::Loading(Ear::new(h))
                }
            },
            Stage::Loading(mut ear) => {
                let mut ready = false;
                for heard in ear.poll() {
                    match heard {
                        Heard::Downloading => {
                            c.alive = Instant::now();
                            self.shared.out.send(Event::Downloading);
                        }
                        Heard::Ready => ready = true,
                        Heard::Failed(why) => return Err(why),
                        // It got no sound yet.
                        Heard::Partial(..) | Heard::Final(..) => {}
                    }
                }
                if ready && self.from_now && c.lang == self.target && c.lang != self.lang
                    && let Some(now) = self.now.take()
                {
                    // What comes meanwhile is for the new one: none is left out,
                    // none is heard twice.
                    ear.fed = self.recent.total;
                    let from = self.settle(now);
                    self.hand_over(c.lang, Trial { base: from, from, since: Instant::now(), words: vec![] }, Over::At(from));
                    // It has nothing to catch up on.
                    (self.now, self.writes) = (Some(ear), None);
                    return Ok(None);
                }
                if ready {
                    let trial = self.hear_again(&mut ear);
                    if !self.ends() {
                        ear.feed(&self.recent, !self.patient)?;
                    }
                    Stage::CatchingUp(ear, trial)
                } else {
                    Stage::Loading(ear)
                }
            }
            Stage::CatchingUp(mut ear, mut trial) => {
                for heard in ear.poll() {
                    match heard {
                        Heard::Partial(text, span) => trial.hear(false, &text, span),
                        Heard::Final(text, span) => trial.hear(true, &text, span),
                        Heard::Failed(why) => return Err(why),
                        Heard::Downloading | Heard::Ready => {}
                    }
                }
                Stage::CatchingUp(ear, trial)
            }
            Stage::Broken(why) => return Err(why),
        };
        if let Stage::CatchingUp(ear, trial) = c.stage {
            let late = trial.since.elapsed() >= self.engine.catch_up_timeout();
            let over = match self.now.take_if(|_| late && self.writes.is_some()) {
                Some(now) => Some(Over::At(self.settle(now))),
                // The old one broke. What it said stays, too.
                None if self.now.is_none() && self.from_now && c.lang == self.target && c.lang != self.lang => Some(Over::At(self.secs())),
                None => self.caught_up(&trial).or(late.then_some(Over::At(self.secs()))),
            };
            let Some(over) = over else {
                return Ok(Some(Coming { stage: Stage::CatchingUp(ear, trial), ..c }));
            };
            self.hand_over(c.lang, trial, over);
            self.now = Some(ear);
            return Ok(None);
        }
        if c.alive.elapsed() >= self.engine.load_timeout() {
            return Err(Why::Failed("the transcriber took too long to load".into()));
        }
        Ok(Some(c))
    }

    /// All that `now` still has to say of the sound so far, before another takes
    /// over from it. Up to where that is: more comes meanwhile.
    fn settle(&mut self, now: Ear) -> f64 {
        let (to, since, theirs) = (self.secs(), self.end_began(), self.speaker == Speaker::Theirs);
        if theirs {
            lock(&self.shared.theirs).settles = true;
        }
        let heard = self.last_words(now, since);
        self.hear(heard);
        if self.broken.is_none() {
            self.cut.heard(self.base, to);
        }
        if theirs {
            lock(&self.shared.theirs).settles = false;
        }
        // The held words go on with the change, so they are compared before.
        while !self.held.is_empty() && lock(&self.shared.theirs).settles && !self.too_late(since) {
            sleep(TICK / 4);
            self.get_more();
            self.release(false);
        }
        to
    }

    /// The sound goes on while something is waited for, and with it what is known
    /// of an echo. Never more than a new engine takes at once, whatever is kept
    /// for a long sentence.
    fn get_more(&mut self) {
        while self.recent.samples.len() < (2.0 * AGAIN * RATE) as usize + self.recent.long
            && let Ok(sound) = self.sound.try_recv()
        {
            self.get(sound);
        }
    }

    /// `ear`, which is ready, is to get the last seconds and the sentence that
    /// isn't settled, or all that has waited.
    fn hear_again(&mut self, ear: &mut Ear) -> Trial {
        let kept = self.recent.first() as f64 / RATE;
        let again = if self.now.is_some() { kept.max(self.secs() - AGAIN) } else { kept };
        // It hears the end of a sentence that stays too: what it says of that
        // begins before `from`, unlike a short answer right after it.
        self.open = self.whole(kept.max(self.secs() - LONG));
        let (again, from) = match self.open {
            Some(s) if s.start < again => (self.secs() - LONG, s.start),
            _ => (again, self.not_inside(again)),
        };
        ear.fed = ((again.max(from - TAIL) * RATE).round() as usize).clamp(self.recent.first(), self.recent.total);
        let base = ear.fed as f64 / RATE;
        Trial { base, from, since: Instant::now(), words: vec![] }
    }

    /// Whether what it had to catch up on is written down.
    fn check_writing(&mut self) {
        let end = self.last().map_or(0.0, |s| s.end);
        if let (Some(now), Some((to, last))) = (&self.now, &mut self.writes) {
            if (now.fed as f64) < *to * RATE {
                *last = Instant::now();
            }
            if end >= *to - CLOSE_TO || last.elapsed() >= QUIET {
                self.writes = None;
            }
        }
    }

    /// Its last sentence, settled or not.
    fn last(&self) -> Option<Span> {
        self.unsettled().or(self.said.back().copied())
    }

    fn unsettled(&self) -> Option<Span> {
        self.partial.as_ref().map(|w| w.span)
    }

    /// From where on `next` hears the sound again, or could if it began now.
    fn reach(&self) -> f64 {
        match &self.next {
            Some(Coming { stage: Stage::CatchingUp(_, trial), .. }) => trial.base,
            _ => self.secs() - LONG,
        }
    }

    /// The sentence that is or was `open`, or else the one that `now` is in, if
    /// all of it is in the sound from `first` on.
    fn whole(&self, first: f64) -> Option<Span> {
        // Its times may have moved since.
        let open = self.open.and_then(|o| self.said.iter().copied().chain(self.unsettled()).find(|s| s.start < o.end && o.start < s.end));
        let now = self.unsettled().filter(|_| self.now.is_some());
        open.into_iter().chain(now).find(|s| s.start >= first)
    }

    /// `at`, or the end of the sentence that this would cut.
    fn not_inside(&self, at: f64) -> f64 {
        self.said.iter().copied().chain(self.unsettled()).find(|s| s.start < at && at < s.end).map_or(at, |s| s.end)
    }

    /// Where it may take over without a word being lost, if it may.
    fn caught_up(&self, trial: &Trial) -> Option<Over> {
        if self.now.is_some() && self.writes.is_some() {
            return None;
        }
        // Not more than the last seconds, however long it took. A long sentence
        // may have been settled since.
        let from = self.not_inside(trial.from.max(self.secs() - AGAIN));
        // But one that wasn't settled then it has heard from its beginning, and
        // that counts however long ago it is by now.
        let from = self.whole(trial.base).map_or(from, |s| from.min(s.start));
        let end = self.last().map_or(0.0, |s| s.end);
        (end <= from || trial.heard(end)).then_some(Over::From(from))
    }

    /// What `trial` heard counts now, and what comes after it.
    fn hand_over(&mut self, lang: Lang, trial: Trial, over: Over) {
        // What of the old one stays though nobody will settle it any more.
        let stays = |w: &Words| match over {
            Over::From(from) => w.span.end <= from,
            Over::At(_) => true,
        };
        if let Some(rest) = self.partial.take_if(|w| stays(w)) {
            self.words(Instant::now() + WAIT, Words { settled: true, ..rest });
        }
        let from = match over {
            Over::From(from) | Over::At(from) => from,
        };
        if lang != self.lang {
            self.held.retain(|(_, w)| w.settled && w.span.start < from);
            self.said.retain(|s| s.start < from);
        }
        // What was said since the old words only the new one can tell, if they
        // all stay or there is no old one.
        let counts = match over {
            Over::From(from) if self.now.is_some() => from,
            _ => self.said.back().map_or(trial.from, |s| s.end.max(trial.from)),
        };
        if lang != self.lang {
            self.release(true);
            if self.speaker == Speaker::Theirs {
                lock(&self.shared.theirs).again(lang, from);
            }
            self.shared.out.send(Event::Lang { speaker: self.speaker, lang, from });
            self.shown = false;
        }
        if !std::mem::replace(&mut self.ready, true) {
            self.shared.out.send(Event::Ready(self.speaker));
        }
        (self.first, self.broken, self.partial) = (None, None, None);
        self.had = counts + if self.said.iter().any(|s| s.end == counts) { SAME } else { EDGE };
        self.writes = self.now.is_none().then(|| (self.secs(), Instant::now()));
        if let Some(old) = self.now.take() {
            self.let_go(old, counts);
        }
        (self.lang, self.base, self.from, self.floor) = (lang, trial.base, counts, counts);
        for (at, words) in trial.words {
            self.words(at + WAIT, words);
        }
    }

    /// Another took over from it, and has all words from `to` on. Whether it got
    /// through the sound until there only `finish` tells, which nobody waits for.
    fn let_go(&mut self, old: Ear, to: f64) {
        let mut sound = lock(&self.cut.sound);
        if sound.heard >= (to * RATE).round() as usize {
            return;
        }
        sound.owed += 1;
        drop(sound);
        self.cut.heard(self.base, to);
        self.old = Some(Old { last: old.finish(&self.recent), since: Instant::now(), base: self.base, known: self.floor, to });
    }

    /// Whether the old one has ended, and well. Words that come only now are too
    /// late to be put in order: they are missing.
    fn see_to_old(&mut self) {
        let Some(old) = self.old.take() else { return };
        let missing = |h: &Heard| match h {
            Heard::Final(text, span) => {
                let (start, end) = (old.base + span.start, old.base + span.end);
                // All of it is new, or it goes on after what is known.
                text.chars().any(char::is_alphanumeric) && (start >= old.known || end > old.known + SAME) && start < old.to - EDGE
            }
            h => matches!(h, Heard::Failed(_)),
        };
        match old.last.try_recv() {
            Ok(heard) if !heard.iter().any(missing) => lock(&self.cut.sound).owed -= 1,
            Err(TryRecvError::Empty) if old.since.elapsed() < LAST_WORDS => self.old = Some(old),
            _ => {}
        }
    }

    /// The sound is over: the last words. Whether the side is lost with them
    /// shows in `cut`.
    fn finish(&mut self) {
        let since = self.end_began();
        let mut coming: Vec<Coming> = [self.next.take(), self.first.take()].into_iter().flatten().collect();
        // The language that is wanted by now first.
        let lang = lock(&self.shared.want).1;
        coming.sort_by_key(|c| c.lang != lang);
        // From where on one gets through all of the sound.
        let mut through = None;
        if let Some(now) = self.now.take() {
            // A language that hasn't caught up doesn't count.
            coming.clear();
            let heard = self.last_words(now, since);
            self.hear(heard);
            through = self.broken.is_none().then_some(self.base);
        }
        while through.is_none()
            && let Some(c) = self.wait_for_one(&mut coming, since)
        {
            through = self.finish_coming(c, since);
        }
        self.release(false);
        while !self.held.is_empty() {
            sleep(TICK / 4);
            self.release(false);
        }
        if let Some(from) = through {
            self.cut.heard(from, self.secs());
        }
        self.see_to_old();
        while self.old.is_some() && !self.too_late(since) {
            sleep(TICK / 4);
            self.see_to_old();
        }
    }

    /// The next one that is open, as all that was said waits for it; None if
    /// none can be or it is too late.
    fn wait_for_one(&mut self, coming: &mut Vec<Coming>, since: Instant) -> Option<Coming> {
        loop {
            for mut c in std::mem::take(coming) {
                if let Stage::Opening(opening) = &c.stage {
                    c.stage = match opening.try_recv() {
                        Err(TryRecvError::Empty) => c.stage,
                        Err(TryRecvError::Disconnected) => Stage::Broken(crashed()),
                        Ok(Err(e)) => Stage::Broken(failed(e)),
                        Ok(Ok(h)) => Stage::Loading(Ear::new(h)),
                    };
                }
                match c.stage {
                    Stage::Broken(why) => self.breaks(why),
                    _ => coming.push(c),
                }
            }
            if let Some(i) = coming.iter().position(|c| !matches!(c.stage, Stage::Opening(_))) {
                return Some(coming.remove(i));
            }
            if coming.is_empty() || self.too_late(since) {
                return None;
            }
            self.release(false);
            sleep(TICK / 4);
        }
    }

    /// Since when the last words are waited for.
    fn end_began(&self) -> Instant {
        self.shared.ending.get().map_or_else(Instant::now, |e| e.0)
    }

    /// Nobody waits for them any more.
    fn too_late(&self, since: Instant) -> bool {
        since.elapsed() >= LAST_WORDS || self.shared.ending.get().is_some_and(|e| !e.1)
    }

    /// With nothing else there, even one that isn't ready may make something
    /// of the sound, which goes after the old words. From where on it got through
    /// all of it, if it did.
    fn finish_coming(&mut self, c: Coming, since: Instant) -> Option<f64> {
        let (ear, mut trial) = match c.stage {
            Stage::CatchingUp(ear, trial) => (ear, trial),
            Stage::Loading(mut ear) => {
                let trial = self.hear_again(&mut ear);
                (ear, trial)
            }
            Stage::Opening(_) | Stage::Broken(_) => return None,
        };
        let mut through = Some(trial.base);
        for heard in self.last_words(ear, since) {
            match heard {
                Heard::Partial(text, span) => trial.hear(false, &text, span),
                Heard::Final(text, span) => trial.hear(true, &text, span),
                Heard::Failed(why) => {
                    if let Some((_, last)) = trial.words.last_mut() {
                        last.sure = false;
                    }
                    self.breaks(why);
                    through = None;
                }
                Heard::Downloading | Heard::Ready => {}
            }
        }
        if !trial.words.is_empty() {
            self.hand_over(c.lang, trial, Over::At(self.secs()));
        }
        through
    }

    /// Meanwhile the held words go on. It fails if it is too late for them.
    fn last_words(&mut self, ear: Ear, since: Instant) -> Vec<Heard> {
        let last = ear.finish(&self.recent);
        loop {
            match last.recv_timeout(TICK) {
                Ok(heard) => return heard,
                Err(RecvTimeoutError::Disconnected) => return vec![Heard::Failed(crashed())],
                Err(RecvTimeoutError::Timeout) if self.too_late(since) => return vec![Heard::Failed(Why::Failed("the transcriber took too long to finish".into()))],
                Err(RecvTimeoutError::Timeout) => {
                    self.get_more();
                    self.release(false);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
