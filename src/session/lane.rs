//! One side: its sound goes to the engine, the words come back on the shared
//! timeline, and another language takes over once it has caught up.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread::sleep;
use std::time::{Duration, Instant};

use super::{LAST_WORDS, QUEUE, RATE, Shared, TICK, Words, lock, spawn};
use crate::{Engine, Event, Heard, Hearing, Lang, Result, Span, Speaker, Why};

/// Seconds that are heard again in a new language, and that wait for the first
/// one to be ready.
const AGAIN: f64 = 10.0;
/// A new language has caught up if it is this close to the end of the old text.
const CLOSE_TO: f64 = 0.5;
/// How long the microphone's words wait for what the loudspeakers said.
const WAIT: Duration = Duration::from_secs(1);
/// And how many of them at most.
const HELD: usize = 1000;

/// The last seconds of sound.
#[derive(Default)]
struct Recent {
    samples: VecDeque<f32>,
    /// All that ever came.
    total: usize,
}

impl Recent {
    fn add(&mut self, s: &[f32]) {
        self.samples.extend(s);
        self.total += s.len();
        let over = self.samples.len().saturating_sub((AGAIN * RATE) as usize);
        self.samples.drain(..over);
    }

    /// The first one that is kept.
    fn first(&self) -> usize {
        self.total - self.samples.len()
    }

    fn since(&self, sample: usize) -> Vec<f32> {
        self.samples.range(sample - self.first()..).copied().collect()
    }
}

/// A `Hearing` whose panics are failures like any other.
struct Ear(Box<dyn Hearing>);

fn crashed() -> Why {
    Why::Failed("the transcriber crashed".into())
}

fn failed(e: anyhow::Error) -> Why {
    Why::Failed(format!("{e:#}"))
}

impl Ear {
    fn push(&mut self, samples: &[f32]) -> Result<(), Why> {
        catch_unwind(AssertUnwindSafe(|| self.0.push(samples).map_err(failed))).unwrap_or_else(|_| Err(crashed()))
    }

    fn poll(&mut self) -> Vec<Heard> {
        catch_unwind(AssertUnwindSafe(|| self.0.poll())).unwrap_or_else(|_| vec![Heard::Failed(crashed())])
    }

    /// By itself, as it may take long. Disconnected if it crashes.
    fn finish(self) -> Receiver<Vec<Heard>> {
        let (tx, last) = channel();
        let _ = spawn("finishing", move || {
            let _ = tx.send(self.0.finish());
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
    /// How far its words got.
    heard: Option<f64>,
    /// Its words, and when they came. Of the partials only the last.
    words: Vec<(Instant, Words)>,
}

/// Where a new language takes over.
enum Over {
    /// The old words from there on are void.
    From(f64),
    /// All of the old words stay.
    Now,
}

impl Trial {
    fn hear(&mut self, settled: bool, text: &str, span: Span) {
        let words = Words::new(settled, text, self.base, span);
        if words.text.is_empty() && !settled {
            return;
        }
        while self.words.last().is_some_and(|(_, w)| !w.settled) {
            self.words.pop();
        }
        if words.text.is_empty() {
            return;
        }
        self.heard = Some(self.heard.map_or(words.span.end, |h| h.max(words.span.end)));
        self.words.push((Instant::now(), words));
    }
}

pub(super) struct Lane {
    speaker: Speaker,
    engine: Arc<dyn Engine>,
    shared: Arc<Shared>,
    sound: Receiver<Vec<f32>>,
    /// The sound can wait until the engine is ready.
    patient: bool,
    /// Tells `start` how the first `open` went.
    opened: Option<Sender<Result<(), String>>>,

    /// The language it is in, and the one it should be in.
    lang: Lang,
    target: Lang,
    /// The last wish that was seen.
    asked: u64,
    /// None until one is ready, or if it broke; its first sample is at `base`
    /// seconds, and its words count from `from` on.
    now: Option<Ear>,
    base: f64,
    from: f64,
    /// `Ready` was said.
    ready: bool,
    /// The one for `lang` until the first is ready.
    first: Option<Coming>,
    /// Why there is none for `lang`. Another language may still work.
    broken: Option<Why>,
    /// The one for another language.
    next: Option<Coming>,

    recent: Recent,
    /// The settled sentences of the last seconds, and what isn't settled. The
    /// next words are not before `floor`.
    said: VecDeque<Span>,
    partial: Option<Words>,
    floor: f64,
    /// The microphone's words that may be an echo, and since when.
    held: VecDeque<(Instant, Words)>,
    /// The caller has a partial that nothing has replaced yet.
    shown: bool,
}

impl Lane {
    pub fn new(speaker: Speaker, lang: Lang, engine: Arc<dyn Engine>, shared: Arc<Shared>, sound: Receiver<Vec<f32>>, patient: bool, opened: Sender<Result<(), String>>) -> Lane {
        Lane {
            speaker,
            engine,
            shared,
            sound,
            patient,
            opened: Some(opened),
            lang,
            target: lang,
            asked: 0,
            now: None,
            base: 0.0,
            from: 0.0,
            ready: false,
            first: None,
            broken: None,
            next: None,
            recent: Recent::default(),
            said: VecDeque::new(),
            partial: None,
            floor: 0.0,
            held: VecDeque::new(),
            shown: false,
        }
    }

    /// Until the sound ends or no engine is left.
    pub fn live(mut self) {
        let end = catch_unwind(AssertUnwindSafe(|| self.run()));
        if let Err(why) = end.unwrap_or_else(|_| Err(crashed())) {
            self.release(true);
            if let Some(opened) = self.opened.take() {
                let _ = opened.send(Err(format!("{why:?}")));
            }
            self.shared.out.send(Event::Lost { speaker: self.speaker, why });
        }
        if self.speaker == Speaker::Theirs {
            lock(&self.shared.theirs).over = true;
        }
    }

    fn run(&mut self) -> Result<(), Why> {
        self.first = Some(self.open(self.lang));
        loop {
            let more = self.take_sound();
            if self.shared.ending.get().is_some_and(|e| !e.1) {
                // Dropped: nobody waits for the last words.
                return Ok(());
            }
            if let Some(now) = &mut self.now {
                let heard = now.poll();
                self.hear(heard);
            }
            if !more {
                return self.finish();
            }
            self.change()?;
            self.release(false);
        }
    }

    fn secs(&self) -> f64 {
        self.recent.total as f64 / RATE
    }

    /// What has come, or a moment's wait; false once the sound is over.
    fn take_sound(&mut self) -> bool {
        let catching_up = matches!(self.next, Some(Coming { stage: Stage::CatchingUp(..), .. }));
        if self.patient && self.now.is_none() && !catching_up && self.shared.ending.get().is_none() {
            sleep(TICK);
            return true;
        }
        let first = match self.sound.recv_timeout(TICK) {
            Ok(s) => s,
            Err(RecvTimeoutError::Timeout) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
        };
        let all: Vec<_> = std::iter::once(first).chain(self.sound.try_iter().take(QUEUE)).collect();
        for s in all {
            self.recent.add(&s);
            if self.speaker == Speaker::Theirs {
                lock(&self.shared.theirs).sound(&s, self.secs());
            }
            if let Some(now) = &mut self.now
                && let Err(why) = now.push(&s)
            {
                // What it understood until then still counts.
                let heard = now.poll();
                self.hear(heard);
                self.breaks(why);
            }
            if let Some(next) = &mut self.next
                && let Stage::CatchingUp(ear, _) = &mut next.stage
                && let Err(why) = ear.push(&s)
            {
                next.stage = Stage::Broken(why);
            }
        }
        true
    }

    /// The first reason counts. Whether the side is lost shows in `change`.
    fn breaks(&mut self, why: Why) {
        self.now = None;
        self.broken.get_or_insert(why);
    }

    fn hear(&mut self, heard: Vec<Heard>) {
        for h in heard {
            match h {
                Heard::Downloading => self.shared.out.send(Event::Downloading),
                // It was, before it got here.
                Heard::Ready => {}
                Heard::Partial(text, span) => self.words(Instant::now(), Words::new(false, &text, self.base, span)),
                Heard::Final(text, span) => self.words(Instant::now(), Words::new(true, &text, self.base, span)),
                Heard::Failed(why) => return self.breaks(why),
            }
        }
    }

    fn words(&mut self, at: Instant, mut words: Words) {
        let Span { start, end } = words.span;
        // The language before has these already, give or take a moment.
        let had = start < self.from - 0.05 && end <= self.from + 0.3;
        if had || (words.text.is_empty() && !words.settled) {
            return;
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
        self.partial = (!words.settled).then(|| words.clone());
        if words.settled && !words.text.is_empty() {
            self.floor = words.span.end;
            self.said.push_back(words.span);
            // One that catches up is compared with them.
            while self.next.is_none() && self.said.front().is_some_and(|s| s.end < now - AGAIN) {
                self.said.pop_front();
            }
        }
        if self.speaker == Speaker::Mine {
            self.held.push_back((at, words));
        } else {
            self.send(words);
        }
    }

    /// An empty text only clears the partial that the caller still has.
    fn send(&mut self, words: Words) {
        if self.speaker == Speaker::Theirs {
            lock(&self.shared.theirs).said(&words);
        }
        let Words { settled, text, span } = words;
        let speaker = self.speaker;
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
        let last = all || self.shared.ending.get().is_some_and(|e| e.0.elapsed() >= LAST_WORDS);
        while let Some((since, words)) = self.held.front() {
            let clear = if words.text.is_empty() { Some(false) } else { lock(&self.shared.theirs).echo(words, self.lang) };
            let late = last || since.elapsed() >= WAIT || self.held.len() > HELD;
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
        let (asked, lang) = *lock(&self.shared.want);
        let new = asked != self.asked;
        if new {
            (self.asked, self.target) = (asked, lang);
        }
        if self.target == self.lang
            && let Some(why) = self.broken.take()
        {
            return Err(why);
        }
        if new && lang == self.lang {
            self.shared.out.send(Event::Lang { speaker: self.speaker, lang, from: self.secs() });
        }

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
                    if let Some(opened) = self.opened.take() {
                        let _ = opened.send(Ok(()));
                    }
                    Stage::Loading(Ear(h))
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
                if ready {
                    let trial = self.hear_again(&mut ear)?;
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
            let Some(over) = self.caught_up(&trial).or(late.then_some(Over::Now)) else {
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

    /// The last seconds go to `ear`, which is ready.
    fn hear_again(&self, ear: &mut Ear) -> Result<Trial, Why> {
        let from = self.not_inside(self.recent.first() as f64 / RATE);
        let sample = ((from * RATE).round() as usize).clamp(self.recent.first(), self.recent.total);
        let sound = self.recent.since(sample);
        if !sound.is_empty() {
            ear.push(&sound)?;
        }
        Ok(Trial { base: sample as f64 / RATE, from, since: Instant::now(), heard: None, words: vec![] })
    }

    /// `at`, or the end of the sentence that this would cut.
    fn not_inside(&self, at: f64) -> f64 {
        self.said.iter().find(|s| s.start < at && at < s.end).map_or(at, |s| s.end)
    }

    /// Where it may take over without a word being lost, if it may.
    fn caught_up(&self, trial: &Trial) -> Option<Over> {
        // A long sentence may have been settled since.
        let from = self.not_inside(trial.from);
        let last = self.partial.as_ref().map(|w| w.span).or(self.said.back().copied());
        let end = last.map_or(0.0, |s| s.end);
        (end <= from || trial.heard.is_some_and(|h| h >= end - CLOSE_TO)).then_some(Over::From(from))
    }

    /// What `trial` heard counts now, and what comes after it.
    fn hand_over(&mut self, lang: Lang, trial: Trial, over: Over) {
        let (from, counts) = match over {
            Over::From(from) => {
                if lang != self.lang {
                    self.held.retain(|(_, w)| w.settled && w.span.start < from);
                    self.said.retain(|s| s.start < from);
                }
                (from, from)
            }
            Over::Now => {
                // Nobody will settle it any more.
                if let Some(rest) = self.partial.take() {
                    self.words(Instant::now(), Words { settled: true, ..rest });
                }
                // What was said since then only the new one can tell.
                (self.secs(), self.said.back().map_or(trial.from, |s| s.end.max(trial.from)))
            }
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
        (self.lang, self.base, self.from, self.floor) = (lang, trial.base, counts, from);
        for (at, words) in trial.words {
            self.words(at, words);
        }
    }

    /// The sound is over: the last words.
    fn finish(&mut self) -> Result<(), Why> {
        let coming = [self.next.take(), self.first.take()];
        if let Some(now) = self.now.take() {
            // A language that hasn't caught up doesn't count.
            drop(coming);
            let heard = self.last_words(now);
            self.hear(heard);
        } else {
            let _ = coming.into_iter().flatten().any(|c| self.finish_coming(c));
        }
        self.release(false);
        while !self.held.is_empty() {
            sleep(TICK / 4);
            self.release(false);
        }
        self.broken.take().map_or(Ok(()), Err)
    }

    /// With nothing else there, even one that isn't ready may make something
    /// of the sound. Whether it did.
    fn finish_coming(&mut self, c: Coming) -> bool {
        let (ear, mut trial) = match c.stage {
            Stage::CatchingUp(ear, trial) => (ear, trial),
            Stage::Loading(mut ear) => match self.hear_again(&mut ear) {
                Ok(trial) => (ear, trial),
                Err(_) => return false,
            },
            Stage::Opening(_) | Stage::Broken(_) => return false,
        };
        for heard in self.last_words(ear) {
            match heard {
                Heard::Partial(text, span) => trial.hear(false, &text, span),
                Heard::Final(text, span) => trial.hear(true, &text, span),
                Heard::Failed(why) if c.lang == self.lang => self.breaks(why),
                Heard::Downloading | Heard::Ready | Heard::Failed(_) => {}
            }
        }
        let over = self.caught_up(&trial).filter(|_| trial.heard.is_some());
        over.map(|over| self.hand_over(c.lang, trial, over)).is_some()
    }

    /// Meanwhile the held words go on.
    fn last_words(&mut self, ear: Ear) -> Vec<Heard> {
        let last = ear.finish();
        let since = self.shared.ending.get().map_or_else(Instant::now, |e| e.0);
        loop {
            match last.recv_timeout(TICK) {
                Ok(heard) => return heard,
                Err(RecvTimeoutError::Disconnected) => return vec![Heard::Failed(crashed())],
                Err(RecvTimeoutError::Timeout) if since.elapsed() >= LAST_WORDS => return vec![],
                Err(RecvTimeoutError::Timeout) => self.release(false),
            }
        }
    }
}
