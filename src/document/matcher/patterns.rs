// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The patterns of one find: how they match, compiled into one engine for the literal ones or
//! one regular expression each; the places found in each chunk as the scan goes; and where
//! each pattern lands once the scan is done, with the lines of its unescaped form when only
//! that is found.

pub use super::engine::{CaseMatch, CaseProbeStatus};

use std::ops::Range;

use crate::base::byte::ByteOffset;
use crate::document::chunk::ChunkText;
use crate::document::encoding::FileEncoding;
use crate::document::layout::LineNumber;

use super::MatcherError;
use super::engine::{
    self, CaseProbe, LiteralMatcher, PatternFlags, RegexCompileError, RegexMatcher,
    WRAPPABLE_WHITESPACE,
};

/// Maximum UTF-8 bytes of a single Unicode scalar value, added to a UTF-8 byte overlap bound
/// so trailing word-boundary or look-ahead assertions see one complete following character.
const UTF8_ASSERTION_MARGIN_BYTES: usize = 4;

/// A find phrase, as distinct from an edit's loose whitespace. Only runs of
/// ASCII spaces and horizontal tabs vary; intervening strings,
/// including non-ASCII whitespace such as U+3000 or NBSP, are taken literally.
#[derive(Debug, Clone, Copy)]
struct WhitespacePhrase<'a> {
    text: &'a str,
}

impl<'a> WhitespacePhrase<'a> {
    /// A phrase only needs the wrapping engine if it has a wrappable space/tab run.
    #[must_use]
    fn new(text: &'a str) -> Option<Self> {
        text.contains(WRAPPABLE_WHITESPACE).then_some(Self { text })
    }

    /// Byte length of the leading run of all-wrappable-space or all-literal characters in
    /// `text`, or `0` when `text` is empty.
    #[must_use]
    fn first_run_len(text: &str) -> usize {
        let Some(first) = text.chars().next() else {
            return 0;
        };
        let is_space = WRAPPABLE_WHITESPACE.contains(&first);
        text.find(|c: char| WRAPPABLE_WHITESPACE.contains(&c) != is_space)
            .unwrap_or(text.len())
    }

    /// Alternating literal and wrappable-space runs, including any at either edge.
    fn runs(self) -> impl Iterator<Item = &'a str> {
        let mut rest = self.text;
        std::iter::from_fn(move || {
            let end = Self::first_run_len(rest);
            if end == 0 {
                return None;
            }
            let (run, next) = rest.split_at(end);
            rest = next;
            Some(run)
        })
    }
}

/// Splits a literal span pattern or its regex match on the ASCII whitespace characters
/// that a wrappable gap can consume (`' '`, `'\t'`, `'\r'`, `'\n'`), keeping non-ASCII
/// whitespace such as U+3000 or NBSP intact inside literal words.
fn split_span_words(text: &str) -> impl Iterator<Item = &str> {
    text.split([' ', '\t', '\r', '\n'])
        .filter(|word| !word.is_empty())
}

/// What searching one chunk gave: the first occurrence of each form per owned line, and how
/// many owned occurrences each original pattern had in that chunk.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ChunkPatternMatches {
    /// First occurrence of each form on each owned line in the chunk.
    pub occurrences: Vec<PatternOccurrence>,
    /// Total owned occurrences for each original pattern (counting multiple on one line).
    pub occurrence_counts: Vec<usize>,
}

/// The patterns of one find, in order, compiled: literal, case-sensitive patterns that are
/// not limited to whole words go into one literal engine; any other way, each pattern is a
/// regular expression of its own, a literal one escaped. A literal pattern with a backslash
/// before punctuation is compiled a second time without those backslashes, into the same
/// engine, so one scan tells whether only that form is there.
///
/// The forms compiled are numbered: the patterns from 0 in order, then the unescaped forms
/// after them, in the order of their patterns.
#[derive(Debug, Clone)]
pub struct Patterns<'a> {
    /// The same numbered forms for text and byte searches.
    forms: PatternForms<'a>,
    /// How the patterns match.
    flags: PatternFlags,
    /// The engine of the forms.
    engine: Engine,
}

impl<'a> Patterns<'a> {
    /// Compiles `patterns` as `flags` says they match.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError::MissingPattern`] when `patterns` is empty,
    /// [`MatcherError::EmptyPattern`] when any pattern is empty,
    /// [`MatcherError::InvalidRegex`] when a `-r` pattern has invalid regular-expression
    /// syntax or exceeds the regex size limit, and [`MatcherError::PatternTooLarge`] when a
    /// non-regex pattern exceeds the matcher size limit.
    pub fn new(patterns: &'a [String], flags: PatternFlags) -> Result<Self, MatcherError> {
        if patterns.is_empty() {
            return Err(MatcherError::MissingPattern);
        }
        if patterns.iter().any(String::is_empty) {
            return Err(MatcherError::EmptyPattern);
        }
        let forms = PatternForms::new(patterns, flags);
        let engine = if flags.is_empty() {
            Engine::Literal(LiteralMatcher::new(
                forms.in_number_order().map(|(_, form)| form),
            ))
        } else {
            let mut matchers = Vec::with_capacity(forms.count);
            for (pattern, form) in forms.in_number_order() {
                let matcher = RegexMatcher::new(form, flags)
                    .map_err(|error| Self::compile_error(pattern, flags, error))?;
                matchers.push(matcher);
            }
            Engine::Regex(matchers)
        };
        Ok(Self {
            forms,
            flags,
            engine,
        })
    }

    /// Number of original patterns requested by the caller.
    #[must_use]
    pub fn len(&self) -> usize {
        self.forms.originals.len()
    }

    /// The patterns as they were given, in order.
    pub fn texts(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.forms.originals.iter().map(|pattern| pattern.text)
    }

    /// Whether the caller supplied regular expressions rather than literal patterns.
    #[must_use]
    pub fn uses_regex_syntax(&self) -> bool {
        self.flags.contains(PatternFlags::REGEX)
    }

    /// Whether original pattern `pattern_index` can match across a line boundary.
    #[must_use]
    pub fn pattern_can_cross_lines(&self, pattern_index: usize) -> bool {
        match &self.engine {
            Engine::Regex(matchers) => matchers
                .get(pattern_index)
                .is_some_and(RegexMatcher::can_cross_lines),
            Engine::Literal(_) => self
                .forms
                .originals
                .get(pattern_index)
                .is_some_and(|pattern| pattern.text.contains('\n')),
        }
    }

    /// How many occurrences `form` has in `line` (or in `text` starting before `own_end`),
    /// using the exact same overlapping/non-overlapping semantics as [`Self::search_with_counts`].
    #[must_use]
    pub fn count_in_line(&self, form: usize, line: &str) -> usize {
        self.count_starting_before(form, line, line.len())
    }

    /// Counts occurrences of `form` in `text` starting before `own_end` bytes, using the same
    /// engine semantics as [`Self::search_with_counts`].
    #[must_use]
    pub fn count_starting_before(&self, form: usize, text: &str, own_end: usize) -> usize {
        match &self.engine {
            Engine::Regex(matchers) => {
                let mut count = 0;
                if let Some(matcher) = matchers.get(form) {
                    matcher.search_non_overlapping_starts(text, own_end, |_| count += 1);
                }
                count
            }
            Engine::Literal(_) => self.forms.form_text(form).map_or(0, |needle| {
                if own_end >= text.len() {
                    LiteralMatcher::count_overlapping(text, needle)
                } else {
                    let matcher = LiteralMatcher::new([needle]);
                    let mut count = 0;
                    matcher.search_overlapping_until(text, own_end, |_, _| count += 1);
                    count
                }
            }),
        }
    }

    /// Bytes to read past each chunk's last newline. Reuses the UTF-8 byte upper bound
    /// computed at compile time without re-parsing HIR or multiplying UTF-8 bounds by 4.
    /// `None` requires the whole file as one search window, not one layout chunk.
    #[must_use]
    pub fn overlap_bytes(&self, encoding: FileEncoding) -> Option<usize> {
        let mut longest_utf8 = 0usize;
        let mut longest_chars = 0usize;
        match &self.engine {
            Engine::Regex(matchers) => {
                for matcher in matchers.iter().take(self.forms.originals.len()) {
                    let bound = matcher.cross_line_bound()?;
                    longest_utf8 = longest_utf8.max(bound);
                    longest_chars = longest_chars.max(bound);
                }
            }
            Engine::Literal(_) => {
                for pattern in &self.forms.originals {
                    if pattern.text.contains('\n') {
                        longest_utf8 = longest_utf8.max(pattern.text.len());
                        longest_chars = longest_chars.max(pattern.text.chars().count());
                    }
                }
            }
        }
        if longest_utf8 == 0 {
            return Some(0);
        }
        if encoding.is_utf8() {
            return longest_utf8.checked_add(UTF8_ASSERTION_MARGIN_BYTES);
        }
        longest_chars
            .checked_add(1)?
            .checked_mul(encoding.max_char_len())
    }

    /// The byte prefilter for plain case-sensitive literals, without a Unicode word boundary
    /// assertion. Returns `None` when flags are non-empty or no pattern is eligible.
    #[must_use]
    pub fn case_probe(&self) -> Option<CaseProbe<'_>> {
        if self.flags.is_empty() {
            CaseProbe::new(self.texts())
        } else {
            None
        }
    }

    /// Whether the byte case prefilter accounts for `pattern`'s exact spelling under `flags`.
    #[must_use]
    pub fn supports_case_probe(flags: PatternFlags, pattern: &str) -> bool {
        flags.is_empty() && CaseProbe::supports(pattern)
    }

    /// Maximum line endings any literal phrase in this set can cross.
    #[must_use]
    pub fn max_wraps(&self) -> usize {
        self.texts()
            .map(|text| Self::max_line_wraps(self.flags, text))
            .max()
            .unwrap_or(0)
    }

    /// Whether a literal (non-regex) pattern runs through [`Self::compile_span_matcher`]
    /// because it contains wrappable ASCII space/tab runs or a literal newline.
    #[must_use]
    pub fn uses_span_literal(pattern: &str) -> bool {
        WhitespacePhrase::new(pattern).is_some() || pattern.contains('\n')
    }

    /// Whether any pattern still needs the full search after a case probe.
    #[must_use]
    pub fn has_unprobed_forms(&self) -> bool {
        self.texts().any(|pattern| {
            pattern.contains('\\')
                || (!Self::uses_span_literal(pattern)
                    && !Self::supports_case_probe(self.flags, pattern))
        })
    }

    /// Whether start occurrences still need a full search after spans.
    #[must_use]
    pub fn needs_start_search(&self, needs_spans: bool) -> bool {
        !needs_spans
            || (!self.uses_regex_syntax()
                && self
                    .texts()
                    .any(|text| !Self::uses_span_literal(text) || text.contains('\\')))
    }

    /// Maximum number of line endings a literal phrase can cross (one per wrappable
    /// space/tab run, plus any literal newlines in the phrase). Regular expressions have
    /// their own overlap calculation and return `0`.
    #[must_use]
    pub fn max_line_wraps(flags: PatternFlags, pattern: &str) -> usize {
        if flags.contains(PatternFlags::REGEX) {
            return 0;
        }
        WhitespacePhrase::new(pattern).map_or(0, |phrase| {
            phrase
                .runs()
                .filter(|run| run.starts_with(WRAPPABLE_WHITESPACE))
                .count()
                + pattern.matches('\n').count()
        })
    }

    /// Builds a matcher that reports both ends of each match for original pattern
    /// `pattern_index`. For regular expressions this borrows the already-compiled
    /// [`RegexMatcher`] from `self` without recompiling or re-parsing HIR. An ordinary
    /// single-line literal without wrappable spaces or tabs stays with the substring finder
    /// and returns `Ok(None)`. A wrappable phrase or literal multiline pattern admits case
    /// variants in the same search so the caller can set them aside as suggestions without
    /// searching the document a second time.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError::PatternTooLarge`] when a literal whitespace phrase exceeds the
    /// engine's size limit, or [`MatcherError::InvalidRegex`] on any other compile error.
    pub fn compile_span_matcher(
        &self,
        pattern_index: usize,
    ) -> Result<Option<SpanMatcher<'_>>, MatcherError> {
        let Some(original) = self.forms.originals.get(pattern_index) else {
            return Ok(None);
        };
        let pattern = original.text;
        if self.uses_regex_syntax() {
            let Engine::Regex(matchers) = &self.engine else {
                return Ok(None);
            };
            let Some(matcher) = matchers.get(pattern_index) else {
                return Ok(None);
            };
            return Ok(Some(SpanMatcher {
                matcher: SpanRegex::Borrowed(matcher),
                kind: SpanMatcherKind::Regex {
                    can_cross_lines: matcher.can_cross_lines(),
                },
            }));
        }
        let expression = if let Some(phrase) = WhitespacePhrase::new(pattern) {
            let mut expression = String::new();
            for run in phrase.runs() {
                if run.starts_with(WRAPPABLE_WHITESPACE) {
                    expression.push_str(r"(?:[ \t]+|[ \t]*\r?\n[ \t]*)");
                } else {
                    expression.push_str(&engine::escape_regex_literal(run));
                }
            }
            expression
        } else if pattern.contains('\n') {
            engine::escape_regex_literal(pattern)
        } else {
            return Ok(None);
        };
        let matcher = RegexMatcher::new(
            &expression,
            self.flags | PatternFlags::REGEX | PatternFlags::IGNORE_CASE,
        )
        .map_err(|error| Self::compile_error(pattern, self.flags, error))?;
        Ok(Some(SpanMatcher {
            matcher: SpanRegex::Owned(matcher),
            kind: SpanMatcherKind::Phrase {
                words: split_span_words(pattern).collect(),
                check_case: !self.flags.contains(PatternFlags::IGNORE_CASE),
            },
        }))
    }

    /// The first occurrence of each form on each owned line, and how many owned occurrences
    /// each original pattern has. Two occurrences on one line count twice here and once as a
    /// hit line.
    #[must_use]
    pub fn search_with_counts(&self, chunk_text: &ChunkText<'_>) -> ChunkPatternMatches {
        let text = chunk_text.as_str();
        let own = chunk_text.chunk().own_text_len();
        let original_count = self.forms.originals.len();
        let mut first = FirstPerLine::new(own, self.forms.count);
        let mut occurrences = Vec::new();
        let mut occurrence_counts = vec![0; original_count];
        match &self.engine {
            Engine::Literal(literal) => {
                literal.search_overlapping_until(text, own, |form, place| {
                    let start = place.start;
                    if let Some(count) = occurrence_counts.get_mut(form) {
                        *count += 1;
                    }
                    if !first.accept_literal(form, start, || {
                        text.get(start..)
                            .and_then(|rest| rest.find('\n'))
                            .map_or(text.len() + 1, |index| start + index + 1)
                    }) {
                        return;
                    }
                    occurrences.push(PatternOccurrence {
                        form,
                        line_lookup_offset: chunk_text.offset_for_line_lookup(start),
                    });
                });
            }
            Engine::Regex(matchers) => {
                for (form, matcher) in matchers.iter().enumerate() {
                    if let Some(slot) = occurrence_counts.get_mut(form) {
                        if matcher.can_cross_lines() {
                            matcher.search_non_overlapping_starts(text, own, |_| *slot += 1);
                            matcher.search_first_per_line(text, own, |start| {
                                occurrences.push(PatternOccurrence {
                                    form,
                                    line_lookup_offset: chunk_text.offset_for_line_lookup(start),
                                });
                            });
                        } else {
                            *slot = matcher.search_line_local_with_counts(text, own, |start| {
                                occurrences.push(PatternOccurrence {
                                    form,
                                    line_lookup_offset: chunk_text.offset_for_line_lookup(start),
                                });
                            });
                        }
                    } else {
                        matcher.search_first_per_line(text, own, |start| {
                            occurrences.push(PatternOccurrence {
                                form,
                                line_lookup_offset: chunk_text.offset_for_line_lookup(start),
                            });
                        });
                    }
                }
            }
        }
        ChunkPatternMatches {
            occurrences,
            occurrence_counts,
        }
    }

    /// How many owned places each original pattern has whose start is at or after `first`.
    /// A decoding prefix before a section is not counted.
    #[must_use]
    pub fn count_starts_at_or_after(
        &self,
        chunk_text: &ChunkText<'_>,
        first: ByteOffset,
    ) -> Vec<usize> {
        let text = chunk_text.as_str();
        let own = chunk_text.chunk().own_text_len();
        let original_count = self.forms.originals.len();
        let mut occurrence_counts = vec![0; original_count];
        match &self.engine {
            Engine::Literal(literal) => {
                literal.search_overlapping_until(text, own, |form, place| {
                    if chunk_text.offset_for_line_lookup(place.start) < first {
                        return;
                    }
                    if let Some(count) = occurrence_counts.get_mut(form) {
                        *count += 1;
                    }
                });
            }
            Engine::Regex(matchers) => {
                for (form, matcher) in matchers.iter().enumerate() {
                    let Some(slot) = occurrence_counts.get_mut(form) else {
                        continue;
                    };
                    matcher.search_non_overlapping_starts(text, own, |start| {
                        if chunk_text.offset_for_line_lookup(start) >= first {
                            *slot += 1;
                        }
                    });
                }
            }
        }
        occurrence_counts
    }

    /// Where each pattern lands, by index, from what the chunks found, sorted and a place
    /// found twice where chunks overlap counted once, with `occurrence_counts` giving the
    /// total owned occurrences of each original pattern.
    #[must_use]
    pub fn resolve_with_counts(
        &self,
        mut occurrences: Vec<PatternOccurrence>,
        occurrence_counts: &[usize],
        mut line_of: impl FnMut(ByteOffset) -> Option<LineNumber>,
    ) -> Vec<PatternMatch> {
        occurrences
            .sort_unstable_by_key(|occurrence| (occurrence.form, occurrence.line_lookup_offset));
        occurrences.dedup();
        let occurrences_for_form = |form: usize| {
            let start = occurrences.partition_point(|occurrence| occurrence.form < form);
            let end = occurrences.partition_point(|occurrence| occurrence.form <= form);
            occurrences.get(start..end).unwrap_or_default()
        };
        let mut distinct_lines = |found: &[PatternOccurrence]| {
            let mut lines = Vec::with_capacity(found.len());
            lines.extend(
                found
                    .iter()
                    .filter_map(|occurrence| line_of(occurrence.line_lookup_offset)),
            );
            lines.dedup();
            lines
        };
        self.forms
            .originals
            .iter()
            .enumerate()
            .map(|(form, pattern)| {
                let found = occurrences_for_form(form);
                if !found.is_empty() {
                    let lines = distinct_lines(found);
                    return PatternMatch::Found {
                        occurrence_count: occurrence_counts
                            .get(form)
                            .copied()
                            .unwrap_or(lines.len()),
                        lines,
                    };
                }
                if let Some(found) = pattern
                    .unescaped
                    .as_ref()
                    .map(|unescaped| occurrences_for_form(unescaped.form_index))
                    .filter(|found| !found.is_empty())
                {
                    return PatternMatch::Unescaped {
                        lines: distinct_lines(found),
                    };
                }
                PatternMatch::NotFound
            })
            .collect()
    }

    fn compile_error(pattern: &str, flags: PatternFlags, error: RegexCompileError) -> MatcherError {
        match error {
            RegexCompileError::TooLarge(_) if !flags.contains(PatternFlags::REGEX) => {
                MatcherError::PatternTooLarge {
                    pattern: pattern.to_owned(),
                }
            }
            RegexCompileError::TooLarge(source) | RegexCompileError::Syntax(source) => {
                MatcherError::InvalidRegex {
                    pattern: pattern.to_owned(),
                    source,
                }
            }
        }
    }
}

/// The engine of the forms of a find: one literal engine for all of them, or a regular
/// expression for each. The literal engine keeps its finder inline, so this variant is large;
/// boxing the matcher would allocate on every literal find.
#[cfg_attr(
    target_arch = "x86_64",
    expect(
        clippy::large_enum_variant,
        reason = "boxing the literal engine would allocate on a find of a single literal"
    )
)]
#[derive(Debug, Clone)]
enum Engine {
    /// One literal engine for every form, numbered as the forms are.
    Literal(LiteralMatcher),
    /// A regular-expression engine for each form, in the order of the forms.
    Regex(Vec<RegexMatcher>),
}

/// Original forms occupy the first indices. Each derived form belongs to its original,
/// even when another pattern has the same spelling.
#[derive(Debug, Clone)]
struct PatternForms<'a> {
    originals: Vec<OriginalPattern<'a>>,
    count: usize,
}

impl<'a> PatternForms<'a> {
    /// Assigns the unescaped forms consecutive indices after all originals.
    fn new(patterns: &'a [String], flags: PatternFlags) -> Self {
        let mut count = patterns.len();
        let mut originals = Vec::with_capacity(count);
        for pattern in patterns {
            let unescaped = if flags.contains(PatternFlags::REGEX) {
                None
            } else {
                Self::unescape(pattern).map(|text| {
                    let form_index = count;
                    count += 1;
                    UnescapedForm { form_index, text }
                })
            };
            originals.push(OriginalPattern {
                text: pattern.as_str(),
                unescaped,
            });
        }
        Self { originals, count }
    }

    /// Returns the compiled spelling for any form index (original or unescaped fallback).
    fn form_text(&self, form: usize) -> Option<&str> {
        if let Some(original) = self.originals.get(form) {
            return Some(original.text);
        }
        self.originals
            .iter()
            .filter_map(|pattern| pattern.unescaped.as_ref())
            .find(|unescaped| unescaped.form_index == form)
            .map(|unescaped| unescaped.text.as_str())
    }

    /// Each spelling to compile, paired with the original to report on a compile error.
    fn in_number_order(&self) -> impl Iterator<Item = (&str, &str)> {
        let originals = self.originals.iter().map(|pattern| {
            let text = pattern.text;
            (text, text)
        });
        let unescaped = self
            .originals
            .iter()
            .filter_map(|pattern| Some((pattern.text, pattern.unescaped.as_ref()?.text.as_str())));
        originals.chain(unescaped)
    }

    /// `pattern` without each backslash that comes before a punctuation character, a
    /// character that is not a letter, a digit, `_` or whitespace; `None` when there is no
    /// such backslash. The backslashes are taken from the start: `\\` leaves one.
    fn unescape(pattern: &str) -> Option<String> {
        if !pattern.contains('\\') {
            return None;
        }
        let mut unescaped = String::with_capacity(pattern.len());
        let mut chars = pattern.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\'
                && let Some(&next) = chars.peek()
                && !(next.is_alphanumeric() || next == '_' || next.is_whitespace())
            {
                unescaped.push(next);
                chars.next();
            } else {
                unescaped.push(c);
            }
        }
        (unescaped.len() < pattern.len()).then_some(unescaped)
    }
}

/// One requested pattern and its optional fallback.
#[derive(Debug, Clone)]
struct OriginalPattern<'a> {
    text: &'a str,
    unescaped: Option<UnescapedForm>,
}

/// The fallback's index in both engines and the spelling compiled at that index.
#[derive(Debug, Clone)]
struct UnescapedForm {
    form_index: usize,
    text: String,
}

/// A chunk owns starts before its overlap. Only literal engines report multiple
/// starts of the same form on a line; allocate the cursors on the first such search hit.
struct FirstPerLine {
    own: usize,
    form_count: usize,
    line_ends: Vec<usize>,
}

impl FirstPerLine {
    /// Starts a chunk without allocating any per-form state.
    fn new(own: usize, form_count: usize) -> Self {
        Self {
            own,
            form_count,
            line_ends: Vec::new(),
        }
    }

    /// Takes the first owned start of `form` on each line, in search order.
    fn accept_literal(
        &mut self,
        form: usize,
        start: usize,
        next_line: impl FnOnce() -> usize,
    ) -> bool {
        if start >= self.own {
            return false;
        }
        if self.line_ends.is_empty() {
            self.line_ends.resize(self.form_count, 0);
        }
        let Some(line_end) = self.line_ends.get_mut(form) else {
            return false;
        };
        if start < *line_end {
            return false;
        }
        *line_end = next_line();
        true
    }
}

/// Backing regex for a [`SpanMatcher`]: borrowed from [`Patterns`] for `-r` patterns to avoid
/// recompiling, or owned for a compiled whitespace phrase.
#[derive(Debug)]
enum SpanRegex<'a> {
    Borrowed(&'a RegexMatcher),
    Owned(RegexMatcher),
}

impl SpanRegex<'_> {
    fn as_matcher(&self) -> &RegexMatcher {
        match self {
            Self::Borrowed(matcher) => matcher,
            Self::Owned(matcher) => matcher,
        }
    }
}

/// Mutually exclusive modes of a [`SpanMatcher`].
#[derive(Debug)]
enum SpanMatcherKind<'a> {
    /// A regular expression; skips to the next line after an inline hit when it cannot cross
    /// line endings.
    Regex { can_cross_lines: bool },
    /// A literal whitespace phrase whose words were split once at construction.
    Phrase {
        words: Vec<&'a str>,
        check_case: bool,
    },
}

/// A pattern that can cover more than its starting line. For a literal phrase,
/// compares the matched words before admitting them as an exact hit.
#[derive(Debug)]
pub struct SpanMatcher<'a> {
    matcher: SpanRegex<'a>,
    kind: SpanMatcherKind<'a>,
}

impl SpanMatcher<'_> {
    /// Preserve a later wrapped hit on a line with an inline hit. Start
    /// again at the next line even if a regex consumed some of that line.
    /// Overlapping phrases matter: in `Ab ab ab` the first `ab ab` is only
    /// a case variant, but the second is an actual hit.
    pub fn search(
        &self,
        text: &str,
        own: usize,
        mut on_occurrence: impl FnMut(Range<usize>, CaseMatch),
    ) {
        let engine = self.matcher.as_matcher();
        let mut from = 0;
        let mut next_line = 0;
        let mut inline = false;
        let mut suggestion = false;
        while from < own {
            let Some(place) = engine.find_at(text, from) else {
                break;
            };
            let start = place.start;
            if start >= own {
                break;
            }
            if start >= next_line {
                next_line = text
                    .get(start..)
                    .and_then(|rest| rest.find('\n'))
                    .map_or(own, |offset| start + offset + 1);
                inline = false;
                suggestion = false;
            }
            let matched = text.get(place.clone()).unwrap_or_default();
            let case_match = match &self.kind {
                SpanMatcherKind::Regex { .. } => CaseMatch::Exact,
                SpanMatcherKind::Phrase { words, check_case } => {
                    if *check_case && !split_span_words(matched).eq(words.iter().copied()) {
                        CaseMatch::DifferentCase
                    } else {
                        CaseMatch::Exact
                    }
                }
            };
            let seen = match case_match {
                CaseMatch::DifferentCase => &mut suggestion,
                CaseMatch::Exact => &mut inline,
            };
            if place.end > next_line {
                on_occurrence(place.clone(), case_match);
            } else if !*seen {
                on_occurrence(place.clone(), case_match);
                *seen = true;
            }
            from = match &self.kind {
                SpanMatcherKind::Regex { can_cross_lines } if !*can_cross_lines && inline => {
                    next_line
                }
                SpanMatcherKind::Regex { .. } if place.is_empty() => {
                    start
                        + text
                            .get(start..)
                            .and_then(|rest| rest.chars().next())
                            .map_or(1, char::len_utf8)
                }
                SpanMatcherKind::Regex { .. } => place.end.min(next_line),
                SpanMatcherKind::Phrase { .. } if place.is_empty() => {
                    start
                        + text
                            .get(start..)
                            .and_then(|rest| rest.chars().next())
                            .map_or(1, char::len_utf8)
                }
                SpanMatcherKind::Phrase { .. } => {
                    // No other first word can start inside the first complete
                    // word. Skip the first run, not the whole phrase.
                    let run_len = WhitespacePhrase::first_run_len(matched).max(1);
                    (start + run_len).min(next_line)
                }
            };
        }
    }
}

/// A place a pattern was found: the index of the form found, the pattern's or, past the
/// patterns, an unescaped form's, and a file offset on its line. It has no line number:
/// [`Patterns::resolve_with_counts`] works lines out with the lookup it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PatternOccurrence {
    form: usize,
    line_lookup_offset: ByteOffset,
}

impl PatternOccurrence {
    /// A place of form `form` whose line is told by `line_lookup_offset`.
    #[must_use]
    pub fn new(form: usize, line_lookup_offset: ByteOffset) -> Self {
        Self {
            form,
            line_lookup_offset,
        }
    }

    /// A file offset on the place's line, for telling that line: where the place starts in
    /// valid UTF-8, and where its line starts in text that was decoded.
    #[must_use]
    pub fn line_lookup_offset(self) -> ByteOffset {
        self.line_lookup_offset
    }
}

/// Where one pattern lands.
#[derive(Debug, Clone)]
pub enum PatternMatch {
    /// The pattern is found on these lines, in order, each once, and in `occurrence_count`
    /// places.
    Found {
        /// The lines the pattern is found on, in order, each once.
        lines: Vec<LineNumber>,
        /// How many occurrences the pattern has, counting two on one line twice.
        occurrence_count: usize,
    },
    /// The pattern is found nowhere.
    NotFound,
    /// The literal pattern is found nowhere, but its form without the backslashes before
    /// punctuation is.
    Unescaped {
        /// The lines that form is found in, in order.
        lines: Vec<LineNumber>,
    },
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkText};
    use crate::document::encoding::FileEncoding;
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, ScanPlan, ScanScratchPool,
    };
    use crate::document::matcher::MatcherError;
    use crate::document::matcher::patterns::{
        CaseMatch, ChunkPatternMatches, PatternFlags, PatternMatch, Patterns, WhitespacePhrase,
    };

    const FILE: &str = "\
a.b\n\
axb\n\
Hello\n\
ctrlword\n\
ctrl\n\
ctrl-r\n\
";

    fn scan<T, F>(text: &str, search: &F) -> (Layout, Vec<T>)
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        scan_bytes(text.as_bytes(), "utf-8", search)
    }

    /// The layout of `bytes` read in `encoding`, and what `search` finds in each chunk.
    fn scan_bytes<T, F>(bytes: &[u8], encoding: &str, search: &F) -> (Layout, Vec<T>)
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("words.txt");
        std::fs::write(&path, bytes).unwrap();
        let encoding = FileEncoding::from_str(encoding).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(encoding)).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let scanned = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(options, 0, search)
            .unwrap();
        (scanned.layout, scanned.findings)
    }

    fn join_findings(findings: Vec<ChunkPatternMatches>) -> ChunkPatternMatches {
        let mut occurrences = Vec::new();
        let mut occurrence_counts = Vec::new();
        for mut chunk in findings {
            occurrences.append(&mut chunk.occurrences);
            if occurrence_counts.len() < chunk.occurrence_counts.len() {
                occurrence_counts.resize(chunk.occurrence_counts.len(), 0);
            }
            for (sum, count) in occurrence_counts.iter_mut().zip(chunk.occurrence_counts) {
                *sum += count;
            }
        }
        ChunkPatternMatches {
            occurrences,
            occurrence_counts,
        }
    }

    /// Where each of `patterns` lands on `layout`, from `found`.
    fn resolve(
        patterns: &Patterns<'_>,
        layout: &Layout,
        found: ChunkPatternMatches,
    ) -> Vec<PatternMatch> {
        patterns.resolve_with_counts(found.occurrences, &found.occurrence_counts, |offset| {
            layout.line_index().line_number(offset)
        })
    }

    fn with_match(pattern: &str, flags: PatternFlags, check: impl FnOnce(PatternMatch)) {
        let raw = [pattern.to_owned()];
        let patterns = Patterns::new(&raw, flags).unwrap();
        let (layout, findings) = scan(FILE, &|chunk| patterns.search_with_counts(chunk));
        let mut matches = resolve(&patterns, &layout, join_findings(findings));
        assert_eq!(matches.len(), 1);
        check(matches.pop().unwrap());
    }

    fn found_lines(matched: &PatternMatch) -> Vec<u32> {
        let PatternMatch::Found { lines, .. } = matched else {
            panic!("expected lines, got {matched:?}");
        };
        lines.iter().map(|line| line.as_u32()).collect()
    }

    #[test]
    fn place_is_at_its_word_in_utf8_and_at_its_line_start_in_decoded_text() {
        // In UTF-8 `word` starts at bytes 9 and 21; in UTF-16LE line 2 starts at byte 20.
        let text = "x €— word\nsecond word\n";
        let raw = ["word".to_owned()];
        let patterns = Patterns::new(&raw, PatternFlags::empty()).unwrap();
        let places = |bytes: &[u8], encoding: &str| {
            let (layout, findings) =
                scan_bytes(bytes, encoding, &|chunk| patterns.search_with_counts(chunk));
            let joined = join_findings(findings);
            let mut offsets: Vec<u64> = joined
                .occurrences
                .iter()
                .map(|occurrence| occurrence.line_lookup_offset().as_u64())
                .collect();
            offsets.sort_unstable();
            let matched = resolve(&patterns, &layout, joined).pop().unwrap();
            (offsets, found_lines(&matched))
        };
        assert_eq!(places(text.as_bytes(), "utf-8"), (vec![9, 21], vec![1, 2]));
        let utf16: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(places(&utf16, "utf-16le"), (vec![0, 20], vec![1, 2]));
    }

    #[test]
    fn search_with_counts_counts_two_ascii_patterns_on_one_line() {
        let raw = ["aa".to_owned(), "bb".to_owned()];
        let patterns = Patterns::new(&raw, PatternFlags::empty()).unwrap();
        let (_, findings) = scan("aa aa\nbb bb\n", &|chunk| {
            patterns.search_with_counts(chunk)
        });
        let joined = join_findings(findings);
        assert_eq!(joined.occurrence_counts, [2, 2]);
    }

    #[test]
    fn count_in_line_matches_overlapping_search_semantics_and_handles_unescaped_forms() {
        let raw_literal = ["aa".to_owned(), r"a\.b".to_owned()];
        let literal = Patterns::new(&raw_literal, PatternFlags::empty()).unwrap();
        assert_eq!(literal.count_in_line(0, "aaa"), 2);
        assert_eq!(literal.count_in_line(1, "a.b"), 0);
        // Form index 2 is the unescaped fallback `a.b` of pattern 1.
        assert_eq!(literal.count_in_line(2, "a.b a.b"), 2);

        let raw_regex = ["aa".to_owned()];
        let regex = Patterns::new(&raw_regex, PatternFlags::REGEX).unwrap();
        assert_eq!(regex.count_in_line(0, "aaa"), 1);
    }

    #[test]
    fn span_matcher_handles_wrapped_phrases_overlapping_case_variants_and_regex() {
        let raw_phrase = ["ab ab".to_owned()];
        let phrase = Patterns::new(&raw_phrase, PatternFlags::empty()).unwrap();
        assert_eq!(Patterns::max_line_wraps(PatternFlags::empty(), "ab ab"), 1);
        assert_eq!(Patterns::max_line_wraps(PatternFlags::REGEX, "ab ab"), 0);
        let matcher = phrase.compile_span_matcher(0).unwrap().unwrap();
        let mut hits = Vec::new();
        matcher.search("Ab ab ab\nab\nab\n", 15, |range, kind| {
            hits.push((range, kind));
        });
        assert_eq!(
            hits,
            [
                (0..5, CaseMatch::DifferentCase),
                (3..8, CaseMatch::Exact),
                (6..11, CaseMatch::Exact),
                (9..14, CaseMatch::Exact),
            ]
        );

        let raw_plain = ["word".to_owned()];
        let plain_word = Patterns::new(&raw_plain, PatternFlags::empty()).unwrap();
        assert!(plain_word.compile_span_matcher(0).unwrap().is_none());
        assert!(plain_word.case_probe().is_some());
        assert!(Patterns::supports_case_probe(PatternFlags::empty(), "word"));
        assert!(!Patterns::supports_case_probe(
            PatternFlags::IGNORE_CASE,
            "word"
        ));

        let raw_regex = [r"foo\nbar".to_owned()];
        let regex = Patterns::new(&raw_regex, PatternFlags::REGEX).unwrap();
        let span = regex.compile_span_matcher(0).unwrap().unwrap();
        let mut regex_hits = Vec::new();
        span.search("foo\nbar\nfoo\nbar\n", 16, |range, kind| {
            regex_hits.push((range, kind));
        });
        assert_eq!(
            regex_hits,
            [(0..7, CaseMatch::Exact), (8..15, CaseMatch::Exact)]
        );
    }

    #[test]
    fn whitespace_phrase_splits_alternating_runs() {
        let phrase = WhitespacePhrase::new("  a\t b ").unwrap();
        let runs: Vec<&str> = phrase.runs().collect();
        assert_eq!(runs, ["  ", "a", "\t ", "b", " "]);
        assert!(WhitespacePhrase::new("nowhitespace").is_none());
    }

    #[test]
    fn non_ascii_whitespace_stays_literal_and_does_not_wrap() {
        for pattern in ["chapter\u{3000}intro", "foo\u{00a0}bar", "a\x0bb", "a\x0cb"] {
            assert!(WhitespacePhrase::new(pattern).is_none(), "{pattern:?}");
            assert_eq!(
                Patterns::max_line_wraps(PatternFlags::empty(), pattern),
                0,
                "{pattern:?}"
            );
            let raw = [pattern.to_owned()];
            let compiled = Patterns::new(&raw, PatternFlags::empty()).unwrap();
            assert!(
                compiled.compile_span_matcher(0).unwrap().is_none(),
                "{pattern:?}"
            );
        }

        let mixed = WhitespacePhrase::new("chapter\u{3000}intro next").unwrap();
        assert_eq!(
            mixed.runs().collect::<Vec<_>>(),
            ["chapter\u{3000}intro", " ", "next"]
        );
        assert_eq!(
            Patterns::max_line_wraps(PatternFlags::empty(), "chapter\u{3000}intro next"),
            1
        );

        let raw = ["foo\u{00a0}bar baz".to_owned()];
        let patterns = Patterns::new(&raw, PatternFlags::empty()).unwrap();
        let matcher = patterns.compile_span_matcher(0).unwrap().unwrap();
        let text = "FOO\u{00a0}BAR\nbaz\nfoo\u{00a0}bar\nbaz\nfoo bar\nbaz\n";
        let mut hits = Vec::new();
        matcher.search(text, text.len(), |range, kind| {
            hits.push((&text[range], kind));
        });
        assert_eq!(
            hits,
            [
                ("FOO\u{00a0}BAR\nbaz", CaseMatch::DifferentCase),
                ("foo\u{00a0}bar\nbaz", CaseMatch::Exact),
            ]
        );
    }

    #[test]
    fn oversized_non_regex_phrase_returns_pattern_too_large_without_mentioning_regex() {
        // A ~200 KiB multi-word phrase exceeds regex's 10 MiB compiled size limit.
        let huge_phrase = "alpha ".repeat(35_000);
        let patterns =
            Patterns::new(std::slice::from_ref(&huge_phrase), PatternFlags::empty()).unwrap();
        let error = patterns.compile_span_matcher(0).unwrap_err();
        assert!(
            matches!(error, MatcherError::PatternTooLarge { .. }),
            "{error:?}"
        );
        let rendered = error.to_string();
        assert!(!rendered.contains("regex"), "{rendered}");
        assert!(rendered.len() < 300, "{rendered}");
    }

    #[test]
    fn literal_dot_is_not_any_character() {
        with_match(".", PatternFlags::empty(), |matched| {
            assert_eq!(found_lines(&matched), [1]);
        });
    }

    #[test]
    fn regex_dot_is_any_character() {
        with_match(".", PatternFlags::REGEX, |matched| {
            assert_eq!(found_lines(&matched), [1, 2, 3, 4, 5, 6]);
        });
    }

    #[test]
    fn ignore_case_matches_letters_across_case_differences() {
        with_match("hello", PatternFlags::empty(), |matched| {
            assert!(matches!(matched, PatternMatch::NotFound));
        });
        with_match("hello", PatternFlags::IGNORE_CASE, |matched| {
            assert_eq!(found_lines(&matched), [3]);
        });
    }

    #[test]
    fn whole_word_does_not_match_inside_a_longer_word() {
        with_match("ctrl", PatternFlags::empty(), |matched| {
            assert_eq!(found_lines(&matched), [4, 5, 6]);
        });
        with_match("ctrl", PatternFlags::WHOLE_WORD, |matched| {
            assert_eq!(found_lines(&matched), [5, 6]);
        });
    }

    #[test]
    fn escaped_literal_that_is_absent_is_unescaped() {
        with_match("ctrl\\-r", PatternFlags::empty(), |matched| {
            let PatternMatch::Unescaped { lines } = matched else {
                panic!("expected the unescaped form, got {matched:?}");
            };
            let numbers: Vec<u32> = lines.iter().map(|line| line.as_u32()).collect();
            assert_eq!(numbers, [6]);
        });
    }

    #[test]
    fn forms_keep_their_numbers_and_prefer_the_original() {
        let texts = [r"a\.b", "a.b", r"ctrl\-r", "missing"].map(str::to_owned);
        for flags in [
            PatternFlags::empty(),
            PatternFlags::IGNORE_CASE | PatternFlags::WHOLE_WORD,
        ] {
            let patterns = Patterns::new(&texts, flags).unwrap();
            assert!(!patterns.uses_regex_syntax());
            let (layout, findings) = scan("a.b a.b\na\\.b\nctrl-r\n", &|chunk| {
                patterns.search_with_counts(chunk)
            });
            let joined = join_findings(findings);
            assert_eq!(joined.occurrence_counts.len(), texts.len());
            let mut forms: Vec<_> = joined.occurrences.iter().map(|hit| hit.form).collect();
            forms.sort_unstable();
            assert_eq!(forms, [0, 1, 4, 5]);
            let matches = resolve(&patterns, &layout, joined);
            let [
                original,
                literal,
                PatternMatch::Unescaped { lines },
                PatternMatch::NotFound,
            ] = matches.as_slice()
            else {
                panic!("unexpected forms: {matches:?}");
            };
            assert_eq!(found_lines(original), [2]);
            assert_eq!(found_lines(literal), [1]);
            assert_eq!(
                lines.iter().map(|line| line.as_u32()).collect::<Vec<_>>(),
                [3]
            );
        }
    }

    #[test]
    fn overlapping_occurrences_give_only_the_first_start_per_line() {
        let raw = ["aa".to_owned()];
        let patterns = Patterns::new(&raw, PatternFlags::empty()).unwrap();
        let (_, findings) = scan("aaa\naaaa\n", &|chunk| patterns.search_with_counts(chunk));
        let joined = join_findings(findings);
        assert_eq!(joined.occurrence_counts, [5]);
        let offsets: Vec<_> = joined
            .occurrences
            .into_iter()
            .map(|hit| hit.line_lookup_offset().as_u64())
            .collect();
        assert_eq!(offsets, [0, 4]);
    }

    #[test]
    fn empty_pattern_list_reports_missing_pattern() {
        let error = Patterns::new(&[], PatternFlags::empty()).unwrap_err();
        assert_eq!(error.to_string(), "no pattern provided");
    }

    #[test]
    fn empty_pattern_string_reports_empty_pattern() {
        let patterns = [String::new()];
        let error = Patterns::new(&patterns, PatternFlags::empty()).unwrap_err();
        assert_eq!(error.to_string(), "pattern cannot be empty");
    }

    #[test]
    fn invalid_regex_reports_the_pattern_and_the_source() {
        let raw = ["(".to_owned()];
        let error = Patterns::new(&raw, PatternFlags::REGEX).unwrap_err();
        assert_eq!(error.to_string(), "invalid regex pattern '('");
        let source = std::error::Error::source(&error).unwrap();
        assert_ne!(source.to_string(), "");
    }

    #[test]
    fn multiline_ignore_case_literal_overlap_covers_unicode_case_expansion_without_4x_utf8_bloat() {
        let utf8 = FileEncoding::from_str("utf-8").unwrap();
        let utf16 = FileEncoding::from_str("utf-16le").unwrap();
        let utf16_max_char = utf16.max_char_len();

        let raw_sharp_s = ["ß\na".to_owned()];
        let sharp_s = Patterns::new(&raw_sharp_s, PatternFlags::IGNORE_CASE).unwrap();
        // "ß\na" matches "ẞ\na" (3+1+1 = 5 UTF-8 bytes) plus 4-byte assertion margin = 9 bytes
        // in UTF-8 (instead of (5+1)*4 = 24 under the old 4x multiplier).
        assert_eq!(sharp_s.overlap_bytes(utf8), Some(9));
        assert!(sharp_s.overlap_bytes(utf16).unwrap() >= 5 * utf16_max_char);

        let raw_ligature = ["\u{FB03}\na".to_owned()];
        let ligature = Patterns::new(&raw_ligature, PatternFlags::IGNORE_CASE).unwrap();
        // "ﬃ\na" matches "ffi\na" (5 UTF-8 bytes) plus 4-byte assertion margin = 9 bytes in UTF-8.
        assert_eq!(ligature.overlap_bytes(utf8), Some(9));
        assert!(ligature.overlap_bytes(utf16).unwrap() >= 6 * utf16_max_char);

        let raw_cross = [r"foo\nbar".to_owned()];
        let cross_regex = Patterns::new(&raw_cross, PatternFlags::REGEX).unwrap();
        // 7 UTF-8 bytes + 4-byte margin = 11 (not (7+1)*4 = 32).
        assert_eq!(cross_regex.overlap_bytes(utf8), Some(11));
    }

    #[test]
    fn cross_line_iso_2022_jp_overlap_leaves_room_for_an_escape_before_each_character() {
        let iso = FileEncoding::from_str("iso-2022-jp").unwrap();
        let raw_single = ["a".to_owned()];
        let single = Patterns::new(&raw_single, PatternFlags::empty()).unwrap();
        assert_eq!(single.overlap_bytes(iso), Some(0));
        let raw_cross = ["a\nb".to_owned()];
        let cross = Patterns::new(&raw_cross, PatternFlags::empty()).unwrap();
        assert_eq!(cross.overlap_bytes(iso), Some(4 * 5));
        let raw_unbounded = [r"a\s+b".to_owned()];
        let unbounded = Patterns::new(&raw_unbounded, PatternFlags::REGEX).unwrap();
        assert_eq!(unbounded.overlap_bytes(iso), None);
    }
}
