// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Hashes of individual lines, ranges and the whole file, and indexed duplicate queries.

use super::{ChunkLines, LineNumber, LineRange, RollingHash};

/// The fewest and the most bits of the filter a line's value is tried against before the
/// anchors' values are searched: 4096 and 2^20, 64 for each anchor's value in between.
const FILTER_BITS_MIN: usize = 1 << 12;
const FILTER_BITS_MAX: usize = 1 << 20;

/// One line of a part of a file and its value, as [`LineHashIndex::new`] takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HashedLine {
    /// The line.
    line: LineNumber,
    /// Its value: its hash modulo 2^61 − 1.
    hash: u64,
}

/// The lines of a part of a file whose value is the value of one of a few lines, by that
/// value, in line order; built by [`LineHashes::build_anchor_index`] for
/// [`LineHashes::has_indexed_duplicate`]. It is one query: the value column
/// of the part is walked once, chunk after chunk, each value tried against a filter of the
/// anchors' values first; the lines found are counted by value, then laid out value after
/// value in one table.
#[derive(Debug, Clone)]
pub struct LineHashIndex {
    /// The anchors' values, sorted, each once.
    hashes: Vec<u64>,
    /// Where the lines of each value of `hashes` start in `lines`, and where the last end.
    starts: Vec<usize>,
    /// The lines of the part with each value, value after value, each in line order.
    lines: Vec<LineNumber>,
}

impl LineHashIndex {
    /// The lines of a part whose value is one of `anchor_hashes`, from `part_hashes`, the value
    /// of each line of the part in line order, which is walked once and only when there is an
    /// anchor's value to look for.
    fn new(
        anchor_hashes: impl IntoIterator<Item = u64>,
        part_hashes: impl Iterator<Item = HashedLine>,
    ) -> Self {
        let mut wanted: Vec<u64> = anchor_hashes.into_iter().collect();
        wanted.sort_unstable();
        wanted.dedup();
        if wanted.is_empty() {
            return Self {
                hashes: Vec::new(),
                starts: vec![0],
                lines: Vec::new(),
            };
        }
        if let &[single] = wanted.as_slice() {
            let lines: Vec<LineNumber> = part_hashes
                .filter_map(|HashedLine { line, hash }| (hash == single).then_some(line))
                .collect();
            let starts = vec![0, lines.len()];
            return Self {
                hashes: wanted,
                starts,
                lines,
            };
        }
        let mut found: Vec<(usize, LineNumber)> = Vec::with_capacity(wanted.len());
        if !wanted.is_empty() {
            let filter = HashBitFilter::new(&wanted);
            for HashedLine { line, hash } in part_hashes {
                if filter.may_contain(hash)
                    && let Ok(slot) = wanted.binary_search(&hash)
                {
                    found.push((slot, line));
                }
            }
        }
        let mut starts = vec![0; wanted.len() + 1];
        for &(slot, _) in &found {
            if let Some(count) = starts.get_mut(slot + 1) {
                *count += 1;
            }
        }
        for slot in 1..starts.len() {
            let before = starts.get(slot - 1).copied().unwrap_or_default();
            if let Some(start) = starts.get_mut(slot) {
                *start += before;
            }
        }
        let mut lines = vec![LineNumber::FIRST; found.len()];
        let mut next = starts.clone();
        for (slot, line) in found {
            if let Some(at) = next.get_mut(slot)
                && let Some(place) = lines.get_mut(*at)
            {
                *place = line;
                *at += 1;
            }
        }
        Self {
            hashes: wanted,
            starts,
            lines,
        }
    }

    /// The lines of the part with the value `hash`, in line order; `None` when the value is
    /// not one of the anchors'.
    #[must_use]
    pub fn lines(&self, hash: u64) -> Option<&[LineNumber]> {
        let slot = self.hashes.binary_search(&hash).ok()?;
        let start = *self.starts.get(slot)?;
        let end = *self.starts.get(slot + 1)?;
        self.lines.get(start..end)
    }
}

/// A single-bit-per-value filter keyed by the low bits of already-hashed anchor values,
/// rejecting non-matching lines before falling back to binary search.
struct HashBitFilter {
    words: Vec<u64>,
    mask: u64,
}

impl HashBitFilter {
    /// The filter of `hashes`: 64 bits for each, a power of two within `FILTER_BITS`.
    fn new(hashes: &[u64]) -> Self {
        let bits = hashes
            .len()
            .saturating_mul(64)
            .next_power_of_two()
            .clamp(FILTER_BITS_MIN, FILTER_BITS_MAX);
        let mut filter = Self {
            words: vec![0; bits / 64],
            mask: bits as u64 - 1,
        };
        for &hash in hashes {
            let (word, bit) = filter.bit_position(hash);
            if let Some(word) = filter.words.get_mut(word) {
                *word |= bit;
            }
        }
        filter
    }

    /// Whether `hash` may be one of the values: its bit is set.
    fn may_contain(&self, hash: u64) -> bool {
        let (word, bit) = self.bit_position(hash);
        self.words.get(word).is_some_and(|word| word & bit != 0)
    }

    /// The word of `hash`'s bit and the bit within it. The filter size is a power of two
    /// at most 2^20, so the word index always fits `usize`.
    fn bit_position(&self, hash: u64) -> (usize, u64) {
        let bit = hash & self.mask;
        ((bit >> 6) as usize, 1 << (bit & 63))
    }
}

/// A view of the prefix hashes across chunks, given by [`crate::document::layout::WholeFile::hashes`].
/// A whole-file query uses the hash folded during the scan. Other queries need the prefix
/// column, which the scanner builds only when its plan requests it.
#[derive(Debug, Clone, Copy)]
pub struct LineHashes<'a> {
    chunks: &'a [ChunkLines],
    /// The rolling hash of all the file's lines.
    file_hash: RollingHash,
    line_count: u32,
}

impl<'a> LineHashes<'a> {
    /// The values of the lines of `chunks`, the line tables of a file of `line_count` lines in
    /// order, `file_hash` being their combined hash.
    #[must_use]
    pub fn new(chunks: &'a [ChunkLines], file_hash: RollingHash, line_count: u32) -> Self {
        Self {
            chunks,
            file_hash,
            line_count,
        }
    }

    /// The value of line `line`: its hash modulo 2^61 − 1; 0 past the end of the file.
    #[must_use]
    pub fn line_hash(&self, line: LineNumber) -> u64 {
        let line = line.as_u32();
        self.chunk(line)
            .and_then(|chunk| chunk.line_hash(line))
            .map_or(0, RollingHash::as_u64)
    }

    /// The value of the lines of `lines` that are in the file: the polynomial prefix sum of
    /// their hashes; 0 when none is.
    #[must_use]
    pub fn range_hash(&self, lines: LineRange) -> u64 {
        self.rolling_hash(lines).as_u64()
    }

    /// Builds an index of lines in `part` whose hashes match any of `anchors` in one pass, for
    /// [`Self::has_indexed_duplicate`].
    #[must_use]
    pub fn build_anchor_index(
        &self,
        part: LineRange,
        anchors: impl IntoIterator<Item = LineNumber>,
    ) -> LineHashIndex {
        LineHashIndex::new(
            anchors.into_iter().map(|anchor| self.line_hash(anchor)),
            self.hashed_lines_in(part),
        )
    }

    /// Whether `index` has another occurrence of `anchor`'s hash in `part` with
    /// the same surrounding run hash as `lines`. A missing index entry gives
    /// `false`: this selects context to show on failure, not a unique edit site.
    #[must_use]
    pub fn has_indexed_duplicate(
        &self,
        part: LineRange,
        lines: LineRange,
        anchor: LineNumber,
        index: &LineHashIndex,
    ) -> bool {
        let Some(others) = index.lines(self.line_hash(anchor)) else {
            return false;
        };
        if !lines.contains(anchor) {
            return false;
        }
        let before = anchor.as_u32() - lines.start().as_u32();
        let after = lines.end().as_u32() - anchor.as_u32();
        let hash = self.range_hash(lines);
        others.iter().any(|&other| {
            other != anchor
                && other
                    .as_u32()
                    .checked_sub(before)
                    .and_then(LineNumber::new)
                    .zip(other.as_u32().checked_add(after).and_then(LineNumber::new))
                    .and_then(|(start, end)| LineRange::new(start, end))
                    .filter(|&candidate| part.contains_range(candidate))
                    .is_some_and(|candidate| self.range_hash(candidate) == hash)
        })
    }

    /// The value of each line of `part` that is in the file, in line order, read off the
    /// column chunk after chunk.
    fn hashed_lines_in(&self, part: LineRange) -> impl Iterator<Item = HashedLine> + 'a {
        let first = part.start().as_u32();
        let last = part.end().as_u32().min(self.line_count());
        ChunkLines::overlapping(self.chunks, first, last).flat_map(move |chunk| {
            let low = chunk.first_line().max(first);
            let high = chunk.last_line().min(last);
            (low..=high).filter_map(move |line| {
                Some(HashedLine {
                    line: LineNumber::new(line)?,
                    hash: chunk.line_hash(line)?.as_u64(),
                })
            })
        })
    }

    /// The number of lines in the file.
    #[must_use]
    fn line_count(&self) -> u32 {
        self.line_count
    }

    /// The value of the lines of `lines` that are in the file: the polynomial prefix sum of
    /// their hashes; the value of no lines when none is. The whole file's is the value the
    /// scan folded; any other run's is read from the value column.
    fn rolling_hash(&self, lines: LineRange) -> RollingHash {
        let first = lines.start().as_u32();
        let line_count = self.line_count();
        let last = lines.end().as_u32().min(line_count);
        let Some(count) = last
            .checked_add(1)
            .and_then(|after| after.checked_sub(first))
            .filter(|&count| count > 0)
        else {
            return RollingHash::EMPTY;
        };
        if first == 1 && last == line_count && self.file_hash != RollingHash::EMPTY {
            return self.file_hash;
        }
        if let Some(chunk) = self.chunk(first).filter(|chunk| last <= chunk.last_line()) {
            return chunk.range_hash(first, last).unwrap_or(RollingHash::EMPTY);
        }
        if let Some(hash) = self.concat_indexed(first, last) {
            return hash;
        }
        self.prefix_hash(last)
            .without_prefix(self.prefix_hash(first - 1), count)
    }

    /// The value of indexed lines `first..=last` by joining each chunk's own value of its
    /// part. `None` when a line in the range is not in any chunk.
    fn concat_indexed(&self, first: u32, last: u32) -> Option<RollingHash> {
        let mut value = RollingHash::EMPTY;
        let mut line = first;
        while line <= last {
            let chunk = self.chunk(line)?;
            let high = chunk.last_line().min(last);
            if high < line {
                return None;
            }
            let part = chunk.range_hash(line, high)?;
            value = value.concat(part, high - line + 1);
            line = high.checked_add(1)?;
        }
        Some(value)
    }

    /// The value of the file's first `line_count` lines, or of all of them if it has fewer.
    fn prefix_hash(&self, line_count: u32) -> RollingHash {
        let line_count = line_count.min(self.line_count());
        self.chunk(line_count).map_or(RollingHash::EMPTY, |chunk| {
            chunk.file_prefix_hash(line_count)
        })
    }

    /// The chunk that holds line `line`; `None` past the end of the file and for 0.
    fn chunk(&self, line: u32) -> Option<&'a ChunkLines> {
        ChunkLines::find(self.chunks, line)
    }
}
