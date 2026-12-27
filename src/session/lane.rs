//! One side: its sound goes to the engine, the words come back on the shared
//! timeline, and another language takes over when it is ready.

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

/// The engine that is to take over.
enum Next {
    None,
    Opening(Lang, Receiver<Result<Box<dyn Hearing>>>),
    Loading(Lang, Box<dyn Hearing>),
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
    /// None until the first is ready; its first sample is at `base` seconds.
    now: Option<Box<dyn Hearing>>,
    base: f64,
    next: Next,

    recent: Recent,
    /// The settled sentences of the last seconds. The next words are not
    /// before `floor`.
    said: VecDeque<Span>,
    floor: f64,
    /// The microphone's words that may be an echo, and since when.
    held: VecDeque<(Instant, Words)>,
}

fn failed(e: anyhow::Error) -> Why {
    Why::Failed(format!("{e:#}"))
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
            next: Next::None,
            recent: Recent::default(),
            said: VecDeque::new(),
            floor: 0.0,
            held: VecDeque::new(),
        }
    }

    /// Until the sound ends or the engine fails, even by a panic.
    pub fn live(mut self) {
        let end = catch_unwind(AssertUnwindSafe(|| self.run()));
        if let Err(why) = end.unwrap_or_else(|_| Err(Why::Failed("the transcriber crashed".into()))) {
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
        loop {
            let more = self.take_sound()?;
            if self.unwanted() {
                return Ok(());
            }
            if let Some(now) = &mut self.now {
                let heard = now.poll();
                self.hear(heard)?;
            }
            if !more {
                return self.finish();
            }
            self.change()?;
            self.release(false);
        }
    }

    /// Dropped: nobody waits for the last words.
    fn unwanted(&self) -> bool {
        self.shared.ending.get().is_some_and(|e| !e.1)
    }

    fn secs(&self) -> f64 {
        self.recent.total as f64 / RATE
    }

    /// What has come, or a moment's wait; false once the sound is over.
    fn take_sound(&mut self) -> Result<bool, Why> {
        if self.patient && self.now.is_none() && self.shared.ending.get().is_none() {
            sleep(TICK);
            return Ok(true);
        }
        let first = match self.sound.recv_timeout(TICK) {
            Ok(s) => s,
            Err(RecvTimeoutError::Timeout) => return Ok(true),
            Err(RecvTimeoutError::Disconnected) => return Ok(false),
        };
        let all: Vec<_> = std::iter::once(first).chain(self.sound.try_iter().take(QUEUE)).collect();
        for s in all {
            self.recent.add(&s);
            if self.speaker == Speaker::Theirs {
                lock(&self.shared.theirs).sound(&s, self.secs());
            }
            if let Some(now) = &mut self.now
                && let Err(e) = now.push(&s)
            {
                // What it understood until then still counts.
                let heard = now.poll();
                self.hear(heard)?;
                return Err(failed(e));
            }
        }
        Ok(true)
    }

    fn hear(&mut self, heard: Vec<Heard>) -> Result<(), Why> {
        for h in heard {
            match h {
                Heard::Downloading => self.shared.out.send(Event::Downloading),
                Heard::Ready => self.shared.out.send(Event::Ready(self.speaker)),
                Heard::Partial(text, span) => self.words(false, &text, span),
                Heard::Final(text, span) => self.words(true, &text, span),
                Heard::Failed(why) => return Err(why),
            }
        }
        Ok(())
    }

    fn words(&mut self, settled: bool, text: &str, span: Span) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        // Whatever the engine says: in order, and not later than the sound.
        let now = self.secs();
        let start = (self.base + span.start).max(self.floor).min(now);
        let span = Span { start, end: (self.base + span.end).max(start).min(now) };
        if settled {
            self.floor = span.end;
            self.said.push_back(span);
            while self.said.front().is_some_and(|s| s.end < now - AGAIN) {
                self.said.pop_front();
            }
        }
        let words = Words { settled, text: text.into(), span };
        if self.speaker == Speaker::Mine {
            self.held.push_back((Instant::now(), words));
        } else {
            self.send(words);
        }
    }

    fn send(&self, words: Words) {
        if self.speaker == Speaker::Theirs {
            lock(&self.shared.theirs).said(&words);
        }
        let Words { settled, text, span } = words;
        let speaker = self.speaker;
        self.shared.out.send(if settled { Event::Final { speaker, text, span } } else { Event::Partial { speaker, text, span } });
    }

    /// Sends the held words on that are no echo, as far as that is clear or
    /// they have waited long enough; or `all` of them.
    fn release(&mut self, all: bool) {
        let last = all || self.shared.ending.get().is_some_and(|e| e.0.elapsed() >= LAST_WORDS);
        while let Some((since, words)) = self.held.front() {
            let clear = lock(&self.shared.theirs).echo(words, self.lang);
            let late = last || since.elapsed() >= WAIT || self.held.len() > HELD;
            let Some(echo) = clear.or(late.then_some(false)) else { return };
            if let Some((_, words)) = self.held.pop_front()
                && !echo
            {
                self.send(words);
            }
        }
    }

    /// One step towards the language it should be in; at first, that is any.
    fn change(&mut self) -> Result<(), Why> {
        let (asked, lang) = *lock(&self.shared.want);
        if asked != self.asked {
            (self.asked, self.target) = (asked, lang);
        }
        match std::mem::replace(&mut self.next, Next::None) {
            Next::None => {
                if self.now.is_none() || self.target != self.lang {
                    self.open();
                }
            }
            // It can't be called off: whether it is still wanted shows later.
            Next::Opening(lang, opening) => match opening.try_recv() {
                Err(TryRecvError::Empty) => self.next = Next::Opening(lang, opening),
                Ok(Ok(h)) => {
                    if let Some(opened) = self.opened.take() {
                        let _ = opened.send(Ok(()));
                    }
                    self.next = Next::Loading(lang, h);
                }
                Ok(Err(e)) => self.stay(lang, failed(e))?,
                Err(TryRecvError::Disconnected) => self.stay(lang, Why::Failed("the transcriber crashed".into()))?,
            },
            Next::Loading(lang, _) if lang != self.target => {}
            Next::Loading(lang, mut h) => {
                let mut ready = false;
                for heard in h.poll() {
                    match heard {
                        Heard::Downloading => self.shared.out.send(Event::Downloading),
                        Heard::Ready => ready = true,
                        Heard::Failed(why) => return self.stay(lang, why),
                        // It got no sound yet.
                        Heard::Partial(..) | Heard::Final(..) => {}
                    }
                }
                if !ready {
                    self.next = Next::Loading(lang, h);
                    return Ok(());
                }
                let first = self.now.is_none();
                self.take_over(lang, h)?;
                if first && self.now.is_some() {
                    self.shared.out.send(Event::Ready(self.speaker));
                }
            }
        }
        Ok(())
    }

    fn open(&mut self) {
        let (tx, opening) = channel();
        let (engine, lang) = (self.engine.clone(), self.target);
        // If it can't start, `opening` is disconnected.
        let _ = spawn("opening", move || {
            let _ = tx.send(engine.open(lang));
        });
        self.next = Next::Opening(lang, opening);
    }

    /// `lang` is not to be had: go on as before, unless that was the only one.
    fn stay(&mut self, lang: Lang, why: Why) -> Result<(), Why> {
        if lang == self.lang {
            return Err(why);
        }
        if self.target == lang {
            self.target = self.lang;
        }
        Ok(())
    }

    /// `h` hears the last seconds, and goes on from there.
    fn take_over(&mut self, lang: Lang, mut h: Box<dyn Hearing>) -> Result<(), Why> {
        let mut from = self.recent.first() as f64 / RATE;
        // Not in the middle of a sentence.
        if let Some(s) = self.said.iter().find(|s| s.start < from && from < s.end) {
            from = s.end;
        }
        let sample = ((from * RATE).round() as usize).clamp(self.recent.first(), self.recent.total);
        let sound = self.recent.since(sample);
        if !sound.is_empty()
            && let Err(e) = h.push(&sound)
        {
            return self.stay(lang, failed(e));
        }
        if lang != self.lang {
            // The old words before `from` stay, the others are void.
            self.held.retain(|(_, w)| w.settled && w.span.start < from);
            self.release(true);
            self.said.retain(|s| s.start < from);
            if self.speaker == Speaker::Theirs {
                lock(&self.shared.theirs).again(lang, from);
            }
            self.shared.out.send(Event::Lang { speaker: self.speaker, lang, from });
        }
        (self.now, self.base, self.lang, self.floor) = (Some(h), sample as f64 / RATE, lang, from);
        Ok(())
    }

    /// The sound is over: the last words.
    fn finish(&mut self) -> Result<(), Why> {
        // One that isn't ready yet may still make something of what there is.
        if let Next::Loading(lang, h) = std::mem::replace(&mut self.next, Next::None)
            && self.now.is_none()
        {
            self.take_over(lang, h)?;
        }
        if let Some(now) = self.now.take() {
            let heard = now.finish();
            self.hear(heard)?;
        }
        self.release(false);
        while !self.held.is_empty() {
            sleep(TICK / 4);
            self.release(false);
        }
        Ok(())
    }
}
