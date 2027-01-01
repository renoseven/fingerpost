// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The edits of one call prepared to be written together: each run of spans that share a
//! line, summed up, with the splice that rewrites its old lines.

use std::borrow::Cow;

use crate::base::byte::ByteRange;
use crate::document::layout::{Layout, LineNumber, LineRange, LineReplacement, decoded_line_count};
use crate::document::matcher::TextTarget;
use crate::document::splice::Splice;

use super::plan::EditSpan;

/// What one run of spans that share a line edits, summed up from its spans in file order: the
/// bytes of the old file those lines take, the old lines themselves, the numbers of its edits,
/// from 1, in order, each once, how many cuts it has, whether its last cut ends at a line
/// boundary, whether an old text of it was found only without its line labels, whether a span
/// of it is a passage, and the cuts that are places of an edit of every place. The line-count
/// change is filled when the splice is known. It holds no text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AffectedRun {
    original_bytes: ByteRange,
    affected_lines: LineRange,
    new_line_count: usize,
    cut_count: usize,
    last_cut_ends_at_line_boundary: bool,
    stripped_line_labels: bool,
    is_passage: bool,
    edit_numbers: Vec<usize>,
    every_cuts: Vec<EveryCut>,
}

impl AffectedRun {
    /// The summary of `spans`, one run in file order, on `layout`; `None` without spans.
    #[must_use]
    pub fn new(layout: &Layout, spans: &[EditSpan<'_>]) -> Option<Self> {
        let last = spans.last()?;
        let affected_lines = EditSpan::lines_of_run(spans)?;
        let original_bytes = layout.line_index().byte_range(affected_lines)?;
        let mut edit_numbers: Vec<usize> = spans.iter().map(EditSpan::edit_number).collect();
        edit_numbers.sort_unstable();
        edit_numbers.dedup();
        let every_cuts = spans
            .iter()
            .enumerate()
            .filter(|(_, span)| span.is_every())
            .map(|(cut, span)| EveryCut {
                cut,
                edit_number: span.edit_number(),
            })
            .collect();
        Some(Self {
            original_bytes,
            affected_lines,
            new_line_count: 0,
            cut_count: spans.len(),
            last_cut_ends_at_line_boundary: last.cut_ends_at_line_boundary(),
            stripped_line_labels: spans.iter().any(EditSpan::stripped_line_labels),
            is_passage: spans.iter().any(EditSpan::is_passage),
            edit_numbers,
            every_cuts,
        })
    }

    /// The bytes of the old file the run's lines take.
    #[must_use]
    pub fn original_bytes(&self) -> ByteRange {
        self.original_bytes
    }

    /// The old lines the run affects, read back to check its cuts and replaced by its splice.
    #[must_use]
    pub fn affected_lines(&self) -> LineRange {
        self.affected_lines
    }

    /// How far the lines after the run moved: new lines minus old lines.
    #[must_use]
    pub fn line_delta(&self) -> i64 {
        i64::try_from(self.new_line_count).map_or(0, |new_count| {
            new_count - i64::from(self.affected_lines.line_count())
        })
    }

    /// The numbers of the run's edits, from 1, in order.
    #[must_use]
    pub fn edit_numbers(&self) -> &[usize] {
        &self.edit_numbers
    }

    /// Whether the run is echoed: it has a cut of an edit of one place.
    fn is_echoed(&self) -> bool {
        self.every_cuts.len() < self.cut_count
    }
}

/// A cut of a run that is a place of an edit of every place: its index among the cuts of the
/// run, and the number of its edit, from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EveryCut {
    cut: usize,
    edit_number: usize,
}

/// A place of an edit of every place, once every splice of the batch is made: the number of
/// its edit, from 1, and the line it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EveryPlace {
    /// The number of its edit, from 1.
    pub edit_number: usize,
    /// The line it is on in the new file.
    pub line: LineNumber,
}

/// The runs of one call's edits, prepared to be written together: each run's summary and its
/// splice, in file order. A run joins only once its cuts are checked and its splice is built,
/// the two together. The text between runs is not held.
#[derive(Debug)]
pub struct EditBatch {
    groups: Vec<AffectedRun>,
    splices: Vec<Splice>,
}

impl EditBatch {
    /// The batch with no run yet, with room for `capacity` runs.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            groups: Vec::with_capacity(capacity),
            splices: Vec::with_capacity(capacity),
        }
    }

    /// Adds `group` after the runs already in the batch, with `splice`, built from its
    /// checked cuts.
    pub fn push(&mut self, mut group: AffectedRun, splice: Splice) {
        group.new_line_count = decoded_line_count(splice.text());
        self.groups.push(group);
        self.splices.push(splice);
    }

    /// Whether the batch has no run.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Each run with its splice, in file order; reversed, from the last run.
    pub fn groups(&self) -> impl DoubleEndedIterator<Item = SplicedGroup<'_>> {
        self.groups
            .iter()
            .zip(&self.splices)
            .map(|(group, splice)| SplicedGroup { group, splice })
    }

    /// One echo per run of consecutive old lines of echoed groups; a group whose cuts are all
    /// places of edits of every place is not echoed and moves no line. Groups already include
    /// every cut on a shared line. Their whole new lines, including their endings, need no
    /// separator. The echo holds the splices' text by range and does not copy it.
    pub fn echo_runs(&self) -> EchoRuns<'_> {
        EchoRuns {
            batch: self,
            next: 0,
        }
    }

    /// Each place of an edit of every place, in file order, on the line it is on once every
    /// splice is made: the first new line of its run, after the lines the runs before it
    /// added or took out, and the line feeds of the run's new lines before its new text.
    /// Newline counts advance with the cuts, so a long line is walked once.
    ///
    /// # Panics
    ///
    /// Panics when an edit of every place has no new text in its splice or a place's line does not
    /// fit a line number.
    #[must_use]
    #[track_caller]
    pub fn every_places(&self) -> Vec<EveryPlace> {
        let mut places = Vec::new();
        let mut shift = 0_i64;
        for group in self.groups() {
            let text = group.splice.text();
            let start = i64::from(group.affected_lines().start().as_u32()) + shift;
            let ranges = group.splice.new_text_ranges();
            let mut scanned = 0;
            let mut feeds_before = 0;
            for every in &group.group.every_cuts {
                let Some(range) = ranges.get(every.cut) else {
                    panic!("an edit of every place has no new text in its splice");
                };
                if range.start > scanned
                    && let Some(before) = text.get(scanned..range.start)
                {
                    feeds_before += before.bytes().filter(|&byte| byte == b'\n').count();
                    scanned = range.start;
                }
                let feeds = feeds_before;
                let line = i64::try_from(feeds)
                    .ok()
                    .and_then(|feeds| u32::try_from(start + feeds).ok())
                    .and_then(LineNumber::new)
                    .unwrap_or_else(|| panic!("a replaced place is past the line number range"));
                places.push(EveryPlace {
                    edit_number: every.edit_number,
                    line,
                });
            }
            shift += group.group.line_delta();
        }
        places
    }

    /// How many places of `target` remain in `scope` after every splice, counting only the
    /// spliced lines that land in that scope. Unchanged lines cannot hold the old text, and
    /// no old text of an edit of every place spans two lines.
    #[must_use]
    pub fn remaining_every(&self, target: &TextTarget<'_>, scope: Option<LineRange>) -> usize {
        let Some(scope) = scope else {
            return self
                .groups()
                .map(|group| target.count_every_place(group.splice().text()))
                .sum();
        };
        let mut remaining = 0;
        let mut shift = 0_i64;
        for group in self.groups() {
            let affected = group.affected_lines();
            if scope.contains(affected.start()) && scope.contains(affected.end()) {
                remaining += target.count_every_place(group.splice().text());
            } else if let Some(new_scope) = self.range_after(scope)
                && let Some(new_lines) = new_lines_of(group, shift)
                && let Some(overlap) = intersect_lines(new_lines, new_scope)
            {
                remaining +=
                    count_every_on_lines(target, group.splice().text(), new_lines.start(), overlap);
            }
            shift += group.group.line_delta();
        }
        remaining
    }

    /// What each run replaces, in file order, for the layout: its old lines and the new lines
    /// of its splice, in the file's encoding.
    #[must_use]
    pub fn line_replacements(&self) -> Vec<LineReplacement<'_>> {
        self.groups()
            .map(|group| LineReplacement {
                lines: group.affected_lines(),
                encoded_lines: group.splice().encoded_lines(),
            })
            .collect()
    }

    /// Where line `line` of the old file is once each splice has replaced the old lines of
    /// its run: moved by the runs before it; `None` when a run replaces it.
    ///
    /// # Panics
    ///
    /// Panics when the shifted line does not fit a line number.
    #[must_use]
    #[track_caller]
    pub fn line_after(&self, line: LineNumber) -> Option<LineNumber> {
        let mut shift = 0_i64;
        for group in self.groups() {
            let affected = group.affected_lines();
            if affected.contains(line) {
                return None;
            }
            if affected.end() < line {
                shift += group.group.line_delta();
            }
        }
        let shifted = u32::try_from(i64::from(line.as_u32()) + shift)
            .ok()
            .and_then(LineNumber::new)
            .unwrap_or_else(|| panic!("a line after the edits is past the line number range"));
        Some(shifted)
    }

    /// The line count of a file of `line_count` lines once each splice has replaced the old
    /// lines of its run; the lines between runs stay.
    #[must_use]
    pub fn line_count_after(&self, line_count: u32) -> u64 {
        self.groups().fold(u64::from(line_count), |count, group| {
            count.saturating_sub(u64::from(group.affected_lines().line_count()))
                + u64::try_from(group.group.new_line_count).unwrap_or(u64::MAX)
        })
    }

    /// The splices in file order, to write.
    #[must_use]
    pub fn into_splices(self) -> Vec<Splice> {
        self.splices
    }

    /// `lines` of the old file as they are once every splice is made; `None` when a splice
    /// replaces either end.
    fn range_after(&self, lines: LineRange) -> Option<LineRange> {
        LineRange::new(
            self.line_after_or_in_run(lines.start())?,
            self.line_after_or_in_run(lines.end())?,
        )
    }

    /// Where `line` of the old file is once each splice is made: moved by the runs before
    /// it, or, when a run replaces it, the new line that holds that old line when the run
    /// keeps its line count, otherwise the first new line of the run.
    fn line_after_or_in_run(&self, line: LineNumber) -> Option<LineNumber> {
        let mut shift = 0_i64;
        for group in self.groups() {
            let affected = group.affected_lines();
            if affected.contains(line) {
                let new_lines = new_lines_of(group, shift)?;
                if group.group.new_line_count == usize::try_from(affected.line_count()).ok()? {
                    let offset = line.as_u32().saturating_sub(affected.start().as_u32());
                    return LineNumber::new(new_lines.start().as_u32().checked_add(offset)?);
                }
                return Some(new_lines.start());
            }
            if affected.end() < line {
                shift += group.group.line_delta();
            }
        }
        u32::try_from(i64::from(line.as_u32()) + shift)
            .ok()
            .and_then(LineNumber::new)
    }
}

/// Consecutive groups echoed together, before numbering and cutting the text to fit.
#[derive(Debug)]
pub struct EchoRun<'a> {
    /// All affected lines in the original file, including deleted lines.
    pub old_lines: LineRange,
    /// The replacement lines in file order: borrowed from the splice when one group is
    /// echoed, joined only when consecutive groups share the echo.
    pub text: Cow<'a, str>,
    /// Whether an old text of any group was found only without its line labels.
    pub stripped_line_labels: bool,
    /// Whether a span of any group is a passage.
    pub is_passage: bool,
    /// The numbers of the edits of its groups, from 1, in order, each once.
    pub edit_numbers: Vec<usize>,
}

impl EchoRun<'_> {
    /// How many lines the echo holds.
    #[must_use]
    pub fn line_count(&self) -> usize {
        decoded_line_count(&self.text)
    }

    /// The first `count` lines, copied.
    #[must_use]
    pub fn first_lines(&self, count: usize) -> String {
        copy_lines(std::iter::once(self.text.as_ref()), 0, count)
    }

    /// The last `count` lines, copied.
    #[must_use]
    pub fn last_lines(&self, count: usize) -> String {
        let total = self.line_count();
        copy_lines(
            std::iter::once(self.text.as_ref()),
            total.saturating_sub(count),
            count,
        )
    }
}

/// The echoed runs of a batch, in file order.
pub struct EchoRuns<'a> {
    batch: &'a EditBatch,
    next: usize,
}

impl<'a> EchoRuns<'a> {
    fn group_at(&self, index: usize) -> Option<SplicedGroup<'a>> {
        Some(SplicedGroup {
            group: self.batch.groups.get(index)?,
            splice: self.batch.splices.get(index)?,
        })
    }

    fn next_echoed(&mut self) -> Option<SplicedGroup<'a>> {
        while self.next < self.batch.groups.len() {
            let group = self.group_at(self.next)?;
            self.next += 1;
            if group.group.is_echoed() {
                return Some(group);
            }
        }
        None
    }

    #[track_caller]
    fn merge(&mut self, first: SplicedGroup<'a>) -> EchoRun<'a> {
        let start = first.affected_lines().start();
        let mut end = first.affected_lines().end();
        let first_text = first
            .echo_line_text()
            .unwrap_or_else(|| panic!("an echoed run has no text for each of its cuts"));
        let mut text = Cow::Borrowed(first_text);
        let mut stripped_line_labels = first.stripped_line_labels();
        let mut is_passage = first.group.is_passage;
        let mut edit_numbers = first.edit_numbers().to_vec();
        while let Some(next) = self.group_at(self.next) {
            if !next.group.is_echoed()
                || end.as_u32().checked_add(1) != Some(next.affected_lines().start().as_u32())
            {
                break;
            }
            self.next += 1;
            end = next.affected_lines().end();
            let next_text = next
                .echo_line_text()
                .unwrap_or_else(|| panic!("an echoed run has no text for each of its cuts"));
            text.to_mut().push_str(next_text);
            stripped_line_labels |= next.stripped_line_labels();
            is_passage |= next.group.is_passage;
            edit_numbers.extend_from_slice(next.edit_numbers());
        }
        edit_numbers.sort_unstable();
        edit_numbers.dedup();
        let old_lines = LineRange::new(start, end)
            .unwrap_or_else(|| panic!("an echoed run is on no line of the file"));
        EchoRun {
            old_lines,
            text,
            stripped_line_labels,
            is_passage,
            edit_numbers,
        }
    }
}

impl<'a> Iterator for EchoRuns<'a> {
    type Item = EchoRun<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let first = self.next_echoed()?;
        Some(self.merge(first))
    }
}

/// The new lines of `group` once the runs before it have moved the file by `shift`.
fn new_lines_of(group: SplicedGroup<'_>, shift: i64) -> Option<LineRange> {
    let start = u32::try_from(i64::from(group.affected_lines().start().as_u32()) + shift).ok()?;
    let count = u32::try_from(group.group.new_line_count).ok()?;
    let end = start.checked_add(count.checked_sub(1)?)?;
    LineRange::new(LineNumber::new(start)?, LineNumber::new(end)?)
}

/// The lines both ranges hold; `None` when they share none.
fn intersect_lines(left: LineRange, right: LineRange) -> Option<LineRange> {
    LineRange::new(left.start().max(right.start()), left.end().min(right.end()))
}

/// How many places of `target` are in `overlap`, lines of `text` numbered from `first`.
fn count_every_on_lines(
    target: &TextTarget<'_>,
    text: &str,
    first: LineNumber,
    overlap: LineRange,
) -> usize {
    let skip =
        usize::try_from(overlap.start().as_u32().saturating_sub(first.as_u32())).unwrap_or(0);
    let take = usize::try_from(overlap.line_count()).unwrap_or(0);
    target.count_every_place(&copy_lines(std::iter::once(text), skip, take))
}

/// `take` lines of `fragments` after skipping `skip` lines.
fn copy_lines<'a>(
    fragments: impl IntoIterator<Item = &'a str>,
    skip: usize,
    take: usize,
) -> String {
    let mut skipped = 0;
    let mut taken = 0;
    let mut out = String::new();
    for fragment in fragments {
        for line in fragment.split_inclusive('\n') {
            if skipped < skip {
                skipped += 1;
                continue;
            }
            if taken == take {
                return out;
            }
            out.push_str(line);
            taken += 1;
        }
    }
    out
}

/// One run of an [`EditBatch`] with its splice.
#[derive(Debug, Clone, Copy)]
pub struct SplicedGroup<'a> {
    group: &'a AffectedRun,
    splice: &'a Splice,
}

impl<'a> SplicedGroup<'a> {
    /// The old lines the run affects.
    #[must_use]
    pub fn affected_lines(self) -> LineRange {
        self.group.affected_lines()
    }

    /// Whether an old text of the run was found only without its line labels.
    #[must_use]
    pub fn stripped_line_labels(self) -> bool {
        self.group.stripped_line_labels
    }

    /// The numbers of the run's edits, from 1, in order.
    #[must_use]
    pub fn edit_numbers(self) -> &'a [usize] {
        self.group.edit_numbers()
    }

    /// The splice that rewrites the run's old lines.
    #[must_use]
    pub fn splice(self) -> &'a Splice {
        self.splice
    }

    /// The new lines the run's cuts are on, to echo: decoded text of the splice from the
    /// start of the line its first new text starts on through the end of the line its last
    /// new text ends on, with the text kept around and between the cuts. Not the new texts
    /// put together. The last cut ends the lines when it ends at a line boundary and its new
    /// text ends with a line feed or is empty at the start of a line; otherwise the rest of
    /// that line, the old text after the cut, is part of them. `None` when the splice does not
    /// have one new text for each cut of the run.
    #[must_use]
    pub fn echo_line_text(self) -> Option<&'a str> {
        let ranges = self.splice.new_text_ranges();
        if ranges.len() != self.group.cut_count {
            return None;
        }
        let (first, last) = (ranges.first()?, ranges.last()?);
        let text = self.splice.text();
        let start = text
            .get(..first.start)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |at| at + 1);
        let last_new_is_empty = last.start == last.end;
        let last_new_ends_with_line_feed = !last_new_is_empty
            && text
                .get(..last.end)
                .is_some_and(|before| before.ends_with('\n'));
        let empty_cut_finishes_lines =
            last_new_is_empty && text.get(last.end..).is_none_or(str::is_empty);
        let at_line_end =
            last.end == start || last_new_ends_with_line_feed || empty_cut_finishes_lines;
        let end = if self.group.last_cut_ends_at_line_boundary && at_line_end {
            last.end
        } else {
            text.get(last.end..)
                .and_then(|rest| rest.find('\n'))
                .map_or(text.len(), |at| last.end + at + 1)
        };
        Some(text.get(start..end).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::LineTerminator;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::layout::{LineNumber, LineRange, MAX_LINE_COUNT, check_line_count};
    use crate::document::splice::{EncodableText, Splice, SpliceCut};
    use crate::error::Error;

    use super::{AffectedRun, EditBatch, EveryCut, SplicedGroup};

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    fn lines(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    /// The splice of the old lines at `old_lines` of `original`, read as UTF-8, with each
    /// `(start, end, new text)` of `cuts` in file order, line breaks written as LF.
    fn splice_of(original: &[u8], old_lines: (u64, u64), cuts: &[(u64, u64, &str)]) -> Splice {
        let file = ChunkFile::write(original, utf8());
        let pool = ChunkPool::new();
        let lease = file
            .reader()
            .read(byte_range(old_lines.0, old_lines.1), &pool)
            .unwrap();
        let cuts: Vec<SpliceCut<'_>> = cuts
            .iter()
            .map(|&(start, end, new_text)| SpliceCut {
                bytes: byte_range(start, end),
                new_text: EncodableText::new(utf8(), new_text).unwrap(),
                line_terminator: LineTerminator::Lf,
            })
            .collect();
        Splice::new(&cuts, &lease)
    }

    fn group(affected_lines: LineRange, cut_count: usize, ends_at_boundary: bool) -> AffectedRun {
        AffectedRun {
            original_bytes: byte_range(0, 1),
            affected_lines,
            new_line_count: 0,
            cut_count,
            last_cut_ends_at_line_boundary: ends_at_boundary,
            stripped_line_labels: false,
            is_passage: false,
            edit_numbers: (1..=cut_count).collect(),
            every_cuts: Vec::new(),
        }
    }

    /// The echo of one run of `cut_count` cuts on `affected_lines`, spliced as `splice`.
    fn echo(
        affected_lines: LineRange,
        cut_count: usize,
        ends_at_boundary: bool,
        splice: Splice,
    ) -> Option<String> {
        let mut batch = EditBatch::with_capacity(1);
        batch.push(group(affected_lines, cut_count, ends_at_boundary), splice);
        let group = batch.groups().next().unwrap();
        group.echo_line_text().map(str::to_owned)
    }

    #[test]
    fn several_cuts_on_one_line_echo_that_whole_new_line() {
        let splice = splice_of(
            b"alpha beta gamma\nnext\n",
            (0, 17),
            &[(0, 5, "A"), (11, 16, "G")],
        );
        assert_eq!(
            echo(lines(1, 1), 2, false, splice).as_deref(),
            Some("A beta G\n")
        );
    }

    #[test]
    fn line_after_a_bom_echoes_without_it() {
        let splice = splice_of(b"\xef\xbb\xbfalpha\nbeta\n", (0, 9), &[(3, 8, "ALPHA")]);
        assert_eq!(splice.encoded_lines(), b"\xef\xbb\xbfALPHA\n");
        assert_eq!(
            echo(lines(1, 1), 1, false, splice).as_deref(),
            Some("ALPHA\n")
        );
    }

    #[test]
    fn whole_lines_cut_with_no_new_text_echo_nothing() {
        let splice = splice_of(b"alpha\nbeta\n", (0, 11), &[(0, 11, "")]);
        assert_eq!(echo(lines(1, 2), 1, true, splice).as_deref(), Some(""));
    }

    #[test]
    fn last_line_without_a_line_feed_echoes_without_one() {
        let original = b"alpha\nbeta";
        let splice = splice_of(original, (6, 10), &[(6, 10, "B1\nB2")]);
        assert_eq!(
            echo(lines(2, 2), 1, true, splice).as_deref(),
            Some("B1\nB2")
        );
        let joined = splice_of(original, (0, 10), &[(0, 6, "A")]);
        assert_eq!(echo(lines(1, 2), 1, true, joined).as_deref(), Some("Abeta"));
    }

    #[test]
    fn last_cut_at_a_line_boundary_ends_the_echo_with_its_new_line() {
        let original = b"alpha\nbeta\n";
        for (ends_at_boundary, echoed) in [(true, "X\n"), (false, "X\nbeta\n")] {
            let splice = splice_of(original, (0, 11), &[(0, 6, "X\n")]);
            assert_eq!(
                echo(lines(1, 2), 1, ends_at_boundary, splice).as_deref(),
                Some(echoed)
            );
        }
    }

    #[test]
    fn splice_without_a_new_text_for_each_cut_has_no_echo() {
        let splice = splice_of(b"alpha beta\n", (0, 11), &[(0, 5, "A")]);
        assert_eq!(echo(lines(1, 1), 2, false, splice), None);
    }

    #[test]
    fn consecutive_groups_share_an_echo_but_keep_their_splices() {
        let original = b"a\r\nb\n\nc";
        let mut batch = EditBatch::with_capacity(3);
        batch.push(
            AffectedRun {
                edit_numbers: vec![3],
                ..group(lines(1, 1), 1, false)
            },
            splice_of(original, (0, 3), &[(0, 1, "A")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![1],
                stripped_line_labels: true,
                ..group(lines(2, 2), 1, false)
            },
            splice_of(original, (3, 5), &[(3, 4, "B")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![2],
                ..group(lines(4, 4), 1, true)
            },
            splice_of(original, (6, 7), &[(6, 7, "C")]),
        );
        let runs: Vec<_> = batch.echo_runs().collect();
        let first = &runs[0];
        assert_eq!(first.old_lines, lines(1, 2));
        assert_eq!(first.text, "A\r\nB\n");
        assert_eq!(first.edit_numbers, [1, 3]);
        assert!(first.stripped_line_labels);
        let last = &runs[1];
        assert_eq!(last.old_lines, lines(4, 4));
        assert_eq!(last.text, "C");
        assert_eq!(last.edit_numbers, [2]);
        assert!(!last.stripped_line_labels);
        assert_eq!(runs.len(), 2);
        drop(runs);
        let cuts: Vec<_> = batch
            .into_splices()
            .iter()
            .map(|splice| splice.as_file_splice().range)
            .collect();
        assert_eq!(cuts, [byte_range(0, 3), byte_range(3, 5), byte_range(6, 7)]);
    }

    #[test]
    fn runs_pair_with_their_splices_both_ways_and_count_the_lines_after() {
        let original = b"a\nb\n\nc\nd\n";
        let mut batch = EditBatch::with_capacity(2);
        assert!(batch.is_empty());
        batch.push(
            group(lines(1, 1), 1, false),
            splice_of(original, (0, 2), &[(0, 1, "A1\nA2")]),
        );
        batch.push(
            group(lines(4, 5), 1, true),
            splice_of(original, (5, 9), &[(5, 9, "")]),
        );
        assert!(!batch.is_empty());
        let forward: Vec<_> = batch
            .groups()
            .map(|group| {
                (
                    group.affected_lines(),
                    group.splice().as_file_splice().range,
                )
            })
            .collect();
        assert_eq!(
            forward,
            [
                (lines(1, 1), byte_range(0, 2)),
                (lines(4, 5), byte_range(5, 9))
            ]
        );
        let backward: Vec<_> = batch
            .groups()
            .rev()
            .map(SplicedGroup::affected_lines)
            .collect();
        assert_eq!(backward, [lines(4, 5), lines(1, 1)]);
        assert_eq!(batch.line_count_after(5), 4);
        let written: Vec<_> = batch
            .into_splices()
            .iter()
            .map(|splice| splice.as_file_splice().range)
            .collect();
        assert_eq!(written, [byte_range(0, 2), byte_range(5, 9)]);
    }

    #[test]
    fn places_of_every_place_are_numbered_after_the_runs_before_them_and_not_echoed() {
        let original = b"a\nb x\ny x\nz x\n";
        let mut batch = EditBatch::with_capacity(4);
        batch.push(
            group(lines(1, 1), 1, false),
            splice_of(original, (0, 2), &[(0, 1, "A1\nA2")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![2],
                every_cuts: vec![EveryCut {
                    cut: 0,
                    edit_number: 2,
                }],
                ..group(lines(2, 2), 1, false)
            },
            splice_of(original, (2, 6), &[(4, 5, "X")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![2, 3],
                every_cuts: vec![EveryCut {
                    cut: 1,
                    edit_number: 2,
                }],
                ..group(lines(3, 3), 2, false)
            },
            splice_of(original, (6, 10), &[(6, 7, "Y1\nY2"), (8, 9, "X")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![2],
                every_cuts: vec![EveryCut {
                    cut: 0,
                    edit_number: 2,
                }],
                ..group(lines(4, 4), 1, false)
            },
            splice_of(original, (10, 14), &[(12, 13, "X")]),
        );
        let places: Vec<_> = batch
            .every_places()
            .iter()
            .map(|place| (place.edit_number, place.line.as_u32()))
            .collect();
        assert_eq!(places, [(2, 3), (2, 5), (2, 6)]);
        let echoed: Vec<_> = batch
            .echo_runs()
            .map(|run| (run.old_lines, run.text.into_owned(), run.edit_numbers))
            .collect();
        assert_eq!(
            echoed,
            [
                (lines(1, 1), "A1\nA2\n".to_owned(), vec![1]),
                (lines(3, 3), "Y1\nY2 X\n".to_owned(), vec![2, 3]),
            ]
        );
    }

    #[test]
    fn every_edit_across_two_echoed_runs_is_listed_once() {
        let original = b"a x\nb x\n";
        let mut batch = EditBatch::with_capacity(2);
        batch.push(
            AffectedRun {
                edit_numbers: vec![1, 2],
                every_cuts: vec![EveryCut {
                    cut: 1,
                    edit_number: 2,
                }],
                ..group(lines(1, 1), 2, false)
            },
            splice_of(original, (0, 4), &[(0, 1, "A"), (2, 3, "X")]),
        );
        batch.push(
            AffectedRun {
                edit_numbers: vec![2, 3],
                every_cuts: vec![EveryCut {
                    cut: 1,
                    edit_number: 2,
                }],
                ..group(lines(2, 2), 2, false)
            },
            splice_of(original, (4, 8), &[(4, 5, "B"), (6, 7, "X")]),
        );
        let runs: Vec<_> = batch.echo_runs().collect();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].edit_numbers, [1, 2, 3]);
    }

    #[test]
    fn joined_line_stays_in_the_echo_when_an_earlier_cut_wrote_a_line_feed() {
        let original = b"alpha\nbeta\ngamma\n";
        let splice = splice_of(original, (0, 11), &[(0, 1, "A\n"), (1, 6, "")]);
        assert_eq!(splice.text(), "A\nbeta\n");
        assert_eq!(
            echo(lines(1, 2), 2, true, splice).as_deref(),
            Some("A\nbeta\n")
        );
    }

    #[test]
    fn splitting_one_line_may_reach_but_not_exceed_the_limit() {
        let original = b"x\n";
        let file = ChunkFile::write(original, utf8());
        let mut batch = EditBatch::with_capacity(1);
        batch.push(
            group(lines(1, 1), 1, false),
            splice_of(original, (0, 2), &[(0, 1, "y\nz")]),
        );
        let limit = MAX_LINE_COUNT;
        let split =
            |line_count| check_line_count(file.reader().path(), batch.line_count_after(line_count));
        assert_eq!(split(limit - 1).unwrap(), limit);
        assert!(matches!(split(limit), Err(Error::TooManyLines { .. })));
    }
}
