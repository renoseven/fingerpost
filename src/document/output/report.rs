// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cross-command shared business-failure reports sitting alongside the pure output primitives:
//! whole-file failures ([`FileFailure`]), invalid fingerprint targets ([`InvalidFingerprint`]),
//! and single-section scope misses ([`ScopeHeadingNotFound`], [`HeadingNotUnique`]).

use std::fmt;

use crate::base::escape::Escape;
use crate::document::fingerprint::FingerprintError;
use crate::document::format::FileFormat;
use crate::document::layout::{Layout, LineNumber, LineRange, SectionSummary};

use crate::error::Error;

use super::{Budget, Record, RecordKind, RecordSink, RecordSubject, SizedSection};

/// A business failure that concerns the whole file rather than one target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileFailure {
    /// The file has a NUL past its first 8192 bytes: output stops before `line_range`.
    UnexpectedNul {
        /// The line as a single-line range, written in the `@error` record.
        line_range: LineRange,
    },
}

impl FileFailure {
    /// The failure of the whole file `layout` was scanned from, if any: a NUL past its first
    /// 8192 bytes, on the line the layout gives.
    #[must_use]
    pub fn from_layout(layout: &Layout) -> Option<Self> {
        Self::from_nul_line(layout.unexpected_nul_line())
    }

    /// The failure for the first unexpected NUL, or `None` if there was none.
    #[must_use]
    pub fn from_nul_line(nul_line: Option<LineNumber>) -> Option<Self> {
        nul_line.map(|line| Self::UnexpectedNul {
            line_range: LineRange::from(line),
        })
    }

    /// Charges `failure`, if present, as a required record in `budget`: a file failure is always
    /// written regardless of the byte limit.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting the record line.
    pub fn plan(budget: &mut Budget, failure: Option<Self>) -> Result<(), Error> {
        if let Some(failure) = failure {
            let record = failure.record();
            budget.charge_required(std::slice::from_ref(&record))?;
        }
        Ok(())
    }

    /// The `@error` record of this failure: `@error text 7 not valid: binary from this line on`.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        match self {
            Self::UnexpectedNul { line_range } => Record {
                subject: Some(RecordSubject::Text),
                lines: std::slice::from_ref(line_range),
                tail: Some(self),
                ..Record::new(RecordKind::Error)
            },
        }
    }

    /// Writes or counts `failure`, if present, into `out`.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of the record's tail.
    pub fn write<W: fmt::Write + ?Sized>(
        failure: Option<Self>,
        out: &mut RecordSink<'_, W>,
    ) -> fmt::Result {
        if let Some(failure) = failure {
            out.write(&failure.record())?;
        }
        Ok(())
    }
}

/// The end of the failure's `@error` record: `not valid: binary from this line on`.
impl fmt::Display for FileFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedNul { .. } => f.write_str("not valid: binary from this line on"),
        }
    }
}

/// A fingerprint argument that failed to decode, shared by `search` scope misses and `selection`
/// invalid targets so both emit the exact same `@error` record format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidFingerprint {
    input: String,
    reason: FingerprintError,
}

impl InvalidFingerprint {
    /// Builds an invalid-fingerprint report for `input` rejected with `reason`.
    #[must_use]
    pub fn new(input: impl Into<String>, reason: FingerprintError) -> Self {
        Self {
            input: input.into(),
            reason,
        }
    }

    /// The single `@error` record for this malformed fingerprint.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        Record {
            tail: Some(self),
            ..Record::new(RecordKind::Error)
        }
    }

    /// The `@error` record list for this malformed fingerprint.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        vec![self.record()]
    }
}

impl fmt::Display for InvalidFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "fingerprint {} not valid: {}",
            self.input.escape(),
            self.reason
        )
    }
}

/// A requested single-section scope heading that lands on no section, with the heading most
/// like it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeHeadingNotFound {
    requested: String,
    similar: Option<SectionSummary>,
    format: FileFormat,
}

impl ScopeHeadingNotFound {
    /// The heading `requested`, as it was written, landing on nothing in a document of
    /// format `format`; `similar` is the section of the heading most like it, if any is.
    #[must_use]
    pub fn new(requested: String, similar: Option<SectionSummary>, format: FileFormat) -> Self {
        Self {
            requested,
            similar,
            format,
        }
    }

    /// Writes the end of the `@error` record of a heading that lands on nothing in a document
    /// of format `format`: `not found`, and in a format without headings, why and what to
    /// locate by instead. The scope stays as asked: nothing is searched or edited without it.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_end<W: fmt::Write + ?Sized>(out: &mut W, format: FileFormat) -> fmt::Result {
        Record::write_not_found(out)?;
        if !format.has_headings() {
            out.write_str(": plain text has no headings; find by content or read lines")?;
        }
        Ok(())
    }

    /// The records of the failure: `@error section … not found` with the heading as asked,
    /// and `@similar section 77-205 …` when a heading is like it.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        let mut records = Vec::with_capacity(1 + usize::from(self.similar.is_some()));
        records.push(Record {
            subject: Some(RecordSubject::Section),
            label: Some(&self.requested),
            tail: Some(self),
            ..Record::new(RecordKind::Error)
        });
        if let Some(similar) = &self.similar {
            records.push(Record::similar_section(similar));
        }
        records
    }
}

/// The end of the failure's `@error` record: `not found`, with the reason in plain text.
impl fmt::Display for ScopeHeadingNotFound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Self::write_end(f, self.format)
    }
}

/// A requested heading that lands on more than one section: on sections none of which holds
/// another, or read as a parent path (`A > B`) and read as one heading whose text holds ` > `
/// on different sections; with those sections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingNotUnique {
    requested: String,
    sections: Vec<SizedSection>,
}

impl HeadingNotUnique {
    /// The heading `requested`, as it was written, landing on `sections`, in line order.
    #[must_use]
    pub fn new(requested: String, sections: Vec<SizedSection>) -> Self {
        Self {
            requested,
            sections,
        }
    }

    /// The records of the failure: `@error section … not unique` with the heading as asked,
    /// then a `@section` record for each section it lands on.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        let error = Record {
            subject: Some(RecordSubject::Section),
            label: Some(&self.requested),
            tail: Some(self),
            ..Record::new(RecordKind::Error)
        };
        std::iter::once(error)
            .chain(self.sections.iter().map(SizedSection::record))
            .collect()
    }
}

/// The end of the failure's `@error` record: `not unique`.
impl fmt::Display for HeadingNotUnique {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("not unique")
    }
}

#[cfg(test)]
mod tests {
    use crate::document::fingerprint::FingerprintError;
    use crate::document::format::FileFormat;
    use crate::document::layout::LineNumber;

    use super::{FileFailure, InvalidFingerprint, ScopeHeadingNotFound};

    #[test]
    fn nul_line_is_one_unexpected_nul_failure() {
        assert_eq!(FileFailure::from_nul_line(None), None);
        let line = LineNumber::new(7).unwrap();
        let failure = FileFailure::from_nul_line(Some(line)).unwrap();
        assert_eq!(failure.to_string(), "not valid: binary from this line on");
        let record = failure.record().to_string();
        assert!(record.contains("@error text 7"), "{record}");
    }

    #[test]
    fn invalid_fingerprint_formats_escaped_input_and_reason() {
        let failure = InvalidFingerprint::new("fp=2024", FingerprintError::InvalidWordCount);
        assert_eq!(failure.input, "fp=2024");
        assert_eq!(
            failure.to_string(),
            "fingerprint fp=2024 not valid: words missing or extra"
        );
        assert_eq!(
            failure.record().to_string(),
            "@error fingerprint fp=2024 not valid: words missing or extra\n"
        );
    }

    #[test]
    fn plain_text_heading_miss_says_to_find_by_content_or_read_lines() {
        let mut markdown = String::new();
        ScopeHeadingNotFound::write_end(&mut markdown, FileFormat::Markdown).unwrap();
        assert_eq!(markdown, "not found");
        let mut plain = String::new();
        ScopeHeadingNotFound::write_end(&mut plain, FileFormat::Plain).unwrap();
        assert_eq!(
            plain,
            "not found: plain text has no headings; find by content or read lines"
        );
        let miss = ScopeHeadingNotFound::new("Nope".to_owned(), None, FileFormat::Markdown);
        assert_eq!(miss.to_string(), "not found");
        assert_eq!(miss.records().len(), 1);
    }
}
