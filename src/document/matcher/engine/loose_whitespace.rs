// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding a text with its whitespace taken loosely: each run of whitespace between its words
//! matches any run in the file, the whitespace before its first word takes in the blanks
//! before a place on its line, and the whitespace after its last word the blanks after it and
//! as many line breaks as it has.

use std::ops::Range;

use super::LiteralMatcher;

/// Extra characters to read past a chunk, in addition to twice the text's length.
const EXTRA_CHARS: usize = 64;

/// What remains to be matched when a loose search stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MatchCompleteness {
    /// The whole text matched.
    Complete,
    /// Whitespace reached the end of the chunk before the next word.
    NeedsWord,
    /// The chunk ended before all trailing line breaks were seen. Only EOF can stand in
    /// for a missing break.
    NeedsBreak,
}

/// A text compared with its whitespace taken loosely, plain data: the finder of the first
/// word, the remaining words packed flat in one buffer, what its two ends take in, and how
/// far to read past a chunk.
#[derive(Debug, Clone)]
pub struct LooseWhitespaceMatcher {
    first_word: LiteralMatcher,
    /// Remaining words concatenated without separators; empty when the text has one word.
    rest_words_text: String,
    /// End byte offsets of each word in `rest_words_text`.
    rest_word_ends: Vec<usize>,
    /// Whether the text starts with whitespace.
    has_leading_space: bool,
    /// The line breaks in the trailing whitespace, or `None` without trailing whitespace.
    trailing_breaks: Option<usize>,
    overlap_chars: usize,
}

impl LooseWhitespaceMatcher {
    /// The loose form of `text`; `None` when it has no word.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        let mut words = text.split_whitespace();
        let first = LiteralMatcher::new([words.next()?]);
        let mut rest_words_text = String::new();
        let mut rest_word_ends = Vec::new();
        for word in words {
            rest_words_text.push_str(word);
            rest_word_ends.push(rest_words_text.len());
        }
        let after = text.get(text.trim_end().len()..).unwrap_or_default();
        Some(Self {
            first_word: first,
            rest_words_text,
            rest_word_ends,
            has_leading_space: text.starts_with(char::is_whitespace),
            trailing_breaks: (!after.is_empty()).then(|| after.matches('\n').count()),
            overlap_chars: text
                .chars()
                .count()
                .saturating_mul(2)
                .saturating_add(EXTRA_CHARS),
        })
    }

    /// How far to read past a chunk. This does not limit the length of a match.
    #[must_use]
    pub fn overlap_chars(&self) -> usize {
        self.overlap_chars
    }

    /// Finds every place in `text` whose first word starts before `own_end` where the words
    /// come in order, each run of whitespace between two of them matched by a run of at least
    /// one whitespace character, and gives `on_occurrence` its byte range. When the text
    /// starts with whitespace, a place takes in the blanks before it on its line; when it
    /// ends with whitespace, the blanks after it, and, for each line break the text ends
    /// with, one line break and the blanks before it. A prefix that runs out of input is
    /// reported too: the caller distinguishes a chunk boundary from EOF before deciding
    /// whether a match is unique.
    pub fn search(
        &self,
        text: &str,
        own_end: usize,
        mut on_occurrence: impl FnMut(Range<usize>, MatchCompleteness),
    ) {
        self.first_word
            .search_overlapping_until(text, own_end, |_, place| {
                let mut rest = text.get(place.end..).unwrap_or_default();
                for word in self.rest_words() {
                    let after = rest.trim_start();
                    if after.len() == rest.len() {
                        return;
                    }
                    if after.is_empty() {
                        let start = self.match_start(text, place.start);
                        on_occurrence(start..text.len(), MatchCompleteness::NeedsWord);
                        return;
                    }
                    let Some(next) = after.strip_prefix(word) else {
                        return;
                    };
                    rest = next;
                }
                match self.trailing_breaks {
                    None => {}
                    Some(0) => {
                        rest = rest.trim_start_matches(Self::is_blank);
                    }
                    Some(breaks) => {
                        for _ in 0..breaks {
                            let after = rest.trim_start_matches(Self::is_blank);
                            if after.is_empty() {
                                let start = self.match_start(text, place.start);
                                on_occurrence(start..text.len(), MatchCompleteness::NeedsBreak);
                                return;
                            }
                            let Some(next) = after
                                .strip_prefix("\r\n")
                                .or_else(|| after.strip_prefix('\n'))
                            else {
                                return;
                            };
                            rest = next;
                        }
                    }
                }
                let start = self.match_start(text, place.start);
                on_occurrence(start..text.len() - rest.len(), MatchCompleteness::Complete);
            });
    }

    /// Iterates the remaining words packed in `rest_words_text`.
    fn rest_words(&self) -> impl Iterator<Item = &str> {
        let mut start = 0;
        self.rest_word_ends.iter().filter_map(move |&end| {
            let word = self.rest_words_text.get(start..end);
            start = end;
            word
        })
    }

    /// Computes the start of a confirmed match, expanding over leading blanks only after
    /// subsequent words and trailing breaks have matched.
    fn match_start(&self, text: &str, first_word_start: usize) -> usize {
        if self.has_leading_space {
            Self::blank_start(text, first_word_start)
        } else {
            first_word_start
        }
    }

    /// Where a place that starts its words at `start` starts when it takes in the blanks
    /// before it on its line.
    fn blank_start(text: &str, start: usize) -> usize {
        text.get(..start).map_or(start, |before| {
            before.trim_end_matches(Self::is_blank).len()
        })
    }

    /// Whether `c` is whitespace inside a line: whitespace other than a line feed or a
    /// carriage return.
    fn is_blank(c: char) -> bool {
        c.is_whitespace() && c != '\n' && c != '\r'
    }
}

#[cfg(test)]
mod tests {
    use super::{LooseWhitespaceMatcher, MatchCompleteness};

    fn places<'t>(sought: &str, text: &'t str) -> Vec<(&'t str, MatchCompleteness)> {
        let loose = LooseWhitespaceMatcher::new(sought).unwrap();
        let mut found = Vec::new();
        loose.search(text, text.len(), |range, completeness| {
            found.push((&text[range], completeness));
        });
        found
    }

    #[test]
    fn run_of_whitespace_matches_any_run() {
        assert_eq!(
            places("set -euo  pipefail", "      set   -euo\tpipefail\n"),
            [("set   -euo\tpipefail", MatchCompleteness::Complete)]
        );
        assert_eq!(
            places("a b", "a\n\nb\n"),
            [("a\n\nb", MatchCompleteness::Complete)]
        );
        assert_eq!(places("a b", "ab\n"), []);
    }

    #[test]
    fn leading_whitespace_takes_in_the_blanks_before_on_the_line_only() {
        assert_eq!(
            places("    item", "x\n  item\n"),
            [("  item", MatchCompleteness::Complete)]
        );
        assert_eq!(
            places("\nitem", "x\n  item\n"),
            [("  item", MatchCompleteness::Complete)]
        );
    }

    #[test]
    fn trailing_whitespace_takes_in_as_many_line_breaks_as_it_has() {
        assert_eq!(
            places("foo\n", "foo  \r\n  bar\n"),
            [("foo  \r\n", MatchCompleteness::Complete)]
        );
        assert_eq!(
            places("foo\n\n", "foo\n \nbar\n"),
            [("foo\n \n", MatchCompleteness::Complete)]
        );
        assert_eq!(
            places("foo ", "foo  \nbar\n"),
            [("foo  ", MatchCompleteness::Complete)]
        );
        assert_eq!(
            places("foo\n", "foo"),
            [("foo", MatchCompleteness::NeedsBreak)]
        );
    }

    #[test]
    fn incomplete_prefix_reports_needs_word_distinct_from_needs_break() {
        assert_eq!(
            places("  a b", "  a   "),
            [("  a   ", MatchCompleteness::NeedsWord)]
        );
        assert_eq!(
            places("  a\n", "  a  "),
            [("  a  ", MatchCompleteness::NeedsBreak)]
        );
    }

    #[test]
    fn search_respects_own_end_for_first_word_starts() {
        let loose = LooseWhitespaceMatcher::new("a b").unwrap();
        let text = "a b\na  b\n";
        let mut found = Vec::new();
        loose.search(text, 4, |range, completeness| {
            found.push((&text[range], completeness));
        });
        assert_eq!(found, [("a b", MatchCompleteness::Complete)]);
    }

    #[test]
    fn missing_line_break_before_more_text_is_not_a_match() {
        for text in ["foobar\n", "foo  bar\n", "foo\rbar\n"] {
            assert_eq!(places("foo\n", text), []);
        }
        assert_eq!(places("foo\n\n", "foo\n bar\n"), []);
    }

    #[test]
    fn text_without_words_has_no_loose_form() {
        assert!(LooseWhitespaceMatcher::new(" \n\t").is_none());
    }

    #[test]
    fn long_whitespace_does_not_hide_a_second_match() {
        for count in [68, 69, 4096] {
            let spread = format!("a{}b", " ".repeat(count));
            let text = format!("a\tb\n{spread}\n");
            assert_eq!(
                places("a b", &text),
                [
                    ("a\tb", MatchCompleteness::Complete),
                    (spread.as_str(), MatchCompleteness::Complete),
                ]
            );
        }
    }
}
