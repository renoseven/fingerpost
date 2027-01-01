// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a find shows of each pattern, chosen once from where the patterns land for both forms
//! of the result: the lines each pattern is found on before the NUL line, in one flat table,
//! their runs in another, the first 40 of them, whose text is written, the first line after
//! those, and per-pattern wrapped coverage and `seen=` tracking; or why a pattern shows nothing.

use std::fmt;
use std::ops::Range;

use crate::document::layout::{self, LineNumber, LineRange};
use crate::document::matcher::PatternMatch;
use crate::document::output::{Record, RecordSink};
use crate::error::Error;

use super::occurrences::LineSpans;
use super::{CaseHint, FOUND_TEXT_LINE_LIMIT, FindFailure, FindTarget};

/// As for `Record::summarize_lines`, but with a count of match starts: the runs written before
/// `,…,` and the last run, when at least two runs between them would be left out.
const WRAPPED_SUMMARY_RUNS: usize = 64;

/// The extra lines of a pattern with wrapped hits. Inline-only patterns keep
/// using the original flat tables and allocate no additional storage.
#[derive(Debug, Default, Clone)]
pub struct MatchCoverage {
    /// All the lines to write, as disjoint runs, when there are continuations.
    runs: Vec<LineRange>,
    /// The first lines to write and the first one beyond the text limit.
    head_lines: Vec<LineNumber>,
    /// Disambiguates patterns with both kinds of hit on the same search.
    mixed: Option<Box<MixedStarts>>,
    /// Complete lines shared with earlier patterns, kept as merged disjoint runs.
    seen: Vec<LineRange>,
    /// Bytes `seen=` writes for [`Self::seen`], kept so selection does not remeasure it.
    seen_len: usize,
}

impl MatchCoverage {
    /// Unite overlapping spans without expanding a long regex match into a
    /// line number per line of the document.
    #[must_use]
    pub fn new(hits: &[LineRange]) -> Self {
        if hits.iter().all(|range| range.start() == range.end()) {
            return Self::default();
        }
        let runs = layout::merge_sorted_ranges(hits.iter().copied());
        let head_lines = runs
            .iter()
            .copied()
            .flat_map(LineRange::numbers)
            .take(FOUND_TEXT_LINE_LIMIT + 1)
            .collect();
        let mixed = hits
            .iter()
            .any(|range| range.start() == range.end())
            .then(|| Box::new(MixedStarts::new(hits)));
        Self {
            runs,
            head_lines,
            mixed,
            seen: Vec::new(),
            seen_len: 0,
        }
    }

    /// The first covered lines to write (capped at [`FOUND_TEXT_LINE_LIMIT`]), or empty when
    /// the pattern is inline-only and uses the flat start-line table.
    #[must_use]
    pub fn shown(&self) -> &[LineNumber] {
        self.head_lines
            .get(..FOUND_TEXT_LINE_LIMIT)
            .unwrap_or(&self.head_lines)
    }

    /// The first covered line beyond [`FOUND_TEXT_LINE_LIMIT`], when this wrapped pattern
    /// exceeds the display cap.
    #[must_use]
    pub fn next_unshown(&self) -> Option<LineNumber> {
        self.head_lines.get(FOUND_TEXT_LINE_LIMIT).copied()
    }

    /// Runs of physical lines, including continuations, or the original start-line table
    /// when each hit covers only its own line.
    #[must_use]
    pub fn covered<'a>(&'a self, starts: &'a [LineRange]) -> &'a [LineRange] {
        if self.runs.is_empty() {
            starts
        } else {
            &self.runs
        }
    }

    /// Add or withdraw one shared line while settling its cost, keeping `seen` merged as
    /// disjoint, non-adjacent runs in file order even when the first pass gives a later
    /// pattern an early turn.
    pub fn set_seen(&mut self, line: LineNumber, included: bool) {
        let at = self.seen.partition_point(|range| range.end() < line);
        if included {
            if self.seen.get(at).is_some_and(|range| range.contains(line)) {
                return;
            }
            let merge_left = at
                .checked_sub(1)
                .and_then(|prev| self.seen.get(prev))
                .is_some_and(|prev| prev.end().as_u32().saturating_add(1) == line.as_u32());
            let merge_right = self
                .seen
                .get(at)
                .is_some_and(|next| line.as_u32().saturating_add(1) == next.start().as_u32());
            match (merge_left, merge_right) {
                (true, true) => {
                    let start = self.seen[at - 1].start();
                    let end = self.seen[at].end();
                    if let Some(joined) = LineRange::new(start, end) {
                        self.seen[at - 1] = joined;
                        self.seen.remove(at);
                    }
                }
                (true, false) => {
                    let start = self.seen[at - 1].start();
                    if let Some(joined) = LineRange::new(start, line) {
                        self.seen[at - 1] = joined;
                    }
                }
                (false, true) => {
                    let end = self.seen[at].end();
                    if let Some(joined) = LineRange::new(line, end) {
                        self.seen[at] = joined;
                    }
                }
                (false, false) => self.seen.insert(at, LineRange::from(line)),
            }
        } else if let Some(&range) = self.seen.get(at).filter(|range| range.contains(line)) {
            let left = (range.start() != line)
                .then(|| {
                    line.as_u32()
                        .checked_sub(1)
                        .and_then(LineNumber::new)
                        .and_then(|end| LineRange::new(range.start(), end))
                })
                .flatten();
            let right = (range.end() != line)
                .then(|| {
                    line.as_u32()
                        .checked_add(1)
                        .and_then(LineNumber::new)
                        .and_then(|start| LineRange::new(start, range.end()))
                })
                .flatten();
            match (left, right) {
                (None, None) => {
                    self.seen.remove(at);
                }
                (Some(left), None) => self.seen[at] = left,
                (None, Some(right)) => self.seen[at] = right,
                (Some(left), Some(right)) => {
                    self.seen[at] = left;
                    self.seen.insert(at + 1, right);
                }
            }
        }
        self.seen_len = line_list_len(&self.seen);
    }

    /// Use the same record tail to budget and to write the marker.
    #[must_use]
    pub fn pattern_record<'a>(&'a self, pattern: &'a str, count: usize) -> Record<'a> {
        Record {
            tail: Some(self),
            ..Record::pattern(pattern, count)
        }
    }

    /// List all unwritten lines, including continuations. The ordinary record
    /// summary counts physical lines, so wrapped runs that need a summary
    /// supply their own count of starts in the same 64-run format.
    pub fn write_more<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
        count: usize,
        record: &Record<'_>,
    ) -> fmt::Result {
        if record.lines.is_empty() && record.extra_lines.is_empty() {
            return Ok(());
        }
        if record.summarize_lines
            && !self.runs.is_empty()
            && record.lines.len() + record.extra_lines.len() > WRAPPED_SUMMARY_RUNS + 2
        {
            return out.write(&Record {
                summary_hits: Some(count),
                ..*record
            });
        }
        out.write(record)
    }

    /// The bytes `Display` writes, counted from the ranges without formatting the record.
    #[must_use]
    pub fn display_len(&self) -> usize {
        let mut len = if let Some(mixed) = &self.mixed {
            "match=inline lines=".len()
                + mixed.inline.display_len()
                + " match=wrapped lines=".len()
                + mixed.wrapped.display_len()
        } else if self.runs.is_empty() {
            "match=inline".len()
        } else {
            "match=wrapped".len()
        };
        if !self.seen.is_empty() {
            len += " seen=".len() + self.seen_len;
        }
        len
    }
}

impl fmt::Display for MatchCoverage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(mixed) = &self.mixed {
            write!(
                f,
                "match=inline lines={} match=wrapped lines={}",
                mixed.inline, mixed.wrapped
            )
        } else if self.runs.is_empty() {
            f.write_str("match=inline")
        } else {
            f.write_str("match=wrapped")
        }?;
        if !self.seen.is_empty() {
            f.write_str(" seen=")?;
            Record::write_lines(f, &self.seen)?;
        }
        Ok(())
    }
}

fn line_list_len(lines: &[LineRange]) -> usize {
    let mut len = 0;
    for (index, range) in lines.iter().enumerate() {
        if index > 0 {
            len += 1;
        }
        len += decimal_len(range.start().as_u32() as usize);
        if range.start() != range.end() {
            len += 1 + decimal_len(range.end().as_u32() as usize);
        }
    }
    len
}

fn decimal_len(value: usize) -> usize {
    let mut value = value;
    let mut len = 1;
    while value >= 10 {
        value /= 10;
        len += 1;
    }
    len
}

/// Starts of both kinds, listed only when a single marker would be ambiguous.
#[derive(Debug, Clone)]
struct MixedStarts {
    inline: StartLines,
    wrapped: StartLines,
}

impl MixedStarts {
    #[must_use]
    fn new(hits: &[LineRange]) -> Self {
        Self {
            inline: StartLines::new(hits.iter().filter(|hit| hit.start() == hit.end())),
            wrapped: StartLines::new(hits.iter().filter(|hit| hit.start() != hit.end())),
        }
    }
}

/// A bounded list, even for a pattern found throughout a large document.
#[derive(Debug, Clone)]
struct StartLines {
    runs: Vec<LineRange>,
    has_more: bool,
}

impl StartLines {
    #[must_use]
    fn new<'a>(hits: impl Iterator<Item = &'a LineRange>) -> Self {
        let mut previous = None;
        let mut starts = hits
            .map(|hit| hit.start())
            .filter(|&line| previous.replace(line) != Some(line));
        let shown: Vec<_> = starts.by_ref().take(FOUND_TEXT_LINE_LIMIT).collect();
        Self {
            runs: LineRange::collect_runs(&shown),
            has_more: starts.next().is_some(),
        }
    }

    fn display_len(&self) -> usize {
        line_list_len(&self.runs) + if self.has_more { ",…".len() } else { 0 }
    }
}

impl fmt::Display for StartLines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Record::write_lines(f, &self.runs)?;
        if self.has_more {
            f.write_str(",…")?;
        }
        Ok(())
    }
}

/// What a find shows of its patterns: the lines they are found on before the NUL line, with
/// their runs, and, in the order of the patterns, where each pattern's are or why it has none.
#[derive(Debug)]
pub struct VisiblePatterns {
    lines: VisibleLines,
    resolutions: Vec<PatternResolution>,
}

impl VisiblePatterns {
    /// The hits of `matches`, whose spans are already applied.
    #[must_use]
    pub fn from_matches(
        compiled: &FindTarget<'_>,
        matches: &[PatternMatch],
        spans: &[LineSpans],
        nul_line: Option<LineNumber>,
    ) -> Self {
        let (line_count, run_count) =
            matches
                .iter()
                .fold((0, 0), |(line_count, run_count), pattern_match| {
                    let PatternMatch::Found { lines: found, .. } = pattern_match else {
                        return (line_count, run_count);
                    };
                    let visible = Self::before_nul(found, nul_line);
                    (
                        line_count + visible.len(),
                        run_count + LineRange::runs(visible).count(),
                    )
                });
        let mut lines = Vec::with_capacity(line_count);
        let mut runs = Vec::with_capacity(run_count);
        let resolutions = compiled
            .patterns
            .texts()
            .zip(matches)
            .enumerate()
            .map(|(index, (pattern, pattern_match))| {
                let pattern = pattern.to_owned();
                let places = spans.get(index);
                let miss_hint = |pattern: &str| {
                    let suggestions = places.map_or(&[][..], LineSpans::suggestions);
                    CaseHint::for_miss(index, pattern, compiled.flags, suggestions)
                };
                let not_found = |pattern, hint| {
                    PatternResolution::Failed(FindFailure::PatternNotFound {
                        pattern,
                        section: compiled.section.map(str::to_owned),
                        hint,
                    })
                };
                match pattern_match {
                    PatternMatch::Found {
                        lines: found,
                        occurrence_count,
                    } => {
                        let visible = Self::before_nul(found, nul_line);
                        if visible.is_empty() {
                            let hint = miss_hint(&pattern);
                            return not_found(pattern, hint);
                        }
                        let line_start = lines.len();
                        lines.extend_from_slice(visible);
                        let run_start = runs.len();
                        runs.extend(LineRange::runs(visible));
                        PatternResolution::Found(MatchedPattern {
                            pattern,
                            line_indexes: line_start..lines.len(),
                            run_indexes: run_start..runs.len(),
                            place_count: *occurrence_count,
                            coverage: places
                                .map(|places| MatchCoverage::new(places.hits()))
                                .unwrap_or_default(),
                        })
                    }
                    PatternMatch::NotFound => {
                        let hint = miss_hint(&pattern);
                        not_found(pattern, hint)
                    }
                    PatternMatch::Unescaped { lines: found } => {
                        let visible = Self::before_nul(found, nul_line);
                        if visible.is_empty() {
                            let hint = miss_hint(&pattern);
                            return not_found(pattern, hint);
                        }
                        let hint = miss_hint(&pattern);
                        PatternResolution::Failed(FindFailure::PatternUnescaped {
                            pattern,
                            section: compiled.section.map(str::to_owned),
                            lines: LineRange::collect_runs(visible),
                            hint,
                        })
                    }
                }
            })
            .collect();
        Self {
            lines: VisibleLines { lines, runs },
            resolutions,
        }
    }

    /// The tables of the lines shown, and each pattern's resolution, in order.
    #[must_use]
    pub fn into_parts(self) -> (VisibleLines, Vec<PatternResolution>) {
        (self.lines, self.resolutions)
    }

    /// The lines of `lines`, in order, before `nul_line`.
    fn before_nul(lines: &[LineNumber], nul_line: Option<LineNumber>) -> &[LineNumber] {
        let count = lines.partition_point(|line| nul_line.is_none_or(|nul_line| *line < nul_line));
        lines.get(..count).unwrap_or(lines)
    }
}

/// Prefer complete, structurally valid spans to raw line starts.
pub fn apply_spans(
    compiled: &FindTarget<'_>,
    matches: &mut [PatternMatch],
    spans: &[LineSpans],
    place_counts: &[usize],
) {
    for (index, (text, matched)) in compiled.patterns.texts().zip(matches).enumerate() {
        if let Some(found) = spans
            .get(index)
            .filter(|places| places.has_hit_after_nul() || !places.hits().is_empty())
        {
            let mut starts: Vec<_> = found.hits().iter().map(|range| range.start()).collect();
            starts.dedup();
            let occurrence_count = match matched {
                PatternMatch::Found {
                    occurrence_count, ..
                } => *occurrence_count,
                _ => place_counts
                    .get(index)
                    .copied()
                    .filter(|&places| places > 0)
                    .unwrap_or(starts.len()),
            };
            *matched = PatternMatch::Found {
                lines: starts,
                occurrence_count,
            };
        } else if !compiled.patterns.uses_regex_syntax()
            && text.contains('\n')
            && matches!(matched, PatternMatch::Found { .. })
        {
            // A raw, explicitly multiline literal is subject to the same
            // structural boundaries as a space spanning that line break.
            *matched = PatternMatch::NotFound;
        }
    }
}

/// The lines patterns are found on before the NUL line, pattern after pattern, each once per
/// pattern, in line order; and the runs of each pattern's lines, pattern after pattern.
#[derive(Debug)]
pub struct VisibleLines {
    lines: Vec<LineNumber>,
    runs: Vec<LineRange>,
}

impl VisibleLines {
    /// The lines `found` is found on.
    #[must_use]
    pub fn lines(&self, found: &MatchedPattern) -> &[LineNumber] {
        self.lines
            .get(found.line_indexes.clone())
            .unwrap_or_default()
    }

    /// Every physical line of `found`, not just the starts and not capped at 40.
    #[must_use]
    pub fn covered_runs<'a>(&'a self, found: &'a MatchedPattern) -> &'a [LineRange] {
        let starts = self.runs.get(found.run_indexes()).unwrap_or_default();
        found.coverage().covered(starts)
    }

    /// Whether a line from another pattern's excerpt is also a hit or continuation
    /// of this one, even beyond its own display limit.
    #[must_use]
    pub fn covers(&self, found: &MatchedPattern, line: LineNumber) -> bool {
        let runs = self.covered_runs(found);
        runs.get(runs.partition_point(|run| run.end() < line))
            .is_some_and(|run| run.contains(line))
    }

    /// The lines of `found` whose text is written: its first 40.
    #[must_use]
    pub fn shown_lines<'a>(&'a self, found: &'a MatchedPattern) -> &'a [LineNumber] {
        let wrapped = found.coverage().shown();
        if wrapped.is_empty() {
            let lines = self.lines(found);
            lines.get(..FOUND_TEXT_LINE_LIMIT).unwrap_or(lines)
        } else {
            wrapped
        }
    }

    /// The first line of `found` after those whose text is written; `None` when every one's is.
    #[must_use]
    pub fn first_unshown_line(&self, found: &MatchedPattern) -> Option<LineNumber> {
        if found.coverage().shown().is_empty() {
            self.lines(found).get(FOUND_TEXT_LINE_LIMIT).copied()
        } else {
            found.coverage().next_unshown()
        }
    }

    /// The table of start-line runs, which the patterns found name ranges of.
    #[must_use]
    pub fn into_start_runs(self) -> Vec<LineRange> {
        self.runs
    }
}

/// A pattern found: the pattern as given, where the lines it is found on are in the table of
/// lines, and where their runs are in the table of runs.
#[derive(Debug, Clone)]
pub struct MatchedPattern {
    /// The pattern as given.
    pattern: String,
    line_indexes: Range<usize>,
    /// Where the runs of its lines are in the table of runs.
    run_indexes: Range<usize>,
    /// How many places the pattern is found in, counting two on one line twice.
    place_count: usize,
    /// Line coverage and the marker to write on the pattern.
    coverage: MatchCoverage,
}

impl MatchedPattern {
    /// The pattern as given.
    #[must_use]
    pub fn pattern(&self) -> &str {
        &self.pattern
    }

    /// Number of distinct start lines, not counting continuations.
    #[must_use]
    pub fn start_line_count(&self) -> usize {
        self.line_indexes.len()
    }

    /// Where the runs of its lines are in the table of runs.
    #[must_use]
    pub fn run_indexes(&self) -> Range<usize> {
        self.run_indexes.clone()
    }

    /// Line coverage and the marker to write on the pattern.
    #[must_use]
    pub fn coverage(&self) -> &MatchCoverage {
        &self.coverage
    }

    /// Mutable coverage used while settling shared lines.
    pub fn coverage_mut(&mut self) -> &mut MatchCoverage {
        &mut self.coverage
    }

    /// The same record is measured during selection and emitted afterwards.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        let mut record = self
            .coverage
            .pattern_record(&self.pattern, self.start_line_count());
        if self.place_count > self.start_line_count() {
            record.count = Some(self.place_count);
        }
        record
    }

    /// The bytes `record` writes, counting the coverage tail from its ranges.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OutputFormat`] when the record without its tail fails to format.
    pub fn output_len(&self) -> Result<usize, Error> {
        let mut record = self.record();
        record.tail = None;
        Ok(record.output_len()? + 1 + self.coverage.display_len())
    }
}

/// Where one pattern lands, as the find shows it: the lines it is found on, or why it shows
/// none.
#[derive(Debug)]
pub enum PatternResolution {
    /// The pattern is found on lines before the NUL line.
    Found(MatchedPattern),
    /// The pattern is found nowhere, only without its escapes, or only from the NUL line on.
    Failed(FindFailure),
}

#[cfg(test)]
mod tests {
    use crate::document::FindOptions;
    use crate::document::layout::{LineNumber, LineRange};
    use crate::document::matcher::PatternMatch;
    use crate::document::search::{CaseHint, FindFailure};

    use super::{MatchCoverage, PatternResolution, VisiblePatterns, apply_spans};

    fn numbers(lines: impl IntoIterator<Item = u32>) -> Vec<LineNumber> {
        lines
            .into_iter()
            .map(|line| LineNumber::new(line).unwrap())
            .collect()
    }

    fn range(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn seen_ranges_merge_adjacent_lines_and_split_cleanly_on_rollback() {
        let mut coverage = MatchCoverage::default();
        let line = |n: u32| LineNumber::new(n).unwrap();
        coverage.set_seen(line(2), true);
        coverage.set_seen(line(4), true);
        assert_eq!(coverage.seen, [range(2, 2), range(4, 4)]);
        coverage.set_seen(line(3), true);
        assert_eq!(coverage.seen, [range(2, 4)]);
        coverage.set_seen(line(3), false);
        assert_eq!(coverage.seen, [range(2, 2), range(4, 4)]);
        coverage.set_seen(line(1), true);
        coverage.set_seen(line(5), true);
        assert_eq!(coverage.seen, [range(1, 2), range(4, 5)]);
        coverage.set_seen(line(1), false);
        coverage.set_seen(line(5), false);
        assert_eq!(coverage.seen, [range(2, 2), range(4, 4)]);
        coverage.set_seen(line(2), false);
        assert_eq!(coverage.seen, [range(4, 4)]);
    }

    #[test]
    fn hits_are_chosen_once_before_the_nul_line_with_their_runs() {
        let texts = ["late", "early", "gone", "unescaped", "missing", "many"].map(str::to_owned);
        let patterns = FindOptions::new(&texts).parse().unwrap();
        let matches = vec![
            PatternMatch::Found {
                lines: numbers([60, 70]),
                occurrence_count: 2,
            },
            PatternMatch::Found {
                lines: numbers([1, 2, 5, 60]),
                occurrence_count: 4,
            },
            PatternMatch::Unescaped {
                lines: numbers([60]),
            },
            PatternMatch::Unescaped {
                lines: numbers([3, 4, 60]),
            },
            PatternMatch::NotFound,
            PatternMatch::Found {
                lines: numbers((10..=51).chain([60])),
                occurrence_count: 43,
            },
        ];
        let mut matches = matches;
        apply_spans(&patterns, &mut matches, &[], &[]);
        let hits = VisiblePatterns::from_matches(&patterns, &matches, &[], LineNumber::new(60));
        let (visible, resolutions) = hits.into_parts();
        let shown: Vec<usize> = resolutions
            .iter()
            .map(|resolution| match resolution {
                PatternResolution::Found(found) => visible.shown_lines(found).len(),
                PatternResolution::Failed(_) => 0,
            })
            .collect();
        assert_eq!(shown, [0, 3, 0, 0, 0, 40]);
        let not_found = |pattern: &str| FindFailure::PatternNotFound {
            pattern: pattern.to_owned(),
            section: None,
            hint: CaseHint::default(),
        };
        assert!(
            matches!(&resolutions[0], PatternResolution::Failed(failure) if *failure == not_found("late"))
        );
        assert!(
            matches!(&resolutions[2], PatternResolution::Failed(failure) if *failure == not_found("gone"))
        );
        assert!(matches!(
            &resolutions[3],
            PatternResolution::Failed(FindFailure::PatternUnescaped { lines, .. })
                if *lines == [range(3, 4)]
        ));
        assert!(
            matches!(&resolutions[4], PatternResolution::Failed(failure) if *failure == not_found("missing"))
        );
        let PatternResolution::Found(early) = &resolutions[1] else {
            panic!("{:?}", resolutions[1]);
        };
        assert_eq!(visible.lines(early), numbers([1, 2, 5]));
        assert_eq!(visible.shown_lines(early), numbers([1, 2, 5]));
        assert_eq!(visible.first_unshown_line(early), None);
        let PatternResolution::Found(many) = &resolutions[5] else {
            panic!("{:?}", resolutions[5]);
        };
        assert_eq!(visible.lines(many), numbers(10..=51));
        assert_eq!(visible.shown_lines(many), numbers(10..=49));
        assert_eq!(visible.first_unshown_line(many), LineNumber::new(50));
        let (early_runs, many_runs) = (early.run_indexes(), many.run_indexes());
        let runs = visible.into_start_runs();
        assert_eq!(runs, [range(1, 2), range(5, 5), range(10, 51)]);
        assert_eq!(runs[early_runs], [range(1, 2), range(5, 5)]);
        assert_eq!(runs[many_runs], [range(10, 51)]);
    }
}
