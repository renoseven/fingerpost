// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Disjoint interval sets and checked interval operations over [`LineRange`].

use std::collections::BTreeMap;

use super::{LineNumber, LineRange};

/// A set of lines stored as disjoint, non-adjacent inclusive runs keyed by start line.
#[derive(Debug, Default)]
pub struct LineRangeSet {
    runs: BTreeMap<u32, u32>,
}

impl LineRangeSet {
    /// Adds `lines`, coalescing any existing runs they overlap or touch.
    pub fn insert(&mut self, lines: LineRange) {
        let mut start = lines.start().as_u32();
        let mut end = lines.end().as_u32();
        if let Some((&before_start, &before_end)) = self.runs.range(..=start).next_back()
            && before_end.checked_add(1).is_none_or(|next| next >= start)
        {
            start = before_start;
            end = end.max(before_end);
        }
        while let Some((&after_start, &after_end)) = self.runs.range(start..).next()
            && end.checked_add(1).is_none_or(|next| after_start <= next)
        {
            end = end.max(after_end);
            self.runs.remove(&after_start);
        }
        self.runs.insert(start, end);
    }

    /// Whether every line of `range` is present in the set.
    #[must_use]
    pub fn covers_range(&self, range: LineRange) -> bool {
        self.runs
            .range(..=range.start().as_u32())
            .next_back()
            .is_some_and(|(_, &end)| end >= range.end().as_u32())
    }

    /// Whether every line of every range in `runs` is present in the set.
    #[must_use]
    pub fn covers(&self, mut runs: impl Iterator<Item = LineRange>) -> bool {
        runs.all(|run| self.covers_range(run))
    }
}

/// Coalesces overlapping or adjacent runs from an iterator already ordered by start line,
/// without allocating.
pub fn coalesce_sorted(runs: impl Iterator<Item = LineRange>) -> impl Iterator<Item = LineRange> {
    let mut runs = runs.peekable();
    std::iter::from_fn(move || {
        let first = runs.next()?;
        let start = first.start();
        let mut end = first.end();
        while let Some(next) = runs.next_if(|next| {
            end.as_u32()
                .checked_add(1)
                .is_none_or(|after| next.start().as_u32() <= after)
        }) {
            end = end.max(next.end());
        }
        LineRange::new(start, end)
    })
}

/// Merges overlapping or adjacent ranges from an iterator already ordered by start line into
/// a compact `Vec<LineRange>`.
#[must_use]
pub fn merge_sorted_ranges(ranges: impl Iterator<Item = LineRange>) -> Vec<LineRange> {
    coalesce_sorted(ranges).collect()
}

/// Sorts and coalesces overlapping or adjacent ranges in place into strictly increasing,
/// disjoint, non-adjacent intervals.
pub fn merge_ranges_in_place(ranges: &mut Vec<LineRange>) {
    if ranges.len() <= 1 {
        return;
    }
    ranges.sort_unstable_by_key(|range| (range.start(), range.end()));
    let mut write = 0;
    for read in 1..ranges.len() {
        let range = ranges[read];
        let last = ranges[write];
        if last
            .end()
            .as_u32()
            .checked_add(1)
            .is_none_or(|after| after >= range.start().as_u32())
        {
            if range.end() > last.end()
                && let Some(joined) = LineRange::new(last.start(), range.end())
            {
                ranges[write] = joined;
            }
        } else {
            write += 1;
            ranges[write] = range;
        }
    }
    ranges.truncate(write + 1);
}

/// Returns the sub-ranges of `base` outside the sorted, disjoint ranges in `excluded`.
/// Uses checked arithmetic so an exclusion ending at `u32::MAX` never saturates back onto
/// the last line.
#[must_use]
pub fn subtract_sorted(
    base: LineRange,
    excluded: impl ExactSizeIterator<Item = LineRange>,
) -> Vec<LineRange> {
    let mut runs = Vec::with_capacity(excluded.len() + 1);
    let mut next = base.start().as_u32();
    let base_end = base.end().as_u32();
    for left_out in excluded {
        let ex_start = left_out.start().as_u32();
        let ex_end = left_out.end().as_u32();
        if ex_end < next {
            continue;
        }
        if ex_start > base_end {
            break;
        }
        if let Some(before_end) = ex_start.checked_sub(1)
            && before_end >= next
            && let Some(run) = LineNumber::new(next)
                .zip(LineNumber::new(before_end.min(base_end)))
                .and_then(|(start, end)| LineRange::new(start, end))
        {
            runs.push(run);
        }
        let Some(after) = ex_end.checked_add(1) else {
            return runs;
        };
        if after > base_end {
            return runs;
        }
        next = after;
    }
    if let Some(run) = LineNumber::new(next).and_then(|start| LineRange::new(start, base.end())) {
        runs.push(run);
    }
    runs
}

/// Subtracts sorted, disjoint ranges `excluded` from each sorted, disjoint range in `bases`,
/// appending surviving fragments into `out`.
pub fn subtract_sorted_many(bases: &[LineRange], excluded: &[LineRange], out: &mut Vec<LineRange>) {
    let mut skip = excluded.iter().copied().peekable();
    for &run in bases {
        let mut rest = Some(run);
        while let Some(part) = rest
            && let Some(&ex) = skip.peek()
            && ex.start() <= part.end()
        {
            if ex.end() < part.start() {
                skip.next();
                continue;
            }
            if let Some(before) = part.clip_before(Some(ex.start())) {
                out.push(before);
            }
            rest = ex
                .end()
                .as_u32()
                .checked_add(1)
                .and_then(LineNumber::new)
                .and_then(|first| LineRange::new(first, part.end()));
            if rest.is_some() {
                skip.next();
            }
        }
        out.extend(rest);
    }
}

/// Whether `sorted_runs` (ordered by start line) cover every line of `target`.
#[must_use]
pub fn covers_range(sorted_runs: impl Iterator<Item = LineRange>, target: LineRange) -> bool {
    let mut next = target.start().as_u32();
    let end_target = target.end().as_u32();
    for run in sorted_runs {
        let start = run.start().as_u32();
        let end = run.end().as_u32();
        if end < next {
            continue;
        }
        if start > next {
            return false;
        }
        if end >= end_target {
            return true;
        }
        let Some(after) = end.checked_add(1) else {
            return true;
        };
        next = after;
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::document::layout::lines::{LineNumber, LineRange};

    use super::{
        LineRangeSet, coalesce_sorted, covers_range, merge_ranges_in_place, subtract_sorted,
        subtract_sorted_many,
    };

    fn range(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn line_range_set_coalesces_adjacent_overlapping_and_u32_max() {
        let mut set = LineRangeSet::default();
        set.insert(range(1, 3));
        set.insert(range(4, 6));
        set.insert(range(10, 12));
        set.insert(range(7, 9));
        assert!(set.covers_range(range(1, 12)));
        assert!(!set.covers_range(range(1, 13)));

        set.insert(range(u32::MAX - 1, u32::MAX));
        assert!(set.covers_range(range(u32::MAX - 1, u32::MAX)));
    }

    #[test]
    fn subtract_sorted_handles_u32_max_without_saturating_last_line_back_in() {
        let base = range(u32::MAX - 5, u32::MAX);
        let excluded = [range(u32::MAX - 2, u32::MAX)];
        assert_eq!(
            subtract_sorted(base, excluded.into_iter()),
            vec![range(u32::MAX - 5, u32::MAX - 3)]
        );
        let full = subtract_sorted(base, std::iter::once(base));
        assert!(full.is_empty(), "{full:?}");
    }

    #[test]
    fn subtract_sorted_many_and_merge_in_place_produce_disjoint_fragments() {
        let mut excluded = vec![range(5, 7), range(2, 4), range(6, 8)];
        merge_ranges_in_place(&mut excluded);
        assert_eq!(excluded, vec![range(2, 8)]);

        let bases = [range(1, 10), range(12, 15)];
        let mut out = Vec::new();
        subtract_sorted_many(&bases, &excluded, &mut out);
        assert_eq!(out, vec![range(1, 1), range(9, 10), range(12, 15)]);
    }

    #[test]
    fn covers_range_and_coalesce_sorted_join_adjacent_runs() {
        let runs = [range(1, 3), range(4, 5), range(6, 8)];
        assert!(covers_range(runs.into_iter(), range(2, 7)));
        assert!(!covers_range(runs.into_iter(), range(2, 9)));
        let joined: Vec<_> = coalesce_sorted(runs.into_iter()).collect();
        assert_eq!(joined, vec![range(1, 8)]);
    }
}
