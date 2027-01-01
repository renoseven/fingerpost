// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A find reports its patterns in input order, then their shared text in file order.
//! A line appears only once, with a colon for a hit and a dash for its context.

mod composer;
mod occurrences;
mod result;
mod searcher;
mod visible;

pub use result::FindOccurrences;
pub use searcher::{SearchResult, Searcher};

use std::fmt;

use crate::base::escape::Escape;
use crate::document::layout::{LineNumber, LineRange};
use crate::document::matcher::{MatcherError, PatternFlags, Patterns};
use crate::document::output::{
    HeadingNotUnique, InvalidFingerprint, Record, RecordKind, RecordSubject, ScopeHeadingNotFound,
    VerifyFailure,
};

/// Maximum number of hit lines per pattern, including continuations.
const FOUND_TEXT_LINE_LIMIT: usize = 40;

/// The options of `find`, borrowed as given: the section searched, the patterns, how they
/// match, and whether the sections of the hits follow whole.
#[derive(Debug, Clone, Copy)]
pub struct FindOptions<'a> {
    section: Option<&'a str>,
    patterns: &'a [String],
    flags: PatternFlags,
    whole: bool,
}

impl<'a> FindOptions<'a> {
    /// The patterns `patterns`, literal, case-sensitive and not limited to whole words, in the
    /// whole document, without the sections of the hits.
    #[must_use]
    pub fn new(patterns: &'a [String]) -> Self {
        Self {
            section: None,
            patterns,
            flags: PatternFlags::empty(),
            whole: false,
        }
    }

    /// Limits all patterns to one section, including its subsections, by a heading or a
    /// fingerprint. Without a section the whole document is searched.
    #[must_use]
    pub fn section(mut self, section: impl Into<Option<&'a str>>) -> Self {
        self.section = section.into();
        self
    }

    /// Sets whether the patterns are regular expressions.
    #[must_use]
    pub fn regex(mut self, regex: bool) -> Self {
        self.flags.set(PatternFlags::REGEX, regex);
        self
    }

    /// Sets whether case does not matter.
    #[must_use]
    pub fn ignore_case(mut self, ignore_case: bool) -> Self {
        self.flags.set(PatternFlags::IGNORE_CASE, ignore_case);
        self
    }

    /// Sets whether only whole words count.
    #[must_use]
    pub fn whole_word(mut self, whole_word: bool) -> Self {
        self.flags.set(PatternFlags::WHOLE_WORD, whole_word);
        self
    }

    /// Sets whether each section the found lines are written under follows the output whole,
    /// as `read` gives a section by its heading. The brief form has no sections.
    #[must_use]
    pub fn whole(mut self, whole: bool) -> Self {
        self.whole = whole;
        self
    }

    /// Whether the patterns are regular expressions.
    #[must_use]
    pub fn is_regex(&self) -> bool {
        self.flags.contains(PatternFlags::REGEX)
    }

    /// Whether the sections the found lines are written under follow the output whole.
    #[must_use]
    pub fn is_whole(&self) -> bool {
        self.whole
    }

    /// The patterns compiled as the options say they match.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] when a pattern is missing, empty, or does not compile as a
    /// regular expression.
    fn parse(&self) -> Result<FindTarget<'a>, MatcherError> {
        let patterns = Patterns::new(self.patterns, self.flags)?;
        let wraps = patterns.max_wraps();
        Ok(FindTarget {
            patterns,
            section: self.section,
            flags: self.flags,
            wraps,
        })
    }
}

/// The ordinary line search and the options needed to find complete ranges.
#[derive(Debug)]
pub struct FindTarget<'a> {
    patterns: Patterns<'a>,
    section: Option<&'a str>,
    flags: PatternFlags,
    /// Maximum number of line endings a literal phrase can cross.
    wraps: usize,
}

impl<'a> FindTarget<'a> {
    /// The patterns compiled as `options` say they match.
    ///
    /// # Errors
    ///
    /// Returns [`MatcherError`] when a pattern is missing, empty, or does not compile as a
    /// regular expression.
    pub fn from_options(options: &FindOptions<'a>) -> Result<Self, MatcherError> {
        options.parse()
    }
}

/// Why a search could not start: the scope did not land on one section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeFailure {
    /// No section matches the requested heading.
    HeadingNotFound(ScopeHeadingNotFound),
    /// Several sections could be the search scope.
    HeadingNotUnique(HeadingNotUnique),
    /// The scope is a fingerprint that does not decode.
    InvalidFingerprint(InvalidFingerprint),
    /// The scope is a fingerprint whose section is not one section found.
    Fingerprint(VerifyFailure),
}

impl ScopeFailure {
    /// The records of a scope failure.
    fn records(&self) -> Vec<Record<'_>> {
        match self {
            Self::HeadingNotFound(failure) => failure.records(),
            Self::HeadingNotUnique(failure) => failure.records(),
            Self::Fingerprint(failure) => failure.records(),
            Self::InvalidFingerprint(failure) => failure.records(),
        }
    }
}

impl fmt::Display for ScopeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeadingNotFound(failure) => failure.fmt(f),
            Self::HeadingNotUnique(failure) => failure.fmt(f),
            Self::Fingerprint(failure) => failure.fmt(f),
            Self::InvalidFingerprint(failure) => failure.fmt(f),
        }
    }
}

/// Why a search could not run or a pattern found nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FindFailure {
    /// The search scope did not land on one section.
    Scope(ScopeFailure),
    /// The pattern is found nowhere.
    PatternNotFound {
        /// The pattern as given.
        pattern: String,
        /// The section searched, as given, if any.
        section: Option<String>,
        /// Lines on which only the case differs, if known.
        hint: CaseHint,
    },
    /// The literal pattern is found nowhere, but its form without the backslashes before
    /// punctuation is.
    PatternUnescaped {
        /// The pattern as given.
        pattern: String,
        /// The section searched, as given, if any.
        section: Option<String>,
        /// The lines that form is found on, runs of consecutive lines joined.
        lines: Vec<LineRange>,
        /// Lines on which only the case differs, if known.
        hint: CaseHint,
    },
}

impl FindFailure {
    /// The records of the failure: `@error pattern hits=0 … not found`, with the reason and
    /// the lines of the unescaped form when only that is found.
    pub fn records(&self) -> Vec<Record<'_>> {
        let (pattern, hint) = match self {
            Self::Scope(failure) => return failure.records(),
            Self::PatternNotFound { pattern, hint, .. }
            | Self::PatternUnescaped { pattern, hint, .. } => (pattern, hint),
        };
        let mut records = Vec::with_capacity(1 + usize::from(!hint.lines.is_empty()));
        records.push(Record {
            subject: Some(RecordSubject::Pattern),
            label: Some(pattern),
            found_line_count: Some(0),
            tail: Some(self),
            ..Record::new(RecordKind::Error)
        });
        if !hint.lines.is_empty() {
            records.push(Record {
                subject: Some(RecordSubject::Pattern),
                tail: Some(hint),
                ..Record::new(RecordKind::Similar)
            });
        }
        records
    }
}

impl From<ScopeFailure> for FindFailure {
    fn from(failure: ScopeFailure) -> Self {
        Self::Scope(failure)
    }
}

/// The end of the failure's `@error` record: `not found`, and for a pattern found only
/// without its escapes, the reason and the lines that form is found on.
impl fmt::Display for FindFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let section = match self {
            Self::Scope(failure) => return failure.fmt(f),
            Self::PatternNotFound { section, .. } | Self::PatternUnescaped { section, .. } => {
                section
            }
        };
        Record::write_not_found(f)?;
        if let Some(section) = section {
            write!(f, " in {}", section.escape())?;
        }
        if let Self::PatternUnescaped { lines, .. } = self {
            f.write_str(": literal unless regex; without the \\ escapes: lines=")?;
            Record::write_lines(f, lines)?;
        }
        Ok(())
    }
}

/// A bounded suggestion, written only alongside a failed literal pattern.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CaseHint {
    lines: Vec<LineRange>,
}

impl CaseHint {
    /// The fast byte search cannot check Unicode case mappings or word
    /// boundaries for a suggestion. Do not rescan a miss to obtain them.
    pub fn for_miss(
        index: usize,
        pattern: &str,
        flags: PatternFlags,
        lines: &[LineNumber],
    ) -> Self {
        if !flags.intersects(PatternFlags::REGEX | PatternFlags::IGNORE_CASE)
            && !Patterns::uses_span_literal(pattern)
            && !Patterns::supports_case_probe(flags, pattern)
            && pattern
                .chars()
                .any(|c| c.is_uppercase() || c.is_lowercase())
        {
            tracing::debug!(pattern = index + 1, "case hint skipped");
        }
        Self {
            lines: LineRange::collect_runs(lines),
        }
    }
}

impl fmt::Display for CaseHint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("different case: lines=")?;
        Record::write_lines(f, &self.lines)
    }
}

#[cfg(test)]
mod tests {
    use crate::document::layout::LineNumber;
    use crate::document::matcher::PatternFlags;

    use super::CaseHint;

    #[test]
    fn case_hint_writes_the_runs_of_lines_it_was_given() {
        let lines = [LineNumber::new(1).unwrap(), LineNumber::new(2).unwrap()];
        let hint = CaseHint::for_miss(0, "Word", PatternFlags::empty(), &lines);
        assert_eq!(hint.to_string(), "different case: lines=1-2");
        assert_eq!(CaseHint::default().to_string(), "different case: lines=");
    }
}
