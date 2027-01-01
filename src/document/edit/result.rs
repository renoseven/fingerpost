// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Result types, failure diagnostics, and record rendering for `edit`: what each run of edits
//! took up once applied, or why no edit was made along with disambiguated current-text sites.

use std::fmt;

use crate::base::escape::Escape;
use crate::document::encoding::FileEncoding;
use crate::document::fingerprint::FingerprintWords;
use crate::document::layout::{Layout, LineNumber, LineRange, SectionSummary};
use crate::document::output::{
    AppliedCounts, Budgeted, Excerpt, FingerprintCheck, HeadingNotUnique, MismatchKind, Record,
    RecordKind, RecordSink, RecordSubject, RenderOptions, ScopeHeadingNotFound,
};

/// The most unmappable characters listed in an `UnmappableChars` failure.
const MAX_UNMAPPABLE_CHARS: usize = 10;

/// The most current-text failure sites shown under one failed edit.
const MAX_SITES: usize = 5;

/// A section an edit limited by a fingerprint landed in, with its fingerprint now.
#[derive(Debug, Clone)]
pub struct SectionFingerprint {
    heading: SectionSummary,
    words: FingerprintWords,
}

impl SectionFingerprint {
    /// The section `heading` with fingerprint `words`.
    #[must_use]
    pub fn new(heading: SectionSummary, words: FingerprintWords) -> Self {
        Self { heading, words }
    }

    /// The `@section` record of the section, with its fingerprint now.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        Record {
            fingerprint: Some(&self.words),
            ..Record::section(&self.heading)
        }
    }
}

/// What editing did.
#[derive(Debug, Clone)]
pub enum EditChange {
    /// Every edit was made: the lines of each edit of every place, written first, in the
    /// order of the edits; then what each run of edits that share a line and holds an edit of
    /// one place takes up now, in file order.
    Applied {
        /// The edits of every place, in the order of the edits.
        replaced: Vec<ReplacedEdit>,
        /// The runs echoed, in file order.
        edited: Vec<AppliedEdit>,
        /// The sections edits limited by a fingerprint landed in, now, in line order, each
        /// with its fingerprint now.
        sections: Vec<SectionFingerprint>,
    },
    /// No edit was made: how many edits the call has, and why, edit by edit.
    Failed {
        /// The edits of the call.
        edit_count: usize,
        /// Why the edits that cannot be made cannot, in the order of the edits.
        failures: Vec<FailedEdit>,
    },
}

impl EditChange {
    /// The `@write applied=0 of=N` record that leads the failures of a call of `edit_count`
    /// edits, none of which was written; `None` for a call of one edit.
    #[must_use]
    pub fn nothing_written_record(edit_count: usize) -> Option<Record<'static>> {
        (edit_count > 1).then_some(Record {
            applied: Some(AppliedCounts {
                applied: 0,
                total: edit_count,
            }),
            ..Record::new(RecordKind::Write)
        })
    }

    /// The `@section` record of a section an edit limited by a fingerprint landed in, with
    /// its lines, its fingerprint now, and its name.
    #[must_use]
    pub fn section_record(section: &SectionFingerprint) -> Record<'_> {
        section.record()
    }

    /// Writes or counts the result into `out`.
    pub fn write_records<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        malformed_bytes_hint: Option<&str>,
    ) -> fmt::Result {
        match self {
            EditChange::Applied {
                replaced,
                edited,
                sections,
            } => {
                for edit in replaced {
                    out.write(&edit.record())?;
                }
                for change in edited {
                    out.write(&change.record())?;
                    match &change.kind {
                        AppliedEditKind::Removed => {}
                        AppliedEditKind::Rewritten {
                            text,
                            unchanged_before,
                            unchanged_after,
                        } => {
                            if !text.written_lines().is_empty() {
                                out.write(&AppliedEdit::saved_record())?;
                                out.write(&text.text_record())?;
                                if let Some(unchanged) = unchanged_before {
                                    unchanged.write_to_record(out)?;
                                }
                                text.write_to_record(out)?;
                                if let Some(unchanged) = unchanged_after {
                                    unchanged.write_to_record(out)?;
                                }
                            }
                            if let Some(more) = Self::more_record(text) {
                                out.write(&more)?;
                            }
                        }
                    }
                }
                for section in sections {
                    out.write(&Self::section_record(section))?;
                }
                Ok(())
            }
            EditChange::Failed {
                edit_count,
                failures,
            } => {
                if let Some(record) = Self::nothing_written_record(*edit_count) {
                    out.write(&record)?;
                }
                for failed in failures {
                    failed.write(out, malformed_bytes_hint)?;
                }
                Ok(())
            }
        }
    }

    /// Writes `record` and the lines of `text` written under it, then the `@more text` of
    /// those not written; only the `@more text` when no line is written.
    fn write_text<W: fmt::Write + ?Sized>(
        out: &mut RecordSink<'_, W>,
        record: &Record<'_>,
        text: &Excerpt,
    ) -> fmt::Result {
        if !text.written_lines().is_empty() {
            out.write(record)?;
            text.write_to_record(out)?;
        }
        if let Some(more) = Self::more_record(text) {
            out.write(&more)?;
        }
        Ok(())
    }

    /// The `@more text` record of the lines of `text` not written; `None` when every line is
    /// written.
    fn more_record(text: &Excerpt) -> Option<Record<'_>> {
        let lines = text.unwritten_lines();
        (!lines.is_empty()).then(|| Record::more_text(lines))
    }
}

/// A run of edits that share a line, made: the lines it takes up now, or, when it deleted
/// whole lines, the lines it deleted, numbered as they were once the edits above them were
/// made; how far the lines after it moved; whether an old text of it was found only without
/// its line labels; the numbers of its edits, from 1, in order, none for a call of one edit;
/// the section it is in, named as the old file named it; and whether it deleted them or
/// rewrote them, with the text of the lines it takes up now.
#[derive(Debug, Clone)]
pub struct AppliedEdit {
    pub lines: LineRange,
    shift: i64,
    stripped_line_labels: bool,
    edits: Vec<usize>,
    section: Option<SectionSummary>,
    pub kind: AppliedEditKind,
}

impl AppliedEdit {
    /// The run of `lines` the edits numbered `edits` made, moved the lines after it by
    /// `shift`, found without line labels or not, in `section`, with `kind`.
    #[must_use]
    pub fn new(
        lines: LineRange,
        shift: i64,
        stripped_line_labels: bool,
        edits: Vec<usize>,
        section: Option<SectionSummary>,
        kind: AppliedEditKind,
    ) -> Self {
        Self {
            lines,
            shift,
            stripped_line_labels,
            edits,
            section,
            kind,
        }
    }

    /// The `@edited` record of the lines the run takes up now, or the `@removed` of the lines
    /// it deleted, with its edits, its shift, whether it was found without line labels and
    /// the name of its section.
    pub fn record(&self) -> Record<'_> {
        let kind = match self.kind {
            AppliedEditKind::Removed => RecordKind::Removed,
            AppliedEditKind::Rewritten { .. } => RecordKind::Edited,
        };
        Self::header_record(
            kind,
            &self.lines,
            &self.edits,
            self.shift,
            self.stripped_line_labels,
            self.section.as_ref(),
        )
    }

    /// The header record of `kind` of a run of the edits numbered `edits` that takes up
    /// `lines` now, moved the lines after it by `shift`, was found without line labels or
    /// not, and is in the section `section`.
    pub fn header_record<'r>(
        kind: RecordKind,
        lines: &'r LineRange,
        edits: &'r [usize],
        shift: i64,
        stripped_line_labels: bool,
        section: Option<&'r SectionSummary>,
    ) -> Record<'r> {
        Record {
            lines: std::slice::from_ref(lines),
            edit_numbers: edits,
            shift: Some(shift),
            is_loose: stripped_line_labels,
            is_path_ambiguous: section.is_some_and(SectionSummary::is_path_ambiguous),
            label: section.and_then(SectionSummary::label),
            ..Record::new(kind)
        }
    }

    /// The `@saved` record between the `@edited` record of a run and its `@text`, written only
    /// when some line of its text is.
    pub fn saved_record() -> Record<'static> {
        Record::new(RecordKind::Saved)
    }
}

/// An edit of every place of its old text, made: its number among the edits of the call,
/// from 1, `None` for a call of one edit; the line of each place it replaced, numbered once
/// every edit is made, in order; whether that list is summarized past 64 segments, as when a
/// limit is set; how many places it replaced and how many remain. It shows no text.
#[derive(Debug, Clone)]
pub struct ReplacedEdit {
    pub number: Option<usize>,
    pub count: usize,
    pub remaining: usize,
    pub lines: Vec<LineRange>,
    pub summarizes_lines: bool,
}

impl ReplacedEdit {
    /// The `@replaced` record of the edit: its lines, its number, both counts and a shift of
    /// 0, as neither text has a line break.
    pub fn record(&self) -> Record<'_> {
        Record {
            lines: &self.lines,
            summarize_lines: self.summarizes_lines,
            edit_numbers: self.number.as_slice(),
            count: Some(self.count),
            remaining: Some(self.remaining),
            shift: Some(0),
            ..Record::new(RecordKind::Replaced)
        }
    }
}

/// What a run of edits did to its lines.
#[derive(Debug, Clone)]
pub enum AppliedEditKind {
    /// It deleted whole lines; they have no text now.
    Removed,
    /// It rewrote its lines: their text now, cut at the limit; for a run that holds a
    /// passage, also the nearest line with text on either side that no run changed, written
    /// after its number and a hyphen around that text.
    Rewritten {
        /// The text of the lines it takes up now.
        text: Excerpt,
        /// The line with text before them, when read in.
        unchanged_before: Option<Box<Excerpt>>,
        /// The line with text after them, when read in.
        unchanged_after: Option<Box<Excerpt>>,
    },
}

/// One edit that cannot be made: its number among the edits of the call, from 1, `None`
/// when the call has one edit; and why.
#[derive(Debug, Clone)]
pub struct FailedEdit {
    pub number: Option<usize>,
    pub failure: EditFailure,
}

impl FailedEdit {
    /// The records of the failure: its `@error`, with the number of the edit, and for a
    /// heading not found the `@similar` heading.
    pub fn records<'r>(&'r self) -> Vec<Record<'r>> {
        let edit_numbers = self.number.as_slice();
        let failure = &self.failure;
        let numbered = |mut records: Vec<Record<'r>>| {
            if let Some(first) = records.first_mut() {
                first.edit_numbers = edit_numbers;
            }
            records
        };
        let error = Record {
            edit_numbers,
            tail: Some(failure),
            ..Record::new(RecordKind::Error)
        };
        match failure {
            EditFailure::HeadingNotFound(failure) => numbered(failure.records()),
            EditFailure::HeadingNotUnique(failure) => numbered(failure.records()),
            EditFailure::SectionNotAsTaken { check, .. } => match check.item.failure() {
                Some(failure) => numbered(failure.records()),
                None => vec![Record {
                    subject: Some(RecordSubject::Section),
                    ..error
                }],
            },
            EditFailure::Old(failure) => vec![failure.record(edit_numbers, RecordSubject::Old)],
            EditFailure::End(failure) => vec![failure.record(edit_numbers, RecordSubject::End)],
            EditFailure::PassageWithoutFingerprint { lines, section, .. } => {
                let error = Record {
                    subject: Some(RecordSubject::End),
                    lines: std::slice::from_ref(lines),
                    ..error
                };
                std::iter::once(error)
                    .chain(
                        section
                            .as_deref()
                            .map(|section| EditChange::section_record(section)),
                    )
                    .collect()
            }
            EditFailure::Overlapping { lines, .. } => vec![Record {
                subject: Some(RecordSubject::Old),
                lines: std::slice::from_ref(lines),
                ..error
            }],
            EditFailure::MalformedBytes { lines, .. } => vec![Record {
                subject: Some(RecordSubject::Old),
                lines,
                ..error
            }],
            EditFailure::NewPartlyLabeled | EditFailure::UnmappableChars { .. } => {
                vec![Record {
                    subject: Some(RecordSubject::New),
                    ..error
                }]
            }
        }
    }

    /// Writes the failure: its records, then each place it shows with its current text; a
    /// place after the first whose text is not all written is left out.
    fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        malformed_bytes_hint: Option<&str>,
    ) -> fmt::Result {
        for record in self.records() {
            if let Some(hint) = malformed_bytes_hint
                && matches!(self.failure, EditFailure::MalformedBytes { .. })
            {
                out.write(&Record {
                    tail: Some(&format_args!("{}; {hint}", self.failure)),
                    ..record
                })?;
            } else {
                out.write(&record)?;
            }
        }
        for (index, site) in self.failure.sites().iter().enumerate() {
            let is_written =
                site.text.unwritten_lines().is_empty() && !site.text.written_lines().is_empty();
            if index > 0 && !is_written {
                break;
            }
            out.write(&site.record())?;
            EditChange::write_text(out, &site.text.text_record(), &site.text)?;
        }
        if let EditFailure::SectionNotAsTaken {
            check,
            render_options,
        } = &self.failure
            && !check.item.is_failed()
        {
            if check.is_included {
                check.item.write(out, *render_options)?;
            } else {
                check.item.write_more(out)?;
            }
        }
        Ok(())
    }
}

/// Why an edit cannot be made.
#[derive(Debug, Clone)]
pub enum EditFailure {
    /// The heading lands on no section.
    HeadingNotFound(ScopeHeadingNotFound),
    /// The heading lands on more than one section.
    HeadingNotUnique(HeadingNotUnique),
    /// The old text is not one place that can be written.
    Old(TextFailure),
    /// The end of a passage is not, its old text being one.
    End(TextFailure),
    /// The old text is found once only without its line labels, and the new text has labels
    /// on some of its lines but not on all.
    NewPartlyLabeled,
    /// The old text takes bytes another edit takes too.
    Overlapping {
        /// The lines it edits.
        lines: LineRange,
        /// The number of the other edit, from 1.
        other: usize,
    },
    /// The new text has characters the file's encoding cannot write.
    UnmappableChars {
        /// The file's encoding.
        encoding: FileEncoding,
        /// The characters, each once, in the order they first appear.
        chars: Vec<char>,
    },
    /// The lines to edit have bytes the scan could not decode.
    MalformedBytes {
        /// The file's encoding.
        encoding: FileEncoding,
        /// The lines with such bytes, as runs in order.
        lines: Vec<LineRange>,
    },
    /// The section of the fingerprint the edit is limited by is not one section as it was.
    SectionNotAsTaken {
        /// What checking the fingerprint found, written after the `@error` record when the
        /// section changed, as far as it fits.
        check: Box<Budgeted<FingerprintCheck>>,
        /// How the check is written.
        render_options: RenderOptions,
    },
    /// The passage is found once, but its edit is not limited by a fingerprint, which
    /// vouches for the lines between its ends.
    PassageWithoutFingerprint {
        /// The lines of the passage, from its first line through its last.
        lines: LineRange,
        /// The section of its heading, or else the smallest that holds it under a heading
        /// above it, with its fingerprint now; `None` when there is none.
        section: Option<Box<SectionFingerprint>>,
        /// Those lines alone and their text, the lines the edit would replace.
        sites: Vec<FailureSite>,
    },
}

impl EditFailure {
    /// The places the failure shows the current text of.
    pub fn sites(&self) -> &[FailureSite] {
        match self {
            Self::Old(failure) | Self::End(failure) => failure.sites(),
            Self::PassageWithoutFingerprint { sites, .. } => sites,
            Self::HeadingNotFound(_)
            | Self::HeadingNotUnique(_)
            | Self::NewPartlyLabeled
            | Self::Overlapping { .. }
            | Self::UnmappableChars { .. }
            | Self::MalformedBytes { .. }
            | Self::SectionNotAsTaken { .. } => &[],
        }
    }

    /// The places the failure shows the current text of, to be read in.
    pub fn sites_mut(&mut self) -> &mut [FailureSite] {
        match self {
            Self::Old(failure) | Self::End(failure) => failure.sites_mut(),
            Self::PassageWithoutFingerprint { sites, .. } => sites,
            Self::HeadingNotFound(_)
            | Self::HeadingNotUnique(_)
            | Self::NewPartlyLabeled
            | Self::Overlapping { .. }
            | Self::UnmappableChars { .. }
            | Self::MalformedBytes { .. }
            | Self::SectionNotAsTaken { .. } => &mut [],
        }
    }
}

/// The end of the failure's `@error` record, after the object word, the lines and the edit's
/// number: why it is not found, not unique or not valid.
impl fmt::Display for EditFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeadingNotFound(failure) => write!(f, "{failure}"),
            Self::HeadingNotUnique(failure) => write!(f, "{failure}"),
            Self::SectionNotAsTaken { check, .. } => match check.item.failure() {
                Some(failure) => write!(f, "{failure}"),
                None => f.write_str(
                    "changed since its fingerprint; if the edit still fits, retry with the new fp in section",
                ),
            },
            Self::Old(failure) | Self::End(failure) => write!(f, "{failure}"),
            Self::PassageWithoutFingerprint {
                section: Some(_), ..
            } => f.write_str(
                "not valid: section is not an fp; nothing written; \
                 to replace the lines below, retry with the fp below in section",
            ),
            Self::PassageWithoutFingerprint { section: None, .. } => f.write_str(
                "not valid: section is not an fp, and no section holds it; nothing written",
            ),
            Self::NewPartlyLabeled => f.write_str("not valid: line labels on some lines only"),
            Self::Overlapping { other, .. } => write!(f, "not valid: overlaps edit {other}"),
            Self::UnmappableChars { encoding, chars } => {
                write!(f, "not valid: {encoding} cannot write")?;
                let mut buffer = [0; 4];
                for c in chars.iter().take(MAX_UNMAPPABLE_CHARS) {
                    write!(f, " '{}'", c.encode_utf8(&mut buffer).escape())?;
                }
                f.write_str("; write them another way")
            }
            Self::MalformedBytes { encoding, .. } => {
                write!(f, "not valid: bytes there are not {encoding}")
            }
        }
    }
}

/// Why a text sought, the old text of an edit or the end of its passage, is not one place that
/// can be written.
#[derive(Debug, Clone)]
pub enum TextFailure {
    /// It is found nowhere, or nowhere within the section of the heading.
    NotFound {
        /// The heading as it was written; `None` without one.
        heading: Option<String>,
        /// Up to five candidates outside that section, or else
        /// the lines most like it; none when no line shares half of its characters.
        sites: Vec<FailureSite>,
    },
    /// Several candidates, or even one incomplete prefix, prevent confirming uniqueness.
    UniquenessUnconfirmed {
        /// The start line of each distinct candidate range, in order.
        candidate_starts: Vec<LineRange>,
        /// Up to five candidate ranges with their surroundings.
        sites: Vec<FailureSite>,
    },
    /// It is found once, but only with its whitespace taken loosely, so it is not the text
    /// there.
    WhitespaceDiffers {
        /// The lines of the place found.
        lines: LineRange,
        /// Those lines alone and their text, the text to copy.
        sites: Vec<FailureSite>,
    },
}

impl TextFailure {
    /// The `@error` record of the failure, of the edit numbered `edit_numbers`, the text it
    /// looks for written as `subject`.
    fn record<'r>(&'r self, edit_numbers: &'r [usize], subject: RecordSubject) -> Record<'r> {
        let error = Record {
            subject: Some(subject),
            edit_numbers,
            tail: Some(self),
            ..Record::new(RecordKind::Error)
        };
        match self {
            Self::NotFound { .. } => error,
            Self::WhitespaceDiffers { lines, .. } => Record {
                lines: std::slice::from_ref(lines),
                mismatch: Some(MismatchKind::Whitespace),
                ..error
            },
            Self::UniquenessUnconfirmed {
                candidate_starts, ..
            } => Record {
                lines: candidate_starts,
                ..error
            },
        }
    }

    /// The places the failure shows the current text of.
    fn sites(&self) -> &[FailureSite] {
        match self {
            Self::NotFound { sites, .. }
            | Self::UniquenessUnconfirmed { sites, .. }
            | Self::WhitespaceDiffers { sites, .. } => sites,
        }
    }

    /// The places the failure shows the current text of, to be read in.
    fn sites_mut(&mut self) -> &mut [FailureSite] {
        match self {
            Self::NotFound { sites, .. }
            | Self::UniquenessUnconfirmed { sites, .. }
            | Self::WhitespaceDiffers { sites, .. } => sites,
        }
    }
}

/// The end of the failure's `@error` record: not found, with the heading it was looked for in,
/// or not unique.
impl fmt::Display for TextFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { heading, .. } => {
                Record::write_not_found(f)?;
                if let Some(heading) = heading {
                    f.write_str(" in ")?;
                    write!(f, "{}", heading.escape())?;
                }
                Ok(())
            }
            Self::WhitespaceDiffers { .. } => Record::write_not_found(f),
            Self::UniquenessUnconfirmed { .. } => f.write_str("not unique"),
        }
    }
}

/// A place a failure shows the current text of, for the next call to copy an old text from:
/// its lines, those of the text found or most like it and one line with text next to them,
/// the heading of the smallest section it is in, and its lines read in.
#[derive(Debug, Clone)]
pub struct FailureSite {
    pub lines: LineRange,
    section: Option<SectionSummary>,
    pub text: Excerpt,
}

impl FailureSite {
    /// Adds context to at most the first five candidate ranges, without reading their text.
    /// Each candidate extends to the nearest line with text before it, or after it if there
    /// is none before or only the latter gives a unique run. Builds the anchor index in one
    /// scan across all candidates that need disambiguation.
    pub fn list(layout: &Layout, candidate_ranges: &[LineRange]) -> Vec<Self> {
        let offsets = layout.line_index();
        let line_count = layout.line_count();
        let candidates: Vec<(LineRange, Option<LineRange>, Option<LineRange>)> = candidate_ranges
            .iter()
            .take(MAX_SITES)
            .map(|&candidate_range| {
                let before = (1..candidate_range.start().as_u32())
                    .rev()
                    .filter_map(LineNumber::new)
                    .find(|&line| offsets.has_text(line))
                    .and_then(|line| LineRange::new(line, candidate_range.end()));
                let after = candidate_range
                    .end()
                    .as_u32()
                    .checked_add(1)
                    .into_iter()
                    .flat_map(|first| first..=line_count)
                    .filter_map(LineNumber::new)
                    .find(|&line| offsets.has_text(line))
                    .and_then(|line| LineRange::new(candidate_range.start(), line));
                (candidate_range, before, after)
            })
            .collect();
        let whole = layout.whole_file();
        let file = layout.root().line_range_or_first();
        let anchor_index = whole.and_then(|whole| {
            let mut anchors = Vec::new();
            for &(candidate_range, before, after) in &candidates {
                if before.is_some() && after.is_some() {
                    anchors.push(candidate_range.start());
                }
            }
            (!anchors.is_empty()).then(|| whole.hashes().build_anchor_index(file, anchors))
        });
        candidates
            .into_iter()
            .map(|(candidate_range, before, after)| {
                let lines = match (before, after) {
                    (Some(before), Some(after)) => {
                        if let (Some(whole), Some(index)) = (whole, anchor_index.as_ref()) {
                            let hashes = whole.hashes();
                            let anchor = candidate_range.start();
                            if hashes.has_indexed_duplicate(file, before, anchor, index)
                                && !hashes.has_indexed_duplicate(file, after, anchor, index)
                            {
                                after
                            } else {
                                before
                            }
                        } else {
                            before
                        }
                    }
                    (Some(lines), None) | (None, Some(lines)) => lines,
                    (None, None) => candidate_range,
                };
                Self {
                    lines,
                    section: Self::section_of(layout, candidate_range, lines),
                    text: Excerpt::unwritten(vec![lines]),
                }
            })
            .collect()
    }

    /// The lines `lines` alone, those of a place found only loosely, without a line next to
    /// them: their text is what the old text is to be.
    pub fn exact(layout: &Layout, lines: LineRange) -> Self {
        Self {
            lines,
            section: Self::section_of(layout, lines, lines),
            text: Excerpt::unwritten(vec![lines]),
        }
    }

    /// The `@lines` record of the place, with the heading of its section.
    pub fn record(&self) -> Record<'_> {
        Record {
            lines: std::slice::from_ref(&self.lines),
            is_path_ambiguous: self
                .section
                .as_ref()
                .is_some_and(SectionSummary::is_path_ambiguous),
            label: self.section.as_ref().and_then(SectionSummary::label),
            ..Record::new(RecordKind::Lines)
        }
    }

    /// The section where `candidate_range` starts, shown with `lines`; `None` when there is
    /// none, or when its heading is the first line shown and leads back to it alone.
    fn section_of(
        layout: &Layout,
        candidate_range: LineRange,
        lines: LineRange,
    ) -> Option<SectionSummary> {
        layout
            .section_containing(candidate_range.start())
            .filter(|section| section.heading().is_some())
            .map(|section| SectionSummary::with_minimal_path(&section))
            .filter(|heading| {
                heading.line_range().map(LineRange::start) != Some(lines.start())
                    || !heading.is_heading_unique()
            })
    }
}
