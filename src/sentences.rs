//! Sentences out of the text of a model that only ever adds to it.

use std::ops::Range;

#[derive(Debug, PartialEq)]
pub struct Sentence<'a> {
    pub text: &'a str,
    /// Which of the model's tokens its words are made of. A mark may come long
    /// after them.
    pub tokens: Range<usize>,
    /// The first token after it.
    pub next: usize,
    /// Doesn't change any more.
    pub settled: bool,
}

fn is_mark(c: char) -> bool {
    matches!(c, '。' | '？' | '！' | '?' | '!' | '.')
}

/// Where a sentence is over: after these bytes, and so many marks.
fn ends(text: &str) -> Vec<(usize, usize)> {
    let marks = text.char_indices().filter(|(_, c)| is_mark(*c)).enumerate();
    // "3.5" and "Node.js" go on. What comes after the last mark isn't known yet.
    let over = |c: char, next: char| !is_mark(next) && !(c.is_ascii() && next.is_ascii_graphic());
    marks
        .map(|(n, (at, c))| (at + c.len_utf8(), n + 1, c))
        .filter(|(to, _, c)| text[*to..].chars().next().is_some_and(|next| over(*c, next)))
        .map(|(to, n, _)| (to, n))
        .collect()
}

/// The sentences of `text` after its first `settled` bytes, and how much of it
/// is settled now. The last one stays open unless nothing more `is over`. A
/// mark alone is none. `tokens` are the pieces the text is made of, but for its
/// spaces.
pub fn cut<'a>(text: &'a str, tokens: &[String], settled: usize, over: bool) -> (Vec<Sentence<'a>>, usize) {
    // The nth mark of the text is the nth of the tokens.
    let token_after = |marks: usize| {
        let mut n = 0;
        let last = tokens.iter().position(|t| {
            n += t.chars().filter(|c| is_mark(*c)).count();
            n >= marks
        });
        last.map_or(tokens.len(), |i| i + 1)
    };
    let mut parts: Vec<_> = ends(text).into_iter().map(|(to, marks)| (to, token_after(marks), true)).collect();
    parts.push((text.len(), tokens.len(), over));
    let (mut said, mut now, mut from, mut token) = (vec![], settled, 0, 0);
    for (to, next, done) in parts {
        if to > settled {
            // Half a character, if the model writes it in several tokens.
            let part = text[from..to].trim_matches(|c: char| c.is_whitespace() || c == '\u{fffd}');
            if part.contains(char::is_alphanumeric) {
                let word = |i: &usize| tokens[*i].contains(char::is_alphanumeric);
                let first = (token..next).find(word).unwrap_or(token);
                let last = (first..next).rfind(word).map_or(next, |i| i + 1);
                said.push(Sentence { text: part, tokens: first..last, next, settled: done });
            }
            if done {
                now = to;
            }
        }
        (from, token) = (to, next);
    }
    (said, now)
}

/// About how long the sound of a token is; the model only tells its start.
const TOKEN: f64 = 0.2;

/// From when to when a sentence is, in seconds: not before the one that ended
/// at `after`, nor into the next, nor beyond what was `heard`. `times` are the
/// starts of all tokens.
pub fn span(s: &Sentence, times: &[f64], after: f64, heard: f64) -> (f64, f64) {
    let start = times.get(s.tokens.start).or(times.last()).copied().unwrap_or(after).max(after).min(heard);
    let last = times.iter().take(s.tokens.end).last().map_or(start, |t| t + TOKEN);
    let next = times.get(s.next).copied().unwrap_or(heard);
    (start, last.min(next).min(heard).max(start))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(all: &[&str]) -> Vec<String> {
        all.iter().map(|t| t.to_string()).collect()
    }

    /// With one mark after its words, if there is one.
    fn made(text: &str, tokens: Range<usize>, settled: bool) -> Sentence<'_> {
        let words = tokens.end - text.ends_with(is_mark) as usize;
        Sentence { text, tokens: tokens.start..words, next: tokens.end, settled }
    }

    fn done(text: &str, tokens: Range<usize>) -> Sentence<'_> {
        made(text, tokens, true)
    }

    fn open(text: &str, tokens: Range<usize>) -> Sentence<'_> {
        made(text, tokens, false)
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

    #[test]
    fn a_mark_alone_is_no_sentence() {
        assert_eq!(cut("。你好", &tokens(&["。", "你", "好"]), 0, false), (vec![open("你好", 1..3)], 3));
        assert_eq!(cut("。", &tokens(&["。"]), 0, true), (vec![], 3));
        assert_eq!(cut("好？ 。", &tokens(&["好", "？", " 。"]), 0, true).0, vec![done("好？", 0..2)]);
    }

    #[test]
    fn a_sentence_ends_before_the_next_begins() {
        let times = [1.0, 1.5, 1.6, 2.0];
        let of = |tokens, times: &[f64], after, heard| span(&done("好", tokens), times, after, heard);
        assert_eq!(of(0..2, &times, 0.0, 9.0), (1.0, 1.6));
        assert_eq!(of(2..4, &times, 1.6, 9.0), (1.6, 2.2));
        // One that was cut in the middle of a word, with the next right after it.
        assert_eq!(of(0..1, &[2.0], 2.25, 9.0), (2.25, 2.25));
        // Never beyond what was heard, and never backwards.
        assert_eq!(of(2..4, &times, 1.6, 2.1), (1.6, 2.1));
        assert_eq!(of(0..0, &[], 3.0, 9.0), (3.0, 3.0));
    }

    #[test]
    fn a_mark_that_comes_after_a_pause_makes_it_no_longer() {
        let (said, _) = cut("你好。", &tokens(&["你", "好", "。"]), 0, true);
        assert_eq!(span(&said[0], &[1.0, 1.5, 3.0], 0.0, 9.0), (1.0, 1.7));
    }
}
