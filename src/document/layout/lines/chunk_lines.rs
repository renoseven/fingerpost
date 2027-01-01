// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A chunk's line table placed in the file: the lines of the table it uses, where they land
//! among the file's lines and bytes, and the value of the file's lines before them, which
//! turns the file's lines into bytes and back.

use std::sync::Arc;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::format::LineKind;

use super::{LineTable, RollingHash};

/// A chunk's line table placed in the file: the `count` lines of `table` from line `first`,
/// where they land among the file's lines and bytes, and the value of the file's lines before
/// them. A merged chunk uses its whole table; a splice keeps parts of tables, moved, and
/// shares them with the layout they came from. It always has a line: [`ChunkLines::new`]
/// makes none of a table without lines, and a part holds at least one.
///
/// Lines are the file's line numbers, from 1. A line's offset in `table` counts from the
/// start of the chunk the table was scanned from, so a part's offsets are taken relative to
/// its first line's.
#[derive(Debug, Clone)]
pub struct ChunkLines {
    /// The line table, shared, not copied.
    table: Arc<LineTable>,
    /// The first line of `table` the chunk uses, counted from 0.
    table_start: u32,
    /// How many lines of `table` the chunk uses; at least one.
    line_count: u32,
    /// How many lines of the file come before the chunk.
    lines_before: u32,
    /// Where the chunk's lines sit in the file, the last line's newline included.
    bytes: ByteRange,
    /// The value of the file's lines before the chunk, which its prefix sums are joined to.
    hash_before: RollingHash,
    /// How many of the chunk's lines end with CRLF.
    crlf_count: u32,
}

impl ChunkLines {
    /// All the lines of `table`, placed after the file's first `lines_before` lines, in the
    /// file's bytes `bytes`, `base` being the value of the lines before them. `None` when
    /// `table` has no line: a chunk without lines places none in the file.
    #[must_use]
    pub fn new(
        table: Arc<LineTable>,
        lines_before: u32,
        bytes: ByteRange,
        hash_before: RollingHash,
        crlf_count: u32,
    ) -> Option<Self> {
        let count = u32::try_from(table.len()).ok().filter(|&count| count > 0)?;
        Some(Self {
            table,
            table_start: 0,
            line_count: count,
            lines_before,
            bytes,
            hash_before,
            crlf_count: crlf_count.min(count),
        })
    }

    /// The chunk of `chunks`, the line tables of a file in order, that holds line `line`;
    /// `None` past the end of the file and for 0.
    #[must_use]
    pub fn find(chunks: &[Self], line: u32) -> Option<&Self> {
        let after = chunks.partition_point(|chunk| chunk.first_line() <= line);
        after
            .checked_sub(1)
            .and_then(|index| chunks.get(index))
            .filter(|chunk| chunk.has_line(line))
    }

    /// The last line number covered by the ordered tables, or 0 without tables.
    /// Gaps count towards the line number, not towards the number of rows.
    #[must_use]
    pub fn last_indexed_line_number(chunks: &[Self]) -> u32 {
        chunks.last().map_or(0, Self::last_line)
    }

    /// The chunks of `chunks` that hold any line from `first` through `last`, in order.
    pub fn overlapping(chunks: &[Self], first: u32, last: u32) -> impl Iterator<Item = &Self> {
        let start = chunks.partition_point(|chunk| chunk.last_line() < first);
        chunks
            .get(start..)
            .unwrap_or_default()
            .iter()
            .take_while(move |chunk| chunk.first_line() <= last)
    }

    /// The number of the chunk's first line.
    #[must_use]
    pub fn first_line(&self) -> u32 {
        self.lines_before + 1
    }

    /// The number of the chunk's last line.
    #[must_use]
    pub fn last_line(&self) -> u32 {
        self.lines_before + self.line_count
    }

    /// Whether line `line` is one of the chunk's.
    #[must_use]
    pub fn has_line(&self, line: u32) -> bool {
        line > self.lines_before && line <= self.last_line()
    }

    /// Where the chunk's first line starts in the file.
    #[must_use]
    pub fn byte_start(&self) -> ByteOffset {
        self.bytes.start()
    }

    /// Where the chunk's last line ends in the file, its newline included.
    #[must_use]
    pub fn byte_end(&self) -> ByteOffset {
        self.bytes.end()
    }

    /// Where line `line`, one of the chunk's, starts in the file.
    #[must_use]
    pub fn line_start(&self, line: u32) -> ByteOffset {
        let from_first = self.table.byte_offset(self.table_index(line))
            - self.table.byte_offset(self.table_start);
        self.bytes.start().saturating_add(u64::from(from_first))
    }

    /// Where line `line`, one of the chunk's, ends in the file, its newline included.
    #[must_use]
    pub fn line_end(&self, line: u32) -> ByteOffset {
        if line < self.last_line() {
            self.line_start(line + 1)
        } else {
            self.bytes.end()
        }
    }

    /// The line that holds byte `offset` of the file, which is one of the chunk's bytes; `None` when its index in the
    /// table does not fit `u32`.
    #[must_use]
    pub fn line_number(&self, offset: ByteOffset) -> Option<u32> {
        let in_table = offset.distance_from(self.bytes.start())?
            + u64::from(self.table.byte_offset(self.table_start));
        let index = self
            .table
            .line_index_at(in_table)?
            .clamp(self.table_start, self.table_start + self.line_count - 1);
        Some(self.lines_before + 1 + (index - self.table_start))
    }

    /// Whether line `line`, one of the chunk's, has a character other than a space or a tab.
    #[must_use]
    pub fn has_text(&self, line: u32) -> bool {
        self.table.has_text(self.table_index(line))
    }

    /// Whether line `line`, one of the chunk's, ends with CRLF.
    #[must_use]
    pub fn is_crlf(&self, line: u32) -> bool {
        self.table.is_crlf(self.table_index(line))
    }

    /// The kind of line `line`, one of the chunk's.
    #[must_use]
    pub fn kind(&self, line: u32) -> LineKind {
        self.table.kind(self.table_index(line))
    }

    /// How many of the chunk's lines from `first_line` through `last_line` inclusive end with CRLF.
    #[must_use]
    pub fn crlf_count(&self, first_line: u32, last_line: u32) -> u64 {
        let first = first_line.max(self.lines_before + 1);
        let last = last_line.min(self.last_line());
        if first > last {
            return 0;
        }
        if first == self.first_line() && last == self.last_line() {
            return u64::from(self.crlf_count);
        }
        if self.crlf_count == 0 {
            return 0;
        }
        if self.crlf_count == self.line_count {
            return u64::from(last - first + 1);
        }
        (first..=last)
            .map(|line| u64::from(self.is_crlf(line)))
            .sum()
    }

    /// The value of the file's first `line_count` lines, which end at the line before the
    /// chunk or at one of its lines.
    #[must_use]
    pub fn file_prefix_hash(&self, line_count: u32) -> RollingHash {
        let count = line_count
            .saturating_sub(self.lines_before)
            .min(self.line_count);
        self.hash_before.concat(
            self.table
                .hash_from_index(self.table_start, count)
                .unwrap_or(RollingHash::EMPTY),
            count,
        )
    }

    /// The value of line `line`, one of the chunk's: its hash modulo 2^61 − 1.
    /// `None` when the scan built no prefix-hash column.
    #[must_use]
    pub fn line_hash(&self, line: u32) -> Option<RollingHash> {
        self.table.hash_from_index(self.table_index(line), 1)
    }

    /// The value of lines `first` through `last`, all of them the chunk's: the same as the
    /// file's value of them, without going through the lines before the chunk.
    /// `None` when the scan built no prefix-hash column.
    #[must_use]
    pub fn range_hash(&self, first: u32, last: u32) -> Option<RollingHash> {
        self.table
            .hash_from_index(self.table_index(first), last - first + 1)
    }

    /// Output bytes for `first_line` through `last_line` inclusive, both file line
    /// numbers in this chunk: each line's decoded text and one line feed.
    #[must_use]
    pub fn range_output_bytes(&self, first_line: u32, last_line: u32) -> Option<u64> {
        self.table
            .output_bytes_from_index(self.table_index(first_line), last_line - first_line + 1)
    }

    /// The part of the chunk that holds lines `first` through `last`, moved as
    /// [`ChunkLines::shifted`] moves a chunk, or `None` when it holds none of them. The part
    /// shares the table.
    #[must_use]
    pub fn part_moved(
        &self,
        first: u32,
        last: u32,
        lines_before: u32,
        byte_start: ByteOffset,
        hash_before: RollingHash,
    ) -> Option<Self> {
        let first = first.max(self.first_line());
        let last = last.min(self.last_line());
        if first > last {
            return None;
        }
        let len = self
            .line_end(last)
            .distance_from(self.line_start(first))
            .unwrap_or(0);
        let byte_end = byte_start.checked_add(len)?;
        let bytes = ByteRange::new(byte_start, byte_end)?;
        Some(Self {
            table: Arc::clone(&self.table),
            table_start: self.table_index(first),
            line_count: last - first + 1,
            lines_before,
            bytes,
            hash_before,
            crlf_count: u32::try_from(self.crlf_count(first, last)).unwrap_or(u32::MAX),
        })
    }

    /// The chunk moved so that `lines_before` lines come before it, its first line starts at
    /// `byte_start`, and `hash_before` is the value of the file's lines before it in the file
    /// it moves into.
    #[must_use]
    pub fn shifted(
        self,
        lines_before: u32,
        byte_start: ByteOffset,
        hash_before: RollingHash,
    ) -> Self {
        let byte_end = byte_start.saturating_add(self.bytes.len());
        let bytes = ByteRange::new(byte_start, byte_end).unwrap_or(self.bytes);
        Self {
            lines_before,
            bytes,
            hash_before,
            ..self
        }
    }

    /// The index in `table` of line `line`, one of the chunk's.
    fn table_index(&self, line: u32) -> u32 {
        self.table_start + (line - self.lines_before - 1)
    }
}
