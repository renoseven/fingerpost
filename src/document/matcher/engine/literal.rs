// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding literal strings in one pass over a text, or over raw bytes.

use std::ops::Range;

use aho_corasick::AhoCorasick;
use memchr::memmem::{Finder, FinderBuilder};

/// ASCII spaces and horizontal tabs are the only wrappable whitespace characters in literal
/// find phrases; non-ASCII whitespace such as U+3000 or NBSP stays literal.
pub const WRAPPABLE_WHITESPACE: [char; 2] = [' ', '\t'];

/// Whether an occurrence matched the pattern's exact casing or differed only in case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseMatch {
    /// Matched with the exact case requested.
    Exact,
    /// Matched only when ignoring case; reported as a suggestion if no exact match is found.
    DifferentCase,
}

/// Whether the full pattern search still needs to run after [`CaseProbe::search`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseProbeStatus {
    /// The full pattern search is still needed (e.g. single-word exact hit or unhandled form).
    NeedsFullSearch,
    /// The probe already reported every exact and different-case start and exact occurrence
    /// count for the patterns it handles.
    Complete,
}

/// A literal prefilter for case-sensitive finds. A single word needs only a
/// two-byte search for either case of one letter. Multiple words use one
/// case-insensitive automaton, never one pass per word. It reports exact and
/// case-only starts separately, without replaying the chunk for each form.
#[derive(Debug)]
pub struct CaseProbe<'a> {
    kind: CaseProbeKind<'a>,
}

impl<'a> CaseProbe<'a> {
    /// Literal words only. Phrases already see alternate cases while matching
    /// the words on either side of their whitespace. Returns `None` when no
    /// pattern is eligible for ASCII case probing, or when the multi-pattern
    /// automaton cannot be built (logged at debug level).
    #[must_use]
    pub fn new(patterns: impl Iterator<Item = &'a str>) -> Option<Self> {
        let mut words = patterns.enumerate().filter_map(|(pattern_index, word)| {
            let letter_index = Self::first_ascii_letter(word)?;
            Some((pattern_index, word.as_bytes(), letter_index))
        });
        let first = words.next()?;
        let Some(second) = words.next() else {
            return Some(Self {
                kind: CaseProbeKind::Single {
                    pattern_index: first.0,
                    needle: first.1,
                    letter_index: first.2,
                },
            });
        };
        let mut needles = vec![(first.0, first.1), (second.0, second.1)];
        needles.extend(words.map(|(pattern_index, needle, _)| (pattern_index, needle)));
        match AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build(needles.iter().map(|&(_, needle)| needle))
        {
            Ok(automaton) => Some(Self {
                kind: CaseProbeKind::Many { automaton, needles },
            }),
            Err(error) => {
                tracing::debug!(
                    %error,
                    "case hint skipped"
                );
                None
            }
        }
    }

    /// Case folding on the byte path is ASCII-only. Uncased characters, for
    /// example Han letters in a mixed-language word, remain literal. Non-ASCII
    /// characters with any Unicode case mapping (uppercase, lowercase, or
    /// titlecase) are excluded so ASCII folding never hides or invents matches.
    #[must_use]
    pub fn supports(word: &str) -> bool {
        Self::first_ascii_letter(word).is_some()
    }

    /// Reports at most `limit` different-case lines per word, in file order, and
    /// accumulates exact overlapping occurrence counts into `exact_counts` (when
    /// provided and returning [`CaseProbeStatus::Complete`]). Returns whether
    /// the full search is still needed. For one word it hands off on the first
    /// exact hit; a miss never retries the search and leaves its count at 0.
    #[must_use]
    pub fn search(
        &self,
        bytes: &[u8],
        limit: usize,
        mut exact_counts: Option<&mut [usize]>,
        mut on_occurrence: impl FnMut(usize, usize, CaseMatch),
    ) -> CaseProbeStatus {
        match &self.kind {
            CaseProbeKind::Single {
                pattern_index,
                needle,
                letter_index,
            } => {
                let byte = needle[*letter_index];
                let mut next_line = 0;
                let mut count = 0;
                for position in memchr::memchr2_iter(
                    byte.to_ascii_lowercase(),
                    byte.to_ascii_uppercase(),
                    bytes,
                ) {
                    let Some(start) = position.checked_sub(*letter_index) else {
                        continue;
                    };
                    let Some(candidate) = bytes.get(start..start + needle.len()) else {
                        break;
                    };
                    if candidate == *needle {
                        return CaseProbeStatus::NeedsFullSearch;
                    }
                    if count < limit && start >= next_line && candidate.eq_ignore_ascii_case(needle)
                    {
                        on_occurrence(*pattern_index, start, CaseMatch::DifferentCase);
                        count += 1;
                        next_line = Self::next_line(bytes, start);
                    }
                }
                CaseProbeStatus::Complete
            }
            CaseProbeKind::Many { automaton, needles } => {
                let mut cursors = vec![CaseProbeCursors::default(); needles.len()];
                for place in automaton.find_overlapping_iter(bytes) {
                    let index = place.pattern().as_usize();
                    let (pattern_index, needle) = needles[index];
                    let state = &mut cursors[index];
                    if bytes.get(place.range()) == Some(needle) {
                        if let Some(slot) = exact_counts
                            .as_deref_mut()
                            .and_then(|counts| counts.get_mut(pattern_index))
                        {
                            *slot += 1;
                        }
                        if place.start() >= state.next_hit {
                            on_occurrence(pattern_index, place.start(), CaseMatch::Exact);
                            state.next_hit = Self::next_line(bytes, place.start());
                        }
                    } else if state.suggestions < limit && place.start() >= state.next_suggestion {
                        on_occurrence(pattern_index, place.start(), CaseMatch::DifferentCase);
                        state.suggestions += 1;
                        state.next_suggestion = Self::next_line(bytes, place.start());
                    }
                }
                CaseProbeStatus::Complete
            }
        }
    }

    /// Single-pass eligibility check returning the byte offset of the first
    /// ASCII letter when `word` is eligible for ASCII case probing. Skips
    /// wrappable space/tab phrases and multiline literals, which run through
    /// the span matcher instead.
    fn first_ascii_letter(word: &str) -> Option<usize> {
        let mut letter_index = None;
        for (byte_index, c) in word.char_indices() {
            if WRAPPABLE_WHITESPACE.contains(&c) || c == '\n' {
                return None;
            }
            if c.is_ascii() {
                if letter_index.is_none() && c.is_ascii_alphabetic() {
                    letter_index = Some(byte_index);
                }
            } else if Self::has_unicode_case_mapping(c) {
                return None;
            }
        }
        letter_index
    }

    /// Whether non-ASCII `c` participates in Unicode case folding, including
    /// titlecase (`General_Category = Lt`, such as `'ǅ'`).
    fn has_unicode_case_mapping(c: char) -> bool {
        c.is_uppercase()
            || c.is_lowercase()
            || c.to_lowercase().ne(std::iter::once(c))
            || c.to_uppercase().ne(std::iter::once(c))
    }

    fn next_line(bytes: &[u8], start: usize) -> usize {
        bytes
            .get(start..)
            .and_then(|rest| memchr::memchr(b'\n', rest))
            .map_or(bytes.len(), |offset| start + offset + 1)
    }
}

/// Internal representation of [`CaseProbe`], keeping third-party types and index invariants
/// sealed inside this module.
#[derive(Debug)]
enum CaseProbeKind<'a> {
    /// One ASCII-cased literal, without allocating another finder.
    Single {
        pattern_index: usize,
        needle: &'a [u8],
        letter_index: usize,
    },
    /// More than one literal, searched together.
    Many {
        automaton: AhoCorasick,
        needles: Vec<(usize, &'a [u8])>,
    },
}

/// Per-pattern line cursors for [`CaseProbe::search`]. An exact match later on the same line
/// must not be hidden by a suggestion.
#[derive(Debug, Clone, Copy, Default)]
struct CaseProbeCursors {
    next_hit: usize,
    next_suggestion: usize,
    suggestions: usize,
}

/// The literal engine. The strings are numbered in the order given. One string that is not
/// empty is compiled once into a substring finder and searched for in text and in bytes.
/// Two or more are compiled into one automaton that finds them all in one pass. Each is
/// case-sensitive and anywhere. An empty string is never found.
#[derive(Debug, Clone)]
pub struct LiteralMatcher {
    engine: Engine,
}

impl LiteralMatcher {
    /// The engine of `patterns`, numbered from 0 in their order.
    #[must_use]
    pub fn new<'p>(patterns: impl IntoIterator<Item = &'p str>) -> Self {
        let mut patterns = patterns
            .into_iter()
            .enumerate()
            .filter(|(_, pattern)| !pattern.is_empty());
        let Some((first_index, first)) = patterns.next() else {
            return Self {
                engine: Engine::Empty,
            };
        };
        let Some((second_index, second)) = patterns.next() else {
            return Self {
                engine: Engine::Single {
                    pattern_index: first_index,
                    finder: Self::build_finder(first),
                },
            };
        };
        let mut kept: Vec<(usize, &str)> = Vec::with_capacity(2 + patterns.size_hint().0);
        kept.push((first_index, first));
        kept.push((second_index, second));
        kept.extend(patterns);
        Self::automaton(&kept)
    }

    /// Counts every overlapping occurrence of `needle` in `text`, matching
    /// [`LiteralMatcher::search_overlapping_until`] semantics.
    #[must_use]
    pub fn count_overlapping(text: &str, needle: &str) -> usize {
        if needle.is_empty() {
            return 0;
        }
        let finder = Finder::new(needle.as_bytes());
        let mut count = 0;
        Self::search_literal_bytes(text.as_bytes(), text.len(), &finder, |_| count += 1);
        count
    }

    /// Finds every place in `text` starting before `own_end` bytes where a string occurs,
    /// overlapping places included, giving `on_occurrence` the string's pattern index and
    /// byte range. Because every pattern is valid non-empty UTF-8, its first byte is never a
    /// UTF-8 continuation byte, so byte-wise searching on `text.as_bytes()` yields the exact
    /// same character-aligned hits.
    pub fn search_overlapping_until(
        &self,
        text: &str,
        own_end: usize,
        on_occurrence: impl FnMut(usize, Range<usize>),
    ) {
        self.search_overlapping_bytes_until(text.as_bytes(), own_end, on_occurrence);
    }

    /// Finds every non-overlapping place of a single-pattern matcher in `text` whose start
    /// is strictly before `own_end`, advancing left to right as `str::replace` does.
    pub fn search_non_overlapping_until(
        &self,
        text: &str,
        own_end: usize,
        mut on_occurrence: impl FnMut(Range<usize>),
    ) {
        let bytes = text.as_bytes();
        let own_end = own_end.min(bytes.len());
        match &self.engine {
            Engine::Empty => {}
            Engine::Single { finder, .. } => {
                let pattern_len = finder.needle().len();
                if pattern_len == 0 {
                    return;
                }
                let mut from = 0;
                while from < own_end {
                    let Some(index) = bytes.get(from..).and_then(|rest| finder.find(rest)) else {
                        break;
                    };
                    let start = from + index;
                    if start >= own_end {
                        break;
                    }
                    let end = start + pattern_len;
                    on_occurrence(start..end);
                    from = end;
                }
            }
            Engine::Automaton { automaton, .. } => {
                for place in automaton.find_iter(bytes) {
                    if place.start() >= own_end {
                        break;
                    }
                    on_occurrence(place.range());
                }
            }
            // coverage-excl-start: non-overlapping search is only used for single-pattern exact targets
            Engine::Fallback(finders) => {
                if let Some((_, finder)) = finders.first() {
                    let pattern_len = finder.needle().len();
                    let mut from = 0;
                    while from < own_end {
                        let Some(index) = bytes.get(from..).and_then(|rest| finder.find(rest))
                        else {
                            break;
                        };
                        let start = from + index;
                        if start >= own_end {
                            break;
                        }
                        let end = start + pattern_len;
                        on_occurrence(start..end);
                        from = end;
                    }
                }
            } // coverage-excl-stop
        }
    }

    /// The automaton of `patterns`, in their order; drops the source strings once built.
    fn automaton(patterns: &[(usize, &str)]) -> Self {
        match AhoCorasick::new(patterns.iter().map(|&(_, pattern)| pattern)) {
            Ok(automaton) => Self {
                engine: Engine::Automaton {
                    automaton,
                    pattern_indexes: patterns.iter().map(|&(index, _)| index).collect(),
                },
            },
            // coverage-excl-start: AhoCorasick::new builds within its default limits, so the one-by-one search is not reached
            Err(error) => {
                tracing::debug!(%error, "cannot build automaton; searching literals individually");
                Self {
                    engine: Engine::Fallback(
                        patterns
                            .iter()
                            .map(|&(index, pattern)| (index, Self::build_finder(pattern)))
                            .collect(),
                    ),
                }
            } // coverage-excl-stop
        }
    }

    fn build_finder(pattern: &str) -> Finder<'static> {
        let needle: Box<[u8]> = pattern.as_bytes().into();
        FinderBuilder::new().build_forward_owned(needle)
    }

    /// Finds every overlapping place in `bytes` whose start is strictly before `own_end`.
    fn search_overlapping_bytes_until(
        &self,
        bytes: &[u8],
        own_end: usize,
        mut on_occurrence: impl FnMut(usize, Range<usize>),
    ) {
        let own_end = own_end.min(bytes.len());
        match &self.engine {
            Engine::Empty => {}
            Engine::Single {
                pattern_index,
                finder,
            } => {
                Self::search_literal_bytes(bytes, own_end, finder, |place| {
                    on_occurrence(*pattern_index, place);
                });
            }
            Engine::Automaton {
                automaton,
                pattern_indexes,
            } => {
                for place in automaton.find_overlapping_iter(bytes) {
                    if place.start() >= own_end {
                        break;
                    }
                    if let Some(&pattern_index) = pattern_indexes.get(place.pattern().as_usize()) {
                        on_occurrence(pattern_index, place.range());
                        // coverage-excl-start: this automaton's pattern ids stay inside pattern_indexes
                    }
                    // coverage-excl-stop
                }
            }
            // coverage-excl-start: AhoCorasick::new builds within its default limits, so the one-by-one search is not reached
            Engine::Fallback(finders) => {
                for (pattern_index, finder) in finders {
                    Self::search_literal_bytes(bytes, own_end, finder, |place| {
                        on_occurrence(*pattern_index, place);
                    });
                }
            } // coverage-excl-stop
        }
    }

    /// The places of one pattern in `bytes` starting before `own_end`, overlapping places
    /// included. The next place starts one byte later.
    fn search_literal_bytes(
        bytes: &[u8],
        own_end: usize,
        finder: &Finder<'_>,
        mut on_occurrence: impl FnMut(Range<usize>),
    ) {
        let pattern_len = finder.needle().len();
        if pattern_len == 0 {
            return;
        }
        let mut from = 0;
        while from < own_end {
            let Some(index) = bytes.get(from..).and_then(|rest| finder.find(rest)) else {
                break;
            };
            let start = from + index;
            if start >= own_end {
                break;
            }
            on_occurrence(start..start + pattern_len);
            from = start + 1;
        }
    }
}

/// How [`LiteralMatcher`] finds its strings. The finder stays inline: boxing it would allocate
/// again on the one-pattern path, and that path's allocation count is not allowed to rise.
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::large_enum_variant,
        reason = "boxing the finder would allocate on a find of a single literal"
    )
)]
#[derive(Debug, Clone)]
enum Engine {
    /// No non-empty patterns.
    Empty,
    /// One string, compiled once. No automaton is built.
    Single {
        pattern_index: usize,
        finder: Finder<'static>,
    },
    /// Two or more strings compiled into one automaton; only their pattern indices are kept.
    Automaton {
        automaton: AhoCorasick,
        pattern_indexes: Vec<usize>,
    },
    /// Fallback when the automaton could not be built within its size limits: prebuilt
    /// individual finders searched one by one.
    Fallback(Vec<(usize, Finder<'static>)>),
}

/// Whether `text` contains a `\r\n` sequence.
#[must_use]
pub fn contains_crlf(text: &str) -> bool {
    memchr::memmem::find(text.as_bytes(), b"\r\n").is_some()
}

/// Calls `on_crlf` with the byte offset of each `\r` immediately followed by `\n` in
/// `text`, in order.
pub fn for_each_crlf(text: &str, mut on_crlf: impl FnMut(usize)) {
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while let Some(offset) = memchr::memmem::find(&bytes[cursor..], b"\r\n") {
        let carriage_return = cursor + offset;
        on_crlf(carriage_return);
        cursor = carriage_return + 2;
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use super::{CaseMatch, CaseProbe, CaseProbeStatus, LiteralMatcher};

    #[test]
    fn case_only_starts_and_real_hits_share_one_literal_search() {
        let single = CaseProbe::new(["needle"].into_iter()).unwrap();
        let mut starts = Vec::new();
        let status = single.search(
            b"NEEDLE Needle\nNEEDLE\nNeedle",
            2,
            None,
            |word, at, kind| {
                starts.push((word, at, kind));
            },
        );
        assert_eq!(status, CaseProbeStatus::Complete);
        assert_eq!(
            starts,
            [
                (0, 0, CaseMatch::DifferentCase),
                (0, 14, CaseMatch::DifferentCase),
            ]
        );
        starts.clear();
        let many = CaseProbe::new(["ab", "a phrase", "cd"].into_iter()).unwrap();
        let mut exact_counts = [0usize; 3];
        let status = many.search(
            b"AB ab ab\nCD cd",
            2,
            Some(&mut exact_counts),
            |word, at, kind| {
                starts.push((word, at, kind));
            },
        );
        assert_eq!(status, CaseProbeStatus::Complete);
        assert_eq!(exact_counts, [2, 0, 1]);
        assert_eq!(
            starts,
            [
                (0, 0, CaseMatch::DifferentCase),
                (0, 3, CaseMatch::Exact),
                (2, 9, CaseMatch::DifferentCase),
                (2, 12, CaseMatch::Exact),
            ]
        );
    }

    #[test]
    fn single_case_probe_hands_off_on_first_exact_hit() {
        let single = CaseProbe::new(["needle"].into_iter()).unwrap();
        let mut starts = Vec::new();
        let status = single.search(b"NEEDLE\nneedle\nNeedle", 2, None, |word, at, kind| {
            starts.push((word, at, kind));
        });
        assert_eq!(status, CaseProbeStatus::NeedsFullSearch);
        assert_eq!(starts, [(0, 0, CaseMatch::DifferentCase)]);
    }

    #[test]
    fn case_probe_rejects_unicode_titlecase_but_accepts_han_with_ascii_letters() {
        assert!(CaseProbe::supports("needle"));
        assert!(CaseProbe::supports("指纹word"));
        assert!(CaseProbe::supports("foo\u{00a0}bar"));
        assert!(CaseProbe::supports("foo\u{3000}bar"));
        assert!(!CaseProbe::supports("two words"));
        assert!(!CaseProbe::supports("two\twords"));
        assert!(!CaseProbe::supports("two\nwords"));
        assert!(!CaseProbe::supports("straßeA"));
        assert!(!CaseProbe::supports("ǅa"));
        assert!(!CaseProbe::supports("12345"));
    }

    #[test]
    fn many_case_probe_counts_overlapping_exact_hits() {
        let many = CaseProbe::new(["aa", "bb"].into_iter()).unwrap();
        let mut exact_counts = [0usize; 2];
        let mut starts = Vec::new();
        let status = many.search(b"aaa\nBB bb", 4, Some(&mut exact_counts), |w, at, kind| {
            starts.push((w, at, kind));
        });
        assert_eq!(status, CaseProbeStatus::Complete);
        assert_eq!(exact_counts, [2, 1]);
        assert_eq!(
            starts,
            [
                (0, 0, CaseMatch::Exact),
                (1, 4, CaseMatch::DifferentCase),
                (1, 7, CaseMatch::Exact),
            ]
        );
    }

    fn places(text: &str, patterns: &[&str]) -> Vec<(usize, Range<usize>)> {
        let matcher = LiteralMatcher::new(patterns.iter().copied());
        let mut found = Vec::new();
        matcher.search_overlapping_until(text, text.len(), |number, place| {
            found.push((number, place));
        });
        found
    }

    fn byte_places(bytes: &[u8], patterns: &[&str]) -> Vec<(usize, Range<usize>)> {
        let matcher = LiteralMatcher::new(patterns.iter().copied());
        let mut found = Vec::new();
        matcher.search_overlapping_bytes_until(bytes, bytes.len(), |number, place| {
            found.push((number, place));
        });
        found
    }

    #[test]
    fn one_pattern_is_found_in_text_and_in_bytes() {
        assert_eq!(places("aaa", &["aa"]), [(0, 0..2), (0, 1..3)]);
        assert_eq!(byte_places(b"aaa", &["aa"]), [(0, 0..2), (0, 1..3)]);
        assert_eq!(LiteralMatcher::count_overlapping("aaa", "aa"), 2);
        assert_eq!(LiteralMatcher::count_overlapping("aaa", ""), 0);
        assert_eq!(places("a.a", &["a"]), [(0, 0..1), (0, 2..3)]);
        let text = "go pipefail; done";
        assert_eq!(
            places(text, &["pipefail"]),
            byte_places(text.as_bytes(), &["pipefail"])
        );
        assert_eq!(places("", &["pipefail"]), []);
        assert_eq!(byte_places(b"xxab\xffab", &["ab"]), [(0, 2..4), (0, 5..7)]);
        assert_eq!(byte_places(b"aab", &["ab"]), [(0, 1..3)]);
        assert_eq!(byte_places(b"za", &["ab"]), []);
        assert_eq!(byte_places(b"aaa", &["b"]), []);
        assert_eq!(byte_places(b"", &["a"]), []);
    }

    #[test]
    fn non_overlapping_and_own_end_bound_search_cleanly() {
        let matcher = LiteralMatcher::new(["aa"]);
        let mut non_overlapping = Vec::new();
        matcher.search_non_overlapping_until("aaaaa", 5, |place| non_overlapping.push(place));
        assert_eq!(non_overlapping, [0..2, 2..4]);

        let mut clipped = Vec::new();
        matcher.search_overlapping_until("aaaa", 2, |_, place| clipped.push(place));
        assert_eq!(clipped, [0..2, 1..3]);
    }

    #[test]
    fn empty_pattern_is_dropped_and_the_number_is_kept() {
        assert_eq!(places("ab", &["", "ab"]), [(1, 0..2)]);
        assert_eq!(places("ab", &[""]), []);
        assert_eq!(byte_places(b"ab", &[""]), []);
    }

    #[test]
    fn two_patterns_are_found_by_the_automaton() {
        assert_eq!(places("ab", &["ab", "b"]), [(0, 0..2), (1, 1..2)]);
        assert_eq!(byte_places(b"ab", &["ab", "b"]), [(0, 0..2), (1, 1..2)]);
    }
}
