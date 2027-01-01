// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Composing and rendering the targeted contents of a `read` result (including fingerprint-only
//! checks and `find --whole` sections): settles targets under the output budget in plan order,
//! reads excerpts only for items that fit, degrades overflowing sections lazily, and renders
//! the resulting [`SelectedContent`].

use std::fmt;

use crate::document::encoding::FileEncoding;
use crate::document::fingerprint::{Fingerprint, FingerprintMatch, FingerprintWords};
use crate::document::layout::{
    Layout, LayoutReader, LineNumber, LineRange, LineRangeSet, ScanPlan, Section,
};
use crate::document::output::{
    Budget, Budgeted, Excerpt, ExcerptReader, FileFailure, FingerprintCheck,
    FingerprintCheckReader, LineNumbering, Record, RecordSink, RenderOptions, SizedSection,
};
use crate::document::view::DocumentView;

use super::content::{self, LinesContent, SectionContent, TargetContent};
use super::outline::{DocumentOutline, OutlineComposer};
use super::plan::{self, NestedOmissionPolicy, ReadPlan};
use crate::error::Error;

use super::{DocumentContent, ReadMatch};

/// Composes the result of `read` from where the targets land: reads the lines it writes out
/// through the reader it borrows, and builds fallback outlines with the document's specified
/// encoding when a heading or fingerprint misses.
#[derive(Debug, Clone, Copy)]
pub struct ReadComposer<'a> {
    layout_reader: LayoutReader<'a>,
    specified_encoding: Option<FileEncoding>,
}

impl<'a> ReadComposer<'a> {
    /// What [`Self::compose_sections`] needs the layout scanned for, as a heading target does:
    /// the headings with their normalized text, which the heading paths of the sections and
    /// their subsections are compared by, the value column and the written column.
    pub const SECTIONS_PLAN: ScanPlan = ScanPlan::NORMALIZED_HEADINGS
        .union(ScanPlan::PREFIX_HASHES)
        .union(ScanPlan::OUTPUT_BYTES);

    /// The composer of a result that reads lines through `layout_reader`.
    #[must_use]
    pub fn new(layout_reader: LayoutReader<'a>, specified_encoding: Option<FileEncoding>) -> Self {
        Self {
            layout_reader,
            specified_encoding,
        }
    }

    /// The composer bound to `view`'s layout reader and specified encoding.
    #[must_use]
    pub fn from_view(view: DocumentView<'a>) -> Self {
        Self::new(view.layout_reader(), view.specified_encoding())
    }

    /// Whether `layout` already holds what [`Self::compose_sections`] needs for `heading_lines`,
    /// including the hashes a section fingerprint writes. A sparse scan that indexed those
    /// sections and their parent heading lines can write `fp=` without a whole-file layout.
    #[must_use]
    pub fn layout_serves_sections(layout: &Layout, heading_lines: &[LineNumber]) -> bool {
        layout.has_plan(Self::SECTIONS_PLAN)
            && heading_lines.iter().all(|&line| {
                layout.section_starting_at(line).is_some_and(|section| {
                    let indexed = section.line_range().is_none_or(|range| {
                        range
                            .numbers()
                            .all(|number| layout.line_index().line_offset(number).is_some())
                    });
                    indexed && layout.line_hashes().is_some() && section.byte_size().is_some()
                })
            })
    }

    /// Composes the result of reading `matches` on `layout`, `depth` levels deep, under
    /// `render_options`, appending a fallback outline when a heading or fingerprint is not found.
    ///
    /// # Errors
    ///
    /// Returns an error if a read fails, the lines differ from the scan, or a record fails to
    /// format.
    pub fn compose(
        self,
        layout: &Layout,
        matches: Vec<ReadMatch<'_>>,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<SelectedContent, Error> {
        let nul_line = layout.unexpected_nul_line();
        let mut contents: Vec<TargetContent> = Vec::with_capacity(matches.len());
        let mut is_heading_missing = false;
        for read_match in matches {
            is_heading_missing |= content::push_target_contents(
                layout,
                read_match,
                depth,
                render_options,
                nul_line,
                &mut contents,
            );
        }
        self.read_selected_contents(layout, contents, depth, render_options, is_heading_missing)
    }

    /// The sections of the headings on `heading_lines` of `layout`, in file order, each read
    /// whole as a heading target lands on it, for output continuing after `written_size` bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if a read fails, the lines differ from the scan, or a record fails to
    /// format.
    pub fn compose_sections(
        self,
        layout: &Layout,
        heading_lines: impl IntoIterator<Item = LineNumber>,
        render_options: RenderOptions,
        written_size: u64,
    ) -> Result<SelectedContent, Error> {
        let nul_line = layout.unexpected_nul_line();
        let contents = content::select_sections(layout, heading_lines, nul_line);
        let mut budget = Budget::continue_from(render_options, written_size);
        let excerpt_reader = ExcerptReader::new(&self.layout_reader, layout, render_options);
        let contents = self.read_targets(
            layout,
            contents,
            false,
            None,
            NestedOmissionPolicy::KeepInner,
            &mut budget,
            &excerpt_reader,
            render_options,
        )?;
        Ok(SelectedContent {
            render_options,
            contents,
            file_failure: None,
            outline: None,
        })
    }

    /// Composes the result of a fingerprint-only check from already-constructed
    /// [`FingerprintCheck`] conclusions (for example reused across a same-version upgrade).
    ///
    /// # Errors
    ///
    /// Returns an error if a read fails, the lines differ from the scan, or a record fails to
    /// format.
    pub fn compose_checks(
        self,
        layout: &Layout,
        checks: Vec<FingerprintCheck>,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<SelectedContent, Error> {
        self.compose_checks_from(
            layout,
            checks.into_iter(),
            depth,
            render_options,
            |check, _| check,
        )
    }

    /// Composes a fingerprint-only check directly from paired `(fingerprint, match)` entries on
    /// `layout`, building lightweight omitted checks once `budget` is already truncated so
    /// sections past the byte limit never segment or allocate diffs.
    ///
    /// # Errors
    ///
    /// Returns an error if a read fails, the lines differ from the scan, or a record fails to
    /// format.
    pub fn compose_matched_checks<'m>(
        self,
        layout: &Layout,
        matched: impl ExactSizeIterator<Item = (&'m Fingerprint, &'m FingerprintMatch<'m>)>,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<SelectedContent, Error> {
        self.compose_checks_from(
            layout,
            matched,
            depth,
            render_options,
            |(fingerprint, found), is_truncated| {
                if is_truncated {
                    FingerprintCheck::new_omitted(fingerprint, found)
                } else {
                    FingerprintCheck::new(layout, fingerprint, found, render_options)
                }
            },
        )
    }

    /// Shared settlement loop for fingerprint-only checks, appending a fallback outline when any
    /// fingerprint missed and reading unchanged neighbor lines into any remaining budget.
    fn compose_checks_from<I>(
        self,
        layout: &Layout,
        items: impl ExactSizeIterator<Item = I>,
        depth: Option<usize>,
        render_options: RenderOptions,
        mut build_check: impl FnMut(I, bool) -> FingerprintCheck,
    ) -> Result<SelectedContent, Error> {
        let mut budget = Budget::new(render_options);
        let file_failure = FileFailure::from_layout(layout);
        FileFailure::plan(&mut budget, file_failure)?;
        let excerpt_reader = ExcerptReader::new(&self.layout_reader, layout, render_options);
        let check_reader = FingerprintCheckReader::new(&excerpt_reader, render_options);
        let mut contents = Vec::with_capacity(items.len());
        for item in items {
            let mut check = build_check(item, budget.is_truncated());
            let is_included = check_reader.settle(&mut check, &mut budget)?;
            contents.push(Budgeted {
                item: TargetContent::Fingerprint(check),
                is_included,
            });
        }
        let is_missing = contents.iter().any(|content| {
            matches!(
                &content.item,
                TargetContent::Fingerprint(checked) if checked.is_not_found()
            )
        });
        let outline = is_missing
            .then(|| {
                self.outline_composer()
                    .compose_fallback(layout, depth, &mut budget)
            })
            .transpose()?;
        if !budget.is_truncated() {
            for content in contents.iter_mut().filter(|content| content.is_included) {
                if let TargetContent::Fingerprint(checked) = &mut content.item {
                    check_reader.read_unchanged_lines(checked, &mut budget)?;
                }
            }
        }
        Ok(SelectedContent {
            render_options,
            contents,
            file_failure,
            outline,
        })
    }

    /// Settles `contents` under `render_options`, appends the fallback outline if a heading or
    /// fingerprint missed, and reads unchanged neighbor lines in any remaining budget.
    fn read_selected_contents(
        self,
        layout: &Layout,
        contents: Vec<TargetContent>,
        depth: Option<usize>,
        render_options: RenderOptions,
        is_heading_missing: bool,
    ) -> Result<SelectedContent, Error> {
        let mut budget = Budget::new(render_options);
        let excerpt_reader = ExcerptReader::new(&self.layout_reader, layout, render_options);
        let file_failure = FileFailure::from_layout(layout);
        FileFailure::plan(&mut budget, file_failure)?;
        let mut planned = self.read_targets(
            layout,
            contents,
            true,
            depth,
            NestedOmissionPolicy::PreferEnclosing,
            &mut budget,
            &excerpt_reader,
            render_options,
        )?;
        let is_missing = is_heading_missing
            || planned.iter().any(|content| {
                matches!(
                    &content.item,
                    TargetContent::Fingerprint(checked) if checked.is_not_found()
                )
            });
        let outline = is_missing
            .then(|| {
                self.outline_composer()
                    .compose_fallback(layout, depth, &mut budget)
            })
            .transpose()?;
        if !budget.is_truncated() {
            let check_reader = FingerprintCheckReader::new(&excerpt_reader, render_options);
            for content in planned.iter_mut().filter(|content| content.is_included) {
                if let TargetContent::Fingerprint(checked) = &mut content.item {
                    check_reader.read_unchanged_lines(checked, &mut budget)?;
                }
            }
        }
        Ok(SelectedContent {
            render_options,
            contents: planned,
            file_failure,
            outline,
        })
    }

    /// Settles each target in plan order, tracking written lines and degraded parents locally,
    /// then prunes emitted subsections and omits covered nested targets.
    #[expect(
        clippy::too_many_arguments,
        reason = "settlement context passed from compose and compose_sections"
    )]
    fn read_targets(
        self,
        layout: &Layout,
        contents: Vec<TargetContent>,
        deduplicate: bool,
        depth: Option<usize>,
        policy: NestedOmissionPolicy,
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        render_options: RenderOptions,
    ) -> Result<Vec<Budgeted<TargetContent>>, Error> {
        let nul_line = layout.unexpected_nul_line();
        let (mut items, nesting, order) = ReadPlan::new(contents, deduplicate).into_parts();
        let is_written_kept = items.len() > 1
            && (!nesting.is_flat() || policy == NestedOmissionPolicy::PreferEnclosing);
        let mut written = LineRangeSet::default();
        let mut is_left_out = vec![false; if nesting.is_flat() { 0 } else { items.len() }];
        let mut degraded_indices: Vec<usize> = Vec::new();
        let mut degraded_extent: Option<LineRange> = None;
        let check_reader = FingerprintCheckReader::new(excerpt_reader, render_options);
        for step in 0..items.len() {
            let index = if order.is_empty() { step } else { order[step] };
            let (before, rest) = items.split_at_mut(index);
            let Some(current) = rest.first_mut() else {
                continue;
            };
            if nesting.has_outer(index)
                && current.item.unwritten_lines().next().is_some()
                && written.covers(current.item.unwritten_lines())
            {
                is_left_out[index] = true;
                continue;
            }
            if let Some(lines) = degraded_extent
                && !current.item.is_failed()
                && !current
                    .item
                    .extent()
                    .is_some_and(|extent| lines.contains_range(extent))
            {
                budget.mark_truncated();
                degraded_extent = None;
            }
            if let TargetContent::Fingerprint(check) = &mut current.item {
                Self::settle_check_change(check, before, nul_line);
            }
            let (is_included, did_degrade) = self.read_target(
                layout,
                &mut current.item,
                depth,
                budget,
                excerpt_reader,
                check_reader,
                render_options,
            )?;
            current.is_included = is_included;
            if is_included {
                if is_written_kept {
                    for run in current.item.written_lines() {
                        written.insert(run);
                    }
                }
                if did_degrade {
                    degraded_indices.push(index);
                    degraded_extent = current.item.extent();
                }
            }
        }
        if degraded_extent.is_some() {
            budget.mark_truncated();
        }
        plan::prune_emitted_subsections(&mut items, &degraded_indices, policy, &written, nul_line);
        if policy == NestedOmissionPolicy::PreferEnclosing && !nesting.is_flat() {
            plan::omit_covered_nested_targets(&items, &nesting, &order, &mut is_left_out);
        }
        if !is_left_out.is_empty() {
            let mut is_left_out = is_left_out.into_iter();
            items.retain(|_| !is_left_out.next().unwrap_or(false));
        }
        Ok(items)
    }

    /// Leaves what changed out of `check` when an earlier included target in `before` already
    /// wrote the entire section (clipped before `nul_line`).
    fn settle_check_change(
        check: &mut FingerprintCheck,
        before: &[Budgeted<TargetContent>],
        nul_line: Option<LineNumber>,
    ) {
        if !check.has_change() {
            return;
        }
        let Some(section) = check
            .section_lines()
            .and_then(|lines| lines.clip_before(nul_line))
        else {
            return;
        };
        let is_given_whole = before
            .iter()
            .any(|item| item.is_included && item.item.covers_written_range(section));
        if is_given_whole {
            check.remove_change();
        }
    }

    /// Settles one target under `budget`, returning `(is_included, did_degrade)`.
    #[expect(
        clippy::too_many_arguments,
        reason = "per-target settlement state in read_targets"
    )]
    fn read_target(
        self,
        layout: &Layout,
        content: &mut TargetContent,
        depth: Option<usize>,
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        check_reader: FingerprintCheckReader<'_>,
        render_options: RenderOptions,
    ) -> Result<(bool, bool), Error> {
        match content {
            TargetContent::Fingerprint(checked) => {
                Ok((check_reader.settle(checked, budget)?, false))
            }
            TargetContent::Failed(failure) => {
                budget.charge_required(&failure.records())?;
                Ok((true, false))
            }
            TargetContent::Section(section) => self.read_section(
                layout,
                section,
                depth,
                budget,
                excerpt_reader,
                render_options,
            ),
            TargetContent::Lines(lines) => Ok((
                self.read_lines(layout, lines, budget, excerpt_reader, render_options)?,
                false,
            )),
            TargetContent::Headings(headings) => {
                let mut transaction = budget.begin();
                let mut is_added = true;
                for heading in headings {
                    if !transaction.stage_record(&heading.heading_record())? {
                        is_added = false;
                        break;
                    }
                }
                Ok((is_added && transaction.commit_if_accepted(), false))
            }
        }
    }

    /// Settles a `Lines` target, verifying whether a whole-section match fits under `budget`
    /// BEFORE staging `@section fp=...` so a truncated range stages its actual `@lines` header
    /// and never overruns the budget.
    fn read_lines(
        self,
        layout: &Layout,
        lines: &mut LinesContent,
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        render_options: RenderOptions,
    ) -> Result<bool, Error> {
        if budget.is_truncated() {
            return Ok(false);
        }
        if lines.is_whole_section && !render_options.is_brief() {
            let numbering = LineNumbering::from(render_options);
            let line_bytes: u64 =
                lines
                    .text
                    .unwritten_lines()
                    .iter()
                    .copied()
                    .fold(0u64, |acc, range| {
                        acc.saturating_add(layout.range_output_bytes(range))
                            .saturating_add(numbering.prefixes_len(range))
                    });
            let total_lines: u64 = lines
                .text
                .unwritten_lines()
                .iter()
                .map(|r| u64::from(r.line_count()))
                .sum();
            let may_fit_whole = match budget.remaining() {
                None => true,
                Some(_) if total_lines <= 1 => true,
                Some(rem) => line_bytes <= rem,
            };
            if may_fit_whole {
                lines.fingerprint = match layout.section_starting_at(lines.lines.start()) {
                    Some(section) => self.section_fingerprint(layout, &section)?,
                    None => None,
                };
                if let Some(remaining) = budget.remaining()
                    && total_lines > 1
                {
                    let fp_header_bytes = lines.record().output_len()? as u64;
                    let text_header_bytes =
                        TargetContent::text_record(&lines.text, Some(lines.lines)).output_len()?
                            as u64;
                    let whole_cost = fp_header_bytes
                        .saturating_add(text_header_bytes)
                        .saturating_add(line_bytes);
                    if whole_cost > remaining {
                        let lines_header_bytes =
                            LinesContent::record_for(lines.section.as_ref(), None, &lines.lines)
                                .output_len()? as u64;
                        // If `@lines <label>` is longer than `@section fp=...`, the text
                        // will still be truncated. Budget for the longer header up front.
                        if lines_header_bytes > fp_header_bytes {
                            lines.fingerprint = None;
                        }
                    }
                }
            }
        }
        let header = (!render_options.is_brief()).then(|| {
            LinesContent::record_for(
                lines.section.as_ref(),
                lines.fingerprint.as_ref(),
                &lines.lines,
            )
        });
        let is_included = Self::read_excerpt_with_records(
            budget,
            excerpt_reader,
            render_options,
            header.as_ref(),
            Some(lines.lines),
            &mut lines.text,
        )?;
        if !lines.text.unwritten_lines().is_empty() {
            lines.fingerprint = None;
        }
        Ok(is_included)
    }

    /// Settles a `Section` target, lazily computing its fingerprint and lazily degrading to
    /// its own body + direct subsections only if it overflows `budget.remaining()`.
    fn read_section(
        self,
        layout: &Layout,
        section: &mut SectionContent,
        depth: Option<usize>,
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        render_options: RenderOptions,
    ) -> Result<(bool, bool), Error> {
        if budget.is_truncated() {
            return Ok((false, false));
        }
        let nul_line = layout.unexpected_nul_line();
        let numbering = LineNumbering::from(render_options);
        let mut body_bytes = 0u64;
        let mut total_lines = 0u64;
        for text in section.texts.as_slice() {
            for &range in text.unwritten_lines() {
                body_bytes = body_bytes
                    .saturating_add(layout.range_output_bytes(range))
                    .saturating_add(numbering.prefixes_len(range));
                total_lines = total_lines.saturating_add(u64::from(range.line_count()));
            }
        }
        let layout_section = section
            .heading
            .line_range()
            .and_then(|range| layout.section_starting_at(range.start()));
        let can_degrade = depth != Some(0)
            && budget.remaining().is_some()
            && layout_section.is_some_and(|ls| {
                ls.own_lines()
                    .and_then(|own| own.clip_before(nul_line))
                    .is_some()
                    && ls.subsections().any(|sub| {
                        nul_line.is_none_or(|nul| sub.line_range().is_none_or(|r| r.start() < nul))
                    })
            });
        if section.can_fingerprint && !render_options.is_brief() {
            let may_fit_whole = match budget.remaining() {
                None => true,
                Some(_) if !can_degrade && total_lines <= 1 => true,
                Some(rem) => body_bytes <= rem,
            };
            if may_fit_whole {
                section.fingerprint = match layout_section.as_ref() {
                    Some(ls) => self.section_fingerprint(layout, ls)?,
                    None => None,
                };
            }
        }
        let mut did_degrade = false;
        if can_degrade
            && let Some(remaining) = budget.remaining()
            && (body_bytes > remaining
                || Self::whole_section_bytes(section, body_bytes, render_options)? > remaining)
            && let Some(ls) = layout_section
            && let Some(own_lines) = ls.own_lines().and_then(|own| own.clip_before(nul_line))
        {
            let direct_subsections: Vec<SizedSection> = ls
                .subsections()
                .filter(|sub| {
                    nul_line.is_none_or(|nul| sub.line_range().is_none_or(|r| r.start() < nul))
                })
                .map(|sub| SizedSection::from(&sub))
                .collect();
            if !direct_subsections.is_empty() {
                section.degrade(own_lines, direct_subsections);
                did_degrade = true;
            }
        }
        let included = Self::read_section_runs(section, budget, excerpt_reader, render_options)?;
        Ok((included, included && did_degrade))
    }

    /// Computes the fingerprint of `section` on `layout`. When a sparse layout indexed
    /// `section` itself but not its parent heading line, reads and hashes that parent line
    /// through `self.layout_reader`, propagating any read or file-changed error instead of
    /// dropping the fingerprint.
    fn section_fingerprint(
        self,
        layout: &Layout,
        section: &Section<'_>,
    ) -> Result<Option<FingerprintWords>, Error> {
        if let Some(fingerprint) = Fingerprint::from_section(section) {
            return Ok(Some(fingerprint.to_words()));
        }
        let Some(heading) = section.heading() else {
            return Ok(None);
        };
        let Some(parent) = heading
            .parent_index()
            .and_then(|index| layout.headings().get(index))
        else {
            return Ok(None);
        };
        if layout
            .line_index()
            .line_offset(parent.line_number())
            .is_some()
        {
            return Ok(None);
        }
        if !layout.has_plan(Fingerprint::SCAN_PLAN) {
            return Ok(None);
        }
        let Some(lines) = section.line_range() else {
            return Ok(None);
        };
        if layout.line_index().line_offset(lines.start()).is_none()
            || layout.line_index().line_offset(lines.end()).is_none()
        {
            return Ok(None);
        }
        let hash = self.layout_reader.hash_heading_line(parent)?;
        Ok(
            Fingerprint::from_section_with_parent_hash(section, Some(hash.as_u64()))
                .map(|fp| fp.to_words()),
        )
    }

    /// Exact byte cost of staging `section` whole, matching the records and lines
    /// [`Self::read_section_runs`] charges, without reading the file.
    fn whole_section_bytes(
        section: &SectionContent,
        body_bytes: u64,
        render_options: RenderOptions,
    ) -> Result<u64, Error> {
        let mut total = body_bytes;
        if !render_options.is_brief() {
            let heading_lines = section.heading.line_range();
            let header =
                SectionContent::section_record(&section.heading, section.fingerprint.as_ref())
                    .output_len()?;
            total = total.saturating_add(header as u64);
            for text in section.texts.as_slice() {
                let record = TargetContent::text_record(text, heading_lines).output_len()?;
                total = total.saturating_add(record as u64);
            }
        }
        Ok(total)
    }

    /// Reads each run of `section` in order as far as it fits.
    fn read_section_runs(
        section: &mut SectionContent,
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        render_options: RenderOptions,
    ) -> Result<bool, Error> {
        let heading_lines = section.heading.line_range();
        let Some((first, rest)) = section.texts.as_mut_slice().split_first_mut() else {
            return Ok(false);
        };
        let is_included = {
            let header = (!render_options.is_brief()).then(|| {
                SectionContent::section_record(&section.heading, section.fingerprint.as_ref())
            });
            Self::read_excerpt_with_records(
                budget,
                excerpt_reader,
                render_options,
                header.as_ref(),
                heading_lines,
                first,
            )?
        };
        if is_included && first.unwritten_lines().is_empty() {
            for text in rest {
                if budget.is_truncated() {
                    break;
                }
                let ok = Self::read_excerpt_with_records(
                    budget,
                    excerpt_reader,
                    render_options,
                    None,
                    heading_lines,
                    text,
                )?;
                if !ok || !text.unwritten_lines().is_empty() {
                    break;
                }
            }
        }
        if section
            .texts
            .as_slice()
            .iter()
            .any(|text| !text.unwritten_lines().is_empty())
        {
            section.fingerprint = None;
        }
        Ok(is_included)
    }

    /// Shared budget transaction helper: stages `header` (when present) and the `@text` record
    /// of `excerpt` (or checks `can_stage()` in brief mode), reads lines into `excerpt`, and
    /// commits only when accepted and non-empty.
    fn read_excerpt_with_records(
        budget: &mut Budget,
        excerpt_reader: &ExcerptReader<'_>,
        render_options: RenderOptions,
        header: Option<&Record<'_>>,
        part_lines: Option<LineRange>,
        excerpt: &mut Excerpt,
    ) -> Result<bool, Error> {
        let mut transaction = budget.begin();
        let is_added = if render_options.is_brief() {
            transaction.can_stage()
        } else {
            let header_ok = match header {
                Some(record) => transaction.stage_record(record)?,
                None => true,
            };
            header_ok
                && transaction.stage_record(&TargetContent::text_record(excerpt, part_lines))?
        };
        if !is_added {
            return Ok(false);
        }
        excerpt_reader.read_into(excerpt, |size| transaction.stage_text_line(size))?;
        let is_read = !excerpt.written_lines().is_empty() || excerpt.unwritten_lines().is_empty();
        Ok(is_read && transaction.commit_if_accepted())
    }

    fn outline_composer(self) -> OutlineComposer<'a> {
        OutlineComposer::new(self.layout_reader, self.specified_encoding)
    }
}

/// What the targeted `read` (including fingerprint-only checks and `find --whole` sections)
/// produces: whole-file failures, settled targets in request order, and the fallback outline
/// when a heading or fingerprint is not found.
#[derive(Debug, Clone)]
pub struct SelectedContent {
    render_options: RenderOptions,
    contents: Vec<Budgeted<TargetContent>>,
    file_failure: Option<FileFailure>,
    outline: Option<DocumentOutline>,
}

impl SelectedContent {
    /// The read result that writes this selected content.
    #[must_use]
    pub fn into_content(self) -> DocumentContent {
        DocumentContent::from_selected(self)
    }

    /// Whether a target failed, whether its item fits or not, or a failure concerns the whole
    /// file.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.contents.iter().any(|content| content.item.is_failed()) || self.file_failure.is_some()
    }

    /// The bytes `Display` writes for this content, without formatting it.
    #[must_use]
    pub fn output_len(&self) -> usize {
        RecordSink::count_bytes_or_zero(|out| self.write_records(out))
    }

    /// Writes the content into `out`, piece by piece, as `Display` writes it, without going
    /// through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.write_records(&mut RecordSink::writing(out))
    }

    /// Writes or counts the failure of the whole file, the contents, and any fallback outline
    /// into `out`.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_records<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
    ) -> fmt::Result {
        FileFailure::write(self.file_failure, out)?;
        for content in &self.contents {
            if content.is_included {
                content.item.write(out, self.render_options)?;
            } else {
                content.item.write_more(out, self.render_options)?;
            }
        }
        if let Some(outline) = &self.outline {
            outline.write_records(out)?;
        }
        Ok(())
    }
}

impl fmt::Display for SelectedContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkReader};
    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::ChunkFile;
    use crate::document::fixture::{line_range, original_text};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutReader, LayoutScanner, LineNumber, ScanPlan, ScanScratchPool,
    };
    use crate::document::output::{Excerpt, RenderOptions};
    use crate::document::selection::ReadTarget;
    use crate::document::selection::content::TargetContent;
    use crate::error::Error;

    use super::{ReadComposer, SelectedContent};

    #[track_caller]
    fn cited(content: &SelectedContent) -> &Excerpt {
        let [item] = content.contents.as_slice() else {
            panic!("expected one item, got {content:?}");
        };
        let TargetContent::Lines(lines) = &item.item else {
            panic!("expected lines, got {item:?}");
        };
        assert!(item.is_included, "{item:?}");
        &lines.text
    }

    struct TestLayout<'a> {
        file: ChunkFile,
        pool: ChunkPool,
        layout: Layout,
        targets: Vec<ReadTarget<'a>>,
    }

    fn scanned<'a>(encoded: &[u8], targets: &'a [String], format: FileFormat) -> TestLayout<'a> {
        let file = ChunkFile::write(encoded, FileEncoding::from_str("utf-8").unwrap());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let parsed = ReadTarget::parse_all(targets, reader.path(), format).collect::<Vec<_>>();
        let plan = parsed
            .iter()
            .fold(ScanPlan::empty(), |plan, target| plan | target.scan_plan());
        let options = LayoutOptions { format, plan };
        let layout = LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        TestLayout {
            file,
            pool,
            layout,
            targets: parsed,
        }
    }

    fn compose(
        scanned: &TestLayout<'_>,
        reader: &ChunkReader,
        limit: Option<u64>,
    ) -> Result<SelectedContent, Error> {
        compose_at(scanned, reader, None, RenderOptions::new().limit(limit))
    }

    fn compose_at(
        scanned: &TestLayout<'_>,
        reader: &ChunkReader,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<SelectedContent, Error> {
        let layout_reader = LayoutReader::new(reader, &scanned.pool);
        let matches = scanned
            .targets
            .iter()
            .map(|target| target.resolve(&scanned.layout))
            .collect();
        ReadComposer::new(layout_reader, None).compose(
            &scanned.layout,
            matches,
            depth,
            render_options,
        )
    }

    #[test]
    fn read_does_not_read_bytes_past_the_lines_it_writes() {
        let lines = ["first-line", "second-line", "third-line"];
        let encoded = original_text(&lines).into_bytes();
        let targets = [String::from("1-3")];
        let scanned = scanned(&encoded, &targets, FileFormat::Plain);
        let full = compose(&scanned, scanned.file.reader(), None).unwrap();
        let mut rendered = String::new();
        full.write_into(&mut rendered).unwrap();
        let head = rendered
            .strip_suffix("third-line\n")
            .unwrap_or_else(|| panic!("the full read writes the last line, got {rendered}"));
        let limit = u64::try_from(head.len()).unwrap();
        let unwritten = line_range(2, 3);
        let limited = compose(&scanned, scanned.file.reader(), Some(limit)).unwrap();
        assert_first_line_only(&limited);
        let cut = usize::try_from(
            scanned
                .layout
                .locations(unwritten)
                .first()
                .unwrap()
                .byte_range()
                .start()
                .as_u64(),
        )
        .unwrap();
        assert!(cut < encoded.len(), "{cut}");
        let mut changed = encoded;
        for byte in &mut changed[cut..] {
            *byte ^= 0x20;
        }
        let changed_file = ChunkFile::write(&changed, FileEncoding::from_str("utf-8").unwrap());
        let read = compose(&scanned, changed_file.reader(), Some(limit)).unwrap();
        assert_first_line_only(&read);
    }

    #[test]
    fn failure_is_written_after_the_output_was_cut() {
        let lines = ["first-line", "second-line", "third-line"];
        let encoded = original_text(&lines).into_bytes();
        let targets = [String::from("1-3"), String::from("9"), String::from("8-9")];
        let scanned = scanned(&encoded, &targets, FileFormat::Plain);
        let unlimited = compose(&scanned, scanned.file.reader(), None).unwrap();
        let mut full = String::new();
        unlimited.write_into(&mut full).unwrap();
        for limit in [1, 10] {
            let limited = compose(&scanned, scanned.file.reader(), Some(limit)).unwrap();
            assert!(limited.has_failures());
            let mut text = String::new();
            limited.write_into(&mut text).unwrap();
            assert!(!text.contains("third-line"), "{text}");
            assert!(text.contains("@more text 2-3"), "{text}");
            assert!(
                text.ends_with("@error lines 9 not found\n@error lines 8-9 not found\n"),
                "{text}"
            );
            assert_eq!(limited.output_len(), text.len());
        }
        assert!(
            full.ends_with("@error lines 9 not found\n@error lines 8-9 not found\n"),
            "{full}"
        );
    }

    #[track_caller]
    fn assert_first_line_only(content: &SelectedContent) {
        let text = cited(content);
        assert_eq!(text.written_lines(), &[line_range(1, 1)]);
        assert_eq!(text.unwritten_lines(), &[line_range(2, 3)]);
        assert_eq!(text.to_string(), "first-line\n");
    }

    fn compose_markdown(
        markdown: &str,
        targets: &[String],
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> SelectedContent {
        let scanned = scanned(markdown.as_bytes(), targets, FileFormat::Markdown);
        compose_at(&scanned, scanned.file.reader(), depth, render_options).unwrap()
    }

    const NESTED_MARKDOWN: &str = "\
# A
a-body
## B
b-body
### B1
b1-body
### B2
b2-body
## C
c-body
### C1
c1-body
## D
d-body
";

    #[track_caller]
    fn render_selected(content: &SelectedContent) -> String {
        let mut rendered = String::new();
        content.write_into(&mut rendered).unwrap();
        assert_eq!(content.to_string(), rendered);
        assert_eq!(content.output_len(), rendered.len());
        rendered
    }

    #[test]
    fn nested_same_name_candidates_cover_only_their_selected_lines() {
        let markdown = "# A\na\n## A\nb\n### A\nc\n";
        let targets = ["A".to_owned(), "4".to_owned()];
        let brief = RenderOptions::new().brief(true);
        assert_eq!(
            render_selected(&compose_markdown(markdown, &targets, Some(0), brief)),
            "# A\na\n@more section 3-6 bytes=15 ## A\n## A\nb\n@more section 5-6 bytes=8 ### A\n### A\nc\n"
        );
        assert_eq!(
            render_selected(&compose_markdown(markdown, &targets, None, brief)),
            markdown
        );
    }

    #[test]
    fn candidate_limit_counts_only_selected_ranges_and_includes_the_boundary() {
        let targets = ["A".to_owned()];
        let brief = RenderOptions::new().brief(true);
        for body in ["x".repeat(8181), "€".repeat(2727)] {
            let at_limit = format!("# A\n{body}\n# A\nz\n");
            assert_eq!(at_limit.len(), 8192);
            assert_eq!(
                render_selected(&compose_markdown(&at_limit, &targets, None, brief)),
                at_limit
            );
            let over = at_limit.replace("z\n", "zz\n");
            assert_eq!(over.len(), 8193);
            assert_eq!(
                render_selected(&compose_markdown(&over, &targets, None, brief)),
                "@section 1-2 path=ambiguous # A\n@section 3-4 path=ambiguous # A\n"
            );
        }
        let nested = format!("# A\n## B\n{}\n# A\nz\n", "x".repeat(8192));
        assert_eq!(
            render_selected(&compose_markdown(&nested, &targets, None, brief)),
            "@section 1-3 path=ambiguous # A\n@section 4-5 path=ambiguous # A\n"
        );
        assert_eq!(
            render_selected(&compose_markdown(&nested, &targets, Some(0), brief)),
            "# A\n@more section 2-3 bytes=8198 ## B\n# A\nz\n"
        );
        let single = format!("# A\n{}\n", "x".repeat(8192));
        assert_eq!(
            render_selected(&compose_markdown(&single, &targets, None, brief)),
            single
        );
    }

    #[test]
    fn candidate_selection_never_reads_lines_that_will_not_be_written() {
        let targets = ["A".to_owned()];
        let large = "x".repeat(8192);
        for (text, expected) in [
            (
                format!("# A\n{large}\n"),
                "@section 1-2\n@text 1\n# A\n@more text 2\n",
            ),
            (
                format!("# A\n{}\n# A\ny\n", "x".repeat(8181)),
                "@section 1-2 path=ambiguous # A\n@text 1\n# A\n@more text 2\n@more section 3-4 bytes=6 path=ambiguous # A\n",
            ),
        ] {
            let scan = scanned(text.as_bytes(), &targets, FileFormat::Markdown);
            let changed =
                ChunkFile::write(text.replace('x', "z").as_bytes(), "utf-8".parse().unwrap());
            let limited = compose(&scan, changed.reader(), Some(1)).unwrap();
            assert_eq!(render_selected(&limited), expected);
            assert!(is_file_changed(
                &compose(&scan, changed.reader(), None).unwrap_err()
            ));
        }
        let text = format!("# A\n{large}\n# A\ny\n");
        let scan = scanned(text.as_bytes(), &targets, FileFormat::Markdown);
        assert!(scan.targets[0].scan_plan().contains(ScanPlan::OUTPUT_BYTES));
        let changed = ChunkFile::write(b"", "utf-8".parse().unwrap());
        let listed = compose(&scan, changed.reader(), None).unwrap();
        assert_eq!(
            render_selected(&listed),
            "@section 1-2 path=ambiguous # A\n@section 3-4 path=ambiguous # A\n"
        );
    }

    #[test]
    fn section_one_byte_over_budget_skips_reading_its_subsections() {
        let raw = ["A".to_owned()];
        let scan = scanned(NESTED_MARKDOWN.as_bytes(), &raw, FileFormat::Markdown);
        let changed = ChunkFile::write(
            NESTED_MARKDOWN.replace("b-body", "x-body").as_bytes(),
            "utf-8".parse().unwrap(),
        );
        let full = compose(&scan, scan.file.reader(), None).unwrap();
        let exact = u64::try_from(full.output_len() + " 1-14".len()).unwrap();
        assert_eq!(
            render_selected(&compose(&scan, scan.file.reader(), Some(exact)).unwrap()),
            render_selected(&full)
        );
        assert!(is_file_changed(
            &compose(&scan, changed.reader(), Some(exact)).unwrap_err()
        ));
        assert_eq!(
            render_selected(&compose(&scan, changed.reader(), Some(exact - 1)).unwrap()),
            "\
@section 1-14
@text 1-2
# A
a-body
@more section 3-8 bytes=42 ## B
@more section 9-12 bytes=27 ## C
@more section 13-14 bytes=12 ## D
"
        );
    }

    #[test]
    fn depth_omitted_subsections_appear_in_their_original_position() {
        let targets = [String::from("A")];

        let depth_one = compose_markdown(NESTED_MARKDOWN, &targets, Some(1), RenderOptions::new());
        assert_eq!(
            render_selected(&depth_one),
            "\
@section 1-14
@text 1-4
# A
a-body
## B
b-body
@more section 5-6 bytes=15 ### B1
@more section 7-8 bytes=15 ### B2
@text 9-10
## C
c-body
@more section 11-12 bytes=15 ### C1
@text 13-14
## D
d-body
"
        );

        let brief = compose_markdown(
            NESTED_MARKDOWN,
            &targets,
            Some(1),
            RenderOptions::new().brief(true),
        );
        assert_eq!(
            render_selected(&brief),
            "\
# A
a-body
## B
b-body
@more section 5-6 bytes=15 ### B1
@more section 7-8 bytes=15 ### B2
## C
c-body
@more section 11-12 bytes=15 ### C1
## D
d-body
"
        );

        let numbered = compose_markdown(
            NESTED_MARKDOWN,
            &targets,
            Some(1),
            RenderOptions::new().line_number(true),
        );
        assert_eq!(
            render_selected(&numbered),
            "\
@section 1-14
@text 1-4
1: # A
2: a-body
3: ## B
4: b-body
@more section 5-6 bytes=15 ### B1
@more section 7-8 bytes=15 ### B2
@text 9-10
9: ## C
10: c-body
@more section 11-12 bytes=15 ### C1
@text 13-14
13: ## D
14: d-body
"
        );

        let depth_zero = compose_markdown(NESTED_MARKDOWN, &targets, Some(0), RenderOptions::new());
        assert_eq!(
            render_selected(&depth_zero),
            "\
@section 1-14
@text 1-2
# A
a-body
@more section 3-8 bytes=42 ## B
@more section 9-12 bytes=27 ## C
@more section 13-14 bytes=12 ## D
"
        );
    }

    #[test]
    fn depth_omitted_subsections_keep_their_position_under_a_limit() {
        let targets = [String::from("A")];

        let through_c_heading = "\
@section 1-14
@text 1-4
# A
a-body
## B
b-body
@text 9-10
## C
";
        let limited = compose_markdown(
            NESTED_MARKDOWN,
            &targets,
            Some(1),
            RenderOptions::new().limit(Some(u64::try_from(through_c_heading.len()).unwrap())),
        );
        assert_eq!(
            render_selected(&limited),
            "\
@section 1-14
@text 1-2
# A
a-body
@more section 3-8 bytes=42 ## B
@more section 9-12 bytes=27 ## C
@more section 13-14 bytes=12 ## D
"
        );

        let cut_first = compose_markdown(
            NESTED_MARKDOWN,
            &targets,
            Some(1),
            RenderOptions::new().limit(Some(1)),
        );
        assert_eq!(
            render_selected(&cut_first),
            "\
@section 1-14
@text 1
# A
@more text 2
@more section 3-8 bytes=42 ## B
@more section 9-12 bytes=27 ## C
@more section 13-14 bytes=12 ## D
"
        );
    }

    #[test]
    fn nul_clipped_lines_target_matching_whole_section_has_no_fingerprint() {
        let mut text = String::from("# Intro\n");
        text.push_str(&"x".repeat(8200));
        text.push_str("\n# Middle\nbefore nul\nbad\0line\nafter nul\n");
        let targets = [String::from("3-6")];
        let rendered = render_selected(&compose_markdown(
            &text,
            &targets,
            None,
            RenderOptions::new(),
        ));
        assert!(
            !rendered.contains("fp="),
            "NUL-clipped lines target must not carry whole-section fingerprint: {rendered}"
        );
        assert!(
            rendered.contains("@lines 3-6 # Middle\n@text 3-4\n# Middle\nbefore nul\n"),
            "{rendered}"
        );
    }

    #[test]
    fn truncated_whole_section_lines_target_does_not_overrun_budget() {
        let long_heading = format!("# {}", "LongUniqueHeadingSegment".repeat(8));
        let body = "body-filler ".repeat(30);
        let text = format!("# A\na\n{long_heading}\n{body}\n{body}\n");
        let targets = [String::from("1-2"), String::from("3-5")];
        let first_only = render_selected(&compose_markdown(
            &text,
            &[String::from("1-2")],
            None,
            RenderOptions::new(),
        ));
        let limit = (first_only.len() + 110 + long_heading.len()) as u64;
        let limited = render_selected(&compose_markdown(
            &text,
            &targets,
            None,
            RenderOptions::new().limit(Some(limit)),
        ));
        let billed: usize = limited
            .lines()
            .filter(|line| !line.starts_with("@more "))
            .map(|line| line.len() + 1)
            .sum();
        assert!(
            billed as u64 <= limit,
            "billed output {billed} exceeded limit {limit}:\n{limited}"
        );
    }

    #[test]
    fn depth_zero_section_after_same_body_lines_target_keeps_omitted_subsections() {
        let text = "# A\na\n## B\nb\n";
        let targets = [String::from("1-2"), String::from("A")];
        let rendered = render_selected(&compose_markdown(
            text,
            &targets,
            Some(0),
            RenderOptions::new(),
        ));
        assert!(
            rendered.contains("@section 1-4\n"),
            "missing @section 1-4 header: {rendered}"
        );
        assert!(
            rendered.contains("@more section 3-4 bytes=7 ## B\n"),
            "missing @more section for omitted subsection B: {rendered}"
        );
    }

    #[test]
    fn degraded_parent_prunes_subsection_whose_pre_nul_lines_were_already_written() {
        let mut doc = String::from("# Root\nroot-line\n## First\n");
        doc.push_str(&"a".repeat(8200));
        doc.push_str("\n## Second\nsecond-ok\nsecond\0nul\n");
        let rendered = render_selected(&compose_markdown(
            &doc,
            &[String::from("Root"), String::from("Second")],
            None,
            RenderOptions::new().limit(Some(500)),
        ));
        assert!(
            rendered.contains("second-ok\n"),
            "Second should be written: {rendered}"
        );
        assert!(
            !rendered.contains("@more section 5-7 "),
            "Root should not keep @more section for Second after Second wrote all pre-NUL lines: {rendered}"
        );
    }

    struct SparseSubsectionFixture {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        reader: ChunkReader,
        pool: ChunkPool,
        sparse_layout: Layout,
        full_layout: Layout,
        parent_line_len: u64,
        child_heading_line: LineNumber,
        child_body_line: LineNumber,
    }

    fn sparse_subsection_fixture() -> SparseSubsectionFixture {
        use std::time::{Duration, SystemTime};

        use crate::document::layout::{ChunkSelection, LineCounter, LineNumber};

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("sparse-parent.md");
        let parent_line = "# Parent\n";
        let text = format!(
            "{parent_line}\n{}\n## Child\n\nchild body line\n",
            "padding line\n".repeat(400)
        );
        std::fs::write(&path, &text).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(60 * 60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        let reader = crate::document::fixture::open_chunk_reader(
            &path,
            Some(FileEncoding::from_str("utf-8").unwrap()),
        )
        .unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let count_report = LineCounter::new(&reader, &pool, &worker_pool)
            .count(
                Some(0),
                false,
                |_| ChunkSelection {
                    finding: (),
                    file_offsets: Vec::new(),
                },
                |(), _| {},
            )
            .unwrap();
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ReadComposer::SECTIONS_PLAN,
        };
        let child_heading_line = LineNumber::new(
            u32::try_from(text.lines().position(|line| line == "## Child").unwrap() + 1).unwrap(),
        )
        .unwrap();
        let child_body_line = LineNumber::new(
            u32::try_from(
                text.lines()
                    .position(|line| line == "child body line")
                    .unwrap()
                    + 1,
            )
            .unwrap(),
        )
        .unwrap();
        let sparse_layout =
            LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
                .scan_sections(options, &[child_body_line], &count_report.summary)
                .unwrap();
        let full_layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        assert!(
            sparse_layout
                .line_index()
                .line_offset(LineNumber::FIRST)
                .is_none(),
            "parent heading line must be unindexed on the sparse layout"
        );
        assert!(
            sparse_layout
                .line_index()
                .line_offset(child_heading_line)
                .is_some(),
            "child heading line must be indexed on the sparse layout"
        );
        SparseSubsectionFixture {
            _dir: dir,
            path,
            reader,
            pool,
            sparse_layout,
            full_layout,
            parent_line_len: parent_line.len() as u64,
            child_heading_line,
            child_body_line,
        }
    }

    fn compose_child_by_lines(
        fixture: &SparseSubsectionFixture,
        layout: &Layout,
    ) -> Result<SelectedContent, Error> {
        let layout_reader = LayoutReader::new(&fixture.reader, &fixture.pool);
        let targets = [format!(
            "{}-{}",
            fixture.child_heading_line.as_u32(),
            fixture.child_body_line.as_u32()
        )];
        let parsed: Vec<_> =
            ReadTarget::parse_all(&targets, fixture.reader.path(), FileFormat::Markdown).collect();
        let matches = parsed.iter().map(|target| target.resolve(layout)).collect();
        ReadComposer::new(layout_reader, None).compose(layout, matches, None, RenderOptions::new())
    }

    fn compose_child_by_heading(
        fixture: &SparseSubsectionFixture,
        layout: &Layout,
    ) -> Result<SelectedContent, Error> {
        let layout_reader = LayoutReader::new(&fixture.reader, &fixture.pool);
        let targets = [String::from("## Child")];
        let parsed: Vec<_> =
            ReadTarget::parse_all(&targets, fixture.reader.path(), FileFormat::Markdown).collect();
        let matches = parsed.iter().map(|target| target.resolve(layout)).collect();
        ReadComposer::new(layout_reader, None).compose(layout, matches, None, RenderOptions::new())
    }

    fn compose_child_section(
        fixture: &SparseSubsectionFixture,
        layout: &Layout,
    ) -> Result<SelectedContent, Error> {
        let layout_reader = LayoutReader::new(&fixture.reader, &fixture.pool);
        ReadComposer::new(layout_reader, None).compose_sections(
            layout,
            [fixture.child_heading_line],
            RenderOptions::new(),
            0,
        )
    }

    #[test]
    fn sparse_subsection_read_computes_fingerprint_matching_full_layout() {
        let fixture = sparse_subsection_fixture();
        let full_section =
            render_selected(&compose_child_section(&fixture, &fixture.full_layout).unwrap());
        let sparse_section =
            render_selected(&compose_child_section(&fixture, &fixture.sparse_layout).unwrap());
        assert!(full_section.contains(" fp="), "{full_section}");
        assert_eq!(sparse_section, full_section);

        let full_read =
            render_selected(&compose_child_by_heading(&fixture, &fixture.full_layout).unwrap());
        let sparse_read =
            render_selected(&compose_child_by_heading(&fixture, &fixture.sparse_layout).unwrap());
        assert!(full_read.contains(" fp="), "{full_read}");
        assert_eq!(sparse_read, full_read);

        let full_lines =
            render_selected(&compose_child_by_lines(&fixture, &fixture.full_layout).unwrap());
        let sparse_lines =
            render_selected(&compose_child_by_lines(&fixture, &fixture.sparse_layout).unwrap());
        assert!(full_lines.contains(" fp="), "{full_lines}");
        assert_eq!(sparse_lines, full_lines);
    }

    #[test]
    fn sparse_subsection_read_returns_changed_when_parent_heading_is_rewritten_in_place() {
        use std::fs::OpenOptions;
        use std::io::{Seek, SeekFrom, Write};

        let fixture = sparse_subsection_fixture();
        let rewritten = b"# XXXXXX\n";
        assert_eq!(rewritten.len() as u64, fixture.parent_line_len);
        let mut file = OpenOptions::new().write(true).open(&fixture.path).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(rewritten).unwrap();
        file.sync_all().unwrap();

        let error = compose_child_section(&fixture, &fixture.sparse_layout).unwrap_err();
        assert!(is_file_changed(&error), "{error:?}");

        let error = compose_child_by_heading(&fixture, &fixture.sparse_layout).unwrap_err();
        assert!(is_file_changed(&error), "{error:?}");

        let error = compose_child_by_lines(&fixture, &fixture.sparse_layout).unwrap_err();
        assert!(is_file_changed(&error), "{error:?}");
    }

    fn is_file_changed(error: &Error) -> bool {
        error.is_changed()
    }
}
