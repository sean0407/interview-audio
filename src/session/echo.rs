//! Whether words from the microphone are what the loudspeakers just said.
//!
//! The comparison is from OpenIV (MIT OR Apache-2.0), which derives from rec-rs.

use std::collections::{HashSet, VecDeque};

use super::Words;
use crate::Lang;

/// Seconds after which an echo is certainly over.
const FADED: f64 = 1.0;
/// More of their sentences than anyone of the person's lasts.
const KEPT: usize = 200;
/// Up to so many characters anyone may say by chance while they do.
const SHORT: usize = 6;
/// Seconds after an echo in which there may be another: someone may have put
/// on headphones since.
const LEAKS: f64 = 120.0;

/// What the computer's side said lately.
pub(super) struct Theirs {
    pub lang: Lang,
    finals: VecDeque<Words>,
    partial: Option<Words>,
    /// How far its sound got, and when it was last not silent.
    heard_to: f64,
    loud_at: f64,
    /// When the microphone was last found to hear the loudspeakers.
    leaked_at: f64,
    /// Nothing more comes from it.
    pub over: bool,
}

impl Theirs {
    pub fn new(lang: Lang) -> Theirs {
        let never = f64::NEG_INFINITY;
        Theirs { lang, finals: VecDeque::new(), partial: None, heard_to: 0.0, loud_at: never, leaked_at: never, over: false }
    }

    pub fn sound(&mut self, samples: &[f32], to: f64) {
        self.heard_to = to;
        if samples.iter().any(|v| v.abs() > 0.001) {
            self.loud_at = to;
        }
    }

    #[cfg(test)]
    pub fn heard_to(&self) -> f64 {
        self.heard_to
    }

    pub fn leaks(&mut self, at: f64) {
        self.leaked_at = self.leaked_at.max(at);
    }

    pub fn said(&mut self, words: &Words) {
        if !words.settled {
            self.partial = Some(words.clone());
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
            if words.iter().map(|w| w.chars().count()).sum::<usize>() > SHORT {
                if same(&words, &theirs) {
                    self.leaks(end);
                    return Some(true);
                }
            } else if start - self.leaked_at < LEAKS && !words.is_empty() && (same(&words, &theirs) || theirs.windows(words.len()).any(|w| w == words)) {
                return Some(true);
            }
        }
        let silent = self.heard_to >= end && self.loud_at < start - FADED;
        // Their finals come in order. In another language they tell nothing.
        let settled = self.lang == lang && self.finals.back().is_some_and(|t| t.span.end >= end);
        (self.over || silent || settled).then_some(false)
    }
}

/// Whether `words` are `others` heard once more.
fn same(words: &[String], others: &[String]) -> bool {
    let have: HashSet<String> = bits(others).into_iter().collect();
    let want = bits(words);
    want.len() >= 2 && want.iter().filter(|w| have.contains(*w)).count() as f32 >= 0.6 * want.len() as f32
}

fn latin(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

/// Latin words, numbers and pairs of Chinese characters.
fn bits(pieces: &[String]) -> Vec<String> {
    let word = |p: &String| p.chars().all(latin);
    let pairs = pieces.windows(2).filter(|w| !w.iter().any(word)).map(|w| w.concat());
    pieces.iter().filter(|p| word(p)).cloned().chain(pairs).collect()
}

/// Latin words, numbers and single other characters.
fn pieces(s: &str) -> Vec<String> {
    let mut pieces: Vec<String> = vec![];
    let mut open = false;
    for c in s.chars() {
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
    use crate::Span;

    fn words(text: &str, start: f64, end: f64) -> Words {
        Words { settled: true, text: text.into(), span: Span { start, end } }
    }

    #[test]
    fn an_echo_is_told_from_an_answer() {
        let mut t = Theirs::new(Lang::EnUs);
        t.sound(&[0.1], 30.0);
        t.said(&words("Have you used Kubernetes before", 20.0, 22.0));
        t.said(&words("So you have used Kubernetes before", 26.0, 28.0));
        let mut echo = |text, start, end| t.echo(&words(text, start, end), Lang::EnUs);
        assert_eq!(echo("Yes I have used Kubernetes before", 22.4, 25.0), Some(false));
        assert_eq!(echo("Yes I did", 26.5, 27.5), Some(false));
        assert_eq!(echo("so you", 26.2, 26.6), Some(false), "no loudspeakers so far");
        assert_eq!(echo("have you use Kubernetes before?", 20.2, 22.2), Some(true));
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
            t.leaks(1.0);
            assert_eq!(t.echo(&words(mine, 2.0, 2.5), Lang::ZhTw), Some(true), "{mine}");
            assert_eq!(t.echo(&words(other, 2.0, 2.5), Lang::ZhTw), Some(false), "{other}");
            t.said(&words(theirs, 200.0, 205.0));
            assert_eq!(t.echo(&words(mine, 201.0, 202.0), Lang::ZhTw), Some(false), "long ago");
        }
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
