// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What checking one fingerprint found, shared by `read`, which writes it, and `edit`, which
//! writes it when the section of a passage changed: the pure data conclusion
//! ([`FingerprintCheck`]) and the stateless business view ([`FingerprintCheckReader`]) that
//! settles it against an output budget and reads changed excerpts and unchanged neighbors.

use std::fmt;

use crate::document::fingerprint::{
    ChangeScope, ChangedRange, Fingerprint, FingerprintMatch, FingerprintSection, FingerprintState,
    FingerprintWords,
};
use crate::document::layout::{Layout, LineNumber, LineRange, Section, SectionSummary};

use crate::error::Error;

use super::{
    Budget, Budgeted, Excerpt, ExcerptReader, LineNumbering, ParentState, Record, RecordKind,
    RecordSink, RecordSubject, RenderOptions, SizedSection,
};

/// What checking one fingerprint found: a pure data value with no I/O methods.
#[derive(Debug, Clone)]
pub struct FingerprintCheck {
    kind: CheckKind,
}

impl FingerprintCheck {
    /// What checking `fingerprint` found, `found` being what checking it on `layout` found:
    /// the section with its state, marked when it is the same under a parent heading line
    /// that is not the one kept; its new fingerprint when it moved, unless the form of
    /// `render_options` is brief, and when it changed; and when it changed, the lines that
    /// changed up to the line of the NUL. Several sections it could be are a failure that
    /// lists them, with no fingerprint.
    #[must_use]
    pub fn new(
        layout: &Layout,
        fingerprint: &Fingerprint,
        found: &FingerprintMatch<'_>,
        render_options: RenderOptions,
    ) -> Self {
        let (section, found) = match Self::found_section(fingerprint, found) {
            Ok(found) => found,
            Err(failure) => {
                return Self {
                    kind: CheckKind::Failed(failure),
                };
            }
        };
        let state = found.state();
        let (new_fingerprint, change) = if state == FingerprintState::Changed {
            let (fresh, scope) = match fingerprint.now_and_locate_changes(&section) {
                Some((fresh, scope)) => (Some(fresh.to_words()), scope),
                None => (None, ChangeScope::WholeSection),
            };
            (
                fresh,
                Self::change_from_scope(scope, &section, layout.unexpected_nul_line()),
            )
        } else {
            let fresh = VerifiedSection::should_report_new_fingerprint(state, render_options)
                .then(|| Fingerprint::from_section(&section))
                .flatten()
                .map(|fp| fp.to_words());
            (fresh, None)
        };
        Self {
            kind: CheckKind::Section {
                heading: SectionSummary::with_minimal_path(&section),
                size: section.byte_size().unwrap_or(0),
                verdict: Box::new(VerifiedSection {
                    fingerprint: new_fingerprint,
                    state,
                    is_parent_different: found.is_parent_different(),
                    change,
                }),
            },
        }
    }

    /// Lightweight check for a found section when the output is already truncated: only
    /// computes heading and size for `@more section`, skipping segmenting and diff building.
    /// Failures are still constructed in full because they are required records.
    #[must_use]
    pub fn new_omitted(fingerprint: &Fingerprint, found: &FingerprintMatch<'_>) -> Self {
        match Self::found_section(fingerprint, found) {
            Ok((section, _)) => Self {
                kind: CheckKind::OmittedSection {
                    heading: SectionSummary::with_minimal_path(&section),
                    size: section.byte_size().unwrap_or(0),
                },
            },
            Err(failure) => Self {
                kind: CheckKind::Failed(failure),
            },
        }
    }

    /// The one section `found`, what checking `fingerprint` found, gives, with what checking
    /// found of it.
    ///
    /// # Errors
    ///
    /// Returns why no one section is it: several sections it could be, listed, or none.
    pub fn found_section<'a, 'f>(
        fingerprint: &Fingerprint,
        found: &'f FingerprintMatch<'a>,
    ) -> Result<(Section<'a>, &'f FingerprintSection<'a>), VerifyFailure> {
        match found {
            FingerprintMatch::Found(found) => Ok((found.section(), found)),
            FingerprintMatch::NotUnique(sections) => {
                let candidates = sections.iter().map(SizedSection::from).collect();
                Err(VerifyFailure::FingerprintNotUnique {
                    lines: fingerprint.line_range(),
                    sections: candidates,
                })
            }
            FingerprintMatch::NotFound => Err(VerifyFailure::FingerprintNotFound {
                lines: fingerprint.line_range(),
            }),
        }
    }

    /// The failure when no single section matched the fingerprint, or `None` when one did.
    #[must_use]
    pub fn failure(&self) -> Option<&VerifyFailure> {
        match &self.kind {
            CheckKind::Failed(failure) => Some(failure),
            CheckKind::Section { .. } | CheckKind::OmittedSection { .. } => None,
        }
    }

    /// Whether no one section is found for the fingerprint.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        self.failure().is_some()
    }

    /// Whether no section is found for the fingerprint, which the outline is given after;
    /// several sections it could be are listed instead.
    #[must_use]
    pub fn is_not_found(&self) -> bool {
        matches!(
            self.kind,
            CheckKind::Failed(VerifyFailure::FingerprintNotFound { .. })
        )
    }

    /// Whether this check carries a section change diff that might be suppressed when an
    /// earlier target already wrote the whole section.
    #[must_use]
    pub fn has_change(&self) -> bool {
        matches!(
            &self.kind,
            CheckKind::Section { verdict, .. } if verdict.change.is_some()
        )
    }

    /// The lines of the section the check is about, `None` when no one section is found.
    #[must_use]
    pub fn section_lines(&self) -> Option<LineRange> {
        match &self.kind {
            CheckKind::Section { heading, .. } | CheckKind::OmittedSection { heading, .. } => {
                heading.line_range()
            }
            CheckKind::Failed(_) => None,
        }
    }

    /// Leaves what changed out of the conclusion, keeping its record, with the state and
    /// the new fingerprint: another target gives the lines the change reads in.
    pub fn remove_change(&mut self) {
        if let CheckKind::Section { verdict, .. } = &mut self.kind {
            verdict.change = None;
        }
    }

    /// Writes the conclusion as `render_options` says.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        render_options: RenderOptions,
    ) -> fmt::Result {
        match &self.kind {
            CheckKind::Section {
                heading, verdict, ..
            } => verdict.write(out, heading, render_options),
            CheckKind::OmittedSection { heading, size } => {
                out.write(&Record::more_section_with_size(heading, *size))
            }
            CheckKind::Failed(failure) => {
                for record in failure.records() {
                    out.write(&record)?;
                }
                Ok(())
            }
        }
    }

    /// Writes the record of the conclusion when it does not fit: `@more section` for a
    /// section; nothing for a failure.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_more<W: fmt::Write + ?Sized>(&self, out: &mut RecordSink<'_, W>) -> fmt::Result {
        match &self.kind {
            CheckKind::Section { heading, size, .. }
            | CheckKind::OmittedSection { heading, size } => {
                out.write(&Record::more_section_with_size(heading, *size))
            }
            CheckKind::Failed(_) => Ok(()),
        }
    }

    /// Turns a computed [`ChangeScope`] for `section` into a [`SectionDiff`], clipped before
    /// `nul_line`, keeping a line between two changed ranges only with the first. Returns
    /// `None` when the section starts at or after the NUL line.
    fn change_from_scope(
        scope: ChangeScope,
        section: &Section<'_>,
        nul_line: Option<LineNumber>,
    ) -> Option<SectionDiff> {
        let kept = section.line_range_or_first().clip_before(nul_line)?;
        match scope {
            ChangeScope::WholeSection => Some(SectionDiff::Whole(Excerpt::unwritten(vec![kept]))),
            ChangeScope::BodyRanges(ranges) => {
                let mut blocks = Vec::with_capacity(ranges.len());
                let mut written_before = None;
                for range in ranges {
                    let Some(block) = ChangedBlock::new(range, written_before, nul_line) else {
                        continue;
                    };
                    written_before = range.unchanged_after();
                    blocks.push(Budgeted {
                        item: block,
                        is_included: false,
                    });
                }
                Some(SectionDiff::Blocks(blocks))
            }
        }
    }
}

/// Internal representation of [`FingerprintCheck`], hiding verdict and diff details from callers.
#[derive(Debug, Clone)]
enum CheckKind {
    /// The section found, with its verdict and any planned change diff.
    Section {
        /// The section now.
        heading: SectionSummary,
        /// The section's byte size in the file.
        size: u64,
        /// What checking found of it, boxed: it is far larger than a failure.
        verdict: Box<VerifiedSection>,
    },
    /// A found section skipped after the output was already truncated: only its heading and
    /// size are needed to write `@more section`, avoiding segmenting and diff allocation.
    OmittedSection {
        /// The section now.
        heading: SectionSummary,
        /// The section's byte size in the file.
        size: u64,
    },
    /// No one section is found: none, or several it could be.
    Failed(VerifyFailure),
}

/// Stateless business view that budgets a [`FingerprintCheck`] and reads its changed excerpts
/// and unchanged neighbor lines from the file.
#[derive(Debug, Clone, Copy)]
pub struct FingerprintCheckReader<'a> {
    excerpt_reader: &'a ExcerptReader<'a>,
    render_options: RenderOptions,
}

impl<'a> FingerprintCheckReader<'a> {
    /// Creates a reader using `excerpt_reader` and formatting options `render_options`.
    #[must_use]
    pub fn new(excerpt_reader: &'a ExcerptReader<'a>, render_options: RenderOptions) -> Self {
        Self {
            excerpt_reader,
            render_options,
        }
    }

    /// Settles whether `check` fits under `budget`, reading its change through the excerpt
    /// reader as far as it fits: its records go with the first of its changed parts that fits,
    /// or alone when nothing changed, and with the brief form when the whole section is given.
    /// Returns `false` once the output is cut, except for a failure, which is always required.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of reading or measuring the lines.
    pub fn settle(self, check: &mut FingerprintCheck, budget: &mut Budget) -> Result<bool, Error> {
        let (heading, verdict) = match &mut check.kind {
            CheckKind::Failed(failure) => {
                budget.charge_required(&failure.records())?;
                return Ok(true);
            }
            CheckKind::OmittedSection { .. } => return Ok(false),
            CheckKind::Section {
                heading, verdict, ..
            } => (heading, verdict),
        };
        let Some(change) = verdict.change.as_mut() else {
            return budget.try_add_records(&[verdict.record(heading, self.render_options)]);
        };
        let header = VerifiedSection::record_of(
            verdict.fingerprint.as_ref(),
            verdict.state,
            heading,
            change,
            self.render_options,
        );
        match change {
            SectionDiff::Blocks(blocks) => self.read_changed_blocks(budget, &header, blocks),
            SectionDiff::Whole(_) if self.render_options.is_brief() => {
                Ok(budget.try_add_records(&[header])?)
            }
            SectionDiff::Whole(text) => self.read_whole_change(budget, &header, text),
        }
    }

    /// Reads, for each part of `check` that changed and was written whole, the lines with text
    /// next to it that did not change, each after its number and a hyphen and only when what
    /// is left of `budget` holds it; none in brief mode or once `budget` is truncated.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of reading or measuring the lines.
    pub fn read_unchanged_lines(
        self,
        check: &mut FingerprintCheck,
        budget: &mut Budget,
    ) -> Result<(), Error> {
        if self.render_options.is_brief() || budget.is_truncated() {
            return Ok(());
        }
        let CheckKind::Section { verdict, .. } = &mut check.kind else {
            return Ok(());
        };
        let Some(SectionDiff::Blocks(blocks)) = verdict.change.as_mut() else {
            return Ok(());
        };
        let unchanged_reader = self.excerpt_reader.numbering(LineNumbering::HyphenSpace);
        for block in blocks
            .iter_mut()
            .filter(|block| block.is_included && block.item.text.unwritten_lines().is_empty())
        {
            let ChangedBlock {
                unchanged_before,
                unchanged_after,
                ..
            } = &mut block.item;
            for slot in [unchanged_before, unchanged_after].into_iter().flatten() {
                if budget.is_truncated() {
                    return Ok(());
                }
                let UnchangedLine::Pending(line) = *slot else {
                    continue;
                };
                let range = LineRange::from(line);
                let excerpt = unchanged_reader
                    .read_whole(std::slice::from_ref(&range), |size| {
                        Ok(budget.try_add_whole_text(size))
                    })?;
                if !excerpt.written_lines().is_empty() {
                    *slot = UnchangedLine::Read(Box::new(excerpt));
                }
            }
        }
        Ok(())
    }

    /// Settles whether the whole section fits: `header` and its `@text` record, with `text`
    /// read as far as it fits.
    fn read_whole_change(
        self,
        budget: &mut Budget,
        header: &Record<'_>,
        text: &mut Excerpt,
    ) -> Result<bool, Error> {
        let mut transaction = budget.begin();
        let is_added =
            transaction.stage_record(header)? && transaction.stage_record(&text.text_record())?;
        if !is_added {
            return Ok(false);
        }
        self.excerpt_reader
            .read_into(text, |size| transaction.stage_text_line(size))?;
        let is_read = !text.written_lines().is_empty() || text.unwritten_lines().is_empty();
        Ok(is_read && transaction.commit_if_accepted())
    }

    /// Settles which of `blocks` fit, each with its `@block` record and, unless brief, its
    /// lines read as far as they fit, `header` going with the first; `header` alone when empty.
    fn read_changed_blocks(
        self,
        budget: &mut Budget,
        header: &Record<'_>,
        blocks: &mut [Budgeted<ChangedBlock>],
    ) -> Result<bool, Error> {
        if blocks.is_empty() {
            return budget.try_add_records(std::slice::from_ref(header));
        }
        let is_brief = self.render_options.is_brief();
        let mut is_header_written = false;
        for block in blocks {
            let text = &mut block.item.text;
            let mut transaction = budget.begin();
            let is_added = (is_header_written || transaction.stage_record(header)?)
                && transaction.stage_record(&SectionDiff::block_record(text))?
                && (is_brief || transaction.stage_record(&text.text_record())?);
            if is_added && !is_brief {
                self.excerpt_reader
                    .read_into(text, |size| transaction.stage_text_line(size))?;
            }
            block.is_included = is_added
                && (is_brief || !text.written_lines().is_empty())
                && transaction.commit_if_accepted();
            is_header_written |= block.is_included;
        }
        Ok(is_header_written)
    }
}

/// What checking a section's fingerprint found: its new fingerprint when it moved or changed,
/// `None` with the brief form when it moved; its state; whether it is the same under a parent
/// heading line that is not the one kept; and what changed, `None` when it is the same or
/// moved.
#[derive(Debug, Clone)]
struct VerifiedSection {
    fingerprint: Option<FingerprintWords>,
    state: FingerprintState,
    is_parent_different: bool,
    change: Option<SectionDiff>,
}

impl VerifiedSection {
    /// A changed section reports its new fingerprint even if its text is cut or skipped.
    /// A moved section reports one only outside brief mode.
    fn should_report_new_fingerprint(
        state: FingerprintState,
        render_options: RenderOptions,
    ) -> bool {
        match state {
            FingerprintState::Same => false,
            FingerprintState::Moved => !render_options.is_brief(),
            FingerprintState::Changed => true,
        }
    }

    /// The `@section` record of `heading`, with the new fingerprint, the state and whether
    /// the parent heading line is another.
    fn record<'a>(
        &'a self,
        heading: &'a SectionSummary,
        render_options: RenderOptions,
    ) -> Record<'a> {
        match &self.change {
            Some(change) => Self::record_of(
                self.fingerprint.as_ref(),
                self.state,
                heading,
                change,
                render_options,
            ),
            None => Record {
                fingerprint: self.fingerprint.as_ref(),
                state: Some(self.state),
                parent: self.is_parent_different.then_some(ParentState::Different),
                ..Record::section(heading)
            },
        }
    }

    /// The `@section` record of `heading` with `fingerprint` and `state`, above `change`:
    /// when the whole section is written under it, whose first line is the heading, its
    /// heading path as the label only when that line does not lead back to the section alone.
    fn record_of<'a>(
        fingerprint: Option<&'a FingerprintWords>,
        state: FingerprintState,
        heading: &'a SectionSummary,
        change: &SectionDiff,
        render_options: RenderOptions,
    ) -> Record<'a> {
        let is_whole_written =
            matches!(change, SectionDiff::Whole(_)) && !render_options.is_brief();
        let record = if is_whole_written {
            Record::section_above_heading(heading)
        } else {
            Record::section(heading)
        };
        Record {
            fingerprint,
            state: Some(state),
            ..record
        }
    }

    /// Writes the record of the section, then its change.
    fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        heading: &SectionSummary,
        render_options: RenderOptions,
    ) -> fmt::Result {
        out.write(&self.record(heading, render_options))?;
        if let Some(change) = &self.change {
            change.write(out, render_options)?;
        }
        Ok(())
    }
}

/// What a section that changed tells of the change.
#[derive(Debug, Clone)]
enum SectionDiff {
    /// The segments tell the parts that changed: each with its lines read in, in line order.
    Blocks(Vec<Budgeted<ChangedBlock>>),
    /// They tell none: all the lines of the section now, read in.
    Whole(Excerpt),
}

impl SectionDiff {
    /// The `@block` record of a part that changed, joining `text`'s written and unwritten
    /// lines without allocating.
    fn block_record(text: &Excerpt) -> Record<'_> {
        Record {
            lines: text.written_lines(),
            extra_lines: text.unwritten_lines(),
            state: Some(FingerprintState::Changed),
            ..Record::new(RecordKind::Block)
        }
    }

    /// Writes the change, its records, then one `@more text` with the lines not written. With
    /// the brief form, the records alone, and nothing for the whole section.
    fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        render_options: RenderOptions,
    ) -> fmt::Result {
        match self {
            Self::Blocks(blocks) => {
                let mut more = Vec::new();
                for block in blocks {
                    let text = &block.item.text;
                    if !block.is_included {
                        more.extend_from_slice(text.written_lines());
                        more.extend_from_slice(text.unwritten_lines());
                        continue;
                    }
                    out.write(&Self::block_record(text))?;
                    if !render_options.is_brief() {
                        out.write(&text.text_record())?;
                        block.item.write_with(out)?;
                        more.extend_from_slice(text.unwritten_lines());
                    }
                }
                if more.is_empty() {
                    return Ok(());
                }
                out.write(&Record {
                    summarize_lines: render_options.size_limit().is_some(),
                    ..Record::more_text(&more)
                })
            }
            Self::Whole(text) => {
                if render_options.is_brief() {
                    return Ok(());
                }
                out.write(&text.text_record())?;
                text.write_to_record(out)?;
                let unwritten = text.unwritten_lines();
                if unwritten.is_empty() {
                    return Ok(());
                }
                out.write(&Record {
                    summarize_lines: render_options.size_limit().is_some(),
                    ..Record::more_text(unwritten)
                })
            }
        }
    }
}

/// An unchanged neighbor line adjacent to a changed block: stays a compact line number until
/// the final budget pass actually reads it into a boxed [`Excerpt`].
#[derive(Debug, Clone)]
enum UnchangedLine {
    Pending(LineNumber),
    Read(Box<Excerpt>),
}

/// A part of a section that changed, as a check writes it: its lines, and on either side the
/// nearest line with text of the section that did not change, `None` on a side without one.
/// Those two are read in only with what is left of the limit once the rest of the result is
/// settled, and are written after their number and a hyphen, as `find` writes a line around
/// a hit, around the lines that changed.
#[derive(Debug, Clone)]
struct ChangedBlock {
    text: Excerpt,
    unchanged_before: Option<UnchangedLine>,
    unchanged_after: Option<UnchangedLine>,
}

impl ChangedBlock {
    /// The part `range` tells, cut before `nul_line`, with the lines next to it that did not
    /// change and are before that line too; the one before it left out when it is
    /// `written_before`, the line after the part before, so that no line is written twice.
    /// `None` when the part starts at or after the line of the NUL.
    fn new(
        range: ChangedRange,
        written_before: Option<LineNumber>,
        nul_line: Option<LineNumber>,
    ) -> Option<Self> {
        let lines = range.lines().clip_before(nul_line)?;
        let pending = |line: Option<LineNumber>| {
            line.filter(|&line| nul_line.is_none_or(|nul_line| line < nul_line))
                .map(UnchangedLine::Pending)
        };
        Some(Self {
            text: Excerpt::unwritten(vec![lines]),
            unchanged_before: pending(
                range
                    .unchanged_before()
                    .filter(|&line| Some(line) != written_before),
            ),
            unchanged_after: pending(range.unchanged_after()),
        })
    }

    /// Writes, or counts, the line before that did not change, the lines that changed, and
    /// the line after that did not change, each as far as it was read in.
    fn write_with<W: fmt::Write + ?Sized>(&self, out: &mut RecordSink<'_, W>) -> fmt::Result {
        if let Some(UnchangedLine::Read(unchanged)) = &self.unchanged_before {
            unchanged.write_to_record(out)?;
        }
        self.text.write_to_record(out)?;
        if let Some(UnchangedLine::Read(unchanged)) = &self.unchanged_after {
            unchanged.write_to_record(out)?;
        }
        Ok(())
    }
}

/// Why a fingerprint handed back gives no section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyFailure {
    /// The fingerprint's section is not found: the lines the section had.
    FingerprintNotFound {
        /// The original line range encoded in the fingerprint.
        lines: LineRange,
    },
    /// The fingerprint's section is not where it was, and several sections could be it.
    FingerprintNotUnique {
        /// The original line range encoded in the fingerprint.
        lines: LineRange,
        /// The candidate sections in line order.
        sections: Vec<SizedSection>,
    },
}

impl VerifyFailure {
    /// The records of the failure.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        match self {
            Self::FingerprintNotFound { lines } => vec![Record {
                subject: Some(RecordSubject::Section),
                lines: std::slice::from_ref(lines),
                tail: Some(self),
                ..Record::new(RecordKind::Error)
            }],
            Self::FingerprintNotUnique { lines, sections } => {
                let error = Record {
                    subject: Some(RecordSubject::Section),
                    lines: std::slice::from_ref(lines),
                    tail: Some(self),
                    ..Record::new(RecordKind::Error)
                };
                std::iter::once(error)
                    .chain(sections.iter().map(SizedSection::record))
                    .collect()
            }
        }
    }
}

/// The end of the failure's `@error` record: not found or not unique.
impl fmt::Display for VerifyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FingerprintNotFound { .. } => Record::write_not_found(f),
            Self::FingerprintNotUnique { .. } => f.write_str("not unique"),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::document::layout::{LineNumber, LineRange};

    use super::VerifyFailure;

    #[test]
    fn missing_fingerprint_writes_not_found_on_its_old_lines() {
        let lines =
            LineRange::new(LineNumber::new(3).unwrap(), LineNumber::new(5).unwrap()).unwrap();
        let failure = VerifyFailure::FingerprintNotFound { lines };
        assert_eq!(failure.to_string(), "not found");
        let records = failure.records();
        assert_eq!(records.len(), 1);
        let written = records[0].to_string();
        assert!(
            written.contains("@error section 3-5 not found"),
            "{written}"
        );
    }
}
