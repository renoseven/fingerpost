// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Plan a single excerpt for all patterns. Reserve hits before context and keep
//! the order of selection independent of the order of the lines in the file.

use std::collections::BTreeMap;

use crate::base::byte::ByteRange;
use crate::document::chunk::RetainedChunkTexts;
use crate::document::layout::{
    Layout, LayoutReader, LineNumber, LineRange, RollingHash, SectionSummary,
};
use crate::document::output::{
    Budgeted, Excerpt, ExcerptReader, ExcerptRun, FileFailure, LineNumbering, Record, RenderOptions,
};

use super::occurrences::{BriefFileOccurrences, FoundLineCursor};
use super::result::{FindOccurrences, Omissions, PatternReport, SharedExcerpt, SourceLabel};
use super::visible::{PatternResolution, VisibleLines, VisiblePatterns};
use crate::error::Error;

use super::FindFailure;

/// A rare pattern shows its surrounding unit. Count starts, not continuation lines.
const CONTEXT_HIT_LIMIT: usize = 5;

/// For a longer unit, show only one adjacent line on each side of a hit.
const WHOLE_UNIT_LIMIT: u32 = 8;

/// Composes the result of `find` from where the patterns land: reads the lines it writes out
/// through the reader it borrows.
#[derive(Debug, Clone, Copy)]
pub struct FindComposer<'a> {
    layout_reader: LayoutReader<'a>,
}

impl<'a> FindComposer<'a> {
    /// A composer that reads selected lines through `layout_reader`.
    #[must_use]
    pub fn new(layout_reader: LayoutReader<'a>) -> Self {
        Self { layout_reader }
    }

    /// Compose a search with a layout. Brief phrases need the layout for matching, but
    /// still omit section records and context. Retained chunks can supply the final text.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with
    /// [`ChecksumError::Changed`](crate::error::ChecksumError::Changed) if the lines differ
    /// from those scanned, and [`Error::OutputFormat`] if a record cannot be formatted.
    pub fn compose(
        self,
        layout: &Layout,
        hits: VisiblePatterns,
        render_options: RenderOptions,
        retained: Option<&RetainedChunkTexts>,
    ) -> Result<FindOccurrences, Error> {
        self.compose_from(
            hits,
            render_options,
            ExcerptSource::File { layout, retained },
            FileFailure::from_layout(layout),
        )
    }

    /// Compose the brief result without a layout. The held buffers remain shared: a
    /// later pattern no longer needs a copy of a line the count already kept.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OutputFormat`] if a record fails to format.
    pub fn compose_brief(
        self,
        brief: BriefMatches,
        render_options: RenderOptions,
    ) -> Result<FindOccurrences, Error> {
        let BriefMatches {
            hits,
            occurrences,
            nul_line,
        } = brief;
        self.compose_from(
            hits,
            render_options,
            ExcerptSource::Brief(occurrences),
            FileFailure::from_nul_line(nul_line),
        )
    }

    /// Failures are mandatory. Give every pattern a turn before filling the remaining
    /// budget in file order. A line shared by several patterns pays for all its references.
    fn compose_from(
        self,
        hits: VisiblePatterns,
        render_options: RenderOptions,
        source: ExcerptSource<'_>,
        file_failure: Option<FileFailure>,
    ) -> Result<FindOccurrences, Error> {
        let (visible, resolutions) = hits.into_parts();
        let layout = source.layout().filter(|_| !render_options.is_brief());
        let pattern_count = resolutions.len();
        let mut plan = FindPlan {
            source,
            layout,
            numbering: LineNumbering::from(render_options),
            remaining: render_options.size_limit().map(std::num::NonZeroU64::get),
            has_selected_line: false,
            headings: BTreeMap::new(),
            patterns: Vec::with_capacity(pattern_count),
            pattern_costs: vec![None; pattern_count],
            pending_costs: Vec::new(),
        };
        if let Some(failure) = file_failure {
            let record = failure.record();
            plan.require(std::slice::from_ref(&record))?;
        }
        let mut lines = BTreeMap::<LineNumber, LinePatternOwners>::new();
        for (index, resolution) in resolutions.into_iter().enumerate() {
            let failure = match resolution {
                PatternResolution::Found(found) => {
                    tracing::info!(
                        pattern = index + 1,
                        hits = found.start_line_count(),
                        "find {}",
                        found.coverage()
                    );
                    // The cap limits new text, not references to text supplied by an
                    // earlier pattern. Only a selected candidate will acquire `seen`.
                    Self::mark_overflow_hits(&visible, &found, index, &mut lines);
                    for &line in visible.shown_lines(&found) {
                        lines.entry(line).or_default().add_hit(index);
                    }
                    plan.patterns.push(Budgeted {
                        item: PatternReport::Found {
                            found,
                            omitted: Omissions::default(),
                        },
                        is_included: false,
                    });
                    continue;
                }
                PatternResolution::Failed(failure) => failure,
            };
            let failure = plan.require_failure(failure)?;
            plan.patterns.push(failure.map(PatternReport::Failed));
        }
        plan.select(&visible, &mut lines)?;
        let mut written = Vec::with_capacity(lines.len());
        written.extend(
            lines
                .iter()
                .filter_map(|(&line, candidate)| candidate.selected.then_some(line)),
        );
        for pattern in &mut plan.patterns {
            if pattern.is_included
                && let PatternReport::Found { found, omitted } = &mut pattern.item
            {
                *omitted = Omissions::new(&visible, found, &written, layout);
            }
        }
        let body = if written.is_empty() {
            None
        } else {
            let labels = plan.take_labels(&lines);
            let is_numbered = plan.numbering.is_numbered();
            let text = self.read(plan.source, &written, &labels, plan.numbering)?;
            tracing::info!(
                added_lines = labels.iter().filter(|label| label.is_context).count(),
                "find unit expansion"
            );
            Some(if labels.is_empty() {
                SharedExcerpt::plain(text)
            } else {
                SharedExcerpt::labeled(text, labels, is_numbered)
            })
        };
        Ok(FindOccurrences::new(
            render_options.size_limit().is_some(),
            plan.patterns,
            file_failure,
            visible.into_start_runs(),
            body,
        ))
    }

    /// Marks candidate lines covered by an overflow pattern after its first unshown line.
    fn mark_overflow_hits(
        visible: &VisibleLines,
        found: &super::visible::MatchedPattern,
        index: usize,
        lines: &mut BTreeMap<LineNumber, LinePatternOwners>,
    ) {
        let Some(first) = visible.first_unshown_line(found) else {
            return;
        };
        for run in visible.covered_runs(found) {
            if run.end() < first {
                continue;
            }
            let start = run.start().max(first);
            for line in LineRange::new(start, run.end())
                .into_iter()
                .flat_map(LineRange::numbers)
            {
                if let Some(candidate) = lines.get_mut(&line) {
                    candidate.add_hit(index);
                }
            }
        }
    }

    /// Read the selected lines together. Selection already charged the labels and text. The
    /// excerpt writes `numbering` itself only when there are no labels to write it.
    fn read(
        self,
        source: ExcerptSource<'_>,
        written: &[LineNumber],
        labels: &[SourceLabel],
        numbering: LineNumbering,
    ) -> Result<Vec<Excerpt>, Error> {
        let numbering = if labels.is_empty() {
            numbering
        } else {
            LineNumbering::None
        };
        match source {
            ExcerptSource::File { layout, retained } => {
                let reader = ExcerptReader::new(&self.layout_reader, layout, RenderOptions::new())
                    .numbering(numbering)
                    .retained(retained);
                // Join nearby reads inside a section, not through the intervening sections.
                let ends = labels
                    .iter()
                    .enumerate()
                    .skip(1)
                    .filter_map(|(i, label)| label.heading.is_some().then_some(i))
                    .chain(std::iter::once(written.len()));
                let mut text = Vec::with_capacity(ends.clone().count());
                let mut first = 0;
                for end in ends {
                    text.push(
                        reader.read(&LineRange::collect_runs(&written[first..end]), |_| true)?,
                    );
                    first = end;
                }
                Ok(text)
            }
            ExcerptSource::Brief(mut found) => {
                let mut buffers = found.take_buffers();
                let mut runs = Vec::with_capacity(written.len());
                let mut cursor = FoundLineCursor::default();
                let mut index = 0;
                while index < written.len() {
                    let number = written[index];
                    let Some((found_line, _)) = found.advance_to_line(number, &mut cursor) else {
                        index += 1;
                        continue;
                    };
                    let mut last = number;
                    let mut bytes = found_line.bytes;
                    let read_start = found_line.read_start;
                    let mut hash = found_line.hash;
                    let mut next = index + 1;
                    while next < written.len()
                        && written[next].as_u32() == last.as_u32().saturating_add(1)
                    {
                        let Some((next_line, _)) =
                            found.advance_to_line(written[next], &mut cursor)
                        else {
                            break;
                        };
                        if next_line.bytes.start() != bytes.end() {
                            break;
                        }
                        bytes =
                            ByteRange::new(bytes.start(), next_line.bytes.end()).unwrap_or(bytes);
                        hash = hash.concat(next_line.hash, 1);
                        last = written[next];
                        next += 1;
                    }
                    let read = if hash == RollingHash::default() {
                        self.layout_reader
                            .read_line_after_file_check(bytes, read_start)?
                    } else {
                        self.layout_reader.read_line(bytes, read_start, hash)?
                    };
                    let end = read.len();
                    let range =
                        LineRange::new(number, last).unwrap_or_else(|| LineRange::from(number));
                    let run = ExcerptRun::new(range, buffers.push(read), 0, end);
                    if !runs
                        .last_mut()
                        .is_some_and(|last_run: &mut ExcerptRun| last_run.join_following(run))
                    {
                        runs.push(run);
                    }
                    index = next;
                }
                Ok(vec![Excerpt::from_buffered_runs(
                    buffers,
                    &runs,
                    false,
                    numbering,
                    |_| true,
                )])
            }
        }
    }
}

/// What the count of a brief find gives [`FindComposer::compose_brief`]: what it shows of each
/// pattern, the buffers that hold the text of the lines shown, the runs of those lines in
/// them, and the line of a NUL past the start of the file.
pub struct BriefMatches {
    /// What the find shows of each pattern.
    pub hits: VisiblePatterns,
    /// The hit lines the count kept, with their text when it still holds it.
    pub occurrences: BriefFileOccurrences,
    /// The line of the first NUL past the start of the file, when there is one.
    pub nul_line: Option<LineNumber>,
}

/// The source of one excerpt: a scanned file or the lines already kept by a brief find.
enum ExcerptSource<'a> {
    File {
        layout: &'a Layout,
        retained: Option<&'a RetainedChunkTexts>,
    },
    Brief(BriefFileOccurrences),
}

impl<'a> ExcerptSource<'a> {
    fn layout(&self) -> Option<&'a Layout> {
        match self {
            Self::File { layout, .. } => Some(layout),
            Self::Brief(_) => None,
        }
    }

    /// Bytes written for one line including its prefix under `numbering` and LF. The file
    /// layout already knows the decoded length; only brief searches use buffered text.
    fn line_output_bytes(&self, number: LineNumber, numbering: LineNumbering) -> Option<u64> {
        let bytes = match self {
            Self::File { layout, .. } => layout.line_output_bytes(number),
            Self::Brief(found) => {
                let mut cursor = FoundLineCursor::default();
                let (found_line, text) = found.advance_to_line(number, &mut cursor)?;
                if let Some(run) = text {
                    let raw = found.buffers().slice_or_empty(
                        run.buffer_index(),
                        run.byte_start(),
                        run.byte_end(),
                    );
                    Excerpt::line_output_bytes(raw)
                } else {
                    found_line.output_bytes
                }
            }
        };
        Some(bytes + numbering.prefix_len(number))
    }
}

/// A source line and its owners in input order. Only a shared line needs a list;
/// a line with no owner is optional context.
#[derive(Default)]
struct LinePatternOwners {
    first: Option<usize>,
    shared: Vec<usize>,
    selected: bool,
}

impl LinePatternOwners {
    fn add_hit(&mut self, pattern: usize) {
        if self.first.is_some() {
            self.shared.push(pattern);
        } else {
            self.first = Some(pattern);
        }
    }
}

/// One find's selection. Unlike an append-only budget, a selection can revise an
/// earlier pattern's `seen` list and try another pattern after a line did not fit.
struct FindPlan<'a> {
    source: ExcerptSource<'a>,
    /// No section grouping or context in brief mode, even for a search with a layout.
    layout: Option<&'a Layout>,
    /// What goes before each line written: its number with `-n`, else nothing.
    numbering: LineNumbering,
    remaining: Option<u64>,
    has_selected_line: bool,
    headings: BTreeMap<LineNumber, SectionSummary>,
    patterns: Vec<Budgeted<PatternReport>>,
    /// Last accepted pattern record cost per pattern, avoiding re-measuring before `set_seen`.
    pattern_costs: Vec<Option<u64>>,
    /// Reusable buffer of `(pattern_index, new_cost)` for the line currently being tried.
    pending_costs: Vec<(usize, u64)>,
}

impl FindPlan<'_> {
    /// A failed pattern remains included even if the other records exhaust the budget.
    fn require_failure(&mut self, failure: FindFailure) -> Result<Budgeted<FindFailure>, Error> {
        self.require(&failure.records())?;
        Ok(Budgeted {
            item: failure,
            is_included: true,
        })
    }

    /// Failures always precede the body and cannot be lost to the limit.
    fn require(&mut self, records: &[Record<'_>]) -> Result<(), Error> {
        if let Some(remaining) = &mut self.remaining {
            for record in records {
                let size = u64::from(u32::try_from(record.output_len()?).unwrap_or(u32::MAX));
                *remaining = remaining.saturating_sub(size);
            }
        }
        Ok(())
    }

    /// With a limit, give each pattern its first not-yet-selected line. A shared line
    /// does not use up a later pattern's turn. Never spend a hit's space on context.
    fn select(
        &mut self,
        visible: &VisibleLines,
        lines: &mut BTreeMap<LineNumber, LinePatternOwners>,
    ) -> Result<(), Error> {
        if self.remaining.is_some() && self.patterns.len() > 1 {
            for index in 0..self.patterns.len() {
                let PatternReport::Found { found, .. } = &self.patterns[index].item else {
                    continue;
                };
                let first = visible
                    .shown_lines(found)
                    .iter()
                    .find(|line| !lines[line].selected);
                if let Some(&number) = first
                    && let Some(candidate) = lines.get_mut(&number)
                {
                    self.try_select_line(number, candidate)?;
                }
            }
        }
        for (&number, candidate) in &mut *lines {
            if !candidate.selected && !self.try_select_line(number, candidate)? {
                return Ok(());
            }
        }
        let Some(layout) = self.layout.filter(|_| self.remaining != Some(0)) else {
            return Ok(());
        };
        self.add_context(layout, visible, lines);
        for (&number, candidate) in lines {
            if candidate.first.is_none() && !self.try_select_line(number, candidate)? {
                break;
            }
        }
        Ok(())
    }

    /// Settle a complete source line, the first record of its section, and all affected
    /// patterns together. A rejected line must leave no dangling `seen` reference.
    fn try_select_line(
        &mut self,
        number: LineNumber,
        candidate: &mut LinePatternOwners,
    ) -> Result<bool, Error> {
        if self.has_selected_line && self.remaining == Some(0) {
            return Ok(false);
        }
        let heading = self
            .layout
            .and_then(|layout| layout.section_containing(number))
            .filter(|section| {
                !self
                    .headings
                    .contains_key(&section.line_range_or_first().start())
            })
            .as_ref()
            .map(SectionSummary::with_minimal_path);
        let mut cost = 0u64;
        let mut available = self.remaining;
        self.pending_costs.clear();
        for &index in candidate.first.iter().chain(&candidate.shared) {
            let pattern = &mut self.patterns[index];
            let PatternReport::Found { found, .. } = &mut pattern.item else {
                continue;
            };
            if candidate.first == Some(index) {
                if pattern.is_included {
                    continue;
                }
            } else {
                // Joining adjacent references can even shorten the pattern. Replace
                // its cached previous cost instead of charging each reference in isolation.
                if pattern.is_included
                    && let Some(left) = &mut available
                    && let Some(previous) = self.pattern_costs[index]
                {
                    *left = left.saturating_add(previous);
                }
                found.coverage_mut().set_seen(number, true);
            }
            if available.is_some() {
                let record_cost = u64::try_from(found.output_len()?).unwrap_or(u64::MAX);
                self.pending_costs.push((index, record_cost));
                cost = cost.saturating_add(record_cost);
            }
        }
        if let Some(left) = available {
            if let Some(heading) = &heading {
                cost = cost.saturating_add(
                    u64::try_from(Record::section(heading).output_len()?).unwrap_or(u64::MAX),
                );
            }
            let size = if !self.has_selected_line || cost <= left {
                self.source.line_output_bytes(number, self.numbering)
            } else {
                None
            };
            let Some(total) = size
                .map(|size| cost.saturating_add(size))
                .filter(|&total| !self.has_selected_line || total <= left)
            else {
                for &index in &candidate.shared {
                    if let PatternReport::Found { found, .. } = &mut self.patterns[index].item {
                        found.coverage_mut().set_seen(number, false);
                    }
                }
                return Ok(false);
            };
            self.remaining = Some(left.saturating_sub(total));
            for &(index, record_cost) in &self.pending_costs {
                self.pattern_costs[index] = Some(record_cost);
            }
        }
        if let Some(heading) = heading
            && let Some(range) = heading.line_range()
        {
            self.headings.insert(range.start(), heading);
        }
        for &index in candidate.first.iter().chain(&candidate.shared) {
            self.patterns[index].is_included = true;
        }
        candidate.selected = true;
        self.has_selected_line = true;
        Ok(true)
    }

    /// An existing hit always wins over a request for the same line as context.
    fn add_context(
        &self,
        layout: &Layout,
        visible: &VisibleLines,
        lines: &mut BTreeMap<LineNumber, LinePatternOwners>,
    ) {
        let mut capped = Vec::new();
        for pattern in &self.patterns {
            let PatternReport::Found { found, .. } = &pattern.item else {
                continue;
            };
            if visible.first_unshown_line(found).is_some() {
                capped.push(found);
            }
            if found.start_line_count() > CONTEXT_HIT_LIMIT {
                continue;
            }
            let mut previous = None;
            for &line in visible.shown_lines(found) {
                if previous.is_some_and(|unit: LineRange| unit.contains(line)) {
                    continue;
                }
                let Some(unit) = Self::enclosing_unit(layout, line) else {
                    continue;
                };
                let short = unit.line_count() <= WHOLE_UNIT_LIMIT;
                if short {
                    previous = Some(unit);
                }
                for other in unit.numbers() {
                    if short || line.as_u32().abs_diff(other.as_u32()) <= 1 {
                        lines.entry(other).or_default();
                    }
                }
            }
        }
        // An omitted hit (including a continuation of a long expression) must not
        // bypass the 40-line limit by returning as a neighboring `N-` line.
        if !capped.is_empty() {
            lines.retain(|&line, candidate| {
                candidate.first.is_some() || !capped.iter().any(|found| visible.covers(found, line))
            });
        }
    }

    /// Only the fingerprint cutter decides where a unit starts. Looking eight lines
    /// either way distinguishes a whole short unit from one with at least nine lines,
    /// even in a document consisting of a single very long paragraph.
    fn enclosing_unit(layout: &Layout, number: LineNumber) -> Option<LineRange> {
        let first = LineNumber::new(number.as_u32().saturating_sub(WHOLE_UNIT_LIMIT).max(1))?;
        let end = LineNumber::new(
            number
                .as_u32()
                .saturating_add(WHOLE_UNIT_LIMIT)
                .min(layout.line_count()),
        )?;
        let window = LineRange::new(first, end)?.clip_before(layout.unexpected_nul_line())?;
        layout
            .line_index()
            .logical_unit_ranges(window)
            .find(|unit| unit.contains(number))
    }

    /// Place each charged section record before its first line in file order.
    fn take_labels(&mut self, lines: &BTreeMap<LineNumber, LinePatternOwners>) -> Vec<SourceLabel> {
        if self.headings.is_empty()
            && !lines
                .values()
                .any(|line| line.selected && line.first.is_none())
        {
            return Vec::new();
        }
        let mut headings = std::mem::take(&mut self.headings).into_iter().peekable();
        let mut labels = Vec::with_capacity(lines.len());
        for (&number, candidate) in lines {
            if candidate.selected {
                labels.push(SourceLabel {
                    number,
                    is_context: candidate.first.is_none(),
                    heading: headings
                        .next_if(|(start, _)| *start <= number)
                        .map(|(_, heading)| heading),
                });
            }
        }
        labels
    }
}
