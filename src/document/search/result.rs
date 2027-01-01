// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Result types and rendering for `find`: the shared file-ordered excerpt, each pattern's
//! report, and the omitted hits grouped by section or line run.

use std::fmt;
use std::slice;

use crate::document::layout::{self, Layout, LineNumber, LineRange, SectionSummary};
use crate::document::output::{
    Budgeted, Excerpt, FileFailure, LineNumbering, Record, RecordKind, RecordSink, RecordSubject,
};
use crate::error::Error;

use super::FindFailure;
use super::visible::{MatchedPattern, VisibleLines};

/// Any further omitted sections share the ordinary line-number summary.
const MORE_SECTION_LIMIT: usize = 15;

/// Each pattern and its omissions, the failures of the whole file, and a shared excerpt.
#[derive(Debug, Clone)]
pub struct FindOccurrences {
    is_limited: bool,
    patterns: Vec<Budgeted<PatternReport>>,
    file_failure: Option<FileFailure>,
    start_runs: Vec<LineRange>,
    body: Option<SharedExcerpt>,
}

impl FindOccurrences {
    /// Assembles a composed find result from its budgeted patterns, whole-file failure,
    /// start-line runs, and shared body.
    #[must_use]
    pub fn new(
        is_limited: bool,
        patterns: Vec<Budgeted<PatternReport>>,
        file_failure: Option<FileFailure>,
        start_runs: Vec<LineRange>,
        body: Option<SharedExcerpt>,
    ) -> Self {
        Self {
            is_limited,
            patterns,
            file_failure,
            start_runs,
            body,
        }
    }

    /// A failed heading prevents the search. In particular, no pattern has a hit count.
    #[must_use]
    pub fn failed_scope(layout: &Layout, failure: super::ScopeFailure) -> Self {
        Self {
            is_limited: false,
            patterns: vec![Budgeted {
                item: PatternReport::Failed(failure.into()),
                is_included: true,
            }],
            file_failure: FileFailure::from_layout(layout),
            start_runs: Vec::new(),
            body: None,
        }
    }

    /// The lines of the headings of the sections the shared excerpt is grouped under, in file
    /// order; none before the first heading or in the brief form.
    pub fn section_heading_lines(&self) -> impl Iterator<Item = LineNumber> + '_ {
        self.body
            .iter()
            .flat_map(SharedExcerpt::labels)
            .filter_map(|label| label.heading.as_ref())
            .filter_map(|heading| heading.line_range().map(LineRange::start))
    }

    /// Whether a pattern failed, whether its item fits or not, or a failure concerns the
    /// whole file.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.patterns
            .iter()
            .any(|pattern| matches!(pattern.item, PatternReport::Failed(_)))
            || self.file_failure.is_some()
    }

    /// The bytes `Display` writes for these occurrences, without formatting them.
    #[must_use]
    pub fn output_len(&self) -> usize {
        RecordSink::count_bytes_or_zero(|out| self.write_records(out))
    }

    /// The bytes `Display` writes, or the formatting error instead of 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OutputFormat`] when measuring a record line fails.
    pub fn try_output_len(&self) -> Result<usize, Error> {
        RecordSink::try_count_bytes(|out| self.write_records(out)).map_err(Error::OutputFormat)
    }

    /// Writes the occurrences into `out`, piece by piece, as `Display` writes them, without
    /// going through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.write_records(&mut RecordSink::writing(out))
    }

    /// Writes or counts the occurrences into `out`.
    pub fn write_records<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
    ) -> fmt::Result {
        FileFailure::write(self.file_failure, out)?;
        for pattern in &self.patterns {
            match &pattern.item {
                PatternReport::Found { found, .. } => {
                    if pattern.is_included {
                        out.write(&found.record())?;
                    }
                }
                PatternReport::Failed(failure) => {
                    for record in failure.records() {
                        out.write(&record)?;
                    }
                }
            }
        }
        if let Some(body) = &self.body {
            body.write(out)?;
        }
        for pattern in &self.patterns {
            let PatternReport::Found { found, omitted } = &pattern.item else {
                continue;
            };
            let starts = self.start_runs.get(found.run_indexes()).unwrap_or_default();
            if pattern.is_included {
                omitted.write(out, found, starts, self.is_limited)?;
            } else {
                let record = Record {
                    subject: Some(RecordSubject::Pattern),
                    lines: found.coverage().covered(starts),
                    label: Some(found.pattern()),
                    summarize_lines: self.is_limited,
                    found_line_count: Some(found.start_line_count()),
                    tail: Some(found.coverage()),
                    ..Record::new(RecordKind::More)
                };
                found
                    .coverage()
                    .write_more(out, found.start_line_count(), &record)?;
            }
        }
        Ok(())
    }
}

impl fmt::Display for FindOccurrences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// What one pattern finds.
#[derive(Debug, Clone)]
pub enum PatternReport {
    /// The pattern is found.
    Found {
        /// The original starts, physical coverage and shared-line references.
        found: MatchedPattern,
        /// The lines not in the shared excerpt, grouped where possible.
        omitted: Omissions,
    },
    /// The pattern is found nowhere.
    Failed(FindFailure),
}

/// One file-ordered excerpt shared by every pattern, with the labels that distinguish
/// hit lines from optional context, and whether the labels write line numbers (`-n`). The
/// excerpt still owns line-ending normalization. File reads use an excerpt per section;
/// already-buffered text uses a single excerpt. Without section records or context, the
/// excerpt itself supplies the line numbers.
#[derive(Debug, Clone)]
pub struct SharedExcerpt {
    text: Vec<Excerpt>,
    labels: Vec<SourceLabel>,
    is_numbered: bool,
}

impl SharedExcerpt {
    /// A body whose excerpts already carry their own line numbers.
    #[must_use]
    pub fn plain(text: Vec<Excerpt>) -> Self {
        Self {
            text,
            labels: Vec::new(),
            is_numbered: false,
        }
    }

    /// A body whose labels name each line. `labels.len()` must equal the excerpt line count.
    #[must_use]
    pub fn labeled(text: Vec<Excerpt>, labels: Vec<SourceLabel>, is_numbered: bool) -> Self {
        Self {
            text,
            labels,
            is_numbered,
        }
    }

    /// The labels of the shared excerpt, in file order.
    #[must_use]
    pub fn labels(&self) -> &[SourceLabel] {
        &self.labels
    }

    /// Count or write each label and each line exactly once.
    fn write<W: fmt::Write + ?Sized>(&self, out: &mut RecordSink<'_, W>) -> fmt::Result {
        if self.labels.is_empty() {
            return self
                .text
                .iter()
                .try_for_each(|part| part.write_to_record(out));
        }
        if out.is_counting() {
            out.add_count(self.text.iter().map(Excerpt::output_len).sum::<usize>());
            for label in &self.labels {
                if let Some(heading) = &label.heading {
                    out.write(&Record::section(heading))?;
                }
                if self.is_numbered {
                    // `N- ` and `N: ` have the same byte length.
                    out.add_count(LineNumbering::ColonSpace.prefix_len_usize(label.number));
                }
            }
            Ok(())
        } else if let Some(sink) = out.writer() {
            let mut labeled = LabeledText {
                sink,
                labels: self.labels.iter(),
                is_numbered: self.is_numbered,
                at_start: true,
            };
            self.text
                .iter()
                .try_for_each(|part| part.write_into(&mut labeled))
        } else {
            Ok(())
        }
    }
}

/// A section record belongs to the first displayed line of the section, even when
/// that line is context added after the hit was selected.
#[derive(Debug, Clone)]
pub struct SourceLabel {
    pub number: LineNumber,
    pub is_context: bool,
    pub heading: Option<SectionSummary>,
}

impl SourceLabel {
    /// The line prefix a copied edit can strip.
    fn write_prefix<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        if self.is_context {
            LineNumbering::HyphenSpace.write_prefix(out, self.number)
        } else {
            LineNumbering::ColonSpace.write_prefix(out, self.number)
        }
    }
}

/// An excerpt can write a run in one piece or a single line in several pieces.
struct LabeledText<'a, W: ?Sized> {
    sink: &'a mut W,
    labels: slice::Iter<'a, SourceLabel>,
    is_numbered: bool,
    at_start: bool,
}

impl<W: fmt::Write + ?Sized> fmt::Write for LabeledText<'_, W> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for part in text.split_inclusive('\n') {
            if self.at_start {
                let label = self.labels.next().ok_or(fmt::Error)?;
                if let Some(heading) = &label.heading {
                    Record::section(heading).write_into(self.sink)?;
                }
                if self.is_numbered {
                    label.write_prefix(self.sink)?;
                }
            }
            self.sink.write_str(part)?;
            self.at_start = part.ends_with('\n');
        }
        Ok(())
    }
}

/// Omitted hits, grouped by the smallest section where possible, then by run of lines.
/// A later pattern can put a line back after a gap, so the unwritten lines need not be a suffix.
#[derive(Debug, Default, Clone)]
pub struct Omissions {
    sections: Vec<SectionCount>,
    /// Omitted runs interleaved with displayed lines or summarized sections.
    lines: Vec<LineRange>,
    /// Remaining runs already contiguous in the coverage table. Never copy a long tail.
    suffix_index: Option<usize>,
    omitted_starts: usize,
}

impl Omissions {
    /// Subtract every written line and every section accounted for by a separate record.
    /// A large expression can span an entire file: work on runs, not one row per line.
    pub fn new(
        visible: &VisibleLines,
        found: &MatchedPattern,
        written: &[LineNumber],
        layout: Option<&Layout>,
    ) -> Self {
        let overflow = visible.first_unshown_line(found).is_some();
        if !overflow
            && visible
                .shown_lines(found)
                .iter()
                .all(|line| written.binary_search(line).is_ok())
        {
            return Self::default();
        }
        let mut omitted = Self::default();
        let mut exclude: Vec<_> = written
            .iter()
            .copied()
            .filter(|&line| visible.covers(found, line))
            .map(LineRange::from)
            .collect();
        let starts = visible.lines(found);
        let runs = visible.covered_runs(found);
        if overflow && let Some(layout) = layout.filter(|layout| !layout.headings().is_empty()) {
            omitted.group_sections(layout, starts, runs, written, &mut exclude);
        }
        layout::merge_ranges_in_place(&mut exclude);
        let suffix_index = exclude.last().map_or(0, |last| {
            runs.partition_point(|run| run.start() <= last.end())
        });
        omitted.suffix_index = (suffix_index < runs.len()).then_some(suffix_index);
        layout::subtract_sorted_many(&runs[..suffix_index], &exclude, &mut omitted.lines);
        let shown = written
            .iter()
            .filter(|n| starts.binary_search(n).is_ok())
            .count();
        let grouped: usize = omitted.sections.iter().map(|section| section.count).sum();
        omitted.omitted_starts = starts.len().saturating_sub(shown + grouped);
        omitted
    }

    /// Count starts, not continuations. A parent contributes only its own lines, never
    /// the lines of its children, even though its displayed range includes both. When an
    /// omitted wrapped hit starts inside a grouped section and its continuation crosses the
    /// section boundary before the next match start, exclude that continuation along with the
    /// grouped section so no stray `@more text` with zero ungrouped starts is emitted.
    fn group_sections(
        &mut self,
        layout: &Layout,
        mut starts: &[LineNumber],
        runs: &[LineRange],
        written: &[LineNumber],
        exclude: &mut Vec<LineRange>,
    ) {
        while self.sections.len() < MORE_SECTION_LIMIT
            && let Some(&first) = starts.first()
        {
            let section = layout
                .section_containing(first)
                .unwrap_or_else(|| layout.root());
            let own = section
                .own_lines()
                .unwrap_or_else(|| LineRange::from(first));
            let (inside, rest) = starts.split_at(starts.partition_point(|&n| n <= own.end()));
            starts = rest;
            if section.heading().is_none() {
                continue;
            }
            let from = written.partition_point(|&n| n < own.start());
            let end = written.partition_point(|&n| n <= own.end());
            let shown = written[from..end]
                .iter()
                .filter(|n| inside.binary_search(n).is_ok())
                .count();
            if shown < inside.len() {
                self.sections.push(SectionCount {
                    heading: SectionSummary::with_minimal_path(&section),
                    count: inside.len() - shown,
                });
                let excluded = Self::extend_grouped_continuation(
                    own,
                    inside,
                    rest.first().copied(),
                    runs,
                    &written[from..end],
                );
                exclude.push(excluded);
            }
        }
    }

    /// Extends a grouped section's excluded range past `own.end()` when an omitted hit inside
    /// `own` has a wrapped continuation crossing the section boundary, stopping before any
    /// subsequent start in `next_start`.
    fn extend_grouped_continuation(
        own: LineRange,
        inside: &[LineNumber],
        next_start: Option<LineNumber>,
        runs: &[LineRange],
        written_in_own: &[LineNumber],
    ) -> LineRange {
        let Some(&last_unshown) = inside
            .iter()
            .rev()
            .find(|line| written_in_own.binary_search(line).is_err())
        else {
            return own;
        };
        let run_idx = runs.partition_point(|run| run.end() < last_unshown);
        let Some(&run) = runs.get(run_idx).filter(|run| run.contains(last_unshown)) else {
            return own;
        };
        if run.end() <= own.end() {
            return own;
        }
        let max_end = next_start
            .and_then(|next| next.as_u32().checked_sub(1))
            .and_then(LineNumber::new)
            .map_or(run.end(), |before_next| run.end().min(before_next));
        if max_end > own.end() {
            LineRange::new(own.start(), max_end).unwrap_or(own)
        } else {
            own
        }
    }

    /// Section labels follow the shared section renderer, just as the body does.
    fn write<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        found: &MatchedPattern,
        starts: &[LineRange],
        limited: bool,
    ) -> fmt::Result {
        for section in &self.sections {
            out.write(&Record {
                found_line_count: Some(section.count),
                ..Record::more_section(&section.heading)
            })?;
        }
        let record = Record {
            summarize_lines: limited,
            extra_lines: self
                .suffix_index
                .map_or(&[], |from| &found.coverage().covered(starts)[from..]),
            ..Record::more_text(&self.lines)
        };
        found
            .coverage()
            .write_more(out, self.omitted_starts, &record)
    }
}

/// The unseen starts in one section's own text.
#[derive(Debug, Clone)]
struct SectionCount {
    heading: SectionSummary,
    count: usize,
}
