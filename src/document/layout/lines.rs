// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lines: the number of a line and a run of lines.

mod chunk_lines;
mod hashes;
mod index;
mod line_ranges;
mod line_table;
mod rolling_hash;

pub use chunk_lines::ChunkLines;
pub use hashes::LineHashes;
pub use index::LineIndex;
pub use line_ranges::{
    LineRangeSet, coalesce_sorted, covers_range, merge_ranges_in_place, merge_sorted_ranges,
    subtract_sorted, subtract_sorted_many,
};
pub use line_table::LineTable;
pub use rolling_hash::RollingHash;

use std::fmt;
use std::num::NonZeroU32;

/// The line ending of a whole file, as `newline=` writes it: only LF, only CRLF, or both.
/// A file without a newline is [`LineEnding::Lf`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineEnding {
    /// Every line ends with LF, or no line has an ending.
    Lf,
    /// Every line that has an ending ends with CRLF.
    Crlf,
    /// Some lines end with LF and some with CRLF.
    Mixed,
}

impl LineEnding {
    /// The word `newline=` writes: `lf`, `crlf` or `mixed`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
            Self::Mixed => "mixed",
        }
    }
}

impl fmt::Display for LineEnding {
    /// The word `newline=` writes: `lf`, `crlf` or `mixed`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The number of a line in the file, from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LineNumber(NonZeroU32);

impl LineNumber {
    /// Line 1, the first line of the file.
    pub const FIRST: Self = Self(NonZeroU32::MIN);

    /// Line `number`, or `None` for 0.
    #[must_use]
    pub const fn new(number: u32) -> Option<Self> {
        match NonZeroU32::new(number) {
            Some(number) => Some(Self(number)),
            None => None,
        }
    }

    /// The number, from 1.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        self.0.get()
    }
}

/// The lines from `start` through `end`, both included. `start` is never after `end`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineRange {
    start: LineNumber,
    end: LineNumber,
}

impl LineRange {
    /// The lines from `start` through `end`, or `None` if `end` is before `start`.
    #[must_use]
    pub fn new(start: LineNumber, end: LineNumber) -> Option<Self> {
        (start <= end).then_some(Self { start, end })
    }

    /// The first lines of the file: line 1 through `end`.
    #[must_use]
    pub fn first_lines(end: LineNumber) -> Self {
        Self {
            start: LineNumber::FIRST,
            end,
        }
    }

    /// The first line of the range.
    #[must_use]
    pub fn start(self) -> LineNumber {
        self.start
    }

    /// The last line of the range.
    #[must_use]
    pub fn end(self) -> LineNumber {
        self.end
    }

    /// How many lines the range holds. A line number is never so large that the range holds
    /// more lines than fit in a `u32`; one that did would be a bug, and the count then stops at
    /// `u32::MAX`.
    #[must_use]
    pub fn line_count(self) -> u32 {
        // `start` is at least 1, so `end - start` is at most `u32::MAX - 1` and adding 1 fits.
        self.end.as_u32() - self.start.as_u32() + 1
    }

    /// The lines of the range, in order, each as its number.
    pub fn numbers(self) -> impl Iterator<Item = LineNumber> {
        (self.start.as_u32()..=self.end.as_u32()).filter_map(LineNumber::new)
    }

    /// Whether `line` is one of the lines of the range.
    #[must_use]
    pub fn contains(self, line: LineNumber) -> bool {
        self.start <= line && line <= self.end
    }

    /// Whether all lines of `other` are in this range.
    #[must_use]
    pub fn contains_range(self, other: Self) -> bool {
        self.start <= other.start && other.end <= self.end
    }

    /// The part strictly before `stop`, or the whole range without a stop. No range
    /// remains if `stop` is at or before the first line.
    #[must_use]
    pub fn clip_before(self, stop: Option<LineNumber>) -> Option<Self> {
        let Some(stop) = stop else {
            return Some(self);
        };
        let last = LineNumber::new(stop.as_u32() - 1)?;
        Self::new(self.start, self.end.min(last))
    }

    /// `lines`, in order, as runs: each run of consecutive lines joined into one range.
    #[must_use]
    pub fn collect_runs(lines: &[LineNumber]) -> Vec<Self> {
        Self::runs(lines).collect()
    }

    /// The runs of `lines`, in order, as [`LineRange::collect_runs`] gives them, one at a time, so a
    /// caller can count them before it lays them out.
    pub fn runs(lines: &[LineNumber]) -> impl Iterator<Item = Self> + '_ {
        let mut lines = lines.iter().copied().peekable();
        std::iter::from_fn(move || {
            let start = lines.next()?;
            let mut end = start;
            while let Some(next) =
                lines.next_if(|next| end.as_u32().checked_add(1) == Some(next.as_u32()))
            {
                end = next;
            }
            Some(Self { start, end })
        })
    }
}

impl From<LineNumber> for LineRange {
    /// The range of the one line `line`.
    fn from(line: LineNumber) -> Self {
        Self {
            start: line,
            end: line,
        }
    }
}

/// How many lines decoded `text` holds: each `\n` ends one, and a last line without
/// one counts.
#[must_use]
pub fn decoded_line_count(text: &str) -> usize {
    let feeds = memchr::memchr_iter(b'\n', text.as_bytes()).count();
    feeds + usize::from(!text.is_empty() && !text.ends_with('\n'))
}

#[cfg(test)]
mod tests {
    use super::{LineNumber, LineRange};

    fn line(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn range(start: u32, end: u32) -> LineRange {
        LineRange::new(line(start), line(end)).unwrap()
    }

    #[test]
    fn runs_join_consecutive_lines() {
        let lines = [line(2), line(3), line(4), line(7), line(9), line(10)];
        assert_eq!(
            LineRange::collect_runs(&lines),
            vec![range(2, 4), range(7, 7), range(9, 10)]
        );
        assert_eq!(LineRange::collect_runs(&[]), Vec::new());
    }

    #[test]
    fn one_line_is_a_range_of_itself() {
        let one = LineRange::from(line(5));
        assert_eq!(one, range(5, 5));
        assert_eq!(one.line_count(), 1);
        assert!(one.contains(line(5)));
        assert!(!one.contains(line(4)));
        assert!(!one.contains(line(6)));
    }

    #[test]
    fn range_counts_and_lists_its_lines() {
        let lines = range(3, 6);
        assert_eq!(lines.line_count(), 4);
        assert!(lines.contains(line(3)));
        assert!(lines.contains(line(6)));
        assert!(!lines.contains(line(2)));
        assert!(!lines.contains(line(7)));
        let numbers: Vec<u32> = lines.numbers().map(LineNumber::as_u32).collect();
        assert_eq!(numbers, [3, 4, 5, 6]);
    }

    #[test]
    fn containment_includes_both_ends_and_clipping_excludes_the_stop() {
        let lines = range(3, 6);
        assert!(lines.contains_range(lines));
        assert!(lines.contains_range(range(4, 5)));
        assert!(!lines.contains_range(range(2, 4)));
        assert!(!lines.contains_range(range(4, 7)));
        assert_eq!(lines.clip_before(None), Some(lines));
        assert_eq!(lines.clip_before(Some(line(1))), None);
        assert_eq!(lines.clip_before(Some(line(3))), None);
        assert_eq!(lines.clip_before(Some(line(6))), Some(range(3, 5)));
        assert_eq!(lines.clip_before(Some(line(7))), Some(lines));
    }

    #[test]
    fn decoded_lines_count_a_last_line_only_when_it_has_text() {
        for (text, count) in [("", 0), ("\n", 1), ("a\r\n\n", 2), ("a\n€\r", 2)] {
            assert_eq!(super::decoded_line_count(text), count, "{text:?}");
        }
    }
}
