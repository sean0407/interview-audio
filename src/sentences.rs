//! Sentences out of the text of a model that only ever adds to it.

use std::ops::Range;

#[derive(Debug, PartialEq)]
pub struct Sentence<'a> {
    pub text: &'a str,
    /// Which of the model's tokens it is made of.
    pub tokens: Range<usize>,
    /// Doesn't change any more.
    pub settled: bool,
}

fn is_mark(c: char) -> bool {
    matches!(c, '。' | '？' | '！' | '?' | '!' | '.')
}

/// Where a sentence is over: after these bytes, and so many marks.
fn ends(text: &str) -> Vec<(usize, usize)> {
    let (mut ends, mut marks) = (vec![], 0);
    for (at, c) in text.char_indices() {
        if is_mark(c) {
            marks += 1;
            let (after, next) = (at + c.len_utf8(), text[at + c.len_utf8()..].chars().next());
            // "3.5" and "Node.js" go on. What comes after the last mark isn't
            // known yet.
            let over = next.is_some_and(|n| !is_mark(n) && (!c.is_ascii() || n.is_whitespace() || !n.is_ascii()));
            if over {
                ends.push((after, marks));
            }
        }
    }
    ends
}

/// The sentences of `text` after its first `settled` bytes, and how much of it
/// is settled now. The last one stays open unless nothing more `is over`.
/// `tokens` are the pieces the text is made of, but for its spaces.
pub fn cut<'a>(text: &'a str, tokens: &[String], settled: usize, over: bool) -> (Vec<Sentence<'a>>, usize) {
    // The nth mark of the text is the nth of the tokens.
    let token_after = |marks: usize| {
        let mut n = 0;
        tokens.iter().position(|t| {
            n += t.chars().filter(|c| is_mark(*c)).count();
            n >= marks
        })
        .map_or(tokens.len(), |i| i + 1)
    };
    let mut ends = ends(text);
    if ends.last().is_none_or(|e| e.0 < text.len()) {
        ends.push((text.len(), usize::MAX));
    }
    let (mut said, mut from, mut token) = (vec![], 0, 0);
    for (to, marks) in ends {
        let next = if marks == usize::MAX { tokens.len() } else { token_after(marks) };
        // Half a character, if the model writes it in several tokens.
        let part = text[from..to].trim_matches(|c: char| c.is_whitespace() || c == '\u{fffd}');
        let done = over || marks != usize::MAX;
        if to > settled && !part.is_empty() {
            said.push(Sentence { text: part, tokens: token..next.max(token), settled: done });
        }
        (from, token) = (to, next);
    }
    let now = if over { text.len() } else { said.iter().filter(|s| s.settled).map(|s| s.text.as_ptr() as usize + s.text.len() - text.as_ptr() as usize).max().unwrap_or(settled).max(settled) };
    (said, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(all: &[&str]) -> Vec<String> {
        all.iter().map(|t| t.to_string()).collect()
    }

    fn done(text: &str, tokens: Range<usize>) -> Sentence<'_> {
        Sentence { text, tokens, settled: true }
    }

    fn open(text: &str, tokens: Range<usize>) -> Sentence<'_> {
        Sentence { text, tokens, settled: false }
    }

    #[test]
    fn a_sentence_is_settled_once_and_the_rest_stays_open() {
        let t = tokens(&["你", "好", "。", "我", "是"]);
        let (first, settled) = cut("你好。", &t[..3], 0, false);
        assert_eq!((first, settled), (vec![open("你好。", 0..3)], 0));
        let (then, settled) = cut("你好。我", &t[..4], settled, false);
        assert_eq!((then, settled), (vec![done("你好。", 0..3), open("我", 3..4)], 9));
        let (more, settled) = cut("你好。我是", &t, settled, false);
        assert_eq!((more, settled), (vec![open("我是", 3..5)], 9));
        assert_eq!(cut("你好。我是", &t, settled, true), (vec![done("我是", 3..5)], 15));
        assert_eq!(cut("你好。我是", &t, 15, true), (vec![], 15));
    }

    #[test]
    fn english_too_with_its_spaces() {
        let t = tokens(&[" I", " do", ".", " Do", " you", "?"]);
        assert_eq!(cut(" I do. Do you?", &t, 0, false), (vec![done("I do.", 0..3), open("Do you?", 3..6)], 6));
        assert_eq!(cut(" I do. Do you?", &t, 6, true), (vec![done("Do you?", 3..6)], 14));
    }

    #[test]
    fn a_point_within_a_word_or_a_number_ends_nothing() {
        let t = tokens(&["用", " Node", ".", "js", " 3", ".", "5"]);
        assert_eq!(cut("用 Node.js 3.5", &t, 0, false), (vec![open("用 Node.js 3.5", 0..7)], 0));
        assert_eq!(cut("用 Node.js 3.5", &t, 0, true).0, vec![done("用 Node.js 3.5", 0..7)]);
    }

    #[test]
    fn several_marks_are_one_end() {
        let t = tokens(&["好", "?!", "是"]);
        assert_eq!(cut("好?!是", &t, 0, false).0, vec![done("好?!", 0..2), open("是", 2..3)]);
    }

    #[test]
    fn nothing_is_nothing() {
        assert_eq!(cut("", &[], 0, false), (vec![], 0));
        assert_eq!(cut("", &[], 0, true), (vec![], 0));
        assert_eq!(cut(" \u{fffd}", &tokens(&["<0xE4>"]), 0, false).0, vec![]);
    }
}
