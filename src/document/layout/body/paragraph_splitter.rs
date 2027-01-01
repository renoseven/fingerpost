// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Splitting a paragraph over 8000 bytes into pieces at its blank lines, least-indented lines,
//! or line ends.

use std::ops::Range;

use crate::base::byte::ByteRange;

use super::BLOCK_SPLIT_THRESHOLD_BYTES;

/// Maximum retained capacity in `groups` / `min_indent_lines` after a huge paragraph so one
/// oversized paragraph does not pin megabytes across later bodies.
const RETAINED_GROUPS_MAX: usize = 256;
const RETAINED_RUNS_MAX: usize = 1024;

/// A non-empty inclusive range of 0-based paragraph line indexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineSpan {
    first: u32,
    last: u32,
}

impl LineSpan {
    const fn single(line: u32) -> Self {
        Self {
            first: line,
            last: line,
        }
    }

    const fn as_range(self) -> Range<usize> {
        let end = self.last as usize + 1;
        self.first as usize..end
    }
}

/// What cutting a paragraph over 8000 bytes into pieces reads, noted line by line so that the
/// cut needs the lines' text no more: the stretches of paragraph lines that have text, which
/// the blank lines inside a paragraph separate, each with its least and its most indent and the
/// lines that have the least.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParagraphSplitter {
    groups: Vec<NonblankLines>,
    /// Inclusive runs of lines that have their stretch's least indent, those of each stretch of
    /// `groups` together and in the same order.
    min_indent_lines: Vec<LineSpan>,
}

impl ParagraphSplitter {
    /// No recorded stretches yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Empties recorded stretches, shrinking back if a previous giant paragraph inflated capacity.
    pub fn clear(&mut self) {
        self.groups.clear();
        self.min_indent_lines.clear();
        if self.groups.capacity() > RETAINED_GROUPS_MAX {
            self.groups.shrink_to(RETAINED_GROUPS_MAX);
        }
        if self.min_indent_lines.capacity() > RETAINED_RUNS_MAX {
            self.min_indent_lines.shrink_to(RETAINED_RUNS_MAX);
        }
    }

    /// The indent of a paragraph line that reads `text`, without its line ending: the spaces and
    /// tabs it starts with; `None` for a line with nothing but whitespace, a blank line inside
    /// the paragraph that a cut may fall on.
    #[must_use]
    pub fn indent(text: &str) -> Option<u32> {
        if text.trim().is_empty() {
            return None;
        }
        let spaces = text.len() - text.trim_start_matches([' ', '\t']).len();
        u32::try_from(spaces).ok()
    }

    /// Notes paragraph line `line`, which has text and starts with `indent` spaces and tabs,
    /// after the lines noted so far: it goes on the last stretch when it is the line right after
    /// it, and starts a new stretch otherwise.
    pub fn record_line(&mut self, line: u32, indent: u32) {
        let Some(group) = self
            .groups
            .last_mut()
            .filter(|group| group.lines.last.checked_add(1) == Some(line))
        else {
            let start = self.min_indent_lines.len();
            self.min_indent_lines.push(LineSpan::single(line));
            self.groups.push(NonblankLines {
                lines: LineSpan::single(line),
                min_indent: indent,
                max_indent: indent,
                min_indent_lines: start..self.min_indent_lines.len(),
            });
            return;
        };
        group.lines.last = line;
        group.max_indent = group.max_indent.max(indent);
        if indent < group.min_indent {
            self.min_indent_lines.truncate(group.min_indent_lines.start);
            group.min_indent = indent;
            self.min_indent_lines.push(LineSpan::single(line));
        } else if indent == group.min_indent {
            match self.min_indent_lines.last_mut() {
                Some(last) if last.last.checked_add(1) == Some(line) => last.last = line,
                Some(_) | None => self.min_indent_lines.push(LineSpan::single(line)),
            }
        }
        group.min_indent_lines.end = self.min_indent_lines.len();
    }

    /// Splits the recorded paragraph of `total_lines` lines into `out` as half-open line-index
    /// ranges, `bounds(line)` being where line `line` starts and ends in the file.
    ///
    /// A paragraph of at most 8000 bytes is one piece (outer blank lines excluded). A bigger one
    /// is cut at its blank lines; each stretch over 8000 bytes is cut before its least-indented
    /// lines (first line aside) when indents differ, joining adjacent parts while within 8000
    /// bytes; a uniform-indent stretch, an oversized part, or a paragraph with no nonblank lines
    /// is cut at line ends before passing 8000 bytes. Every piece has at least one line.
    pub fn split_into(
        &self,
        total_lines: usize,
        bounds: impl Fn(usize) -> ByteRange,
        out: &mut Vec<Range<usize>>,
    ) {
        out.clear();
        if total_lines == 0 {
            return;
        }
        let span_len = |first: usize, last: usize| -> u64 {
            bounds(last)
                .end()
                .saturating_distance_from(bounds(first).start())
        };
        let (Some(first), Some(last)) = (self.groups.first(), self.groups.last()) else {
            Self::cut_at_line_ends(0..total_lines, &span_len, out);
            return;
        };
        let whole_first = first.lines.first as usize;
        let whole_last = last.lines.last as usize;
        if whole_first == whole_last
            || span_len(whole_first, whole_last) <= BLOCK_SPLIT_THRESHOLD_BYTES
        {
            let whole_end = whole_last + 1;
            out.push(whole_first..whole_end);
            return;
        }
        for group in &self.groups {
            self.split_group(group, &span_len, out);
        }
    }

    /// Cuts `group` before its least-indented lines, or else at line ends, into `out`.
    fn split_group(
        &self,
        group: &NonblankLines,
        span_len: &impl Fn(usize, usize) -> u64,
        out: &mut Vec<Range<usize>>,
    ) {
        let group_first = group.lines.first as usize;
        let group_last = group.lines.last as usize;
        let group_range = group.lines.as_range();
        if group_first == group_last
            || span_len(group_first, group_last) <= BLOCK_SPLIT_THRESHOLD_BYTES
        {
            out.push(group_range);
            return;
        }
        if group.min_indent < group.max_indent {
            let mut unit_start = group_first;
            let mut packed = None;
            let min_indent_lines = self
                .min_indent_lines
                .get(group.min_indent_lines.clone())
                .unwrap_or_default()
                .iter()
                .flat_map(|span| span.as_range())
                .filter(|&line| line > group_first);
            for line in min_indent_lines {
                Self::pack(unit_start..line, &mut packed, span_len, out);
                unit_start = line;
            }
            if unit_start > group_first {
                Self::pack(unit_start..group_range.end, &mut packed, span_len, out);
                out.extend(packed);
                return;
            }
        }
        Self::cut_at_line_ends(group_range, span_len, out);
    }

    /// Takes `unit` into `packed` while the joined range stays within 8000 bytes; otherwise
    /// flushes `packed` into `out` and starts again from `unit`. A part over 8000 bytes by
    /// itself is cut at line ends.
    fn pack(
        unit: Range<usize>,
        packed: &mut Option<Range<usize>>,
        span_len: &impl Fn(usize, usize) -> u64,
        out: &mut Vec<Range<usize>>,
    ) {
        let Some(unit_last) = unit.end.checked_sub(1) else {
            return;
        };
        if span_len(unit.start, unit_last) > BLOCK_SPLIT_THRESHOLD_BYTES {
            out.extend(packed.take());
            Self::cut_at_line_ends(unit, span_len, out);
            return;
        }
        *packed = match packed.take() {
            Some(joined) if span_len(joined.start, unit_last) <= BLOCK_SPLIT_THRESHOLD_BYTES => {
                Some(joined.start..unit.end)
            }
            Some(joined) => {
                out.push(joined);
                Some(unit)
            }
            None => Some(unit),
        };
    }

    /// Cuts at line ends before a piece would exceed 8000 bytes. A single longer line stays
    /// whole.
    fn cut_at_line_ends(
        lines: Range<usize>,
        span_len: &impl Fn(usize, usize) -> u64,
        out: &mut Vec<Range<usize>>,
    ) {
        let mut start = lines.start;
        for line in lines.clone() {
            if line > start && span_len(start, line) > BLOCK_SPLIT_THRESHOLD_BYTES {
                out.push(start..line);
                start = line;
            }
        }
        if start < lines.end {
            out.push(start..lines.end);
        }
    }
}

/// A stretch of paragraph lines with text, between blank lines or the ends of a paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NonblankLines {
    /// Its inclusive line span.
    lines: LineSpan,
    /// The least spaces and tabs its lines start with.
    min_indent: u32,
    /// The most spaces and tabs its lines start with.
    max_indent: u32,
    /// Where the runs of lines with the least indent are in `min_indent_lines`.
    min_indent_lines: Range<usize>,
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};

    use super::{ParagraphSplitter, RETAINED_GROUPS_MAX, RETAINED_RUNS_MAX};

    fn uniform_bounds(line_len: u64) -> impl Fn(usize) -> ByteRange {
        move |line| {
            let start = (line as u64) * line_len;
            ByteRange::new(ByteOffset::new(start), ByteOffset::new(start + line_len)).unwrap()
        }
    }

    #[test]
    fn indent_counts_leading_spaces_and_tabs_and_rejects_blank() {
        assert_eq!(ParagraphSplitter::indent(""), None);
        assert_eq!(ParagraphSplitter::indent("   \t  "), None);
        assert_eq!(ParagraphSplitter::indent("fn main()"), Some(0));
        assert_eq!(ParagraphSplitter::indent("  \tlet x = 1;"), Some(3));
    }

    #[test]
    fn split_by_min_indent_packs_adjacent_units_and_flushes_oversized() {
        // 3 top-level functions (indent 0), each 3 lines (3 * 1500 = 4500 B).
        // Unit 0 = 0..3 (4500 B), Unit 1 = 3..6 (4500 B -> 9000 B > 8000 B, flushes 0..3),
        // Unit 2 = 6..9 (4500 B -> 9000 B > 8000 B, flushes 3..6, keeps 6..9).
        let mut splitter = ParagraphSplitter::new();
        for func in 0..3u32 {
            let base = func * 3;
            splitter.record_line(base, 0);
            splitter.record_line(base + 1, 4);
            splitter.record_line(base + 2, 4);
        }
        let mut out = Vec::new();
        splitter.split_into(9, uniform_bounds(1500), &mut out);
        assert_eq!(out, vec![0..3, 3..6, 6..9]);

        // With 1000 B lines, each unit is 3000 B: Unit 0 + Unit 1 = 6000 B <= 8000 B (packed!),
        // then Unit 2 = 3000 B makes 9000 B > 8000 B, so result is [0..6, 6..9].
        splitter.split_into(9, uniform_bounds(1000), &mut out);
        assert_eq!(out, vec![0..6, 6..9]);
    }

    #[test]
    fn split_falls_back_to_line_ends_when_only_first_line_has_min_indent_or_unit_exceeds_limit() {
        // Line 0 has indent 0, lines 1..10 have indent 4 -> no min_indent line after line 0.
        let mut splitter = ParagraphSplitter::new();
        splitter.record_line(0, 0);
        for line in 1..10u32 {
            splitter.record_line(line, 4);
        }
        let mut out = Vec::new();
        splitter.split_into(10, uniform_bounds(1000), &mut out);
        assert_eq!(out, vec![0..8, 8..10]);

        // Min indent refreshes downward mid-group, truncating earlier candidates.
        splitter.clear();
        splitter.record_line(0, 4);
        splitter.record_line(1, 4);
        splitter.record_line(2, 2); // new min_indent -> truncates 0..2
        splitter.record_line(3, 4);
        splitter.record_line(4, 2);
        splitter.record_line(5, 4);
        splitter.split_into(6, uniform_bounds(2000), &mut out);
        // Units are 0..2 (4000 B), 2..4 (4000 B -> packed with 0..2 = 8000 B), 4..6 (4000 B).
        assert_eq!(out, vec![0..4, 4..6]);
    }

    #[test]
    fn all_blank_oversized_paragraph_falls_back_to_line_ends_instead_of_dropping() {
        let splitter = ParagraphSplitter::new();
        let mut out = Vec::new();
        splitter.split_into(10, uniform_bounds(1000), &mut out);
        assert_eq!(out, vec![0..8, 8..10]);
    }

    #[test]
    fn record_line_handles_u32_max_without_overflow_and_clear_shrinks_oversized() {
        let mut splitter = ParagraphSplitter::new();
        splitter.record_line(u32::MAX - 1, 2);
        splitter.record_line(u32::MAX, 2);
        assert_eq!(splitter.groups.len(), 1);
        assert_eq!(splitter.groups[0].lines.last, u32::MAX);

        // Inflate beyond retained caps and verify clear() shrinks back.
        splitter.clear();
        for i in 0..2000u32 {
            splitter.record_line(i * 2, 0);
        }
        assert!(splitter.groups.capacity() > RETAINED_GROUPS_MAX);
        splitter.clear();
        assert!(splitter.groups.capacity() <= RETAINED_GROUPS_MAX * 2);
        assert!(splitter.min_indent_lines.capacity() <= RETAINED_RUNS_MAX * 2);
    }
}
