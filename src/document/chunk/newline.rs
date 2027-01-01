// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The newline of an encoding, finding and counting it in bytes, and finding NUL bytes.

use std::iter;

use memchr::{self, Memchr};

use crate::base::byte::ByteOffset;
use crate::document::encoding::FileEncoding;

/// The bytes [`Newline::line_feeds_into`] looks at in one step: 32, which the compiler
/// compares at once with vector instructions.
const LINE_FEED_BLOCK_LEN: usize = 32;

/// The newline of an encoding: its code unit, and where the byte 0x0A sits in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Newline {
    /// The code unit, in its first `len` bytes.
    unit: [u8; 4],
    /// The size of the code unit: 1, 2 or 4.
    len: usize,
    /// The index of the byte 0x0A in the code unit.
    line_feed_index: usize,
}

impl Newline {
    /// The byte 0x0A of UTF-8 and the other encodings that keep ASCII.
    pub const LINE_FEED: Self = Self {
        unit: [b'\n', 0, 0, 0],
        len: 1,
        line_feed_index: 0,
    };

    /// The newline of `encoding`: the code unit [`FileEncoding::newline_unit`] gives.
    #[must_use]
    pub fn new(encoding: FileEncoding) -> Self {
        let encoded = encoding.newline_unit();
        let mut unit = [0; 4];
        let (Some(target), Some(line_feed_index)) = (
            unit.get_mut(..encoded.len()),
            encoded.iter().position(|&byte| byte == b'\n'),
        ) else {
            return Self::LINE_FEED;
        };
        target.copy_from_slice(encoded);
        Self {
            unit,
            len: encoded.len(),
            line_feed_index,
        }
    }

    /// The size of the code unit, in bytes: 1, 2 or 4.
    #[must_use]
    pub fn unit_len(self) -> usize {
        self.len
    }

    /// The index in `bytes`, which start at file offset `offset`, of the first newline whose
    /// code unit starts at or after index `from`.
    #[must_use]
    pub fn find(self, bytes: &[u8], offset: ByteOffset, from: usize) -> Option<usize> {
        let haystack = bytes.get(from..)?;
        if self.len == 1 {
            return memchr::memchr(b'\n', haystack).map(|index| from + index);
        }
        memchr::memchr_iter(b'\n', haystack).find_map(|index| {
            let start = (from + index).checked_sub(self.line_feed_index)?;
            (start >= from && self.is_unit_at(bytes, offset, start)).then_some(start)
        })
    }

    /// The index in `bytes`, which start at file offset `offset`, of the last newline whose
    /// code unit lies completely within `[0, before)`.
    #[must_use]
    pub fn rfind(self, bytes: &[u8], offset: ByteOffset, before: usize) -> Option<usize> {
        let limit = before.min(bytes.len());
        let haystack = bytes.get(..limit)?;
        if self.len == 1 {
            return memchr::memrchr(b'\n', haystack);
        }
        memchr::memrchr_iter(b'\n', haystack).find_map(|index| {
            let start = index.checked_sub(self.line_feed_index)?;
            (start + self.len <= limit && self.is_unit_at(bytes, offset, start)).then_some(start)
        })
    }

    /// The index in `bytes`, which start at file offset `offset`, of every newline whose code
    /// unit starts in `bytes`, in order, walking `bytes` once with `memchr_iter`.
    #[must_use]
    pub fn positions(self, bytes: &[u8], offset: ByteOffset) -> NewlinePositions<'_> {
        NewlinePositions {
            newline: self,
            bytes,
            offset,
            line_feeds: memchr::memchr_iter(b'\n', bytes),
        }
    }

    /// The byte indexes of `0x0A` in `bytes`, in order, walked once with `memchr_iter`.
    #[must_use]
    pub fn line_feeds(bytes: &[u8]) -> BytePositions<'_> {
        BytePositions(memchr::memchr_iter(b'\n', bytes))
    }

    /// Puts the byte indexes of `0x0A` in `bytes` in `positions`, emptied first, in order.
    /// `bytes` are walked once, [`LINE_FEED_BLOCK_LEN`] at a time: each block gives a mask of
    /// its line feeds and the indexes are taken from the mask, so a short line costs no
    /// search of its own. When a block with line feeds finds less than a block of room left,
    /// the rest are counted and `positions` is made anew with room for them all and a block
    /// more, at least twice what it had: it is never resized in place, and a table that held
    /// the line feeds of some bytes holds as many again without growing.
    pub fn line_feeds_into(bytes: &[u8], positions: &mut Vec<usize>) {
        positions.clear();
        let (blocks, rest) = bytes.as_chunks::<LINE_FEED_BLOCK_LEN>();
        let mut last = [0; LINE_FEED_BLOCK_LEN];
        if let Some(head) = last.get_mut(..rest.len()) {
            head.copy_from_slice(rest);
        }
        for (index, block) in blocks.iter().chain(iter::once(&last)).enumerate() {
            let mut mask = Self::line_feed_mask(block);
            if mask == 0 {
                continue;
            }
            let start = index * LINE_FEED_BLOCK_LEN;
            if positions.capacity() - positions.len() < LINE_FEED_BLOCK_LEN {
                Self::grow_line_feeds(positions, bytes.get(start..).unwrap_or_default());
            }
            while mask != 0 {
                positions.push(start + mask.trailing_zeros() as usize);
                mask &= mask - 1;
            }
        }
    }

    /// The line feeds of `block`, a bit each, the first byte's lowest: compiled to one compare
    /// of the block and one move of the mask.
    #[inline]
    fn line_feed_mask(block: &[u8; LINE_FEED_BLOCK_LEN]) -> u32 {
        let mut mask = 0;
        for (bit, &byte) in block.iter().enumerate() {
            mask |= u32::from(byte == b'\n') << bit;
        }
        mask
    }

    /// Makes `positions` anew with room for what it holds, the line feeds of `rest`, the bytes
    /// not walked yet, and a block more, and at least twice the room it had.
    #[cold]
    fn grow_line_feeds(positions: &mut Vec<usize>, rest: &[u8]) {
        let len = positions.len() + memchr::memchr_iter(b'\n', rest).count() + LINE_FEED_BLOCK_LEN;
        let mut grown = Vec::with_capacity(len.max(2 * positions.capacity()));
        grown.extend_from_slice(positions);
        *positions = grown;
    }

    /// Whether the code unit is at index `start` of `bytes`, which start at file offset
    /// `offset`, a whole number of code units from the start of the file.
    fn is_unit_at(self, bytes: &[u8], offset: ByteOffset, start: usize) -> bool {
        offset
            .as_u64()
            .wrapping_add(start as u64)
            .is_multiple_of(self.len as u64)
            && bytes.get(start..start + self.len) == self.unit.get(..self.len)
    }
}

/// The byte index of the first NUL (`0x00`) in `bytes`, if any.
#[must_use]
pub fn find_nul(bytes: &[u8]) -> Option<usize> {
    memchr::memchr(0, bytes)
}

/// The byte indexes of one byte in a slice, walked once with `memchr_iter`.
#[derive(Debug)]
pub struct BytePositions<'a>(Memchr<'a>);

impl<'a> BytePositions<'a> {
    /// The byte indexes of every NUL (`0x00`) in `bytes`, in order.
    #[must_use]
    pub fn nuls(bytes: &'a [u8]) -> Self {
        Self(memchr::memchr_iter(0, bytes))
    }
}

impl Iterator for BytePositions<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        self.0.next()
    }

    fn count(self) -> usize {
        self.0.count()
    }
}

/// The byte indexes of every newline in a slice, aligned to its encoding's code unit.
#[derive(Debug)]
pub struct NewlinePositions<'a> {
    newline: Newline,
    bytes: &'a [u8],
    offset: ByteOffset,
    line_feeds: Memchr<'a>,
}

impl Iterator for NewlinePositions<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.newline.len == 1 {
            return self.line_feeds.next();
        }
        self.line_feeds.find_map(|index| {
            let start = index.checked_sub(self.newline.line_feed_index)?;
            self.newline
                .is_unit_at(self.bytes, self.offset, start)
                .then_some(start)
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::ByteOffset;

    use super::{BytePositions, Newline, find_nul};

    #[test]
    fn find_nul_and_nuls_report_nul_bytes() {
        assert_eq!(find_nul(b"ab\0c\0"), Some(2));
        assert_eq!(
            BytePositions::nuls(b"ab\0c\0").collect::<Vec<_>>(),
            vec![2, 4]
        );
        assert_eq!(find_nul(b"abc"), None);
    }

    #[test]
    fn utf16_newlines_are_found_only_at_whole_code_units() {
        let newline = Newline {
            unit: [b'\n', 0, 0, 0],
            len: 2,
            line_feed_index: 0,
        };
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[b'a', 0, b'\n', 0, b'b', 0]);
        assert_eq!(newline.find(&bytes, ByteOffset::ZERO, 0), Some(2));
        assert_eq!(newline.rfind(&bytes, ByteOffset::ZERO, 6), Some(2));
        // A 0x0A off the code-unit grid is not a newline.
        let skewed = [0, b'\n', 0, b'a'];
        assert_eq!(newline.find(&skewed, ByteOffset::ZERO, 0), None);
    }

    #[test]
    fn line_feeds_into_finds_the_line_feeds_memchr_finds() {
        let others = [b'a', 0x8a, 0x0b, 0x00, 0xff, b'\r'];
        let mut positions = Vec::new();
        for len in [0, 1, 31, 32, 33, 64, 95, 200, 1000] {
            for every in [1, 2, 3, 31, 32, 33, 47] {
                let bytes: Vec<u8> = (0..len)
                    .map(|index| {
                        if index % every == every - 1 {
                            b'\n'
                        } else {
                            others[index % others.len()]
                        }
                    })
                    .collect();
                let room = positions.capacity();
                Newline::line_feeds_into(&bytes, &mut positions);
                let expected: Vec<usize> = Newline::line_feeds(&bytes).collect();
                assert_eq!(
                    positions, expected,
                    "{len} bytes, a line feed every {every}"
                );
                assert!(
                    positions.capacity() == room || positions.capacity() >= 2 * room,
                    "{len} bytes, a line feed every {every}"
                );
            }
        }
    }
}
