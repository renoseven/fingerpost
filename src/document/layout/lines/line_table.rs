// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The line table of a chunk, in the columns the scan plan asks for, each allocated once at
//! the chunk's line count: always the line's offset in the chunk with its kind and two
//! flags; the prefix sum of the line hashes, or only their sum over the chunk; and the prefix
//! sum of the bytes each line writes out.

use bitflags::bitflags;

use crate::document::encoding::LineTerminator;
use crate::document::format::LineKind;
use crate::document::layout::ScanPlan;
use crate::error::Error;

use super::RollingHash;

/// The bits of a start entry that hold the line's offset in its chunk: 24 bits, so a
/// line that starts 16 MiB or more past the chunk's start is refused. A nominal chunk
/// is at most 4 MiB and a file of one chunk is under 8 MiB; a chunk keeps a whole long
/// line, which can put the next line farther than the nominal size, still within 24 bits
/// while the nominal size stays at most 16 MiB.
const OFFSET_MASK: u32 = (1 << KIND_SHIFT) - 1;

/// Where the line kind starts in a start entry: above the 24 bits of the offset.
const KIND_SHIFT: u32 = 24;

/// The bits of a start entry's kind, above the offset and below the flags.
const KIND_BITS: u32 = 5;

/// The mask of the kind once shifted down.
const KIND_MASK: u32 = (1 << KIND_BITS) - 1;

const _: () = assert!(LineKind::ALL.len() <= 1 << KIND_BITS);

bitflags! {
    /// The flags of a line, in the top bits of its start entry above its offset and its kind.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct LineFlags: u32 {
        /// The line has a character other than a space or a tab.
        const HAS_TEXT = 1 << 30;
        /// The line ends with CRLF.
        const CRLF = 1 << 31;
    }
}

/// The line table of a chunk. Its columns are kept apart, so a line takes 4 bytes for the
/// column every scan builds and 8 for each other column the scan plan asks for:
///
/// - `starts`, always: the line's byte offset from the chunk's start in the low 24 bits, its
///   [`LineKind`] in the 5 bits above, and its two `LineFlags` in the top 2;
/// - `prefix_hashes`, with [`ScanPlan::PREFIX_HASHES`]: the prefix sum of the chunk's line hashes through
///   this line;
/// - `written`, with [`ScanPlan::OUTPUT_BYTES`]: the prefix sum of the bytes the chunk's lines
///   write out through this line, each one's decoded text and one line feed, in any encoding
///   and in a chunk decoded with U+FFFD alike. It is the one source of a line's output length.
///
/// The prefix sum starts from 0 at the chunk's first line and takes each line in as
/// `S = (S × R + (h mod P)) mod P`, `h` being the line's hash, `P` 2^61 − 1 and `R`
/// `0x1E3779B97F4A7C19`. With [`ScanPlan::FILE_HASH`] alone the lines are hashed and folded the
/// same way into the chunk's value, and no column keeps the sums. A run of lines across
/// chunks is valued when it is read, by joining the runs of each chunk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineTable {
    /// The columns it keeps besides `starts`, and whether it folds the chunk's value.
    plan: ScanPlan,
    packed_lines: Vec<u32>,
    prefix_hashes: Vec<RollingHash>,
    prefix_output_bytes: Vec<u64>,
    /// The value of the lines recorded so far; [`RollingHash::EMPTY`] without
    /// [`ScanPlan::FILE_HASH`].
    total_hash: RollingHash,
}

impl LineTable {
    /// An empty table for `count` lines with the columns `plan` asks for, each allocated now at
    /// that size, so recording them allocates nothing.
    #[must_use]
    pub fn with_capacity(count: usize, plan: ScanPlan) -> Self {
        let room = |column: ScanPlan| if plan.contains(column) { count } else { 0 };
        Self {
            plan: plan & (ScanPlan::FILE_HASH | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES),
            packed_lines: Vec::with_capacity(count),
            prefix_hashes: Vec::with_capacity(room(ScanPlan::PREFIX_HASHES)),
            prefix_output_bytes: Vec::with_capacity(room(ScanPlan::OUTPUT_BYTES)),
            total_hash: RollingHash::EMPTY,
        }
    }

    /// The number of lines recorded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.packed_lines.len()
    }

    /// The value of all the lines recorded, as the plan folded it; [`RollingHash::EMPTY`]
    /// without [`ScanPlan::FILE_HASH`].
    #[must_use]
    pub fn total_hash(&self) -> RollingHash {
        self.total_hash
    }

    /// Records the next line: it starts `offset` bytes after the chunk's start, reads `text`
    /// without its line ending, is of `kind`, and ends with `terminator`, `None` for a last
    /// line without a newline. Its hash is computed now when the plan values the lines.
    ///
    /// The columns it fills are the table's plan as constants, fixed once for a chunk's loop so
    /// that a line tests no plan bit: `FILE_HASH` folds the hash into the chunk's value
    /// ([`ScanPlan::FILE_HASH`]), `PREFIX_HASHES` keeps the prefix sum in the value column
    /// ([`ScanPlan::PREFIX_HASHES`], with `FILE_HASH`), and `OUTPUT_BYTES` keeps the bytes written
    /// ([`ScanPlan::OUTPUT_BYTES`]).
    ///
    /// # Errors
    ///
    /// Returns [`Error::LineOffsetOverflow`] without changing any column if the
    /// line starts 16 MiB or more into this chunk.
    pub fn try_push<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        &mut self,
        offset: u64,
        text: &str,
        kind: LineKind,
        terminator: Option<LineTerminator>,
    ) -> Result<(), Error> {
        let Ok(offset @ 0..=OFFSET_MASK) = u32::try_from(offset) else {
            return Err(Error::LineOffsetOverflow {
                offset,
                location: std::panic::Location::caller(),
            });
        };
        debug_assert!(
            self.has_columns::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(),
            "the columns are the table's plan"
        );
        let mut flags = LineFlags::empty();
        flags.set(
            LineFlags::HAS_TEXT,
            text.bytes().any(|byte| byte != b' ' && byte != b'\t'),
        );
        flags.set(LineFlags::CRLF, terminator == Some(LineTerminator::Crlf));
        self.packed_lines.push(Self::pack_line(offset, kind, flags));
        if FILE_HASH {
            self.total_hash = self
                .total_hash
                .fold_line(RollingHash::hash_bytes(text.as_bytes()));
            if PREFIX_HASHES {
                self.prefix_hashes.push(self.total_hash);
            }
        }
        if OUTPUT_BYTES {
            let previous = self.prefix_output_bytes.last().copied().unwrap_or_default();
            self.prefix_output_bytes
                .push(previous + text.len() as u64 + 1);
        }
        Ok(())
    }

    /// Bulk-copies rows `from_index..` of `other`, a table built from the exact same chunk
    /// lines with the same columns, onto the end of `self`. Because line hashes depend only on
    /// line text and not on line kinds, `other.total_hash` is already the exact chunk hash for
    /// both `FILE_HASH` and `PREFIX_HASHES`.
    pub fn append_tail_from(&mut self, other: &Self, from_index: u32) {
        debug_assert_eq!(self.plan, other.plan);
        let Ok(from) = usize::try_from(from_index) else {
            return;
        };
        if let Some(tail) = other.packed_lines.get(from..) {
            self.packed_lines.extend_from_slice(tail);
        }
        if self.plan.contains(ScanPlan::PREFIX_HASHES)
            && let Some(tail) = other.prefix_hashes.get(from..)
        {
            self.prefix_hashes.extend_from_slice(tail);
        }
        if self.plan.contains(ScanPlan::FILE_HASH) {
            self.total_hash = other.total_hash;
        }
        if self.plan.contains(ScanPlan::OUTPUT_BYTES)
            && let Some(tail) = other.prefix_output_bytes.get(from..)
        {
            self.prefix_output_bytes.extend_from_slice(tail);
        }
    }

    /// Where line `index` starts, in bytes from the chunk's start; 0 past the end.
    #[must_use]
    pub fn byte_offset(&self, index: u32) -> u32 {
        self.packed_line(index)
            .map_or(0, |start| start & OFFSET_MASK)
    }

    /// The line that holds byte `offset` of the chunk: the last line that starts at or before
    /// it; `None` when its index does not fit `u32`.
    #[must_use]
    pub fn line_index_at(&self, offset: u64) -> Option<u32> {
        let after = self
            .packed_lines
            .partition_point(|start| u64::from(start & OFFSET_MASK) <= offset);
        u32::try_from(after.saturating_sub(1)).ok()
    }

    /// Whether line `index` has a character other than a space or a tab.
    #[must_use]
    pub fn has_text(&self, index: u32) -> bool {
        self.flags(index).contains(LineFlags::HAS_TEXT)
    }

    /// Whether line `index` ends with CRLF.
    #[must_use]
    pub fn is_crlf(&self, index: u32) -> bool {
        self.flags(index).contains(LineFlags::CRLF)
    }

    /// The kind of line `index`; [`LineKind::Blank`] past the end.
    #[must_use]
    pub fn kind(&self, index: u32) -> LineKind {
        self.packed_line(index)
            .and_then(|start| {
                u8::try_from((start >> KIND_SHIFT) & KIND_MASK)
                    .ok()
                    .and_then(LineKind::from_code)
            })
            .unwrap_or(LineKind::Blank)
    }

    /// Gives line `index` the kind `kind`, as when the line after it shows it is a heading.
    pub fn set_kind(&mut self, index: u32, kind: LineKind) {
        let Some(start) = self.packed_lines.get_mut(index as usize) else {
            return;
        };
        *start = Self::pack_line(
            *start & OFFSET_MASK,
            kind,
            LineFlags::from_bits_truncate(*start),
        );
    }

    /// Output bytes for `count` rows from zero-based `start_index`: each line's decoded
    /// text and one line feed. `None` when the scan built no written column, or when the
    /// requested rows are not in the column.
    #[must_use]
    pub fn output_bytes_from_index(&self, start_index: u32, count: u32) -> Option<u64> {
        let Some(last) = count.checked_sub(1) else {
            return Some(0);
        };
        if !self.plan.contains(ScanPlan::OUTPUT_BYTES) {
            return None;
        }
        let end = self
            .prefix_output_bytes
            .get((start_index + last) as usize)
            .copied()?;
        let before = match start_index.checked_sub(1) {
            Some(index) => self.prefix_output_bytes.get(index as usize).copied()?,
            None => 0,
        };
        end.checked_sub(before)
    }

    /// The hash of `count` rows from zero-based `start_index`. `None` when the scan
    /// built no prefix-hash column, or when the requested rows are not in the column.
    #[must_use]
    pub fn hash_from_index(&self, start_index: u32, count: u32) -> Option<RollingHash> {
        let Some(last) = count.checked_sub(1).map(|after| start_index + after) else {
            return Some(RollingHash::EMPTY);
        };
        if !self.plan.contains(ScanPlan::PREFIX_HASHES) {
            return None;
        }
        Some(
            self.prefix_hash(last)?
                .without_prefix(self.prefix_before(start_index)?, count),
        )
    }

    /// The prefix sum through line `index`.
    fn prefix_hash(&self, index: u32) -> Option<RollingHash> {
        self.prefix_hashes.get(index as usize).copied()
    }

    /// The value of the lines before line `index`: 0 before the first.
    fn prefix_before(&self, index: u32) -> Option<RollingHash> {
        match index.checked_sub(1) {
            Some(previous) => self.prefix_hash(previous),
            None => Some(RollingHash::EMPTY),
        }
    }

    /// Whether `FILE_HASH`, `PREFIX_HASHES` and `OUTPUT_BYTES` are the columns the table's plan asks for.
    fn has_columns<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        &self,
    ) -> bool {
        self.plan.contains(ScanPlan::FILE_HASH) == FILE_HASH
            && self.plan.contains(ScanPlan::PREFIX_HASHES) == PREFIX_HASHES
            && self.plan.contains(ScanPlan::OUTPUT_BYTES) == OUTPUT_BYTES
    }

    /// The flags of line `index`; none past the end.
    fn flags(&self, index: u32) -> LineFlags {
        self.packed_line(index)
            .map_or(LineFlags::empty(), LineFlags::from_bits_truncate)
    }

    /// The start entry of line `index`.
    fn packed_line(&self, index: u32) -> Option<u32> {
        self.packed_lines.get(index as usize).copied()
    }

    /// The start entry of a line at `offset` of `kind` with `flags`.
    fn pack_line(offset: u32, kind: LineKind, flags: LineFlags) -> u32 {
        flags.bits() | (u32::from(kind.code()) << KIND_SHIFT) | (offset & OFFSET_MASK)
    }
}

#[cfg(test)]
mod tests {
    use crate::document::encoding::LineTerminator;
    use crate::document::format::LineKind;
    use crate::document::layout::ScanPlan;
    use crate::document::layout::lines::RollingHash;

    use super::{LineFlags, LineTable};

    const PRIME: u64 = (1 << 61) - 1;
    const BASE: u64 = 0x1E37_79B9_7F4A_7C19;
    const HAS_TEXT: u32 = 1 << 30;
    const CRLF: u32 = 1 << 31;

    fn mul_mod(left: u64, right: u64) -> u64 {
        u64::try_from((u128::from(left) * u128::from(right)) % u128::from(PRIME)).unwrap()
    }

    fn add_mod(left: u64, right: u64) -> u64 {
        u64::try_from((u128::from(left) + u128::from(right)) % u128::from(PRIME)).unwrap()
    }

    /// The line-value polynomial: from 0, each line without its newline contributes
    /// `(hash mod P)` after the accumulator is multiplied by R, then modulo P.
    fn polynomial(text: &str) -> u64 {
        let mut value = 0;
        for with_ending in text.split_inclusive('\n') {
            let without_lf = with_ending.strip_suffix('\n').unwrap_or(with_ending);
            let line = without_lf.strip_suffix('\r').unwrap_or(without_lf);
            value = mul_mod(value, BASE);
            let residue = u64::try_from(
                u128::from(RollingHash::hash_bytes(line.as_bytes())) % u128::from(PRIME),
            )
            .unwrap();
            value = add_mod(value, residue);
        }
        value
    }

    #[test]
    fn every_line_kind_packs_above_the_offset() -> Result<(), super::Error> {
        let mut table = LineTable::default();
        let offsets = [0u64, 1, 64, 1_048_576, (1 << 24) - 1];
        let mut row = 0u32;
        for (code, kind) in LineKind::ALL.iter().copied().enumerate() {
            let code = u32::try_from(code).unwrap();
            for offset in offsets {
                table.try_push::<false, false, false>(
                    offset,
                    "x",
                    kind,
                    Some(LineTerminator::Crlf),
                )?;
                let start = table.packed_lines[usize::try_from(row).unwrap()];
                let packed_offset = u32::try_from(offset).unwrap();
                assert_eq!((start >> 24) & 0x1F, code, "kind {kind:?} at {offset}");
                assert_eq!(
                    start & ((1 << 24) - 1),
                    packed_offset,
                    "kind {kind:?} at {offset}"
                );
                assert_eq!(start & (HAS_TEXT | CRLF), HAS_TEXT | CRLF);
                assert_eq!(table.kind(row), kind);
                assert_eq!(table.byte_offset(row), packed_offset);
                assert!(table.is_crlf(row));
                row += 1;
            }
        }
        table.set_kind(0, LineKind::Heading);
        assert_eq!(table.kind(0), LineKind::Heading);
        assert!(table.has_text(0) && table.is_crlf(0));
        Ok(())
    }

    #[test]
    fn line_offset_overflow_leaves_every_column_unchanged() -> Result<(), super::Error> {
        let mut table =
            LineTable::with_capacity(2, ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES);
        table.try_push::<true, true, true>((1 << 24) - 1, "last", LineKind::Text, None)?;
        let before = table.clone();
        for offset in [1 << 24, 1 << 32, u64::MAX] {
            let result = table.try_push::<true, true, true>(offset, "bad", LineKind::Heading, None);
            assert!(
                matches!(result, Err(super::Error::LineOffsetOverflow { offset: at, .. }) if at == offset)
            );
            assert_eq!(table, before);
        }
        Ok(())
    }

    #[test]
    fn line_flags_are_the_top_bits_of_the_start() -> Result<(), super::Error> {
        assert_eq!(LineFlags::HAS_TEXT.bits(), HAS_TEXT);
        assert_eq!(LineFlags::CRLF.bits(), CRLF);

        let mut table = LineTable::default();
        // Empty and spaces-only lines have no text. A letter has text.
        let samples = [("", false), ("   ", false), ("a", true)];
        for (index, (text, has_text)) in samples.into_iter().enumerate() {
            let row = u32::try_from(index).unwrap();
            let kind = if text.is_empty() || text.bytes().all(|byte| byte == b' ') {
                LineKind::Blank
            } else {
                LineKind::Text
            };
            table.try_push::<false, false, false>(0, text, kind, None)?;
            let entry = table.packed_lines[index];
            let expected_text = if has_text { HAS_TEXT } else { 0 };
            assert_eq!(entry & HAS_TEXT, expected_text, "{text:?}");
            assert_eq!(entry & CRLF, 0, "{text:?}");
            assert_eq!(table.has_text(row), has_text, "{text:?}");
        }
        assert!(!table.has_text(0));
        assert!(table.has_text(2));
        Ok(())
    }

    const LINES: [(&str, LineKind); 3] = [
        ("alpha", LineKind::Text),
        ("", LineKind::Blank),
        ("beta", LineKind::Text),
    ];

    /// A table of `LINES` with the columns of `plan`, which `FILE_HASH`, `PREFIX_HASHES` and `OUTPUT_BYTES`
    /// are.
    fn fill<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        plan: ScanPlan,
    ) -> Result<LineTable, super::Error> {
        let mut table = LineTable::with_capacity(LINES.len(), plan);
        let mut offset = 0u64;
        for (line, kind) in LINES {
            table.try_push::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(
                offset,
                line,
                kind,
                Some(LineTerminator::Lf),
            )?;
            offset += u64::try_from(line.len()).unwrap() + 1;
        }
        Ok(table)
    }

    /// A table with the columns of `plan` built by pushing line 0 and bulk-copying the remaining
    /// rows from `source`.
    fn copy_tail<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        plan: ScanPlan,
        source: &LineTable,
    ) -> Result<LineTable, super::Error> {
        let mut copied = LineTable::with_capacity(LINES.len(), plan);
        copied.try_push::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(
            0,
            LINES[0].0,
            LINES[0].1,
            Some(LineTerminator::Lf),
        )?;
        copied.append_tail_from(source, 1);
        Ok(copied)
    }

    #[test]
    fn columns_are_kept_as_the_plan_asks() -> Result<(), super::Error> {
        let text = "alpha\n\nbeta\n";
        let all = fill::<true, true, true>(ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES)?;
        assert_eq!(all.prefix_hashes.len(), LINES.len());
        assert_eq!(all.prefix_output_bytes.len(), LINES.len());
        assert_eq!(all.total_hash(), RollingHash::hash_lines(text));
        assert_eq!(
            all.hash_from_index(0, 3),
            Some(RollingHash::hash_lines(text))
        );
        assert_eq!(
            all.output_bytes_from_index(0, 3),
            Some(u64::try_from(text.len()).unwrap())
        );
        let folded = fill::<true, false, false>(ScanPlan::FILE_HASH)?;
        assert!(folded.prefix_hashes.is_empty() && folded.prefix_hashes.capacity() == 0);
        assert!(
            folded.prefix_output_bytes.is_empty() && folded.prefix_output_bytes.capacity() == 0
        );
        assert_eq!(folded.total_hash(), RollingHash::hash_lines(text));
        assert_eq!(folded.hash_from_index(0, 3), None);
        assert_eq!(folded.output_bytes_from_index(0, 3), None);

        let bare = fill::<false, false, false>(ScanPlan::empty())?;
        assert_eq!(bare.len(), LINES.len());
        assert_eq!(bare.total_hash(), RollingHash::EMPTY);
        assert_eq!(bare.kind(2), LineKind::Text);
        assert_eq!(bare.byte_offset(2), 7);
        assert_eq!(bare.packed_lines.capacity(), LINES.len());
        assert_eq!(bare.hash_from_index(0, 3), None);
        assert_eq!(bare.output_bytes_from_index(0, 3), None);

        let both =
            copy_tail::<true, true, true>(ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES, &all)?;
        let value = copy_tail::<true, false, false>(ScanPlan::FILE_HASH, &folded)?;
        for copied in [both, value] {
            assert_eq!(copied.total_hash(), RollingHash::hash_lines(text));
            assert_eq!(copied.packed_lines, all.packed_lines);
        }
        Ok(())
    }

    #[test]
    fn hash_lines_follows_the_polynomial() {
        let text = "alpha\nbeta\r\n";
        assert_eq!(RollingHash::hash_lines(text).as_u64(), polynomial(text));
        assert_eq!(RollingHash::hash_lines("solo").as_u64(), polynomial("solo"));
    }

    #[test]
    fn kinds_round_trip_in_the_table_and_an_empty_span_writes_nothing() {
        let mut table = LineTable::with_capacity(LineKind::ALL.len(), ScanPlan::empty());
        for (index, &kind) in LineKind::ALL.iter().enumerate() {
            table
                .try_push::<false, false, false>(
                    u64::try_from(index).unwrap(),
                    "line",
                    kind,
                    Some(LineTerminator::Lf),
                )
                .unwrap();
        }
        for (index, &kind) in LineKind::ALL.iter().enumerate() {
            assert_eq!(table.kind(u32::try_from(index).unwrap()), kind);
        }
        let table = LineTable::with_capacity(0, ScanPlan::OUTPUT_BYTES);
        assert_eq!(table.output_bytes_from_index(0, 0), Some(0));
        let mut table = LineTable::with_capacity(0, ScanPlan::empty());
        table.set_kind(0, LineKind::Text);
        assert_eq!(table.kind(0), LineKind::Blank);
    }
}
