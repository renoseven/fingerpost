// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Suggesting current lines after a miss: find anchor starts, select a window,
//! then score runs inside that window. Suggestions are line ranges, never edits.

use std::cmp::Reverse;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::ChunkText;
use crate::document::layout::{Layout, LineNumber, LineRange, ReadLocation};
use crate::document::matcher::engine::{FuzzyIndex, FuzzyScratch};

/// How many of the sought text's longest lines are anchors.
const ANCHOR_COUNT: usize = 3;

/// How many lines more than the sought text has a run tried for the closest lines can have.
const EXTRA_LINES: usize = 3;

/// One anchor line: its index in `trimmed_lines` and its immutable character index, built once
/// and shared across worker threads during parallel chunk scanning.
#[derive(Debug, Clone)]
struct IndexedAnchor {
    line_index: usize,
    fuzzy: FuzzyIndex,
    /// Minimum shared characters required to reach the 50% threshold (`ceil(chars / 2)`).
    min_shared: usize,
}

/// The sought lines and their longest non-empty anchors, used only for suggestions.
#[derive(Debug, Clone)]
pub struct ClosestLinesFinder<'a> {
    /// The lines of the text, newlines at either end taken off first, each with surrounding
    /// whitespace taken off.
    trimmed_lines: Vec<&'a str>,
    /// The anchors: the longest non-empty lines, at most three, longest first.
    anchors: [Option<IndexedAnchor>; ANCHOR_COUNT],
}

impl<'a> ClosestLinesFinder<'a> {
    /// Trims the sought lines (stripping leading and trailing LF or CRLF endings), picks
    /// anchors in descending order of character count, and prebuilds immutable [`FuzzyIndex`]
    /// tables so chunk scans share them across threads without rebuilding per chunk.
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        let mut stripped = text;
        while let Some(rest) = stripped
            .strip_prefix("\r\n")
            .or_else(|| stripped.strip_prefix('\n'))
        {
            stripped = rest;
        }
        while let Some(rest) = stripped
            .strip_suffix("\r\n")
            .or_else(|| stripped.strip_suffix('\n'))
        {
            stripped = rest;
        }
        let trimmed_lines: Vec<&str> = stripped.split('\n').map(str::trim).collect();
        // Insert into a fixed top three. An earlier line wins a tie, even when
        // displaced into a later slot by a longer line.
        let mut longest = [None; ANCHOR_COUNT];
        for (index, line) in trimmed_lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let mut rank = Some((line.chars().count(), Reverse(index)));
            for slot in &mut longest {
                if rank > *slot {
                    std::mem::swap(slot, &mut rank);
                }
            }
        }
        let anchors = longest.map(|rank| {
            rank.map(|(_, Reverse(line_index))| {
                let fuzzy = FuzzyIndex::new(trimmed_lines[line_index]);
                let min_shared = fuzzy.char_count().div_ceil(2);
                IndexedAnchor {
                    line_index,
                    fuzzy,
                    min_shared,
                }
            })
        });
        Self {
            trimmed_lines,
            anchors,
        }
    }

    /// The first step to the closest lines, for one chunk: in a single pass over the chunk's
    /// lines, finds for each anchor the line that shares the most characters with it in order
    /// (earliest on ties) when it shares at least half of the anchor's characters. An empty
    /// `anchor_start_ranges` allows every line; otherwise out-of-scope chunks short-circuit
    /// immediately and only lines starting in those byte ranges compete.
    #[must_use]
    pub fn search_anchors(
        &self,
        chunk_text: &ChunkText<'_>,
        anchor_start_ranges: &[ByteRange],
    ) -> AnchorCandidates {
        let mut candidates = AnchorCandidates::default();
        if self.anchors.iter().all(Option::is_none) {
            return candidates;
        }
        let chunk_bytes = chunk_text.chunk().byte_range();
        if !anchor_start_ranges.is_empty()
            && !anchor_start_ranges
                .iter()
                .any(|range| range.start() < chunk_bytes.end() && chunk_bytes.start() < range.end())
        {
            return candidates;
        }
        let text = chunk_text.as_str();
        let own_end = chunk_text.chunk().own_text_len();
        let is_anchor_start = |start: usize| {
            anchor_start_ranges.is_empty() || {
                let offset = chunk_text.offset_for_line_lookup(start);
                anchor_start_ranges
                    .iter()
                    .any(|bytes| bytes.start() <= offset && offset < bytes.end())
            }
        };
        let mut scratch = FuzzyScratch::new();
        // Track per-anchor `(threshold, best_start)`: starting at `min_shared - 1` prunes
        // every candidate below the 50% requirement before running the O(n*m) block DP.
        let mut states: [Option<(usize, Option<usize>)>; ANCHOR_COUNT] =
            std::array::from_fn(|slot| {
                self.anchors[slot]
                    .as_ref()
                    .map(|anchor| (anchor.min_shared.saturating_sub(1), None))
            });
        let mut line_start = 0;
        for with_ending in text.split_inclusive('\n') {
            let start = line_start;
            line_start += with_ending.len();
            if start >= own_end {
                break;
            }
            if !is_anchor_start(start) {
                continue;
            }
            let trimmed = with_ending.trim();
            if trimmed.is_empty() {
                continue;
            }
            for (anchor, state) in self.anchors.iter().zip(&mut states) {
                let (Some(anchor), Some((threshold, best))) = (anchor, state) else {
                    continue;
                };
                if trimmed.len() <= *threshold {
                    continue;
                }
                let prepared = anchor.fuzzy.prepare(&mut scratch, trimmed);
                if prepared.max_shared_chars() <= *threshold {
                    continue;
                }
                let shared = prepared.shared_chars();
                if shared > *threshold {
                    *threshold = shared;
                    *best = Some(start);
                }
            }
        }
        for ((anchor, state), slot) in self.anchors.iter().zip(states).zip(&mut candidates.best) {
            if let (Some(anchor), Some((top, Some(start)))) = (anchor, state)
                && top >= anchor.min_shared
            {
                *slot = Some(AnchorCandidate {
                    offset: chunk_text.offset_for_line_lookup(start),
                    shared: top,
                });
            }
        }
        candidates
    }

    /// The second step to the closest lines: the lines to read, from the merged candidates.
    /// Each anchor is put at the line of the file most like it, the first of those as good.
    /// A run tried starts or ends at such a line, or at the line before it by as many lines
    /// as the anchor is into the sought text, and has at most three lines more than the
    /// sought text; the lines read are all those runs can reach, within the single chunk of
    /// the scan that holds the line of the longest anchor put. `None` when no line shares
    /// half of any anchor's characters.
    #[must_use]
    pub fn closest_window(
        &self,
        layout: &Layout,
        candidates: &AnchorCandidates,
    ) -> Option<ClosestWindow> {
        let mut longest = None;
        let mut starts = Vec::with_capacity(2 * self.anchors.len());
        for (anchor, best) in self.anchors.iter().zip(candidates.best) {
            let Some(anchor) = anchor else {
                continue;
            };
            let Some(line) =
                best.and_then(|candidate| layout.line_index().line_number(candidate.offset))
            else {
                continue;
            };
            longest.get_or_insert(line);
            starts.push(line);
            let into = u32::try_from(anchor.line_index).ok()?;
            if let Some(aligned) = line.as_u32().checked_sub(into).and_then(LineNumber::new) {
                starts.push(aligned);
            }
        }
        let longest = longest?;
        starts.sort_unstable();
        starts.dedup();
        let reach = u32::try_from(self.trimmed_lines.len() + EXTRA_LINES - 1).ok()?;
        let window_first = starts.first()?.as_u32().saturating_sub(reach).max(1);
        let window_last = starts
            .last()?
            .as_u32()
            .saturating_add(reach)
            .min(layout.line_count());
        let window = LineRange::new(
            LineNumber::new(window_first)?,
            LineNumber::new(window_last)?,
        )?;
        let location = layout.location_containing(window, longest)?;
        Some(ClosestWindow { starts, location })
    }

    /// The last step to the closest lines, from `text`, the lines at the location of
    /// `window`, which the second step gave, read back. Each run tried and the sought text
    /// are taken without surrounding whitespace on each line and joined by newlines, and the
    /// run is scored by F2 on the characters they share in order: the share of the sought
    /// text's characters, recall, weighs four times the share of the run's, precision. A run
    /// must start and end on a line with text. The best F2 to three decimals wins; of those
    /// as good, a run of as many lines as the sought text, then one whose count is nearest
    /// it, then the first tried, by start line, by length, a run starting at its line before
    /// one ending there. `None` when the closest lines share fewer than half of the sought
    /// text's characters, or when `text` does not hold the window's lines. An empty
    /// `section_lines` allows every run; otherwise a run is scored only when its first and
    /// last lines are in one of them.
    #[must_use]
    pub fn closest_lines(
        &self,
        window: &ClosestWindow,
        text: &str,
        section_lines: &[LineRange],
    ) -> Option<LineRange> {
        self.anchors[0].as_ref()?;
        let range = window.location.line_range();
        let first = range.start().as_u32();
        let last = range.end().as_u32();
        let body = text.strip_suffix('\n').unwrap_or(text);
        let trimmed_lines: Vec<&str> = body.split('\n').map(str::trim).collect();
        if u32::try_from(trimmed_lines.len()).ok() != Some(range.line_count()) {
            return None;
        }
        let sought_line_count = self.trimmed_lines.len();
        let is_in_one_section = |run_lines: LineRange| {
            section_lines.is_empty()
                || section_lines
                    .iter()
                    .any(|section| section.contains_range(run_lines))
        };
        let mut scorer = RunScorer::new(&self.trimmed_lines);
        for (start_index, &start) in window.starts.iter().enumerate() {
            let start_u32 = start.as_u32();
            for len in 1..=sought_line_count + EXTRA_LINES {
                let extra_lines = u32::try_from(len - 1).ok()?;
                let ends_at_start = start_u32
                    .checked_sub(extra_lines)
                    .filter(|_| extra_lines > 0)
                    .and_then(LineNumber::new);
                for (is_pair_b, run_first) in
                    [Some((false, start)), ends_at_start.map(|l| (true, l))]
                        .into_iter()
                        .flatten()
                {
                    // `window.starts` is strictly increasing: Pair A `(start, start + extra)`
                    // never duplicates an earlier pair, and Pair B `(run_first, start)`
                    // duplicates an earlier Pair A if and only if `run_first` appeared earlier
                    // in `window.starts[..start_index]`.
                    if is_pair_b && window.starts[..start_index].contains(&run_first) {
                        continue;
                    }
                    let Some(run_last) = run_first
                        .as_u32()
                        .checked_add(extra_lines)
                        .and_then(LineNumber::new)
                    else {
                        continue;
                    };
                    if run_first.as_u32() < first || run_last.as_u32() > last {
                        continue;
                    }
                    let Some(run_lines) = LineRange::new(run_first, run_last) else {
                        continue;
                    };
                    if !is_in_one_section(run_lines) {
                        continue;
                    }
                    let Some(run) = trimmed_lines.get(
                        (run_first.as_u32() - first) as usize
                            ..=(run_last.as_u32() - first) as usize,
                    ) else {
                        continue;
                    };
                    if run.first().is_none_or(|trimmed| trimmed.is_empty())
                        || run.last().is_none_or(|trimmed| trimmed.is_empty())
                    {
                        continue;
                    }
                    scorer.score(run_lines, run);
                }
            }
        }
        scorer.best.map(|best| best.lines)
    }
}

/// Reusable state for scoring candidate line runs inside [`ClosestLinesFinder::closest_lines`].
struct RunScorer {
    sought_line_count: usize,
    fuzzy: FuzzyIndex,
    scratch: FuzzyScratch,
    joined: String,
    best: Option<ScoredLines>,
}

impl RunScorer {
    fn new(trimmed_lines: &[&str]) -> Self {
        let sought_text = trimmed_lines.join("\n");
        let fuzzy = FuzzyIndex::new(&sought_text);
        let scratch = fuzzy.scratch();
        Self {
            sought_line_count: trimmed_lines.len(),
            fuzzy,
            scratch,
            joined: String::new(),
            best: None,
        }
    }

    /// Scores one candidate run of trimmed lines against the sought text, pruning early with
    /// character multiset upper bounds before running the full subsequence matcher.
    fn score(&mut self, run_lines: LineRange, run: &[&str]) {
        let len = run.len();
        self.joined.clear();
        for (index, trimmed) in run.iter().enumerate() {
            if index > 0 {
                self.joined.push('\n');
            }
            self.joined.push_str(trimmed);
        }
        let sought_chars = self.fuzzy.char_count();
        let prepared = self.fuzzy.prepare(&mut self.scratch, &self.joined);
        let max_shared = prepared.max_shared_chars();
        let run_chars = prepared.candidate_char_count();
        if 2 * max_shared < sought_chars {
            return;
        }
        if let Some(current_best) = self.best {
            let max_rank = Self::rank(
                Self::f2_thousandths(max_shared, sought_chars, run_chars),
                len,
                self.sought_line_count,
            );
            if max_rank <= current_best.rank {
                return;
            }
        }
        let shared = prepared.shared_chars();
        if 2 * shared < sought_chars {
            return;
        }
        let rank = Self::rank(
            Self::f2_thousandths(shared, sought_chars, run_chars),
            len,
            self.sought_line_count,
        );
        if self.best.is_none_or(|current| rank > current.rank) {
            self.best = Some(ScoredLines {
                lines: run_lines,
                rank,
            });
        }
    }

    fn rank(score: u64, len: usize, sought_line_count: usize) -> (u64, bool, Reverse<usize>) {
        (
            score,
            len == sought_line_count,
            Reverse(len.abs_diff(sought_line_count)),
        )
    }

    /// F2 in thousandths, rounded half to even: five times the characters shared over four
    /// times the sought text's characters and the run's, the same as `5PR / (4P + R)` with
    /// precision `P` and recall `R`.
    fn f2_thousandths(shared: usize, sought_len: usize, run_len: usize) -> u64 {
        let to_u64 = |value: usize| value as u64;
        let numerator = to_u64(shared).saturating_mul(5000);
        let denominator = to_u64(sought_len)
            .saturating_mul(4)
            .saturating_add(to_u64(run_len))
            .max(1);
        let quotient = numerator / denominator;
        let twice_remainder = 2 * (numerator % denominator);
        if twice_remainder > denominator || (twice_remainder == denominator && quotient % 2 == 1) {
            quotient + 1
        } else {
            quotient
        }
    }
}

/// One slot per anchor in longest-first order. A miss leaves its slot vacant.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AnchorCandidates {
    best: [Option<AnchorCandidate>; ANCHOR_COUNT],
}

impl AnchorCandidates {
    /// Keeps the highest score for each anchor, preferring the earliest file offset on ties.
    pub fn merge(&mut self, other: Self) {
        for (best, candidate) in self.best.iter_mut().zip(other.best) {
            if let Some(candidate) = candidate
                && best.is_none_or(|current| candidate.rank() > current.rank())
            {
                *best = Some(candidate);
            }
        }
    }
}

/// Where a candidate line starts and how many characters it shares with its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AnchorCandidate {
    /// Where the line starts in the file.
    offset: ByteOffset,
    /// How many characters the line and the anchor share in order.
    shared: usize,
}

impl AnchorCandidate {
    fn rank(self) -> (usize, Reverse<ByteOffset>) {
        (self.shared, Reverse(self.offset))
    }
}

/// The lines read to find the closest lines in, and the lines a run tried starts or ends at:
/// what the second step to the closest lines gives and the last step takes.
#[derive(Debug, Clone)]
pub struct ClosestWindow {
    /// The lines each anchor is most like, and the line before each by as many lines as the
    /// anchor is into the sought text, in order, each once.
    starts: Vec<LineNumber>,
    /// Where to read the lines around them.
    location: ReadLocation,
}

impl ClosestWindow {
    /// Where to read the lines the last step takes.
    #[must_use]
    pub fn location(&self) -> &ReadLocation {
        &self.location
    }
}

/// A run of lines tried for the closest lines, with how it ranks.
#[derive(Debug, Clone, Copy)]
struct ScoredLines {
    lines: LineRange,
    rank: (u64, bool, Reverse<usize>),
}

#[cfg(test)]
mod tests {
    use crate::base::byte::ByteOffset;

    use super::{AnchorCandidate, AnchorCandidates, ClosestLinesFinder};

    fn anchor_indexes(finder: &ClosestLinesFinder<'_>) -> [Option<usize>; 3] {
        finder
            .anchors
            .each_ref()
            .map(|anchor| anchor.as_ref().map(|a| a.line_index))
    }

    #[test]
    fn longest_anchors_count_characters_and_break_ties_by_original_line() {
        let finder = ClosestLinesFinder::new("€—\n ab \n   \ncd\nlonger\nef\n");
        assert_eq!(anchor_indexes(&finder), [Some(4), Some(0), Some(1)]);
        assert_eq!(
            anchor_indexes(&ClosestLinesFinder::new(" \na\n ")),
            [Some(1), None, None]
        );
        assert_eq!(anchor_indexes(&ClosestLinesFinder::new("\n \n")), [None; 3]);
    }

    #[test]
    fn crlf_boundary_endings_do_not_create_empty_edge_lines() {
        let finder = ClosestLinesFinder::new("\r\nalpha\r\nbeta\r\n");
        assert_eq!(finder.trimmed_lines, ["alpha", "beta"]);
        assert_eq!(anchor_indexes(&finder), [Some(0), Some(1), None]);
    }

    #[test]
    fn merging_is_independent_of_chunk_order_and_keeps_anchor_slots() {
        let hit = |offset, shared| {
            Some(AnchorCandidate {
                offset: ByteOffset::new(offset),
                shared,
            })
        };
        let first = AnchorCandidates {
            best: [hit(2, 4), None, hit(5, 2)],
        };
        let last = AnchorCandidates {
            best: [hit(12, 4), hit(14, 3), hit(15, 3)],
        };
        for (mut best, other) in [(first, last), (last, first)] {
            best.merge(other);
            assert_eq!(best.best, [hit(2, 4), hit(14, 3), hit(15, 3)]);
        }
    }
}
