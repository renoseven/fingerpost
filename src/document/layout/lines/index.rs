// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The column of line offsets of a layout seen as one: where each line starts and ends in the
//! file, the line that holds a byte, and each line's kind and flags, kept with its offset.

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::format::LineKind;

use super::{ChunkLines, LineNumber, LineRange};

/// The offsets of a layout's lines, with each line's kind and whether it is non-empty, has
/// text and ends with CRLF: a view of the column every scan builds, across the line tables of
/// the chunks, given by [`crate::document::layout::Layout::line_index`]. A line is found by its chunk
/// first, then within the chunk's table.
#[derive(Debug, Clone, Copy)]
pub struct LineIndex<'a> {
    chunks: &'a [ChunkLines],
    line_count: u32,
}

impl<'a> LineIndex<'a> {
    /// The offsets of the lines of `chunks`, the line tables of a file of `line_count` lines
    /// in order.
    #[must_use]
    pub fn new(chunks: &'a [ChunkLines], line_count: u32) -> Self {
        Self { chunks, line_count }
    }

    /// The line that holds byte `offset` of the file; `None` past its end.
    #[must_use]
    pub fn line_number(&self, offset: ByteOffset) -> Option<LineNumber> {
        let after = self
            .chunks
            .partition_point(|chunk| chunk.byte_start() <= offset);
        let chunk = after
            .checked_sub(1)
            .and_then(|index| self.chunks.get(index))
            .filter(|chunk| offset < chunk.byte_end())?;
        LineNumber::new(chunk.line_number(offset)?)
    }

    /// Where line `line` starts in the file; `None` past its end.
    #[must_use]
    pub fn line_offset(&self, line: LineNumber) -> Option<ByteOffset> {
        let line = line.as_u32();
        self.chunk(line).map(|chunk| chunk.line_start(line))
    }

    /// The bytes of the lines of `lines` that are in the file, from the start of the first
    /// through the end of the last, its newline included; `None` when none of them is.
    #[must_use]
    pub fn byte_range(&self, lines: LineRange) -> Option<ByteRange> {
        let first = lines.start().as_u32();
        let last = lines.end().as_u32().min(self.line_count());
        if first > last {
            return None;
        }
        ByteRange::new(
            self.chunk(first)?.line_start(first),
            self.chunk(last)?.line_end(last),
        )
    }

    /// The kind of line `line`; `LineKind::Blank` when the line is not indexed.
    /// Callers that must tell a missing line from a blank one use [`Self::indexed_kind`].
    #[must_use]
    pub fn line_kind(&self, line: LineNumber) -> LineKind {
        self.indexed_kind(line).unwrap_or(LineKind::Blank)
    }

    /// The kind of line `line`; `None` when the line is not indexed.
    #[must_use]
    pub fn indexed_kind(&self, line: LineNumber) -> Option<LineKind> {
        self.chunk(line.as_u32())
            .map(|chunk| chunk.kind(line.as_u32()))
    }

    /// The last line in `from..before` whose kind `is_reset` accepts, walking backward and
    /// keeping the chunk so each line is not found by a fresh binary search.
    #[must_use]
    pub fn last_reset_line(
        &self,
        from: u32,
        before: u32,
        is_reset: impl Fn(LineKind) -> bool,
    ) -> Option<u32> {
        let mut chunk: Option<&ChunkLines> = None;
        (from..before).rev().find(|&line| {
            if !chunk.is_some_and(|found| found.has_line(line)) {
                chunk = ChunkLines::find(self.chunks, line);
            }
            chunk.is_some_and(|found| found.has_line(line) && is_reset(found.kind(line)))
        })
    }

    /// Whether line `line` has a character other than a space or a tab; false past the end of
    /// the file.
    #[must_use]
    pub fn has_text(&self, line: LineNumber) -> bool {
        let line = line.as_u32();
        self.chunk(line).is_some_and(|chunk| chunk.has_text(line))
    }

    /// Streams the logical units within `body` in line order without allocating: each heading
    /// line as its own unit, and each run of paragraph lines, cut again before each line that
    /// starts a list item. `body` is clipped to the file first. A line that is not indexed ends
    /// the open unit and is not treated as a blank line.
    pub fn logical_unit_ranges(&self, body: LineRange) -> impl Iterator<Item = LineRange> + 'a {
        let first = body.start().as_u32();
        let last = body.end().as_u32().min(self.line_count());
        let chunk = (first <= last)
            .then(|| ChunkLines::find(self.chunks, first))
            .flatten();
        LogicalUnitRanges {
            chunks: self.chunks,
            chunk,
            next_line: first,
            last_line: last,
            open: None,
            pending: None,
        }
    }

    /// The number of lines in the file.
    #[must_use]
    fn line_count(&self) -> u32 {
        self.line_count
    }

    /// The chunk that holds line `line`; `None` past the end of the file and for 0.
    fn chunk(&self, line: u32) -> Option<&'a ChunkLines> {
        ChunkLines::find(self.chunks, line)
    }
}

/// Streaming iterator over the logical units of a line range, keeping the current chunk cursor
/// so each line lookup is amortized O(1).
struct LogicalUnitRanges<'a> {
    chunks: &'a [ChunkLines],
    chunk: Option<&'a ChunkLines>,
    next_line: u32,
    last_line: u32,
    open: Option<LineRange>,
    pending: Option<LineRange>,
}

impl Iterator for LogicalUnitRanges<'_> {
    type Item = LineRange;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(unit) = self.pending.take() {
            return Some(unit);
        }
        while self.next_line <= self.last_line {
            let raw = self.next_line;
            self.next_line = raw.saturating_add(1);
            let Some(line) = LineNumber::new(raw) else {
                continue;
            };
            if !self.chunk.is_some_and(|found| found.has_line(raw)) {
                self.chunk = ChunkLines::find(self.chunks, raw);
            }
            let Some(kind) = self
                .chunk
                .filter(|found| found.has_line(raw))
                .map(|found| found.kind(raw))
            else {
                if let Some(range) = self.open.take() {
                    return Some(range);
                }
                continue;
            };
            if kind == LineKind::Heading {
                let heading = LineRange::from(line);
                if let Some(range) = self.open.take() {
                    self.pending = Some(heading);
                    return Some(range);
                }
                return Some(heading);
            }
            if kind == LineKind::ListItem {
                let prev = self.open.replace(LineRange::from(line));
                if let Some(range) = prev {
                    return Some(range);
                }
            } else if kind.is_body_content() {
                self.open = Some(match self.open {
                    Some(range) => LineRange::new(range.start(), line).unwrap_or(range),
                    None => LineRange::from(line),
                });
            } else if let Some(range) = self.open.take() {
                return Some(range);
            }
        }
        self.open.take()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::{FileFormat, LineKind};
    use crate::document::layout::lines::{LineNumber, LineRange};
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, ScanPlan, ScanScratchPool,
    };

    fn line(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn range(start: u32, end: u32) -> LineRange {
        LineRange::new(line(start), line(end)).unwrap()
    }

    fn scan(text: &str) -> Layout {
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS,
        };
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    #[test]
    fn logical_unit_ranges_stop_at_the_end_of_the_file() {
        let layout = scan("# Title\nbody\n- item\nmore\n");
        let offsets = layout.line_index();
        let units: Vec<LineRange> = offsets.logical_unit_ranges(range(1, 99)).collect();
        assert_eq!(units, vec![range(1, 1), range(2, 2), range(3, 4)]);
        assert_eq!(
            offsets
                .logical_unit_ranges(range(9, 12))
                .collect::<Vec<_>>(),
            []
        );
        assert_eq!(offsets.line_kind(line(9)), LineKind::Blank);
        assert!(offsets.indexed_kind(line(9)).is_none());
        assert_eq!(offsets.indexed_kind(line(2)), Some(LineKind::Text));
    }

    #[test]
    fn last_reset_line_finds_the_blank_without_missing_a_later_one() {
        let layout = scan("# Title\nbody\n\nmore\n\nend\n");
        let offsets = layout.line_index();
        assert_eq!(
            offsets.last_reset_line(1, 6, |kind| kind == LineKind::Blank),
            Some(5)
        );
        assert_eq!(
            offsets.last_reset_line(1, 3, |kind| kind == LineKind::Blank),
            None
        );
    }
}
