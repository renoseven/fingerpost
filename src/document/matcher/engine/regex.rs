// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding one pattern by a regular expression: a pattern given as one, or a literal one that
//! is case-insensitive or whole-word; and such a literal one in raw bytes.

use std::ops::Range;

use bitflags::bitflags;
use regex::{Regex, RegexBuilder};
use regex_syntax::ParserBuilder;
use regex_syntax::hir::{Class, Hir, HirKind, Look};

/// Maximum bytes of a syntax-error message kept verbatim before truncating long patterns.
const MAX_SYNTAX_ERROR_BYTES: usize = 512;

bitflags! {
    /// How the patterns of one find match. The empty set is literal, case-sensitive and not
    /// limited to whole words.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct PatternFlags: u8 {
        /// The patterns are regular expressions, `-r`.
        const REGEX = 1;
        /// Case does not matter, `-i`.
        const IGNORE_CASE = 1 << 1;
        /// Only whole words count, `-w`.
        const WHOLE_WORD = 1 << 2;
    }
}

/// Escapes `literal` so it matches literally inside a regular expression.
#[must_use]
pub fn escape_regex_literal(literal: &str) -> String {
    regex::escape(literal)
}

/// Why compiling a regular expression failed, keeping `regex::Error` inside this module.
#[derive(Debug)]
pub enum RegexCompileError {
    /// The pattern has invalid regular-expression syntax (or another compile failure).
    Syntax(Box<dyn std::error::Error + Send + Sync>),
    /// The compiled automaton exceeded the regex engine's size limit.
    TooLarge(Box<dyn std::error::Error + Send + Sync>),
}

/// A truncated syntax-error wrapper used only when a huge invalid pattern would otherwise
/// echo megabytes into `Caused by:`.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
struct TruncatedSyntaxError(String);

/// The regular-expression engine of one pattern. `^` and `$` match at the start and end of
/// each line, a CRLF line ending included; `\w` and `\b` are Unicode-aware.
#[derive(Debug, Clone)]
pub struct RegexMatcher {
    regex: Regex,
    /// Upper bound in UTF-8 bytes for a match crossing a line boundary: `Some(0)` for a
    /// line-local expression, `Some(n)` for a bounded cross-line expression, `None` when
    /// the whole file is needed as one haystack.
    cross_line_bound: Option<usize>,
}

impl RegexMatcher {
    /// The engine of `pattern` as `flags` reads it: as a regular expression with
    /// `PatternFlags::REGEX`, else literally, escaped; case-insensitive with
    /// `PatternFlags::IGNORE_CASE`; with `PatternFlags::WHOLE_WORD`, only where no word
    /// character is right before it or right after it, so a run of Han characters is one
    /// word.
    ///
    /// # Errors
    ///
    /// Returns [`RegexCompileError::Syntax`] when `pattern` is not a valid regular
    /// expression, or [`RegexCompileError::TooLarge`] when it compiles to more than the
    /// engine's size limit.
    pub fn new(pattern: &str, flags: PatternFlags) -> Result<Self, RegexCompileError> {
        let (expression, cross_line_bound) = Self::prepare_expression(pattern, flags)?;
        let regex = RegexBuilder::new(&expression)
            .case_insensitive(flags.contains(PatternFlags::IGNORE_CASE))
            .multi_line(true)
            .crlf(true)
            .build()
            .map_err(|error| match error {
                regex::Error::CompiledTooBig(_) => RegexCompileError::TooLarge(Box::new(error)),
                other => Self::map_syntax_error(Box::new(other), pattern.len()),
            })?;
        Ok(Self {
            regex,
            cross_line_bound,
        })
    }

    /// Upper bound in UTF-8 bytes for a match crossing a line boundary, computed once when
    /// this matcher was built. `Some(0)` for a line-local expression; `None` when the
    /// expression needs the file as one haystack.
    #[must_use]
    pub fn cross_line_bound(&self) -> Option<usize> {
        self.cross_line_bound
    }

    /// Whether this expression can match across a line boundary (including unbounded or
    /// whole-file anchored expressions).
    #[must_use]
    pub fn can_cross_lines(&self) -> bool {
        self.cross_line_bound != Some(0)
    }

    /// Finds the first match at or after byte offset `start` in `text`.
    #[must_use]
    pub fn find_at(&self, text: &str, start: usize) -> Option<Range<usize>> {
        self.regex.find_at(text, start).map(|place| place.range())
    }

    /// Finds the pattern in `text` starting before `own_end` and gives `on_occurrence` the
    /// byte index of the first place in each line it is found in, in order. A place that
    /// starts at the end of `text` (or at/past `own_end`) is not one.
    pub fn search_first_per_line(
        &self,
        text: &str,
        own_end: usize,
        mut on_occurrence: impl FnMut(usize),
    ) {
        let limit = own_end.min(text.len());
        let mut from = 0;
        while from < limit {
            let Some(place) = self.regex.find_at(text, from) else {
                break;
            };
            let start = place.start();
            if start >= limit {
                break;
            }
            on_occurrence(start);
            let Some(line_end) = text.get(start..).and_then(|rest| rest.find('\n')) else {
                break;
            };
            from = start + line_end + 1;
        }
    }

    /// Gives `on_occurrence` the byte index where each non-overlapping place starting before
    /// `own_end` starts, in order. Empty matches advance by one byte (`start + 1`) and
    /// exclude the end of `text`, matching `regex::Regex::find_at` semantics.
    pub fn search_non_overlapping_starts(
        &self,
        text: &str,
        own_end: usize,
        mut on_occurrence: impl FnMut(usize),
    ) {
        let limit = own_end.min(text.len());
        let mut from = 0;
        while from < limit {
            let Some(place) = self.regex.find_at(text, from) else {
                break;
            };
            let start = place.start();
            if start >= limit {
                break;
            }
            on_occurrence(start);
            from = place.end().max(start + 1);
        }
    }

    /// Single-pass search for a line-local expression (`!self.can_cross_lines()`): reports
    /// the first start on each owned line to `on_first_in_line` and returns the total count
    /// of non-overlapping starts before `own_end`.
    ///
    /// Because a line-local expression cannot consume `\n`, `place.end()` stays on the same
    /// line as `start` and `place.end().max(start + 1)` never skips past the start of the
    /// next line, so one scan yields the exact same starts and counts as separate passes.
    #[must_use]
    pub fn search_line_local_with_counts(
        &self,
        text: &str,
        own_end: usize,
        mut on_first_in_line: impl FnMut(usize),
    ) -> usize {
        let limit = own_end.min(text.len());
        let mut from = 0;
        let mut next_line = 0;
        let mut count = 0;
        while from < limit {
            let Some(place) = self.regex.find_at(text, from) else {
                break;
            };
            let start = place.start();
            if start >= limit {
                break;
            }
            count += 1;
            if start >= next_line {
                on_first_in_line(start);
                next_line = text
                    .get(start..)
                    .and_then(|rest| rest.find('\n'))
                    .map_or(text.len() + 1, |line_end| start + line_end + 1);
            }
            from = place.end().max(start + 1);
        }
        count
    }

    /// Parses and validates `pattern` under `flags`, wraps whole-word expressions without
    /// leaking synthetic wrappers into user-facing syntax errors or letting `(?x)` trailing
    /// comments swallow the closing `)`, and computes the cross-line bound from the parsed
    /// HIR in one step.
    fn prepare_expression(
        pattern: &str,
        flags: PatternFlags,
    ) -> Result<(String, Option<usize>), RegexCompileError> {
        let parse = |expr: &str| {
            ParserBuilder::new()
                .case_insensitive(flags.contains(PatternFlags::IGNORE_CASE))
                .multi_line(true)
                .crlf(true)
                .build()
                .parse(expr)
                .map_err(Box::new)
        };
        if !flags.contains(PatternFlags::REGEX) {
            let expression = Self::literal_expression(pattern, flags);
            let bound = if flags.contains(PatternFlags::IGNORE_CASE) && pattern.contains('\n') {
                parse(&expression)
                    .ok()
                    .and_then(|hir| Self::hir_bound(&hir))
            } else if pattern.contains('\n') {
                Some(pattern.len())
            } else {
                Some(0)
            };
            return Ok((expression, bound));
        }
        // Validate the raw user pattern first so syntax errors never mention synthetic
        // `\b{start-half}(?:...)\b{end-half}` wrappers or accept unbalanced `a)(b`.
        let raw_hir =
            parse(pattern).map_err(|error| Self::map_syntax_error(error, pattern.len()))?;
        if !flags.contains(PatternFlags::WHOLE_WORD) {
            let bound = Self::hir_bound(&raw_hir);
            return Ok((pattern.to_owned(), bound));
        }
        let wrapped = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        if let Ok(hir) = parse(&wrapped) {
            let bound = Self::hir_bound(&hir);
            Ok((wrapped, bound))
        } else {
            // `pattern` already parsed cleanly on its own, so a syntax error after
            // wrapping means `(?x)` is active at the end with a trailing `# comment`
            // commenting out `)\b{end-half}`. Terminate the comment with `\n`.
            let terminated = format!("\\b{{start-half}}(?:{pattern}\n)\\b{{end-half}}");
            let hir =
                parse(&terminated).map_err(|error| Self::map_syntax_error(error, pattern.len()))?;
            let bound = Self::hir_bound(&hir);
            Ok((terminated, bound))
        }
    }

    /// Escaped expression for a literal pattern under `flags` (without `REGEX`).
    fn literal_expression(pattern: &str, flags: PatternFlags) -> String {
        let expression = regex::escape(pattern);
        if flags.contains(PatternFlags::WHOLE_WORD) {
            format!(r"\b{{start-half}}(?:{expression})\b{{end-half}}")
        } else {
            expression
        }
    }

    fn hir_bound(hir: &Hir) -> Option<usize> {
        let looks = hir.properties().look_set();
        if looks.contains(Look::Start) || looks.contains(Look::End) {
            return None;
        }
        if Self::can_consume_lf(hir) {
            hir.properties().maximum_len()
        } else {
            Some(0)
        }
    }

    /// Chunk boundaries always follow LF. A class (including `.` with `s` enabled)
    /// can consume it even when the pattern contains no literal newline.
    fn can_consume_lf(hir: &Hir) -> bool {
        match hir.kind() {
            HirKind::Literal(literal) => literal.0.contains(&b'\n'),
            HirKind::Class(Class::Unicode(class)) => class
                .iter()
                .any(|range| (range.start()..=range.end()).contains(&'\n')),
            HirKind::Class(Class::Bytes(class)) => class
                .iter()
                .any(|range| (range.start()..=range.end()).contains(&b'\n')),
            kind => kind.subs().iter().any(Self::can_consume_lf),
        }
    }

    fn map_syntax_error(
        error: Box<dyn std::error::Error + Send + Sync>,
        pattern_len: usize,
    ) -> RegexCompileError {
        if pattern_len <= MAX_SYNTAX_ERROR_BYTES {
            return RegexCompileError::Syntax(error);
        }
        let rendered = error.to_string();
        if rendered.len() <= MAX_SYNTAX_ERROR_BYTES {
            return RegexCompileError::Syntax(error);
        }
        let mut cut = MAX_SYNTAX_ERROR_BYTES;
        while cut > 0 && !rendered.is_char_boundary(cut) {
            cut -= 1;
        }
        let prefix = rendered.get(..cut).unwrap_or_default().trim_end();
        RegexCompileError::Syntax(Box::new(TruncatedSyntaxError(format!("{prefix}\n..."))))
    }
}

#[cfg(test)]
mod tests {
    use regex::RegexBuilder;

    use super::{PatternFlags, RegexCompileError, RegexMatcher, escape_regex_literal};

    fn collect_starts(matcher: &RegexMatcher, text: &str) -> Vec<usize> {
        let mut starts = Vec::new();
        matcher.search_non_overlapping_starts(text, text.len(), |start| starts.push(start));
        starts
    }

    #[test]
    fn cross_line_bounds_follow_the_compiled_flags_and_assertions() {
        for (pattern, bound) in [
            (r"^a.*$", Some(0)),
            (r"[^\n]+", Some(0)),
            (r"foo\x0Abar", Some(7)),
            (r"(?s:.)", Some(4)),
            (r"(?s:.*)", None),
            (r"\s+", None),
            (r"\Afirst", None),
            (r"last\z", None),
            (r"(?-m:^first)", None),
        ] {
            let matcher = RegexMatcher::new(pattern, PatternFlags::REGEX).unwrap();
            assert_eq!(matcher.cross_line_bound(), bound, "{pattern}");
        }
    }

    #[test]
    fn line_assertions_report_the_first_start_even_on_empty_lines() {
        for (pattern, expected) in [("^", [0, 5, 6]), ("$", [3, 5, 9])] {
            let matcher = RegexMatcher::new(pattern, PatternFlags::REGEX).unwrap();
            let text = "aaa\r\n\naaa\n";
            let mut starts = Vec::new();
            matcher.search_first_per_line(text, text.len(), |start| starts.push(start));
            assert_eq!(starts, expected, "{pattern}");

            let mut single_pass_starts = Vec::new();
            let single_pass_count =
                matcher.search_line_local_with_counts(text, text.len(), |start| {
                    single_pass_starts.push(start);
                });
            assert_eq!(single_pass_starts, expected, "{pattern}");
            assert_eq!(single_pass_count, collect_starts(&matcher, text).len());
        }
    }

    #[test]
    fn find_at_and_search_starts_do_not_panic_on_multibyte_zero_width() {
        for hay in ["€\n", "e\u{0301}x", "aaa"] {
            for pattern in ["^", "$", r"\b", "a*", "x?"] {
                let regex = RegexBuilder::new(pattern)
                    .multi_line(true)
                    .crlf(true)
                    .build()
                    .unwrap();
                for start in 0..=hay.len() {
                    let _ = regex.find_at(hay, start);
                }
                let matcher = RegexMatcher::new(pattern, PatternFlags::REGEX).unwrap();
                let _ = collect_starts(&matcher, hay);
            }
        }
    }

    #[test]
    fn search_non_overlapping_starts_keeps_empty_match_after_nonempty_unlike_find_iter() {
        let matcher = RegexMatcher::new("a*", PatternFlags::REGEX).unwrap();
        let starts = collect_starts(&matcher, "ab");
        assert_eq!(starts, [0, 1]);
        let regex = RegexBuilder::new("a*")
            .multi_line(true)
            .crlf(true)
            .build()
            .unwrap();
        let iterated: Vec<usize> = regex
            .find_iter("ab")
            .map(|place| place.start())
            .filter(|&start| start < 2)
            .collect();
        assert_eq!(iterated, [0]);
    }

    #[test]
    fn empty_haystack_does_not_report_a_start_at_end() {
        let matcher = RegexMatcher::new("a*", PatternFlags::REGEX).unwrap();
        assert_eq!(collect_starts(&matcher, ""), Vec::<usize>::new());
    }

    #[test]
    fn whole_word_regex_validates_raw_pattern_and_handles_trailing_x_comment() {
        let flags = PatternFlags::REGEX | PatternFlags::WHOLE_WORD;
        for invalid in ["(", ")", "a)(b"] {
            let Err(RegexCompileError::Syntax(source)) = RegexMatcher::new(invalid, flags) else {
                panic!("expected syntax error for {invalid:?}");
            };
            let message = source.to_string();
            assert!(
                !message.contains("start-half") && !message.contains("end-half"),
                "leaked wrapper in {invalid:?}: {message}"
            );
        }

        let commented = RegexMatcher::new("(?x)foo # trailing comment", flags).unwrap();
        assert_eq!(commented.find_at("a foo bar", 0), Some(2..5));
        assert_eq!(commented.find_at("a foobar", 0), None);
    }

    #[test]
    fn single_pass_matches_two_pass_and_respects_own_end() {
        let text = "aa aa\naa\r\n\naa";
        let flags = PatternFlags::IGNORE_CASE | PatternFlags::WHOLE_WORD;
        let text_matcher = RegexMatcher::new("AA", flags).unwrap();

        for own_end in [0, 3, 6, 10, text.len()] {
            let mut two_pass_lines = Vec::new();
            text_matcher.search_first_per_line(text, own_end, |s| two_pass_lines.push(s));
            let mut two_pass_count = 0;
            text_matcher.search_non_overlapping_starts(text, own_end, |_| two_pass_count += 1);

            let mut one_pass_lines = Vec::new();
            let one_pass_count = text_matcher
                .search_line_local_with_counts(text, own_end, |s| one_pass_lines.push(s));
            assert_eq!(one_pass_lines, two_pass_lines, "own_end={own_end}");
            assert_eq!(one_pass_count, two_pass_count, "own_end={own_end}");
        }
    }

    #[test]
    fn escape_regex_literal_quotes_metacharacters() {
        assert_eq!(escape_regex_literal("a.b+c?"), r"a\.b\+c\?");
    }
}
