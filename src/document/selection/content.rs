// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Target selection for `read`: turns resolved matches into NUL-clipped [`TargetContent`]
//! entries before reading any file lines. Clips line targets before recognizing whole sections
//! so a NUL-truncated range never carries a whole-section fingerprint, enforces the 8 KiB
//! multi-match candidate cap with early stopping, and defers degradation and fingerprint
//! hashing until the composer knows an item will be read.

use std::fmt;

use crate::document::fingerprint::FingerprintWords;
use crate::document::format::FileFormat;
use crate::document::layout::{self, Layout, LineNumber, LineRange, Section, SectionSummary};
use crate::document::matcher::{HeadingMatch, LinesMatch, LinesTarget};
use crate::document::output::{
    Excerpt, FingerprintCheck, Record, RecordKind, RecordSink, RecordSubject, RenderOptions,
    ScopeHeadingNotFound, SizedSection,
};

use super::{CANDIDATE_BYTES, InvalidReadTarget, ReadMatch};

/// The most similar headings suggested under a missing heading in `read`.
const MAX_SIMILAR_HEADINGS: usize = 3;

/// A section selected by depth before applying the output budget. Uses separate lifetimes for
/// the temporary `&Section` borrow and the underlying `&Layout` so callers can stream sections
/// without collecting an intermediate `Vec<Section<'_>>`.
pub struct SectionSelection<'s, 'a> {
    section: &'s Section<'a>,
    selected_ranges: Vec<LineRange>,
    /// Layout `Section` views kept until materialized into [`SizedSection`], so overflowed
    /// heading candidates never compute minimal paths for omitted subsections.
    omitted_headings: Vec<Section<'a>>,
}

impl<'s, 'a> SectionSelection<'s, 'a> {
    /// Selects the runs between omitted subsections once, without reading any lines.
    #[must_use]
    pub fn new(section: &'s Section<'a>, depth: Option<usize>) -> Self {
        let mut omitted_headings = Vec::new();
        if let Some(depth) = depth {
            Self::push_omitted(section, depth, &mut omitted_headings);
        }
        let selected_ranges = layout::subtract_sorted(
            section.line_range_or_first(),
            omitted_headings.iter().map(Section::line_range_or_first),
        );
        Self {
            section,
            selected_ranges,
            omitted_headings,
        }
    }

    /// The selected line ranges of this section.
    #[must_use]
    pub fn selected_ranges(&self) -> &[LineRange] {
        &self.selected_ranges
    }

    /// Materializes the selection into a NUL-clipped [`TargetContent`]. Returns `None` if no
    /// selected lines remain before `nul_line`. Only a depth-complete, unclipped section stays
    /// eligible for lazy whole-section fingerprinting.
    #[must_use]
    pub fn into_content(self, nul_line: Option<LineNumber>) -> Option<TargetContent> {
        let heading = SectionSummary::with_minimal_path(self.section);
        let is_nul_clipped = nul_line
            .is_some_and(|nul| heading.line_range().is_some_and(|range| range.end() >= nul));
        let can_fingerprint = self.omitted_headings.is_empty() && !is_nul_clipped;
        let mut texts = if self.selected_ranges.len() <= 1 {
            SectionTexts::One(Excerpt::unwritten(self.selected_ranges))
        } else {
            SectionTexts::Many(
                self.selected_ranges
                    .into_iter()
                    .map(|run| Excerpt::unwritten(vec![run]))
                    .collect(),
            )
        };
        if let Some(nul) = nul_line
            && !texts.clip_at_nul(nul)
        {
            return None;
        }
        let omitted_headings = self
            .omitted_headings
            .into_iter()
            .filter(|section| {
                nul_line
                    .is_none_or(|nul| section.line_range().is_none_or(|range| range.start() < nul))
            })
            .map(|section| SizedSection::from(&section))
            .collect();
        Some(TargetContent::Section(SectionContent {
            heading,
            size: self.section.byte_size().unwrap_or(0),
            fingerprint: None,
            can_fingerprint,
            texts,
            omitted_headings,
        }))
    }

    /// Lists the first headings beyond `depth` in line order, skipping their descendants.
    fn push_omitted(section: &Section<'a>, depth: usize, omitted_headings: &mut Vec<Section<'a>>) {
        for subsection in section.subsections() {
            match depth.checked_sub(1) {
                None => omitted_headings.push(subsection),
                Some(below) => Self::push_omitted(&subsection, below, omitted_headings),
            }
        }
    }
}

/// Appends what `read_match` produces (clipped before `nul_line`) directly into `out`,
/// avoiding temporary single-element `Vec` allocations, and returns whether a missing heading
/// calls for a fallback outline.
pub fn push_target_contents(
    layout: &Layout,
    read_match: ReadMatch<'_>,
    depth: Option<usize>,
    render_options: RenderOptions,
    nul_line: Option<LineNumber>,
    out: &mut Vec<TargetContent>,
) -> bool {
    match read_match {
        ReadMatch::Heading {
            heading_match: HeadingMatch::Found(sections),
            ..
        } => {
            push_heading_sections(layout, &sections, depth, nul_line, out);
            false
        }
        ReadMatch::Heading {
            target,
            requested,
            heading_match: HeadingMatch::NotFound,
        } => {
            let similar = target
                .closest_sections(layout, MAX_SIMILAR_HEADINGS)
                .iter()
                .map(SizedSection::from)
                .collect();
            out.push(TargetContent::Failed(ReadFailure::HeadingNotFound {
                requested: requested.to_owned(),
                similar,
                format: layout.format(),
            }));
            true
        }
        ReadMatch::Fingerprint {
            fingerprint,
            fingerprint_match,
        } => {
            out.push(TargetContent::Fingerprint(FingerprintCheck::new(
                layout,
                fingerprint,
                &fingerprint_match,
                render_options,
            )));
            false
        }
        ReadMatch::Lines {
            target,
            lines_match,
        } => {
            if let Some(item) = select_lines(layout, target, lines_match, nul_line) {
                out.push(item);
            }
            false
        }
        ReadMatch::Invalid(failure) => {
            out.push(TargetContent::Failed(ReadFailure::Invalid(failure.clone())));
            false
        }
    }
}

/// Selects the sorted, deduplicated whole sections for `find --whole` in a single fused pass
/// without an intermediate `Vec<Section<'_>>`.
#[must_use]
pub fn select_sections(
    layout: &Layout,
    heading_lines: impl IntoIterator<Item = LineNumber>,
    nul_line: Option<LineNumber>,
) -> Vec<TargetContent> {
    let mut lines: Vec<LineNumber> = heading_lines.into_iter().collect();
    lines.sort_unstable();
    lines.dedup();
    lines
        .into_iter()
        .filter_map(|line| layout.section_starting_at(line))
        .filter_map(|section| SectionSelection::new(&section, None).into_content(nul_line))
        .collect()
}

/// Clips an unwritten [`Excerpt`] before `nul_line`; returns `false` when no lines remain.
pub fn clip_excerpt_at_nul(excerpt: &mut Excerpt, nul_line: LineNumber) -> bool {
    let kept: Vec<LineRange> = excerpt
        .unwritten_lines()
        .iter()
        .filter_map(|run| run.clip_before(Some(nul_line)))
        .collect();
    if kept.is_empty() {
        return false;
    }
    *excerpt = Excerpt::unwritten(kept);
    true
}

/// Pushes a heading's matched sections, streaming against [`CANDIDATE_BYTES`] so overflowed
/// multi-match headings stop early and emit only heading lines.
fn push_heading_sections(
    layout: &Layout,
    sections: &[Section<'_>],
    depth: Option<usize>,
    nul_line: Option<LineNumber>,
    out: &mut Vec<TargetContent>,
) {
    if let [section] = sections {
        if let Some(item) = SectionSelection::new(section, depth).into_content(nul_line) {
            out.push(item);
        }
        return;
    }
    if depth.is_none() {
        let fits = sections
            .iter()
            .try_fold(CANDIDATE_BYTES, |left, section| {
                left.checked_sub(layout.range_output_bytes(section.line_range_or_first()))
            })
            .is_some();
        if !fits {
            push_candidate_headings(sections, nul_line, out);
            return;
        }
        for section in sections {
            if let Some(item) = SectionSelection::new(section, None).into_content(nul_line) {
                out.push(item);
            }
        }
        return;
    }
    let mut left = CANDIDATE_BYTES;
    let mut selections = Vec::with_capacity(sections.len());
    for section in sections {
        let selection = SectionSelection::new(section, depth);
        let Some(next) = selection
            .selected_ranges()
            .iter()
            .try_fold(left, |rem, &range| {
                rem.checked_sub(layout.range_output_bytes(range))
            })
        else {
            push_candidate_headings(sections, nul_line, out);
            return;
        };
        left = next;
        selections.push(selection);
    }
    for selection in selections {
        if let Some(item) = selection.into_content(nul_line) {
            out.push(item);
        }
    }
}

fn push_candidate_headings(
    sections: &[Section<'_>],
    nul_line: Option<LineNumber>,
    out: &mut Vec<TargetContent>,
) {
    let headings: Vec<SizedSection> = sections
        .iter()
        .filter(|section| {
            nul_line.is_none_or(|nul| section.line_range().is_none_or(|range| range.start() < nul))
        })
        .map(SizedSection::from)
        .collect();
    if !headings.is_empty() {
        out.push(TargetContent::Headings(headings));
    }
}

/// Selects lines pointed at by number, clipping before `nul_line` FIRST so a NUL-truncated
/// range never matches a whole section or carries a whole-section fingerprint.
fn select_lines(
    layout: &Layout,
    target: &LinesTarget,
    lines_match: LinesMatch,
    nul_line: Option<LineNumber>,
) -> Option<TargetContent> {
    match lines_match {
        LinesMatch::Found { lines } => {
            let kept = lines.clip_before(nul_line)?;
            let is_whole_section = kept == lines
                && layout
                    .section_starting_at(kept.start())
                    .is_some_and(|section| section.line_range() == Some(kept));
            Some(TargetContent::Lines(LinesContent {
                section: layout
                    .section_containing(kept.start())
                    .map(|section| SectionSummary::with_minimal_path(&section)),
                lines,
                is_whole_section,
                fingerprint: None,
                text: Excerpt::unwritten(vec![kept]),
            }))
        }
        LinesMatch::NotFound => Some(TargetContent::Failed(ReadFailure::LinesNotFound(
            target.line_range(),
        ))),
    }
}

/// What one `read` target gives.
#[derive(Debug, Clone)]
pub enum TargetContent {
    /// A section.
    Section(SectionContent),
    /// A run of lines.
    Lines(LinesContent),
    /// What checking a fingerprint handed back gives.
    Fingerprint(FingerprintCheck),
    /// The heading lines of several sections, listed instead of their text when that text is
    /// over [`CANDIDATE_BYTES`] in UTF-8.
    Headings(Vec<SizedSection>),
    /// The target gives nothing.
    Failed(ReadFailure),
}

impl TargetContent {
    /// Whether the target gives nothing, or checking its fingerprint found no one section.
    #[must_use]
    pub fn is_failed(&self) -> bool {
        match self {
            Self::Failed(_) => true,
            Self::Fingerprint(checked) => checked.is_failed(),
            Self::Section(_) | Self::Lines(_) | Self::Headings(_) => false,
        }
    }

    /// The lines read in to be written, in line order; empty for a failure, headings, and
    /// what checking a fingerprint gives.
    pub fn written_lines(&self) -> impl Iterator<Item = LineRange> + '_ {
        self.excerpts()
            .iter()
            .flat_map(|text| text.written_lines().iter().copied())
    }

    /// The lines still to be read, in line order; empty for a failure, headings, and what
    /// checking a fingerprint gives.
    pub fn unwritten_lines(&self) -> impl Iterator<Item = LineRange> + '_ {
        self.excerpts()
            .iter()
            .flat_map(|text| text.unwritten_lines().iter().copied())
    }

    /// The lines still to be read coalesced into non-touching runs, in line order.
    pub fn joined_lines(&self) -> impl Iterator<Item = LineRange> + '_ {
        layout::coalesce_sorted(self.unwritten_lines())
    }

    /// The lines the content is about, whatever part of them it writes: all of a section, the
    /// lines pointed at, the section a check is about; `None` for headings and a failure.
    #[must_use]
    pub fn extent(&self) -> Option<LineRange> {
        match self {
            Self::Section(section) => section.heading.line_range(),
            Self::Lines(lines) => Some(lines.lines),
            Self::Fingerprint(checked) => checked.section_lines(),
            Self::Headings(_) | Self::Failed(_) => None,
        }
    }

    /// The line ranges of omitted subsections for a section target; empty for other targets.
    pub fn omitted_heading_ranges(&self) -> impl Iterator<Item = LineRange> + '_ {
        let omitted: &[SizedSection] = match self {
            Self::Section(section) => &section.omitted_headings,
            Self::Lines(_) | Self::Fingerprint(_) | Self::Headings(_) | Self::Failed(_) => &[],
        };
        omitted
            .iter()
            .filter_map(|item| item.heading().line_range())
    }

    /// The lines that `@more` records of a written section or lines item cover: those left
    /// unwritten, plus omitted subsections; none for other targets.
    pub fn omitted_record_lines(&self) -> impl Iterator<Item = LineRange> + '_ {
        self.unwritten_lines().chain(self.omitted_heading_ranges())
    }

    /// Whether the lines already written by this target cover every line of `target`.
    #[must_use]
    pub fn covers_written_range(&self, target: LineRange) -> bool {
        self.extent().is_some_and(|e| e.contains_range(target))
            && layout::covers_range(self.written_lines(), target)
    }

    /// The `@text` record of `text`, the lines given of a part of lines `lines`: that of the
    /// text, and with the lines written too when they are not all of the part, as when a cut
    /// at a NUL or the sections left out take some of them.
    #[must_use]
    pub fn text_record(text: &Excerpt, lines: Option<LineRange>) -> Record<'_> {
        let record = text.text_record();
        let count: u64 = text
            .written_lines()
            .iter()
            .map(|run| u64::from(run.line_count()))
            .sum();
        if record.lines.is_empty()
            && lines.is_none_or(|lines| count != u64::from(lines.line_count()))
        {
            return Record {
                lines: text.written_lines(),
                ..record
            };
        }
        record
    }

    /// Writes the content that fits as `render_options` says.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        render_options: RenderOptions,
    ) -> fmt::Result {
        match self {
            Self::Fingerprint(checked) => checked.write(out, render_options),
            Self::Section(section) => section.write(out, render_options),
            Self::Lines(lines) => {
                if !render_options.is_brief() {
                    out.write(&lines.record())?;
                    out.write(&Self::text_record(&lines.text, Some(lines.lines)))?;
                }
                lines.text.write_to_record(out)?;
                if !lines.text.unwritten_lines().is_empty() {
                    let record = Record {
                        summarize_lines: render_options.size_limit().is_some(),
                        ..Record::more_text(lines.text.unwritten_lines())
                    };
                    out.write(&record)?;
                }
                Ok(())
            }
            Self::Headings(headings) => {
                for item in headings {
                    out.write(&item.heading_record())?;
                }
                Ok(())
            }
            Self::Failed(failure) => {
                for record in failure.records() {
                    out.write(&record)?;
                }
                Ok(())
            }
        }
    }

    /// Writes the record of the content when it does not fit: `@more section` for a section,
    /// `@more text` with the lines for lines; nothing for a failure, or for no lines.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_more<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        render_options: RenderOptions,
    ) -> fmt::Result {
        match self {
            Self::Section(section) => out.write(&Record::more_section_with_size(
                &section.heading,
                section.size,
            )),
            Self::Lines(lines) if !lines.text.unwritten_lines().is_empty() => out.write(&Record {
                summarize_lines: render_options.size_limit().is_some(),
                ..Record::more_text(lines.text.unwritten_lines())
            }),
            Self::Headings(headings) => {
                for item in headings {
                    out.write(&item.more_record())?;
                }
                Ok(())
            }
            Self::Fingerprint(checked) => checked.write_more(out),
            Self::Lines(_) | Self::Failed(_) => Ok(()),
        }
    }

    /// The runs of lines of a section or of lines; none for the other contents.
    fn excerpts(&self) -> &[Excerpt] {
        match self {
            Self::Section(section) => section.texts.as_slice(),
            Self::Lines(lines) => std::slice::from_ref(&lines.text),
            Self::Fingerprint(_) | Self::Failed(_) | Self::Headings(_) => &[],
        }
    }
}

/// The runs of lines of a section: one run when no omitted subsection sits between kept
/// lines, avoiding an extra list allocation, or several runs separated by omitted subsections.
#[derive(Debug, Clone)]
pub enum SectionTexts {
    One(Excerpt),
    Many(Vec<Excerpt>),
}

impl SectionTexts {
    /// The runs as a slice, in line order.
    #[must_use]
    pub fn as_slice(&self) -> &[Excerpt] {
        match self {
            Self::One(text) => std::slice::from_ref(text),
            Self::Many(texts) => texts.as_slice(),
        }
    }

    /// The runs as a mutable slice, in line order.
    #[must_use]
    pub fn as_mut_slice(&mut self) -> &mut [Excerpt] {
        match self {
            Self::One(text) => std::slice::from_mut(text),
            Self::Many(texts) => texts.as_mut_slice(),
        }
    }

    /// Clips each run before `nul_line`; returns `false` when no lines remain.
    fn clip_at_nul(&mut self, nul_line: LineNumber) -> bool {
        match self {
            Self::One(text) => clip_excerpt_at_nul(text, nul_line),
            Self::Many(texts) => {
                texts.retain_mut(|text| clip_excerpt_at_nul(text, nul_line));
                !texts.is_empty()
            }
        }
    }
}

/// A section read: its heading and lines, its byte size, its fingerprint when written whole,
/// its selected line runs, and omitted subsections in line order. Carries no planning-only
/// degradation backup or flag.
#[derive(Debug, Clone)]
pub struct SectionContent {
    pub heading: SectionSummary,
    pub size: u64,
    pub fingerprint: Option<FingerprintWords>,
    pub can_fingerprint: bool,
    pub texts: SectionTexts,
    pub omitted_headings: Vec<SizedSection>,
}

impl SectionContent {
    /// Replaces this section's runs with `own_lines` and its omitted headings with
    /// `direct_subsections` after it overflows the byte limit.
    pub fn degrade(&mut self, own_lines: LineRange, direct_subsections: Vec<SizedSection>) {
        self.fingerprint = None;
        self.can_fingerprint = false;
        self.texts = SectionTexts::One(Excerpt::unwritten(vec![own_lines]));
        self.omitted_headings = direct_subsections;
    }

    /// The `@section` record, its heading path as the label only when the heading, the first
    /// line of the text, does not lead back to the section alone.
    #[must_use]
    pub fn section_record<'a>(
        heading: &'a SectionSummary,
        fingerprint: Option<&'a FingerprintWords>,
    ) -> Record<'a> {
        Record {
            fingerprint,
            ..Record::section_above_heading(heading)
        }
    }

    /// Writes the section that fits: `@section`, then its written runs, omitted
    /// `@more section` records with `bytes=`, and any limit-cut `@more text` record in line
    /// order.
    fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        render_options: RenderOptions,
    ) -> fmt::Result {
        if !render_options.is_brief() {
            out.write(&Self::section_record(
                &self.heading,
                self.fingerprint.as_ref(),
            ))?;
        }
        let texts = self.texts.as_slice();
        let more_text_owned: Vec<LineRange>;
        let more_text: &[LineRange] = match texts {
            [only] => only.unwritten_lines(),
            _ if texts.iter().any(|text| !text.unwritten_lines().is_empty()) => {
                more_text_owned = texts
                    .iter()
                    .flat_map(|text| text.unwritten_lines().iter().copied())
                    .collect();
                &more_text_owned
            }
            _ => &[],
        };
        let mut more_text_start = more_text.first().copied().map(LineRange::start);
        let mut text_index = 0;
        let mut omitted_index = 0;
        loop {
            while let Some(text) = texts.get(text_index) {
                if !text.written_lines().is_empty() {
                    break;
                }
                text_index += 1;
            }
            let next_text = texts
                .get(text_index)
                .and_then(|text| Some((text, text.written_lines().first()?.start())));
            let next_omitted = self
                .omitted_headings
                .get(omitted_index)
                .and_then(|item| Some((item, item.heading().line_range()?.start())));
            match (next_text, next_omitted, more_text_start) {
                (None, None, None) => break,
                (Some((text, t)), o, m)
                    if o.is_none_or(|(_, o)| t <= o) && m.is_none_or(|m| t <= m) =>
                {
                    text_index += 1;
                    if !render_options.is_brief() {
                        out.write(&TargetContent::text_record(text, self.heading.line_range()))?;
                    }
                    text.write_to_record(out)?;
                }
                (_, Some((item, o)), m) if m.is_none_or(|m| o <= m) => {
                    omitted_index += 1;
                    out.write(&item.more_record())?;
                }
                _ => {
                    more_text_start = None;
                    out.write(&Record {
                        summarize_lines: render_options.size_limit().is_some(),
                        ..Record::more_text(more_text)
                    })?;
                }
            }
        }
        Ok(())
    }
}

/// A run of lines read: the smallest section its first line is in, `None` before the first
/// heading; whether it matches a whole unclipped section; its fingerprint once settled whole;
/// its requested range; and its excerpt.
#[derive(Debug, Clone)]
pub struct LinesContent {
    pub section: Option<SectionSummary>,
    pub lines: LineRange,
    pub is_whole_section: bool,
    pub fingerprint: Option<FingerprintWords>,
    pub text: Excerpt,
}

impl LinesContent {
    /// The `@lines` record, with the heading path of the section the lines are in as the
    /// label; without a label before the first heading. Lines that are a whole section and
    /// written whole have the `@section` record a heading gives it instead, with its
    /// fingerprint.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        Self::record_for(
            self.section.as_ref(),
            self.fingerprint.as_ref(),
            &self.lines,
        )
    }

    /// Disjoint-borrow form of [`Self::record`] so callers can stage the header while borrowing
    /// `self.text` mutably.
    #[must_use]
    pub fn record_for<'a>(
        section: Option<&'a SectionSummary>,
        fingerprint: Option<&'a FingerprintWords>,
        lines: &'a LineRange,
    ) -> Record<'a> {
        if let (Some(words), Some(section)) = (fingerprint, section) {
            return Record {
                fingerprint: Some(words),
                ..Record::section_above_heading(section)
            };
        }
        Record {
            is_path_ambiguous: section.is_some_and(SectionSummary::is_path_ambiguous),
            label: section.and_then(SectionSummary::label),
            lines: std::slice::from_ref(lines),
            ..Record::new(RecordKind::Lines)
        }
    }
}

/// Why a target of `read` gives nothing: a heading that lands on no section, line numbers
/// whose first line is not in the file, or an invalid explicit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadFailure {
    /// A requested heading lands on no section, with up to three similar sections.
    HeadingNotFound {
        requested: String,
        similar: Vec<SizedSection>,
        format: FileFormat,
    },
    /// The first line asked for is not in the file.
    LinesNotFound(LineRange),
    /// An explicit fingerprint or line target that did not parse.
    Invalid(InvalidReadTarget),
}

impl ReadFailure {
    /// The records of the failure.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        match self {
            Self::HeadingNotFound {
                requested, similar, ..
            } => {
                let mut records = Vec::with_capacity(1 + similar.len());
                records.push(Record {
                    subject: Some(RecordSubject::Section),
                    label: Some(requested),
                    tail: Some(self),
                    ..Record::new(RecordKind::Error)
                });
                for item in similar {
                    records.push(item.similar_record());
                }
                records
            }
            Self::LinesNotFound(lines) => vec![Record {
                subject: Some(RecordSubject::Lines),
                lines: std::slice::from_ref(lines),
                tail: Some(self),
                ..Record::new(RecordKind::Error)
            }],
            Self::Invalid(failure) => failure.records(),
        }
    }
}

/// The end of the failure's `@error` record.
impl fmt::Display for ReadFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HeadingNotFound { format, .. } => ScopeHeadingNotFound::write_end(f, *format),
            Self::LinesNotFound(_) => Record::write_not_found(f),
            Self::Invalid(failure) => fmt::Display::fmt(failure, f),
        }
    }
}
