//! Whether words from the microphone are what the loudspeakers just said.
//!
//! The comparison is from OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::collections::VecDeque;

use super::{FRAME, RATE, Words};
use crate::{Lang, Span};

/// Seconds after which an echo is certainly over.
const FADED: f64 = 1.0;
/// More of their sentences than anyone of the person's lasts.
const KEPT: usize = 200;
/// Up to so many words or Chinese characters anyone may say by chance while
/// they do.
const SHORT: usize = 6;
/// Times are off by so much: a word that begins there may not be whole yet.
const NEAR: f64 = 0.2;
/// The last word of a sentence may sound so much longer than its end says.
const TAIL: f64 = 0.5;
/// Seconds of which it is known when there was sound.
const LATELY: f64 = 60.0;
/// Seconds after an echo in which there may be another.
const LEAKS: f64 = 120.0;

/// What the computer's side said lately.
pub(super) struct Theirs {
    pub lang: Lang,
    finals: VecDeque<Words>,
    partial: Option<Words>,
    /// How far its sound got, and from when to when it was not silent since
    /// `known`.
    heard_to: f64,
    loud: VecDeque<(f64, f64)>,
    known: f64,
    /// When the microphone was last found to hear the loudspeakers.
    leaked_at: f64,
    /// Nothing more comes from it.
    pub over: bool,
    /// Its last words in a language are on their way: the microphone's wait for
    /// them, however long that takes.
    pub settles: bool,
}

impl Theirs {
    pub fn new(lang: Lang) -> Theirs {
        let never = f64::NEG_INFINITY;
        Theirs { lang, finals: VecDeque::new(), partial: None, heard_to: 0.0, loud: VecDeque::new(), known: never, leaked_at: never, over: false, settles: false }
    }

    pub fn sound(&mut self, samples: &[f32], to: f64) {
        self.heard_to = to;
        let mut left = samples.len();
        for piece in samples.chunks(FRAME) {
            let from = to - left as f64 / RATE;
            left -= piece.len();
            if !piece.iter().any(|v| v.abs() > 0.001) {
                continue;
            }
            let until = to - left as f64 / RATE;
            match self.loud.back_mut() {
                Some(last) if from - last.1 < NEAR / 2.0 => last.1 = until,
                _ => self.loud.push_back((from, until)),
            }
        }
        while let Some(first) = self.loud.pop_front_if(|l| l.1 < to - LATELY) {
            self.known = first.1;
        }
    }

    /// Whether there was sound between these, as far as that is known.
    fn sounds(&self, from: f64, to: f64) -> bool {
        from < self.known || self.loud.iter().any(|l| l.1 > from && l.0 < to)
    }

    /// Whether all that it said until the end of `mine` is written down, with an
    /// engine that never takes a word back: it wrote more after that, or was
    /// silent since a sentence that is settled. While one is open, silence after it
    /// tells nothing: its last words come later than their sound. Silence from
    /// before `mine` began still does: nothing can have come back then.
    pub fn told(&self, mine: &Words, lang: Lang) -> bool {
        let Span { start, end } = mine.span;
        let never = f64::NEG_INFINITY;
        // In another language they tell nothing.
        let same = self.lang == lang;
        let (to, settled) = match (&self.partial, self.finals.back()) {
            (Some(open), _) if same => (open.span.end - NEAR, never),
            (None, Some(last)) if same => (last.span.end + TAIL, last.span.end + TAIL),
            _ => (never, never),
        };
        to >= end || (self.heard_to >= end + NEAR && !self.sounds(settled.max(start - FADED), end + NEAR))
    }

    #[cfg(test)]
    pub fn heard_to(&self) -> f64 {
        self.heard_to
    }

    /// Whether the microphone has just been found to hear the loudspeakers.
    pub fn leaks(&mut self, at: Option<f64>) {
        self.leaked_at = at.unwrap_or(f64::NEG_INFINITY);
    }

    pub fn said(&mut self, words: &Words) {
        if !words.settled {
            self.partial = (!words.text.is_empty()).then(|| words.clone());
            return;
        }
        self.partial = None;
        if words.text.is_empty() {
            return;
        }
        self.finals.push_back(words.clone());
        if self.finals.len() > KEPT {
            self.finals.pop_front();
        }
    }

    /// It is in `lang` from `from` on.
    pub fn again(&mut self, lang: Lang, from: f64) {
        self.lang = lang;
        self.partial = None;
        self.finals.retain(|w| w.span.start < from);
    }

    /// Whether `mine`, in `lang`, is an echo; None if that may still turn out.
    pub fn echo(&mut self, mine: &Words, lang: Lang) -> Option<bool> {
        let (start, end) = (mine.span.start, mine.span.end);
        let shared = |t: &Words| (t.span.end.min(end) - t.span.start.max(start)).max(0.0);
        let near: Vec<&Words> = self.finals.iter().chain(&self.partial).filter(|t| shared(t) > 0.0).collect();
        // Saying the same before or after them doesn't count.
        if !near.is_empty() && near.iter().map(|t| shared(t)).sum::<f64>() >= 0.5 * (end - start) {
            let theirs = pieces(&near.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join("\n"));
            let words = pieces(&mine.text);
            let wrong = differences(&words, &theirs);
            let leaks = start - self.leaked_at < LEAKS;
            if words.len() > SHORT && wrong <= words.len() / 10 {
                self.leaked_at = self.leaked_at.max(end);
                return Some(true);
            }
            if leaks && !words.is_empty() && wrong <= if words.len() > SHORT { words.len() / 5 } else { 0 } {
                return Some(true);
            }
        }
        let silent = self.heard_to >= end && self.loud.back().is_none_or(|l| l.1 < start - FADED);
        // Their finals come in order. In another language they tell nothing.
        let settled = self.lang == lang && self.finals.back().is_some_and(|t| t.span.end >= end);
        (self.over || silent || settled).then_some(false)
    }
}

/// How many of `words` were misheard, or left out in between, if they are a
/// part of `others`, in order. `OTHER` if they say something else.
fn differences(words: &[String], others: &[String]) -> usize {
    let not = |w: &String| NOT.contains(&w.as_str());
    // These make it another sentence.
    let weight = |w: &String| if not(w) || WHO.contains(&w.as_str()) { OTHER } else { 1 };
    // For the words so far: up to each place in `others`. They may start
    // anywhere, but not just after a "not".
    let mut row: Vec<usize> = (0..=others.len()).map(|i| if i > 0 && not(&others[i - 1]) { OTHER } else { 0 }).collect();
    for word in words {
        // A word more is of the person's own, unless it means nothing.
        let own = if FILLS.contains(&word.as_str()) { 1 } else { OTHER };
        let mut next = vec![row[0] + own];
        for (i, other) in others.iter().enumerate() {
            let heard = row[i] + if word == other { 0 } else { weight(word).max(weight(other)) };
            next.push(heard.min(row[i + 1] + own).min(next[i] + weight(other)));
        }
        row = next;
    }
    row.into_iter().min().unwrap_or(OTHER).min(OTHER)
}

const OTHER: usize = 1000;
const FILLS: &[&str] = &[
    "的", "了", "嗯", "呃", "啊", "喔", "哦", "噢", "欸", "誒", "哎", "唉", "呀", "啦", "嘛", "吧", "呢", "耶", "囉", "a", "an", "the", "um", "uh", "er", "ah",
    "oh", "hm", "hmm",
];
const NOT: &[&str] = &[
    "不", "沒", "没", "別", "无", "無", "非", "未", "not", "no", "never", "cannot", "cant", "dont", "doesnt", "didnt", "wont", "wouldnt", "shouldnt",
    "couldnt", "isnt", "arent", "wasnt", "werent", "havent", "hasnt", "hadnt", "without",
];
/// Who it is about, and what makes it a question.
const WHO: &[&str] = &["我", "你", "嗎", "i", "you"];

fn latin(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// Latin words, numbers and single other characters.
fn pieces(s: &str) -> Vec<String> {
    let mut pieces: Vec<String> = vec![];
    let mut open = false;
    for c in s.chars() {
        if open && matches!(c, '\'' | '’') {
            // "don't"
            continue;
        }
        let c = match c {
            // Full-width forms.
            '\u{ff01}'..='\u{ff5e}' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            // Pairs that speech models mix up ("發生沖突", "係統").
            '臺' => '台',
            '沖' => '衝',
            '係' => '系',
            '裏' => '裡',
            '麵' => '面',
            '后' => '後',
            '妳' => '你',
            c => c,
        }
        .to_ascii_lowercase();
        if latin(c) && open {
            pieces.last_mut().unwrap().push(c);
        } else if c.is_alphanumeric() {
            pieces.push(c.into());
        }
        open = latin(c);
    }
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str, start: f64, end: f64) -> Words {
        Words { settled: true, sure: true, text: text.into(), span: Span { start, end } }
    }

    #[test]
    fn an_echo_is_told_from_an_answer() {
        let mut t = Theirs::new(Lang::EnUs);
        t.sound(&[0.1], 30.0);
        t.said(&words("Well have you ever used Kubernetes before", 20.0, 22.0));
        t.said(&words("So you have used Kubernetes before", 26.0, 28.0));
        let mut echo = |text, start, end| t.echo(&words(text, start, end), Lang::EnUs);
        assert_eq!(echo("Yes I have used Kubernetes before", 22.4, 25.0), Some(false));
        assert_eq!(echo("Yes I did", 26.5, 27.5), Some(false));
        assert_eq!(echo("so you", 26.2, 26.6), Some(false), "no loudspeakers so far");
        assert_eq!(echo("well, have you ever used kubernetes before?", 20.2, 22.2), Some(true));
        assert_eq!(echo("so you", 26.2, 26.6), Some(true));
        assert_eq!(echo("Kubernetes", 28.5, 29.0), None, "they may have said it, but not settled yet");
        assert_eq!(t.echo(&words("別的語言", 26.5, 27.5), Lang::ZhTw), None);
    }

    #[test]
    fn short_answers_count_unless_the_loudspeakers_are_heard() {
        for (theirs, mine, other) in [("你覺得對不對，有沒有", "對", "好"), ("好的好的我們繼續", "好的好的", "可以"), ("do you know that", "know", "no")] {
            let mut t = Theirs::new(Lang::ZhTw);
            t.said(&words(theirs, 1.0, 5.0));
            assert_eq!(t.echo(&words(mine, 2.0, 2.5), Lang::ZhTw), Some(false), "{mine}");
            t.leaks(Some(1.0));
            assert_eq!(t.echo(&words(mine, 2.0, 2.5), Lang::ZhTw), Some(true), "{mine}");
            assert_eq!(t.echo(&words(other, 2.0, 2.5), Lang::ZhTw), Some(false), "{other}");
            t.said(&words(theirs, 200.0, 205.0));
            assert_eq!(t.echo(&words(mine, 201.0, 202.0), Lang::ZhTw), Some(false), "long ago");
        }
    }

    #[test]
    fn what_turns_the_meaning_round_is_no_echo() {
        for (theirs, mine) in [
            ("I do agree", "I do not agree"),
            ("We can do it", "We cannot do it"),
            ("You are ready", "Are you ready"),
            ("so I do agree with all of what you said", "so I do not agree with all of what you said"),
            ("so I don't agree with all of what you said", "I agree with all of what you said"),
            ("you are ready to start with the new project today", "are you ready to start with the new project today"),
            ("這個專案你不應該用這個方法來做", "應該用這個方法來做"),
            ("我們明天可以開始做這個新的專案", "我們明天都可以開始做這個新的專案"),
            ("你負責過這個模型的部署", "我負責過這個模型的部署"),
            ("這個模型可以直接上線使用", "這個模型可以直接上線使用嗎"),
        ] {
            for leaks in [None, Some(1.0)] {
                let mut t = Theirs::new(Lang::ZhTw);
                t.leaks(leaks);
                t.said(&words(theirs, 1.0, 5.0));
                assert_eq!(t.echo(&words(mine, 1.2, 4.8), Lang::ZhTw), Some(false), "{mine}, {leaks:?}");
            }
        }
    }

    #[test]
    fn a_misheard_echo_needs_one_that_was_measured() {
        let mut t = Theirs::new(Lang::ZhTw);
        t.said(&words("請談談你怎麼處理模型的幻覺", 1.0, 5.0));
        let mut echo = |leaks, text| {
            t.leaks(leaks);
            (t.echo(&words(text, 1.2, 4.8), Lang::ZhTw), t.leaked_at)
        };
        // As good as the same, which also tells that there is an echo.
        assert_eq!(echo(None, "請談談你怎麼處理模型的換覺"), (Some(true), 4.8));
        assert_eq!(echo(None, "請彈彈你怎麼處理模型的換覺").0, Some(false));
        // That doesn't count as one more.
        assert_eq!(echo(Some(2.0), "請談彈你怎麼處理模型的換覺"), (Some(true), 2.0));
        assert_eq!(echo(None, "怎麼處理"), (Some(false), f64::NEG_INFINITY));
    }

    #[test]
    fn little_words_more_or_less_change_nothing() {
        for (theirs, mine) in [
            ("tell me about project that you did last year with them", "the tell me about a project that you did last year with them"),
            ("tell me about the project that you did last year", "tell me about project that you did last year"),
            ("請談談你做過最難的一個專案", "嗯請談談你做過最難的一個專案"),
            ("請談談你做過最難的一個專案", "請談談你做過最難一個專案"),
            ("請談談你做過最難一個專案", "請談談你做過了最難一個專案"),
        ] {
            let mut t = Theirs::new(Lang::ZhTw);
            t.leaks(Some(1.0));
            t.said(&words(theirs, 1.0, 5.0));
            assert_eq!(t.echo(&words(mine, 1.2, 4.8), Lang::ZhTw), Some(true), "{mine}");
        }
    }

    #[test]
    fn a_long_word_alone() {
        let mut t = Theirs::new(Lang::EnUs);
        t.said(&words("Kubernetes", 1.0, 2.0));
        assert_eq!(t.echo(&words("Kubernetes", 1.1, 2.0), Lang::EnUs), Some(false));
        t.leaks(Some(1.0));
        assert_eq!(t.echo(&words("Kubernetes", 1.1, 2.0), Lang::EnUs), Some(true));
        assert_eq!(t.echo(&words("Kubernete", 1.1, 2.0), Lang::EnUs), Some(false));
    }

    #[test]
    fn while_they_are_silent_nothing_has_to_wait() {
        let mut t = Theirs::new(Lang::EnUs);
        t.sound(&[0.1], 5.0);
        t.sound(&[0.0], 9.0);
        assert_eq!(t.echo(&words("mine", 6.5, 8.0), Lang::EnUs), Some(false));
        assert_eq!(t.echo(&words("mine", 5.2, 8.0), Lang::EnUs), None, "the room may still echo");
        assert_eq!(t.echo(&words("mine", 6.5, 9.5), Lang::EnUs), None, "not heard that far");
    }
}
