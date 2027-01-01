// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The list of lines a record writes, with adjacent and overlapping ranges joined: which
//! ranges are shown, the comma before each but the first, and, when summarized, what is left
//! out.

use std::fmt;

use crate::document::layout::LineRange;
use crate::document::output::DecimalInt;

/// The joined segments a summarized list of lines writes before the ellipsis: 64. A list that
/// would leave out at least two segments writes the first 64, then `,…,` and the last one, then
/// ` hits=N next=M`; a shorter one is written in full.
const LINE_SUMMARY_LIMIT: usize = 64;

/// The list of lines of a record, joining adjacent and overlapping ranges across one or two
/// ordered slices: every range with a comma before each but the first; or, when summarized and
/// at least two ranges would be left out between the first [`LINE_SUMMARY_LIMIT`] and the
/// last, the first ones, then `,…,`, the last one, the lines of all of them as `hits=`, and the
/// first line of the first one left out as `next=`. Writing and counting go through the same
/// single pass, so the count is the bytes written, neither allocates, and both report whether
/// ranges were omitted.
#[derive(Debug, Clone, Copy)]
pub struct LineList<'a> {
    first: &'a [LineRange],
    second: &'a [LineRange],
    summarize: bool,
    found_line_count: Option<usize>,
}

impl<'a> LineList<'a> {
    /// The list of `first` followed by `second`, joining adjacent and overlapping ranges on
    /// the fly, summarized when `summarize` is true.
    #[must_use]
    pub fn new(first: &'a [LineRange], second: &'a [LineRange], summarize: bool) -> Self {
        Self {
            first,
            second,
            summarize,
            found_line_count: None,
        }
    }

    /// Uses `count` as `hits=` when the list is summarized, instead of the physical line sum.
    #[must_use]
    pub fn with_found_line_count(mut self, count: Option<usize>) -> Self {
        self.found_line_count = count;
        self
    }

    /// Writes the list into `out`, returning whether ranges were omitted by summarization.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_into<W: fmt::Write + ?Sized>(
        self,
        out: &mut W,
    ) -> Result<LineListForm, fmt::Error> {
        let omitted = self.for_each_piece(|piece| match piece {
            LinePiece::Range {
                range,
                has_separator,
            } => {
                if has_separator {
                    out.write_str(",")?;
                }
                DecimalInt::from(range.start().as_u32())
                    .write_range(DecimalInt::from(range.end().as_u32()), out)
            }
            LinePiece::Omitted {
                last,
                line_count,
                next,
            } => {
                out.write_str(",…,")?;
                DecimalInt::from(last.start().as_u32())
                    .write_range(DecimalInt::from(last.end().as_u32()), out)?;
                out.write_str(" hits=")?;
                DecimalInt::from(line_count).write_into(out)?;
                out.write_str(" next=")?;
                DecimalInt::from(next).write_into(out)
            }
        })?;
        Ok(if omitted {
            LineListForm::Summarized
        } else {
            LineListForm::Full
        })
    }

    /// Hands each piece of the list to `piece`, in order, up to the first error, and returns
    /// whether ranges were omitted.
    fn for_each_piece<E>(
        self,
        mut piece: impl FnMut(LinePiece) -> Result<(), E>,
    ) -> Result<bool, E> {
        if self.summarize && self.is_already_merged() && self.merged_len() > LINE_SUMMARY_LIMIT + 2
        {
            return self.emit_merged_summary(piece);
        }
        let shown = if self.summarize {
            LINE_SUMMARY_LIMIT
        } else {
            usize::MAX
        };
        let mut joined = self.joined_ranges();
        let mut line_count = 0_u64;
        for index in 0..shown {
            let Some(range) = joined.next() else {
                return Ok(false);
            };
            line_count += u64::from(range.line_count());
            piece(LinePiece::Range {
                range,
                has_separator: index > 0,
            })?;
        }
        let Some(first_omitted) = joined.next() else {
            return Ok(false);
        };
        let Some(second_omitted) = joined.next() else {
            return piece(LinePiece::separated(first_omitted)).map(|()| false);
        };
        let Some(mut last) = joined.next() else {
            piece(LinePiece::separated(first_omitted))?;
            return piece(LinePiece::separated(second_omitted)).map(|()| false);
        };
        line_count += u64::from(first_omitted.line_count())
            + u64::from(second_omitted.line_count())
            + u64::from(last.line_count());
        for range in joined {
            line_count += u64::from(range.line_count());
            last = range;
        }
        let hits = self
            .found_line_count
            .map_or(line_count, |count| count as u64);
        piece(LinePiece::Omitted {
            last,
            line_count: hits,
            next: first_omitted.start().as_u32(),
        })?;
        Ok(true)
    }

    /// Summarizes already-merged ranges in O(1) after the merge check: first 64, last, hits,
    /// next.
    fn emit_merged_summary<E>(
        self,
        mut piece: impl FnMut(LinePiece) -> Result<(), E>,
    ) -> Result<bool, E> {
        for index in 0..LINE_SUMMARY_LIMIT {
            let Some(range) = self.range_at(index) else {
                return Ok(false);
            };
            piece(LinePiece::Range {
                range,
                has_separator: index > 0,
            })?;
        }
        let Some(first_omitted) = self.range_at(LINE_SUMMARY_LIMIT) else {
            return Ok(false);
        };
        let Some(last) = self.range_at(self.merged_len() - 1) else {
            return Ok(false);
        };
        let line_count = if let Some(count) = self.found_line_count {
            count as u64
        } else {
            let mut total = 0_u64;
            for index in 0..self.merged_len() {
                if let Some(range) = self.range_at(index) {
                    total += u64::from(range.line_count());
                }
            }
            total
        };
        piece(LinePiece::Omitted {
            last,
            line_count,
            next: first_omitted.start().as_u32(),
        })?;
        Ok(true)
    }

    /// The ranges of `first` followed by `second`, with adjacent and overlapping ones joined,
    /// in order.
    fn joined_ranges(self) -> impl Iterator<Item = LineRange> + 'a {
        let mut lines = self.first.iter().chain(self.second).peekable();
        let mut previous_start = 0_u32;
        std::iter::from_fn(move || {
            let first = lines.next()?;
            debug_assert!(
                first.start().as_u32() >= previous_start,
                "LineList ranges must be ordered by start"
            );
            previous_start = first.start().as_u32();
            let mut end = first.end();
            while let Some(next) =
                lines.next_if(|next| next.start().as_u32() <= end.as_u32().saturating_add(1))
            {
                debug_assert!(
                    next.start().as_u32() >= previous_start,
                    "LineList ranges must be ordered by start"
                );
                previous_start = next.start().as_u32();
                end = end.max(next.end());
            }
            LineRange::new(first.start(), end)
        })
    }

    /// Whether `first` followed by `second` is already joined, disjoint and ordered.
    fn is_already_merged(self) -> bool {
        let mut previous: Option<LineRange> = None;
        for range in self.first.iter().chain(self.second) {
            if let Some(prev) = previous
                && (range.start().as_u32() < prev.start().as_u32()
                    || range.start().as_u32() <= prev.end().as_u32().saturating_add(1))
            {
                return false;
            }
            previous = Some(*range);
        }
        true
    }

    fn range_at(self, index: usize) -> Option<LineRange> {
        if index < self.first.len() {
            self.first.get(index).copied()
        } else {
            self.second.get(index - self.first.len()).copied()
        }
    }

    fn merged_len(self) -> usize {
        self.first.len() + self.second.len()
    }
}

/// Whether a summarized list left ranges out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineListForm {
    /// Every joined range was written.
    Full,
    /// The first ranges, `,…,` and the last range were written.
    Summarized,
}

/// One piece of a list of lines, in the order it is written.
#[derive(Debug, Clone, Copy)]
enum LinePiece {
    /// A range shown, with a comma before it unless it is the first.
    Range {
        range: LineRange,
        has_separator: bool,
    },
    /// What a summarized list leaves out, written after the ranges shown: the last range, the
    /// lines of every range, and the first line of the first range left out.
    Omitted {
        last: LineRange,
        line_count: u64,
        next: u32,
    },
}

impl LinePiece {
    /// `range` shown after another one.
    fn separated(range: LineRange) -> Self {
        Self::Range {
            range,
            has_separator: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use crate::document::fixture::line_range;
    use crate::document::layout::LineRange;

    use super::{LINE_SUMMARY_LIMIT, LineList, LineListForm};

    struct CountLen<'a>(&'a mut usize);

    impl std::fmt::Write for CountLen<'_> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            *self.0 += text.len();
            Ok(())
        }
    }

    fn output_len(list: LineList<'_>) -> (usize, LineListForm) {
        let mut len = 0;
        let mut counting = CountLen(&mut len);
        let form = list.write_into(&mut counting).unwrap_or(LineListForm::Full);
        (len, form)
    }

    /// `count` ranges apart, the first two lines long and the rest one line.
    fn apart(count: u32) -> Vec<LineRange> {
        (0..count)
            .map(|i| {
                let start = i * 3 + 1;
                line_range(start, if i == 0 { start + 1 } else { start })
            })
            .collect()
    }

    /// What the list of `ranges` writes, after checking that `output_len` counts those bytes
    /// and both passes agree on whether ranges were omitted.
    #[track_caller]
    fn written(ranges: &[LineRange], summarize: bool) -> String {
        let list = LineList::new(ranges, &[], summarize);
        let mut text = String::new();
        let form = list.write_into(&mut text).unwrap();
        let (counted_len, counted_form) = output_len(list);
        assert_eq!(counted_len, text.len(), "{text}");
        assert_eq!(
            form == LineListForm::Summarized,
            text.contains(",…"),
            "{text}"
        );
        assert_eq!(counted_form, form, "{text}");
        text
    }

    #[test]
    fn line_list_writes_up_to_64_ranges_and_the_last_and_summarizes_what_is_between() {
        assert_eq!(LINE_SUMMARY_LIMIT, 64);
        let ranges = apart(70);
        let mut expected = String::from("1-2");
        for i in 1..63 {
            write!(expected, ",{}", i * 3 + 1).unwrap();
        }
        assert_eq!(written(&ranges[..63], true), expected);
        expected.push_str(",190");
        assert_eq!(written(&ranges[..64], true), expected);
        assert_eq!(written(&ranges[..65], true), format!("{expected},193"));
        assert_eq!(written(&ranges[..66], true), format!("{expected},193,196"));
        assert_eq!(
            written(&ranges[..67], true),
            format!("{expected},…,199 hits=68 next=193")
        );
        assert_eq!(
            written(&ranges, true),
            format!("{expected},…,208 hits=71 next=193")
        );
        assert_eq!(
            written(&ranges[..67], false),
            format!("{expected},193,196,199")
        );
    }

    #[test]
    fn line_list_writes_the_last_range_whole_after_the_ellipsis() {
        let mut ranges = apart(67);
        ranges.push(line_range(300, 304));
        let text = written(&ranges, true);
        assert!(text.ends_with(",…,300-304 hits=73 next=193"), "{text}");
    }

    #[test]
    fn line_list_writes_nothing_for_no_range_and_no_comma_before_the_first() {
        assert_eq!(written(&[], true), "");
        assert_eq!(written(&[], false), "");
        assert_eq!(written(&[line_range(7, 7)], true), "7");
        assert_eq!(
            written(&[line_range(1, 3), line_range(5, u32::MAX)], false),
            format!("1-3,5-{}", u32::MAX)
        );
    }

    #[test]
    fn line_list_counts_the_utf8_bytes_of_the_ellipsis() {
        let text = written(&apart(67), true);
        assert!(text.ends_with(",…,199 hits=68 next=193"), "{text}");
        assert_eq!(text.len(), text.chars().count() + '…'.len_utf8() - 1);
    }

    #[test]
    fn line_list_joins_adjacent_overlapping_and_cross_slice_ranges() {
        let adjacent = [line_range(1, 3), line_range(4, 5)];
        assert_eq!(written(&adjacent, false), "1-5");
        let overlapping = [line_range(1, 4), line_range(3, 6)];
        assert_eq!(written(&overlapping, false), "1-6");
        let first = [line_range(1, 2)];
        let second = [line_range(3, 4), line_range(8, 8)];
        let list = LineList::new(&first, &second, false);
        let mut text = String::new();
        list.write_into(&mut text).unwrap();
        assert_eq!(text, "1-4,8");
        let max = [
            line_range(u32::MAX - 1, u32::MAX - 1),
            line_range(u32::MAX, u32::MAX),
        ];
        assert_eq!(
            written(&max, false),
            format!("{}-{}", u32::MAX - 1, u32::MAX)
        );
    }

    #[test]
    fn hits_override_replaces_the_physical_line_sum() {
        let ranges = apart(67);
        let list = LineList::new(&ranges, &[], true).with_found_line_count(Some(3));
        let mut text = String::new();
        list.write_into(&mut text).unwrap();
        assert!(text.contains(" hits=3 next="), "{text}");
        assert!(!text.contains(" hits=68 "), "{text}");
    }
}
