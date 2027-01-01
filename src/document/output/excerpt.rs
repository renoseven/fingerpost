// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The lines of the file a result writes out, cut at the limit: the bytes held from the reads
//! that filled them, how one line is written and how big it is written, reading the lines
//! that fit from the file, and the error of reading or measuring them.

mod reader;

pub use reader::ExcerptReader;

use std::fmt;
use std::mem;
use std::ops::Range;

use crate::document::chunk::OwnedLines;
use crate::document::encoding::LineTerminator;
use crate::document::layout::{LineNumber, LineRange, decoded_line_count};

use super::LineNumbering;
use super::record::{Record, RecordKind, RecordSink};

/// A small inline list of zero, one, or many items: no heap allocation until a second item is
/// pushed.
#[derive(Debug, Clone, Default)]
enum InlineList<T> {
    /// No items.
    #[default]
    Empty,
    /// One item, held inline.
    One(T),
    /// Two or more items.
    Many(Vec<T>),
}

impl<T> InlineList<T> {
    /// Appends `value` and returns its index.
    fn push(&mut self, value: T) -> usize {
        match mem::replace(self, Self::Empty) {
            Self::Empty => {
                *self = Self::One(value);
                0
            }
            Self::One(first) => {
                *self = Self::Many(vec![first, value]);
                1
            }
            Self::Many(mut items) => {
                let index = items.len();
                items.push(value);
                *self = Self::Many(items);
                index
            }
        }
    }

    /// The item at `index`, if present.
    #[must_use]
    fn get(&self, index: usize) -> Option<&T> {
        match self {
            Self::One(item) if index == 0 => Some(item),
            Self::Many(items) => items.get(index),
            Self::Empty | Self::One(_) => None,
        }
    }

    /// All items in order, without allocating for one.
    #[must_use]
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Empty => &[],
            Self::One(item) => std::slice::from_ref(item),
            Self::Many(items) => items,
        }
    }

    /// The last item, mutably, if any.
    fn last_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Empty => None,
            Self::One(item) => Some(item),
            Self::Many(items) => items.last_mut(),
        }
    }

    /// Whether there are no items.
    #[must_use]
    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }
}

impl<T> FromIterator<T> for InlineList<T> {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut iter = iter.into_iter();
        let Some(first) = iter.next() else {
            return Self::Empty;
        };
        let Some(second) = iter.next() else {
            return Self::One(first);
        };
        let mut many = Vec::with_capacity(iter.size_hint().0.saturating_add(2));
        many.push(first);
        many.push(second);
        many.extend(iter);
        Self::Many(many)
    }
}

/// The bytes a result holds from the reads that filled it. Each positional read is one
/// buffer, allocated once at the length of that read: the file's bytes when they are valid
/// UTF-8, and the decoded text in one buffer otherwise. A carriage return stays, and a last
/// line without a newline stays without one; writing turns them into the output.
///
/// One buffer is the string itself. A second buffer is what first allocates the list.
#[derive(Debug, Clone, Default)]
pub struct ExcerptBuffers {
    buffers: InlineList<String>,
}

impl ExcerptBuffers {
    /// No bytes yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `buffer` and returns its index.
    #[must_use]
    pub fn push(&mut self, buffer: String) -> usize {
        self.buffers.push(buffer)
    }

    /// Bytes `start..end` of buffer `index`, offsets into the decoded buffer as it is held,
    /// not bytes of the output. Empty when that buffer is not there, when the
    /// range is out of it or reversed, or when an end is not on a character boundary: the
    /// same empty slice a valid empty range gives, never a panic.
    #[must_use]
    pub fn slice_or_empty(&self, index: usize, start: usize, end: usize) -> &str {
        let Some(buffer) = self.buffers.get(index) else {
            return "";
        };
        buffer.get(start..end).unwrap_or_default()
    }

    /// Whether buffer `index` holds `start..end` as a character-aligned slice.
    #[must_use]
    pub fn holds_slice(&self, index: usize, start: usize, end: usize) -> bool {
        self.buffers
            .get(index)
            .is_some_and(|buffer| buffer.get(start..end).is_some())
    }
}

/// One buffer for each string, in order: the first is buffer 0.
impl FromIterator<String> for ExcerptBuffers {
    fn from_iter<I: IntoIterator<Item = String>>(buffers: I) -> Self {
        Self {
            buffers: buffers.into_iter().collect(),
        }
    }
}

/// Lines a result still has to read. The ranges are borrowed, never taken: a failed read
/// leaves this plan as it was.
#[derive(Debug, Clone, Copy)]
pub struct PlannedExcerpt<'a> {
    lines: &'a [LineRange],
}

impl<'a> PlannedExcerpt<'a> {
    /// The lines `lines`, none of them read yet.
    #[must_use]
    pub fn new(lines: &'a [LineRange]) -> Self {
        Self { lines }
    }

    /// The lines still to read, in order.
    #[must_use]
    pub fn lines(self) -> &'a [LineRange] {
        self.lines
    }

    /// The `@text` record of these lines, listing every line still to read.
    #[must_use]
    pub fn text_record(self) -> Record<'a> {
        Record {
            lines: self.lines,
            ..Record::new(RecordKind::Text)
        }
    }
}

/// One run of lines already held in a [`ExcerptBuffers`], handed to
/// [`Excerpt::from_buffered_runs`]: the lines, and which buffer and which bytes of it they
/// are, as they were read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExcerptRun {
    lines: LineRange,
    buffer_index: usize,
    byte_start: usize,
    byte_end: usize,
}

impl ExcerptRun {
    /// The run of `lines` held in `buffer_index` at `byte_start..byte_end`.
    #[must_use]
    pub fn new(lines: LineRange, buffer_index: usize, byte_start: usize, byte_end: usize) -> Self {
        Self {
            lines,
            buffer_index,
            byte_start,
            byte_end,
        }
    }

    /// The lines of the run.
    #[must_use]
    pub fn lines(self) -> LineRange {
        self.lines
    }

    /// Which buffer holds the run.
    #[must_use]
    pub fn buffer_index(self) -> usize {
        self.buffer_index
    }

    /// Where the run's bytes start in that buffer.
    #[must_use]
    pub fn byte_start(self) -> usize {
        self.byte_start
    }

    /// Where the run's bytes end in that buffer.
    #[must_use]
    pub fn byte_end(self) -> usize {
        self.byte_end
    }

    /// Joins `next` onto this run when it is the next line and its bytes follow in the same
    /// buffer.
    pub fn join_following(&mut self, next: Self) -> bool {
        if self.lines().end().as_u32().checked_add(1) == Some(next.lines().start().as_u32())
            && self.buffer_index == next.buffer_index
            && self.byte_end == next.byte_start
            && let Some(joined) = LineRange::new(self.lines().start(), next.lines().end())
        {
            self.lines = joined;
            self.byte_end = next.byte_end;
            true
        } else {
            false
        }
    }
}

/// The lines of the file a result writes out, cut at the limit, plain data: the bytes that
/// were read, held in [`ExcerptBuffers`]; each written run pairing its buffer slice with its
/// lines; the lines of the run not written; and how the lines are written after their
/// numbers. The held bytes keep a carriage return and a last line without a newline. A value
/// with no line written is valid: its written lines are empty and every line is unwritten.
#[derive(Debug, Clone)]
pub struct Excerpt {
    buffers: ExcerptBuffers,
    written: InlineList<WrittenRun>,
    written_lines: InlineList<LineRange>,
    unwritten_lines: InlineList<LineRange>,
    numbering: LineNumbering,
}

impl Excerpt {
    /// The lines of `text`, which did not come from the file, numbered from the start of
    /// `lines`, one for each line of `text`. With `limited`, each line is measured as
    /// `write_line` writes it and handed to `accept_line`; the lines from the first that does
    /// not fit on are not written. Without a limit, `accept_line` is not asked.
    /// `text` is held as it is: a carriage return before a line feed is left out, and a last
    /// line without a line feed gains one, when the lines are written.
    #[must_use]
    pub fn new(
        text: String,
        lines: LineRange,
        limited: bool,
        numbering: LineNumbering,
        mut accept_line: impl FnMut(u64) -> bool,
    ) -> Self {
        let mut excerpt = Self::new_empty(numbering);
        if text.is_empty() {
            return excerpt;
        }
        let (end, line_count, stop) = if limited {
            let fitting = Self::written_prefix(&text, lines.start(), numbering, &mut accept_line);
            (
                fitting.source_byte_len,
                fitting.written_line_count,
                fitting.first_unwritten,
            )
        } else {
            (text.len(), decoded_line_count(&text), None)
        };
        if end > 0 {
            let mut text = text;
            text.truncate(end);
            let kept = text.len();
            if let Some(written) = Self::written_range(lines.start(), line_count) {
                excerpt.push_buffer(text, 0, kept, written);
            }
        }
        if let Some(unwritten) = stop.and_then(|stop| LineRange::new(stop, lines.end())) {
            excerpt.push_unwritten(unwritten);
        }
        excerpt
    }

    /// An empty excerpt configured with `numbering`.
    pub fn new_empty(numbering: LineNumbering) -> Self {
        Self {
            numbering,
            ..Self::unwritten(std::iter::empty())
        }
    }

    /// The lines `lines`, none of them written yet.
    #[must_use]
    pub fn unwritten(lines: impl IntoIterator<Item = LineRange>) -> Self {
        Self {
            buffers: ExcerptBuffers::new(),
            written: InlineList::Empty,
            written_lines: InlineList::Empty,
            unwritten_lines: lines.into_iter().collect(),
            numbering: LineNumbering::None,
        }
    }

    /// The lines of `runs`, in order, each run's text the bytes of `buffers` it names, as
    /// they were read, its lines numbered as in the file; the result keeps `buffers` whole,
    /// bytes no run writes included, and copies nothing. With `limited`, each line is
    /// measured as [`Self::write_line`] writes it and handed to `accept_line`; the lines from
    /// the first that does not fit on are not written. Without a limit, nothing is measured,
    /// `accept_line` is not asked and every line is written. Runs that follow one another, in
    /// one buffer or in two, are written as one run of them would be.
    ///
    /// # Panics
    ///
    /// Panics when a run names bytes the buffers do not hold, or when the decoded line count of
    /// those bytes is not the line count of the run.
    #[must_use]
    #[track_caller]
    pub fn from_buffered_runs(
        buffers: ExcerptBuffers,
        runs: &[ExcerptRun],
        limited: bool,
        numbering: LineNumbering,
        mut accept_line: impl FnMut(u64) -> bool,
    ) -> Self {
        let mut excerpt = Self::new_empty(numbering);
        let mut stopped = false;
        for run in runs {
            assert!(
                buffers.holds_slice(run.buffer_index, run.byte_start, run.byte_end),
                "an excerpt run names bytes the buffers do not hold"
            );
            let text = buffers.slice_or_empty(run.buffer_index, run.byte_start, run.byte_end);
            let decoded = u32::try_from(decoded_line_count(text))
                .unwrap_or_else(|_| panic!("an excerpt run's bytes do not match its line count"));
            assert_eq!(
                decoded,
                run.lines.line_count(),
                "an excerpt run's bytes do not match its line count"
            );
            if stopped {
                excerpt.push_unwritten(run.lines);
                continue;
            }
            let (source_byte_len, stop) = if limited {
                let fitting =
                    Self::written_prefix(text, run.lines.start(), numbering, &mut accept_line);
                (fitting.source_byte_len, fitting.first_unwritten)
            } else {
                (text.len(), None)
            };
            if let Some(written) = run.lines.clip_before(stop) {
                excerpt.push_buffered_run(WrittenRun {
                    lines: written,
                    buffer_index: run.buffer_index,
                    byte_start: run.byte_start,
                    byte_end: run.byte_start + source_byte_len,
                });
            }
            if let Some(stop) = stop {
                stopped = true;
                if let Some(unwritten) = LineRange::new(stop, run.lines.end()) {
                    excerpt.push_unwritten(unwritten);
                }
            }
        }
        excerpt.buffers = buffers;
        excerpt
    }

    /// The lines of `text` as [`Self::new`] gives them, but for `skipped`, lines inside
    /// `lines` with lines on both sides: their text is not written, and they are among the
    /// lines not written, in line order. The lines before and after them are two runs, each
    /// measured and handed to `accept_line` as [`Self::new`] does; once one does not fit, the
    /// lines from it on are not written either. A `skipped` that sits on an edge of `lines`
    /// still leaves those lines unwritten and writes the rest.
    #[must_use]
    pub fn with_gap(
        text: String,
        lines: LineRange,
        skipped: LineRange,
        limited: bool,
        numbering: LineNumbering,
        accept_line: impl FnMut(u64) -> bool,
    ) -> Self {
        let before = lines.clip_before(Some(skipped.start()));
        let after = skipped
            .end()
            .as_u32()
            .checked_add(1)
            .and_then(LineNumber::new)
            .and_then(|first| LineRange::new(first, lines.end()))
            .filter(|after| after.start() >= lines.start() && after.end() <= lines.end());
        if before.is_none() && after.is_none() {
            let mut excerpt = Self::new_empty(numbering);
            excerpt.push_unwritten(lines);
            return excerpt;
        }
        let kept: [Option<LineRange>; 2] = [before, after];
        let runs_kept: Vec<LineRange> = kept.into_iter().flatten().collect();
        let cut = Self::cut_ranges(&text, lines.start(), &runs_kept);
        let mut buffers = ExcerptBuffers::new();
        let mut owned_runs = Vec::with_capacity(runs_kept.len());
        for (kept_lines, range) in runs_kept.iter().copied().zip(cut) {
            let slice = text.get(range).unwrap_or("");
            let kept = slice.to_owned();
            let byte_end = kept.len();
            let buffer_index = buffers.push(kept);
            owned_runs.push(ExcerptRun::new(kept_lines, buffer_index, 0, byte_end));
        }
        drop(text);
        let mut excerpt =
            Self::from_buffered_runs(buffers, &owned_runs, limited, numbering, accept_line);
        excerpt.push_unwritten(skipped);
        excerpt.sort_unwritten();
        excerpt
    }

    /// The same lines, numbered from `first` instead of their current start. `None` when
    /// the new numbers do not fit.
    #[must_use]
    pub fn numbered_from(mut self, first: LineNumber) -> Option<Self> {
        let current = self
            .written_lines
            .as_slice()
            .first()
            .copied()
            .map(LineRange::start)
            .or_else(|| {
                self.unwritten_lines
                    .as_slice()
                    .first()
                    .copied()
                    .map(LineRange::start)
            })?;
        let shift = i64::from(first.as_u32()) - i64::from(current.as_u32());
        let map_range = |range: LineRange| {
            let start = u32::try_from(i64::from(range.start().as_u32()) + shift).ok()?;
            let end = u32::try_from(i64::from(range.end().as_u32()) + shift).ok()?;
            LineRange::new(LineNumber::new(start)?, LineNumber::new(end)?)
        };
        let written: Option<Vec<_>> = self
            .written
            .as_slice()
            .iter()
            .copied()
            .map(|mut run| {
                run.lines = map_range(run.lines)?;
                Some(run)
            })
            .collect();
        let written_lines: Option<Vec<_>> = self
            .written_lines
            .as_slice()
            .iter()
            .copied()
            .map(map_range)
            .collect();
        let unwritten: Option<Vec<_>> = self
            .unwritten_lines
            .as_slice()
            .iter()
            .copied()
            .map(map_range)
            .collect();
        self.written = written?.into_iter().collect();
        self.written_lines = written_lines?.into_iter().collect();
        self.unwritten_lines = unwritten?.into_iter().collect();
        Some(self)
    }

    /// Holds `read` and writes its checked lines as `lines`.
    pub fn push_read(&mut self, read: OwnedLines, lines: LineRange) {
        let (start, end) = (read.start(), read.end());
        self.push_buffer(read.into_buffer(), start, end, lines);
    }

    /// Holds one joined positional `read` spanning `joined_lines` and records only the
    /// sub-ranges `parts` within it, sharing the one buffer without copying.
    pub fn push_joined_read(
        &mut self,
        read: OwnedLines,
        joined_lines: LineRange,
        parts: &[LineRange],
    ) {
        if parts.len() == 1 && parts.first() == Some(&joined_lines) {
            self.push_read(read, joined_lines);
            return;
        }
        let (base, end) = (read.start(), read.end());
        let buffer = read.into_buffer();
        let buffer_index = self.buffers.push(buffer);
        let ranges = {
            let joined_text = self.buffers.slice_or_empty(buffer_index, base, end);
            Self::cut_ranges(joined_text, joined_lines.start(), parts)
        };
        for (range, &part) in ranges.into_iter().zip(parts) {
            self.push_buffered_run(WrittenRun {
                lines: part,
                buffer_index,
                byte_start: base + range.start,
                byte_end: base + range.end,
            });
        }
    }

    /// Adds `lines` to the lines not written, joined to the last ones when they follow them.
    pub fn push_unwritten(&mut self, lines: LineRange) {
        if let Some(last) = self.unwritten_lines.last_mut()
            && last.end().as_u32().checked_add(1) == Some(lines.start().as_u32())
            && let Some(joined) = LineRange::new(last.start(), lines.end())
        {
            *last = joined;
            return;
        }
        let _ = self.unwritten_lines.push(lines);
    }

    /// The lines written, in order, numbered as in the file.
    #[must_use]
    pub fn written_lines(&self) -> &[LineRange] {
        self.written_lines.as_slice()
    }

    /// The lines of the run that were not written, in order.
    #[must_use]
    pub fn unwritten_lines(&self) -> &[LineRange] {
        self.unwritten_lines.as_slice()
    }

    /// The plan of lines this slot still has to read, borrowed from the unwritten lines.
    #[must_use]
    pub fn planned(&self) -> PlannedExcerpt<'_> {
        PlannedExcerpt::new(self.unwritten_lines.as_slice())
    }

    /// The `@text` record above this text, worked out from which lines are written and which
    /// are not: the lines written when some are not, the lines to be read when none is
    /// written, and none when every line is written. It is the only place a `@text` is made:
    /// before reading, a budget charges it with every line to be read, and after, it is
    /// written with what was read, never longer than what was charged.
    #[must_use]
    pub fn text_record(&self) -> Record<'_> {
        if self.written_lines.is_empty() {
            return self.planned().text_record();
        }
        let lines: &[LineRange] = if self.unwritten_lines.is_empty() {
            &[]
        } else {
            self.written_lines.as_slice()
        };
        Record {
            lines,
            ..Record::new(RecordKind::Text)
        }
    }

    /// Bytes one held line writes, without a line number: the decoded text and one line feed.
    #[must_use]
    pub fn line_output_bytes(with_ending: &str) -> u64 {
        let terminator = LineTerminator::trailing(with_ending);
        match terminator {
            Some(LineTerminator::Lf) => with_ending.len() as u64,
            Some(LineTerminator::Crlf) => (with_ending.len() - 1) as u64,
            None => (with_ending.len() + 1) as u64,
        }
    }

    /// The bytes `Display` writes for these lines, counted from the written runs without
    /// formatting them.
    #[must_use]
    pub fn output_len(&self) -> usize {
        self.written_slices()
            .map(|run| Self::run_output_len(run.text, run.lines, self.numbering))
            .sum()
    }

    /// Writes the lines written into `out`, piece by piece, as `Display` writes them, without
    /// going through a formatter: each run whole as [`Self::write_run`] writes it, or
    /// line by line through [`Self::write_line`] with line numbers.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        for run in self.written_slices() {
            if !self.numbering.is_numbered() {
                Self::write_run(out, run.text)?;
                continue;
            }
            for (with_ending, number) in run.text.split_inclusive('\n').zip(run.lines.numbers()) {
                Self::write_line(out, with_ending, number, self.numbering)?;
            }
        }
        Ok(())
    }

    /// Writes the lines written through `out`, or counts their bytes when it counts.
    ///
    /// # Errors
    ///
    /// Returns the error of the sink when writing.
    pub fn write_to_record<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
    ) -> fmt::Result {
        if out.is_counting() {
            out.add_count(self.output_len());
            Ok(())
        } else if let Some(sink) = out.writer() {
            self.write_into(sink)
        } else {
            Ok(())
        }
    }

    /// Each written run, in order, its text still as it was read paired with its lines.
    fn written_slices(&self) -> impl Iterator<Item = WrittenSlice<'_>> {
        self.written.as_slice().iter().map(|run| WrittenSlice {
            text: self
                .buffers
                .slice_or_empty(run.buffer_index, run.byte_start, run.byte_end),
            lines: run.lines,
        })
    }

    /// Writes one held segment without line numbers: as one whole slice when it has no
    /// carriage return and ends with a line feed, and between carriage-return line feeds
    /// otherwise, adding the trailing line feed when the last line has none.
    fn write_run<W: fmt::Write + ?Sized>(out: &mut W, raw: &str) -> fmt::Result {
        if raw.is_empty() {
            return Ok(());
        }
        let Some(first_cr) = raw.find('\r') else {
            out.write_str(raw)?;
            if !raw.ends_with('\n') {
                out.write_str("\n")?;
            }
            return Ok(());
        };
        let (clean_prefix, mut rest) = raw.split_at(first_cr);
        if !clean_prefix.is_empty() {
            out.write_str(clean_prefix)?;
        }
        while let Some((before, after)) = rest.split_once("\r\n") {
            out.write_str(before)?;
            out.write_str("\n")?;
            rest = after;
        }
        if !rest.is_empty() {
            out.write_str(rest)?;
            if !rest.ends_with('\n') {
                out.write_str("\n")?;
            }
        }
        Ok(())
    }

    /// Writes line `number` of the file to `out`: what `numbering` puts before it, then
    /// `with_ending` with a carriage return before a line feed left out and one line feed after
    /// it. `with_ending` is the line as it was read, through its newline when it has one. It is
    /// the only way a line of the file is written, and what a line's size is measured as. A
    /// line number is written here and is not part of the held bytes.
    fn write_line<W: fmt::Write + ?Sized>(
        out: &mut W,
        with_ending: &str,
        number: LineNumber,
        numbering: LineNumbering,
    ) -> fmt::Result {
        numbering.write_prefix(out, number)?;
        let terminator = LineTerminator::trailing(with_ending);
        if terminator == Some(LineTerminator::Lf) {
            return out.write_str(with_ending);
        }
        // A carriage return before the line feed, or a last line without a line feed: the
        // bytes to write are not one slice of `with_ending`.
        out.write_str(LineTerminator::strip_known(with_ending, terminator))?;
        out.write_str("\n")
    }

    /// The bytes `Display` writes for one held segment `raw` holding `lines`.
    fn run_output_len(raw: &str, lines: LineRange, numbering: LineNumbering) -> usize {
        if raw.is_empty() {
            return 0;
        }
        let (crlf, trailing) = Self::crlf_and_trailing(raw);
        let prefixes = numbering.prefixes_len_usize(lines);
        raw.len() - crlf + trailing + prefixes
    }

    /// How many `\r\n` pairs `raw` holds, and whether the last line has no line feed.
    fn crlf_and_trailing(raw: &str) -> (usize, usize) {
        let crlf = match raw.find('\r') {
            Some(first_cr) => raw[first_cr..].matches("\r\n").count(),
            None => 0,
        };
        (crlf, usize::from(!raw.ends_with('\n')))
    }

    /// The lines `count` of them from `start`, or `None` when there are none or the numbers
    /// do not fit.
    fn written_range(start: LineNumber, count: usize) -> Option<LineRange> {
        let count = u32::try_from(count).ok()?;
        let last_offset = count.checked_sub(1)?;
        let end = start.as_u32().checked_add(last_offset)?;
        LineRange::new(start, LineNumber::new(end)?)
    }

    /// Where each of `runs`, in line order, is in `text`, the lines from line `first` on.
    /// The ranges are byte ranges of `text` and still hold a carriage return.
    fn cut_ranges(text: &str, first: LineNumber, runs: &[LineRange]) -> Vec<Range<usize>> {
        let mut cut = Vec::with_capacity(runs.len());
        let mut lines = text.split_inclusive('\n');
        let mut number = first.as_u32();
        let mut offset = 0;
        for run in runs {
            while number < run.start().as_u32()
                && let Some(with_ending) = lines.next()
            {
                offset += with_ending.len();
                let Some(next) = number.checked_add(1) else {
                    break;
                };
                number = next;
            }
            let start = offset;
            while number <= run.end().as_u32()
                && let Some(with_ending) = lines.next()
            {
                offset += with_ending.len();
                let Some(next) = number.checked_add(1) else {
                    break;
                };
                number = next;
            }
            cut.push(start..offset);
        }
        cut
    }

    /// How much of `line_texts`, lines as read numbered from `first`, fits: the bytes of
    /// `line_texts` before the first line `accept_line` turns down, a carriage return included, each
    /// line measured as `write_line` writes it, the count of lines that fit, and
    /// the first line that did not fit. Each line's output length is computed without copying.
    fn written_prefix(
        line_texts: &str,
        first: LineNumber,
        numbering: LineNumbering,
        accept_line: &mut impl FnMut(u64) -> bool,
    ) -> WrittenPrefix {
        let mut source_byte_len = 0;
        let mut written_line_count = 0;
        let numbers = (first.as_u32()..=u32::MAX).filter_map(LineNumber::new);
        for (with_ending, number) in line_texts.split_inclusive('\n').zip(numbers) {
            let size = Self::line_output_bytes(with_ending) + numbering.prefix_len(number);
            if !accept_line(size) {
                return WrittenPrefix {
                    source_byte_len,
                    written_line_count,
                    first_unwritten: Some(number),
                };
            }
            source_byte_len += with_ending.len();
            written_line_count += 1;
        }
        WrittenPrefix {
            source_byte_len,
            written_line_count,
            first_unwritten: None,
        }
    }

    /// Holds `buffer` and writes `start..end` of it as `lines`. Nothing when that range is
    /// empty, and `buffer` is dropped.
    fn push_buffer(
        &mut self,
        buffer: String,
        byte_start: usize,
        byte_end: usize,
        lines: LineRange,
    ) {
        if byte_start >= byte_end {
            return;
        }
        let buffer_index = self.buffers.push(buffer);
        self.push_buffered_run(WrittenRun {
            lines,
            buffer_index,
            byte_start,
            byte_end,
        });
    }

    /// Writes `run`, bytes of a buffer already held, as its lines. Nothing when the range is
    /// empty.
    fn push_buffered_run(&mut self, run: WrittenRun) {
        if run.byte_start >= run.byte_end {
            return;
        }
        let _ = self.written.push(run);
        let _ = self.written_lines.push(run.lines);
    }

    /// Sorts unwritten ranges by start and joins those that follow one another.
    fn sort_unwritten(&mut self) {
        let mut ranges: Vec<LineRange> = self.unwritten_lines.as_slice().to_vec();
        ranges.sort_unstable_by_key(|range| range.start());
        self.unwritten_lines = InlineList::Empty;
        for range in ranges {
            self.push_unwritten(range);
        }
    }
}

impl fmt::Display for Excerpt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// One written run of an [`Excerpt`]: which buffer holds it, the bytes in that buffer, and
/// the lines in the file. Counting and writing both walk this one list.
#[derive(Debug, Clone, Copy)]
struct WrittenRun {
    lines: LineRange,
    buffer_index: usize,
    byte_start: usize,
    byte_end: usize,
}

/// One written run borrowed from an [`Excerpt`]: its text as it was read, and its lines.
#[derive(Debug, Clone, Copy)]
struct WrittenSlice<'a> {
    text: &'a str,
    lines: LineRange,
}

/// How much of some lines fits: the bytes of the lines before the first that does not, how
/// many lines fit, and the first line that did not fit.
#[derive(Debug, Clone, Copy)]
struct WrittenPrefix {
    /// The bytes of the lines that fit in the decoded text they were measured from, a
    /// carriage return included: where to cut that text, not the output size.
    source_byte_len: usize,
    /// How many lines fit before `first_unwritten`.
    written_line_count: usize,
    /// The first line that does not fit; `None` when every line fits.
    first_unwritten: Option<LineNumber>,
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::ops::Range;
    use std::str::FromStr;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::utf8;
    use crate::document::fixture::{ChunkFile, held_buffer_count};
    use crate::document::format::FileFormat;
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutReader, LayoutScanner, LineNumber, LineRange, ScanPlan,
        decoded_line_count,
    };
    use crate::document::output::RenderOptions;
    use crate::document::output::budget::Budget;
    use crate::document::output::record::{Record, RecordKind, RecordSink};

    use super::{Excerpt, ExcerptBuffers, ExcerptRun, InlineList, LineNumbering, PlannedExcerpt};

    /// A file scanned as plain text, and the chunk pool it is read through.
    pub struct TestFile {
        pub file: ChunkFile,
        pub pool: ChunkPool,
        pub layout: Layout,
    }

    /// What a text writes, run by run and in all, and its written and unwritten lines.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct TextSnapshot {
        pub display: String,
        pub texts: Vec<String>,
        pub lines: Vec<LineRange>,
        pub unwritten: Vec<LineRange>,
    }

    pub fn line(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    pub fn lines(start: u32, end: u32) -> LineRange {
        LineRange::new(line(start), line(end)).unwrap()
    }

    pub fn open(encoded: &[u8], encoding: FileEncoding) -> TestFile {
        let file = ChunkFile::write(encoded, encoding);
        let reader = file.reader();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let layout = LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        TestFile { file, pool, layout }
    }

    pub fn normalize(raw: &str) -> String {
        let mut out = String::new();
        for with_ending in raw.split_inclusive('\n') {
            Excerpt::write_line(&mut out, with_ending, line(1), LineNumbering::None).unwrap();
        }
        out
    }

    /// The text as `Display` writes it, after checking that `write_into` writes the same bytes
    /// and `output_len` counts them.
    #[track_caller]
    pub fn written(text: &Excerpt) -> String {
        let display = text.to_string();
        let mut direct = String::new();
        text.write_into(&mut direct).unwrap();
        assert_eq!(direct, display);
        assert_eq!(text.output_len(), display.len());
        display
    }

    pub fn shown(text: &Excerpt) -> TextSnapshot {
        let display = written(text);
        let texts = text
            .written_slices()
            .map(|run| normalize(run.text))
            .collect();
        TextSnapshot {
            display,
            unwritten: text.unwritten_lines().to_vec(),
            texts,
            lines: text.written_lines().to_vec(),
        }
    }

    fn kept_lines(layout: &Layout, layout_reader: &LayoutReader<'_>) -> Vec<String> {
        let lines = LineRange::first_lines(line(layout.line_count()));
        let mut text = String::new();
        for location in layout.locations(lines) {
            let raw = layout_reader
                .read_text_with(&location, str::to_owned)
                .unwrap();
            text.push_str(&normalize(&raw));
        }
        text.split_inclusive('\n').map(str::to_owned).collect()
    }

    #[test]
    fn write_line_matches_output_len() {
        let mut encoded = vec![0xEF, 0xBB, 0xBF];
        encoded.extend_from_slice(b"alpha\r\n");
        for byte in b'b'..=b'i' {
            encoded.push(byte);
            encoded.push(b'\n');
        }
        encoded.push(b'j');
        let mut expected = vec!["alpha\n".to_string()];
        for byte in b'b'..=b'i' {
            expected.push(format!("{}\n", char::from(byte)));
        }
        expected.push("j\n".to_string());
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();

        let opened = open(&encoded, utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        assert_write_line_matches(&opened.layout, &layout_reader, &expected);
    }

    #[test]
    fn write_line_matches_output_len_in_gbk_and_lossy_utf8() {
        let gbk = FileEncoding::from_str("gbk").unwrap();
        let gbk_text = "甲\n乙\n";
        let opened = open(&crate::document::fixture::encode_bytes(gbk, gbk_text), gbk);
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        assert_write_line_matches(&opened.layout, &layout_reader, &["甲\n", "乙\n"]);

        let mut lossy = b"alpha\n".to_vec();
        lossy.push(0xFF);
        lossy.extend_from_slice(b"beta\n");
        let opened = open(&lossy, utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        assert_write_line_matches(
            &opened.layout,
            &layout_reader,
            &["alpha\n", "\u{FFFD}beta\n"],
        );
    }

    fn assert_write_line_matches(
        layout: &Layout,
        layout_reader: &LayoutReader<'_>,
        expected: &[&str],
    ) {
        let kept = kept_lines(layout, layout_reader);
        assert_eq!(kept, expected);
        for (index, with_ending) in kept.iter().enumerate() {
            let number = u32::try_from(index).unwrap() + 1;
            let line_number = line(number);
            let mut plain = String::new();
            Excerpt::write_line(&mut plain, with_ending, line_number, LineNumbering::None).unwrap();
            assert_eq!(plain, *with_ending, "line {number}");
            let len = layout.line_output_bytes(line_number);
            assert_eq!(len, u64::try_from(plain.len()).unwrap(), "line {number}");
            for (numbering, prefix) in [
                (LineNumbering::ColonSpace, format!("{number}: ")),
                (LineNumbering::HyphenSpace, format!("{number}- ")),
            ] {
                let mut numbered = String::new();
                Excerpt::write_line(&mut numbered, with_ending, line_number, numbering).unwrap();
                assert_eq!(
                    u64::try_from(numbered.len()).unwrap(),
                    len + numbering.prefix_len(line_number),
                    "line {number}"
                );
                assert_eq!(
                    numbering.prefix_len(line_number),
                    u64::try_from(prefix.len()).unwrap()
                );
                assert_eq!(numbered, format!("{prefix}{with_ending}"), "line {number}");
            }
        }
    }

    fn buffers_of(buffers: &[&str]) -> ExcerptBuffers {
        buffers.iter().map(|&buffer| buffer.to_owned()).collect()
    }

    fn buffered_run(start: u32, end: u32, buffer_index: usize, bytes: Range<usize>) -> ExcerptRun {
        ExcerptRun::new(lines(start, end), buffer_index, bytes.start, bytes.end)
    }

    /// `from_buffered_runs` with `options`, each line fitting while the lines so far stay within
    /// `limit` bytes, and the sizes it asked about.
    fn from_buffered_runs_within(
        buffers: ExcerptBuffers,
        runs: &[ExcerptRun],
        options: RenderOptions,
        limit: u64,
    ) -> (Excerpt, Vec<u64>) {
        let mut calls = Vec::new();
        let mut used = 0;
        let numbering = LineNumbering::from(options);
        let limited = options.size_limit().is_some();
        let text = Excerpt::from_buffered_runs(buffers, runs, limited, numbering, |size| {
            calls.push(size);
            let fits = size <= limit.saturating_sub(used);
            if fits {
                used += size;
            }
            fits
        });
        (text, calls)
    }

    #[test]
    fn from_buffered_runs_cuts_a_run_at_the_first_line_that_does_not_fit_and_keeps_the_buffer() {
        let buffer = "alpha\r\nbeta\ngamma\nskipped\ndelta\n";
        let runs = [buffered_run(1, 3, 0, 0..18), buffered_run(5, 5, 0, 26..32)];
        let (text, calls) = from_buffered_runs_within(
            buffers_of(&[buffer]),
            &runs,
            RenderOptions::new().limit(Some(11)),
            11,
        );
        assert_eq!(held_buffer_count(&text.buffers), 1);
        assert_eq!(
            (calls, shown(&text)),
            (
                vec![6, 5, 6],
                TextSnapshot {
                    display: "alpha\nbeta\n".to_string(),
                    texts: vec!["alpha\nbeta\n".to_string()],
                    lines: vec![lines(1, 2)],
                    unwritten: vec![lines(3, 3), lines(5, 5)],
                },
            )
        );

        let (text, calls) =
            from_buffered_runs_within(buffers_of(&[buffer]), &runs, RenderOptions::new(), 0);
        assert_eq!(
            (calls, shown(&text)),
            (
                Vec::new(),
                TextSnapshot {
                    display: "alpha\nbeta\ngamma\ndelta\n".to_string(),
                    texts: vec!["alpha\nbeta\ngamma\n".to_string(), "delta\n".to_string()],
                    lines: vec![lines(1, 3), lines(5, 5)],
                    unwritten: Vec::new(),
                },
            )
        );
    }

    #[test]
    fn from_buffered_runs_writes_a_run_across_two_buffers_as_one_run() {
        let split = ["skip\none\ntwo\n", "three\r\nfour"];
        let split_runs = [
            buffered_run(10, 11, 0, 5..13),
            buffered_run(12, 13, 1, 0..11),
        ];
        let joined = "one\ntwo\nthree\r\nfour";
        let joined_runs = [buffered_run(10, 13, 0, 0..joined.len())];
        for numbered in [false, true] {
            for limit in [None, Some(4), Some(8), Some(14), Some(16), Some(100)] {
                let options = RenderOptions::new().line_number(numbered).limit(limit);
                let budget = limit.unwrap_or(u64::MAX);
                let (split_text, split_calls) =
                    from_buffered_runs_within(buffers_of(&split), &split_runs, options, budget);
                let (joined_text, joined_calls) =
                    from_buffered_runs_within(buffers_of(&[joined]), &joined_runs, options, budget);
                let split_shown = shown(&split_text);
                let joined_shown = shown(&joined_text);
                assert_eq!(
                    (split_calls, split_shown.display, split_shown.unwritten),
                    (joined_calls, joined_shown.display, joined_shown.unwritten),
                    "numbered={numbered} limit={limit:?}"
                );
            }
        }

        let (text, _) = from_buffered_runs_within(
            buffers_of(&split),
            &split_runs,
            RenderOptions::new().line_number(true),
            0,
        );
        assert_eq!(held_buffer_count(&text.buffers), 2);
        assert_eq!(text.written_lines(), &[lines(10, 11), lines(12, 13)]);
        assert_eq!(written(&text), "10: one\n11: two\n12: three\n13: four\n");

        let (text, calls) = from_buffered_runs_within(
            buffers_of(&split),
            &split_runs,
            RenderOptions::new().line_number(true).limit(Some(16)),
            16,
        );
        assert_eq!(
            (calls, shown(&text)),
            (
                vec![8, 8, 10],
                TextSnapshot {
                    display: "10: one\n11: two\n".to_string(),
                    texts: vec!["one\ntwo\n".to_string()],
                    lines: vec![lines(10, 11)],
                    unwritten: vec![lines(12, 13)],
                },
            )
        );
    }

    #[test]
    fn written_runs_pair_each_buffer_range_with_its_lines_for_counting_and_writing() {
        let split = ["skip\none\n", "two\r\nthree"];
        let runs = [buffered_run(4, 4, 0, 5..9), buffered_run(5, 6, 1, 0..10)];
        for numbered in [false, true] {
            let options = RenderOptions::new().line_number(numbered);
            let (text, _) = from_buffered_runs_within(buffers_of(&split), &runs, options, 0);
            let paired: Vec<(String, LineRange)> = text
                .written_slices()
                .map(|run| (run.text.to_owned(), run.lines))
                .collect();
            assert_eq!(
                paired,
                [
                    ("one\n".to_owned(), lines(4, 4)),
                    ("two\r\nthree".to_owned(), lines(5, 6)),
                ]
            );
            assert!(matches!(text.written, InlineList::Many(_)));
            let expected = if numbered {
                "4: one\n5: two\n6: three\n"
            } else {
                "one\ntwo\nthree\n"
            };
            assert_eq!(written(&text), expected);
        }

        let (one, _) =
            from_buffered_runs_within(buffers_of(&split), &runs[..1], RenderOptions::new(), 0);
        assert!(matches!(one.written, InlineList::One(_)));
        assert_eq!(one.written_lines(), &[lines(4, 4)]);
        assert_eq!(written(&one), "one\n");
    }

    #[test]
    fn from_buffered_runs_keeps_the_buffers_and_measures_nothing_unlimited() {
        let split = ["one\ntwo\n", "three\n"];
        let runs = [buffered_run(1, 2, 0, 0..8), buffered_run(3, 3, 1, 0..6)];
        let (text, calls) =
            from_buffered_runs_within(buffers_of(&split), &runs, RenderOptions::new(), 0);
        assert_eq!(calls, Vec::<u64>::new());
        assert_eq!(held_buffer_count(&text.buffers), 2);
        assert_eq!(text.written_lines(), &[lines(1, 2), lines(3, 3)]);
        assert_eq!(written(&text), "one\ntwo\nthree\n");

        let (none, calls) = from_buffered_runs_within(
            buffers_of(&split),
            &[],
            RenderOptions::new().limit(Some(1)),
            1,
        );
        assert_eq!(calls, Vec::<u64>::new());
        assert_eq!(held_buffer_count(&none.buffers), 2);
        assert_eq!(
            (none.written_lines(), none.unwritten_lines()),
            (&[][..], &[][..])
        );
        assert_eq!(written(&none), "");
        assert_eq!(none.text_record().to_string(), "@text\n");
    }

    #[test]
    fn from_buffered_runs_panics_on_a_bad_slice_or_line_count_mismatch() {
        let bad = [ExcerptRun::new(lines(1, 1), 0, 0, 99)];
        let panic = std::panic::catch_unwind(|| {
            let _ = Excerpt::from_buffered_runs(
                buffers_of(&["one\ntwo\n"]),
                &bad,
                false,
                LineNumbering::None,
                |_| true,
            );
        });
        assert!(panic.is_err());

        let mismatch = [ExcerptRun::new(lines(1, 2), 0, 0, 4)];
        let panic = std::panic::catch_unwind(|| {
            let _ = Excerpt::from_buffered_runs(
                buffers_of(&["one\ntwo\n"]),
                &mismatch,
                false,
                LineNumbering::None,
                |_| true,
            );
        });
        assert!(panic.is_err());
    }

    #[test]
    fn first_line_over_the_limit_is_written_and_the_rest_is_cut_while_the_item_is_accepted() {
        let record = Record::new(RecordKind::Lines);
        let record_size = u64::try_from(record.to_string().len()).unwrap();
        let buffers = buffers_of(&["alpha\nb\nc"]);
        let runs = [buffered_run(1, 3, 0, 0..9)];
        for (limit, expected, unwritten) in [
            (record_size + 2, "alpha\n", lines(2, 3)),
            (record_size + 8, "alpha\nb\n", lines(3, 3)),
        ] {
            let options = RenderOptions::new().limit(Some(limit));
            let mut budget = Budget::new(options);
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            let text = Excerpt::from_buffered_runs(
                buffers.clone(),
                &runs,
                true,
                LineNumbering::None,
                |size| transaction.stage_text_line(size),
            );
            assert!(transaction.commit_if_accepted(), "{limit}");
            assert!(budget.is_truncated(), "{limit}");
            assert_eq!(written(&text), expected, "{limit}");
            assert_eq!(text.unwritten_lines(), &[unwritten], "{limit}");
        }
    }

    #[test]
    fn write_to_record_writes_or_counts_the_lines_written() {
        let text = Excerpt::new(
            "one\r\ntwo".to_owned(),
            lines(9, 10),
            true,
            LineNumbering::ColonSpace,
            |_| true,
        );
        let mut out = String::new();
        text.write_to_record(&mut RecordSink::writing(&mut out))
            .unwrap();
        assert_eq!(out, "9: one\n10: two\n");
        let mut len = 0;
        text.write_to_record(&mut RecordSink::counting(&mut len))
            .unwrap();
        assert_eq!(len, out.len());
    }

    #[test]
    fn text_record_writes_lines_only_when_they_are_not_all() {
        let unwritten = Excerpt::unwritten(vec![lines(2, 4)]);
        assert_eq!(unwritten.text_record().to_string(), "@text 2-4\n");

        let whole = Excerpt::from_buffered_runs(
            buffers_of(&["b\nc\n"]),
            &[buffered_run(2, 3, 0, 0..4)],
            false,
            LineNumbering::None,
            |_| true,
        );
        assert_eq!(whole.text_record().to_string(), "@text\n");

        let cut = Excerpt::from_buffered_runs(
            buffers_of(&["b\nc\nd\n"]),
            &[buffered_run(2, 4, 0, 0..6)],
            true,
            LineNumbering::None,
            {
                let mut seen = 0;
                move |_| {
                    seen += 1;
                    seen <= 2
                }
            },
        );
        assert_eq!(cut.text_record().to_string(), "@text 2-3\n");
    }

    #[test]
    fn segment_writing_matches_line_by_line_and_output_len() {
        let samples = [
            "alpha\nbeta\n",
            "alpha\nbeta",
            "alpha\r\nbeta\r\n",
            "alpha\r\nbeta",
            "one\ntwo\nthree\r\nfour\nfive",
            "a\rb\n",
            "a\r",
            "a\r\r\n",
        ];
        for sample in samples {
            for numbering in [
                LineNumbering::None,
                LineNumbering::ColonSpace,
                LineNumbering::HyphenSpace,
            ] {
                let count = u32::try_from(decoded_line_count(sample)).unwrap();
                let range = lines(8, 8 + count - 1);
                let text = Excerpt::new(sample.to_owned(), range, false, numbering, |_| true);
                let mut expected = String::new();
                for (with_ending, number) in sample.split_inclusive('\n').zip(range.numbers()) {
                    Excerpt::write_line(&mut expected, with_ending, number, numbering).unwrap();
                }
                assert_eq!(written(&text), expected, "{sample:?} {numbering:?}");
            }
        }
    }

    #[test]
    fn new_cuts_at_the_limit_and_with_gap_keeps_an_edge_skip() {
        let cut = Excerpt::new(
            "alpha\nbeta\ngamma\n".to_owned(),
            lines(1, 3),
            true,
            LineNumbering::None,
            {
                let mut used = 0;
                move |size| {
                    let fits = size <= 11_u64.saturating_sub(used);
                    if fits {
                        used += size;
                    }
                    fits
                }
            },
        );
        assert_eq!(written(&cut), "alpha\nbeta\n");
        assert_eq!(cut.unwritten_lines(), &[lines(3, 3)]);

        let gapped = Excerpt::with_gap(
            "one\ntwo\nthree\nfour\n".to_owned(),
            lines(1, 4),
            lines(2, 3),
            false,
            LineNumbering::None,
            |_| true,
        );
        assert_eq!(written(&gapped), "one\nfour\n");
        assert_eq!(gapped.unwritten_lines(), &[lines(2, 3)]);

        let edge = Excerpt::with_gap(
            "one\ntwo\nthree\n".to_owned(),
            lines(1, 3),
            lines(1, 1),
            false,
            LineNumbering::None,
            |_| true,
        );
        assert_eq!(written(&edge), "two\nthree\n");
        assert_eq!(edge.unwritten_lines(), &[lines(1, 1)]);
    }

    #[test]
    fn new_keeps_a_run_that_ends_on_the_last_line_number() {
        let start = line(u32::MAX);
        let range = LineRange::new(start, start).unwrap();
        let text = Excerpt::new("last".to_owned(), range, false, LineNumbering::None, |_| {
            true
        });
        assert_eq!(text.written_lines(), &[range]);
        assert_eq!(written(&text), "last\n");
    }

    #[test]
    fn with_gap_numbers_through_the_last_line_number() {
        let first = line(u32::MAX - 2);
        let last = line(u32::MAX);
        let range = LineRange::new(first, last).unwrap();
        let skipped = LineRange::new(line(u32::MAX - 1), line(u32::MAX - 1)).unwrap();
        let text = Excerpt::with_gap(
            "a\nb\nc".to_owned(),
            range,
            skipped,
            false,
            LineNumbering::None,
            |_| true,
        );
        assert_eq!(
            text.written_lines(),
            &[
                LineRange::new(first, first).unwrap(),
                LineRange::new(last, last).unwrap()
            ]
        );
        assert_eq!(written(&text), "a\nc\n");
    }

    #[test]
    fn with_gap_holds_only_the_lines_it_writes() {
        let text = "HEAD\n".to_owned() + &"M\n".repeat(2000) + "TAIL\n";
        let excerpt = Excerpt::with_gap(
            text.clone(),
            lines(1, 2002),
            lines(2, 2001),
            true,
            LineNumbering::None,
            |_| true,
        );
        assert_eq!(written(&excerpt), "HEAD\nTAIL\n");
        let held_len: usize = (0..usize::MAX)
            .take_while(|&index| excerpt.buffers.holds_slice(index, 0, 0))
            .map(|index| {
                // `holds_slice(index, 0, len)` succeeds up to the exact byte length of the ASCII buffer.
                let mut len = 0;
                while excerpt.buffers.holds_slice(index, 0, len + 1) {
                    len += 1;
                }
                len
            })
            .sum();
        assert!(
            held_len < text.len() / 2,
            "held {held_len} of {}",
            text.len()
        );
        assert!(held_len <= "HEAD\nTAIL\n".len());
    }

    #[test]
    fn planned_excerpt_text_record_lists_the_lines_still_to_read() {
        let ranges = [lines(2, 4)];
        let planned = PlannedExcerpt::new(&ranges);
        assert_eq!(planned.lines(), &ranges);
        assert_eq!(planned.text_record().to_string(), "@text 2-4\n");
        let slot = Excerpt::unwritten([lines(2, 4)]);
        assert_eq!(slot.planned().text_record().to_string(), "@text 2-4\n");
    }

    #[test]
    fn prefix_len_on_none_is_zero_without_counting_digits() {
        assert_eq!(LineNumbering::None.prefix_len(line(1)), 0);
        assert_eq!(LineNumbering::None.prefix_len(line(u32::MAX)), 0);
        assert_eq!(LineNumbering::ColonSpace.prefix_len(line(1)), 3);
    }

    /// How many buffers `held` holds.
    fn buffer_count(held: &ExcerptBuffers) -> usize {
        held.buffers.as_slice().len()
    }

    #[test]
    fn excerpt_buffers_hold_no_list_until_a_second_buffer() {
        let mut held = ExcerptBuffers::new();
        assert_eq!(buffer_count(&held), 0);
        assert_eq!(held.push("one".to_owned()), 0);
        assert_eq!(buffer_count(&held), 1);
        assert!(matches!(held.buffers, InlineList::One(_)));
        assert_eq!(held.push("two".to_owned()), 1);
        assert_eq!(held.push("three".to_owned()), 2);
        assert_eq!(buffer_count(&held), 3);
        assert_eq!(held.slice_or_empty(2, 0, 5), "three");
    }

    #[test]
    fn index_or_range_that_is_not_there_is_the_empty_slice_of_an_empty_range() {
        let one: ExcerptBuffers = std::iter::once("ab\n".to_owned()).collect();
        let two: ExcerptBuffers = ["ab\n", "€\n"].into_iter().map(str::to_owned).collect();
        for buffers in [&ExcerptBuffers::new(), &one, &two] {
            let empty = buffers.slice_or_empty(0, 1, 1);
            assert_eq!(empty, "");
            for (index, start, end) in [(0, 2, 1), (0, 0, 4), (0, 4, 4), (2, 0, 1), (9, 0, 0)] {
                assert_eq!(buffers.slice_or_empty(index, start, end), empty);
            }
        }
        assert_eq!(one.slice_or_empty(0, 0, 3), "ab\n");
        assert_eq!(two.slice_or_empty(1, 0, 3), "€");
        assert_eq!(two.slice_or_empty(1, 0, 1), "");
        assert_eq!(two.slice_or_empty(1, 3, 4), "\n");
        assert!(one.holds_slice(0, 0, 3));
        assert!(!one.holds_slice(0, 0, 4));
        assert!(!two.holds_slice(1, 0, 1));
    }

    #[test]
    fn excerpt_buffers_collect_one_buffer_for_each_string() {
        for (strings, count) in [(&[][..], 0), (&["a"][..], 1), (&["a", "b", "c"][..], 3)] {
            let held: ExcerptBuffers = strings.iter().map(|&text| text.to_owned()).collect();
            assert_eq!(buffer_count(&held), count);
        }
    }
}
