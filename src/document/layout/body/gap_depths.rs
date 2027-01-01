// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cutting a body's pieces into blocks from their gap depth scores: topic cuts, linear-time
//! splitting of oversized blocks via a max Cartesian tree (with linear scan for short blocks),
//! and merging of undersized blocks.

use std::collections::VecDeque;
use std::ops::Range;

use super::body_piece::{BodyPiece, GapKind};
use super::{BLOCK_MERGE_THRESHOLD_BYTES, BLOCK_SPLIT_THRESHOLD_BYTES, WHOLE_BODY_MAX_LEN};

/// The depth score from which a gap is a change of topic: 0.2, the same for every document.
const TOPIC_DEPTH_MIN: f32 = 0.2;

/// Piece count above which an oversized (> 8000 B) block builds a max Cartesian tree instead of
/// scanning gaps linearly. Short blocks pay zero tree allocation.
const CARTESIAN_TREE_MIN_PIECES: usize = 32;

/// The depth score of each gap between consecutive pieces of a body, the gap after piece `i` at
/// index `i`.
#[derive(Debug, Clone, PartialEq)]
pub struct GapDepths {
    depths: Vec<f32>,
}

impl GapDepths {
    /// Computes the depth score of each gap of `pieces`: how far its similarity is below the
    /// peak on its left plus how far below the peak on its right. The peak on a side is where
    /// similarities stop rising as they are walked away from the gap within the body; a gap
    /// without a similarity counts as 0.
    #[must_use]
    pub fn from_pieces(pieces: &[BodyPiece]) -> Self {
        let gap_count = pieces.len().saturating_sub(1);
        let mut depths = Vec::with_capacity(gap_count);
        let mut before: Option<(f32, f32)> = None;
        for piece in pieces.iter().take(gap_count) {
            let similarity = piece.similarity().unwrap_or(0.0);
            let peak = match before {
                Some((previous, peak)) if previous >= similarity => peak,
                Some(_) | None => similarity,
            };
            depths.push(peak - similarity);
            before = Some((similarity, peak));
        }
        let mut after: Option<(f32, f32)> = None;
        for (piece, slot) in pieces.iter().take(gap_count).zip(depths.iter_mut()).rev() {
            let similarity = piece.similarity().unwrap_or(0.0);
            let peak = match after {
                Some((next, peak)) if next >= similarity => peak,
                Some(_) | None => similarity,
            };
            *slot += peak - similarity;
            after = Some((similarity, peak));
        }
        Self { depths }
    }

    /// Cuts `pieces` into block ranges by index. A body of at most 2000 bytes is one block. A
    /// bigger one is cut in three steps: topic cuts at each gap with depth >= 0.2 and not
    /// [`GapKind::SuppressTopicCut`]; oversized (> 8000 B) blocks split at their deepest gap
    /// (leftmost on a tie) until none with more than one piece exceeds 8000 B; undersized
    /// (< 500 B) blocks merged across the shallower gap when a neighbour fits within 8000 B.
    #[must_use]
    pub fn cut(pieces: &[BodyPiece]) -> Vec<Range<usize>> {
        if pieces.is_empty() {
            return Vec::new();
        }
        let whole = 0..pieces.len();
        if BodyPiece::span_bytes(pieces, whole.clone()) <= WHOLE_BODY_MAX_LEN {
            return vec![whole];
        }
        Self::from_pieces(pieces).cut_blocks(pieces)
    }

    /// The first (leftmost) of the deepest gaps among `gaps`.
    pub fn deepest(depths: &[f32], gaps: Range<usize>) -> Option<usize> {
        let mut deepest: Option<(usize, f32)> = None;
        for gap in gaps {
            let Some(&depth) = depths.get(gap) else {
                continue;
            };
            if deepest.is_none_or(|(_, best)| depth > best) {
                deepest = Some((gap, depth));
            }
        }
        deepest.map(|(gap, _)| gap)
    }

    /// Runs topic cut, oversized split, and undersized merge using these precomputed depths.
    #[must_use]
    fn cut_blocks(&self, pieces: &[BodyPiece]) -> Vec<Range<usize>> {
        let mut topics = Vec::new();
        let mut start = 0;
        for (gap, (piece, &depth)) in pieces.iter().zip(&self.depths).enumerate() {
            if depth >= TOPIC_DEPTH_MIN && piece.gap() != GapKind::SuppressTopicCut {
                let next_start = gap + 1;
                topics.push(start..next_start);
                start = next_start;
            }
        }
        topics.push(start..pieces.len());
        let split = self.split_large(pieces, &topics);
        self.merge_small(pieces, split)
    }

    /// Splits each block over 8000 bytes at its deepest gap (leftmost on a tie), and each part
    /// in turn, until no block of more than one piece exceeds 8000 bytes. Short blocks do not
    /// allocate a tree; long blocks build a max Cartesian tree in O(K) so equal depths stay
    /// linear instead of degrading to Theta(K^2).
    fn split_large(&self, pieces: &[BodyPiece], blocks: &[Range<usize>]) -> Vec<Range<usize>> {
        let mut split = Vec::with_capacity(blocks.len());
        let mut linear_stack = Vec::new();
        let mut tree = MaxGapTree::new();
        let mut spine = Vec::new();
        let mut tree_stack = Vec::new();
        for block in blocks {
            if block.len() < 2
                || BodyPiece::span_bytes(pieces, block.clone()) <= BLOCK_SPLIT_THRESHOLD_BYTES
            {
                split.push(block.clone());
                continue;
            }
            if block.len() <= CARTESIAN_TREE_MIN_PIECES || u32::try_from(block.len()).is_err() {
                Self::split_block_linear(
                    pieces,
                    &self.depths,
                    block.clone(),
                    &mut linear_stack,
                    &mut split,
                );
                continue;
            }
            let local_depths = self
                .depths
                .get(block.start..block.end - 1)
                .unwrap_or_default();
            let _ = tree.build(local_depths, &mut spine);
            let _ = tree.split_block(pieces, block.clone(), &mut tree_stack, &mut split);
        }
        split
    }

    /// Linear-scan split for short oversized blocks (at most [`CARTESIAN_TREE_MIN_PIECES`]
    /// pieces), avoiding tree allocation.
    fn split_block_linear(
        pieces: &[BodyPiece],
        depths: &[f32],
        block: Range<usize>,
        stack: &mut Vec<Range<usize>>,
        out: &mut Vec<Range<usize>>,
    ) {
        stack.clear();
        stack.push(block);
        while let Some(range) = stack.pop() {
            if range.len() < 2
                || BodyPiece::span_bytes(pieces, range.clone()) <= BLOCK_SPLIT_THRESHOLD_BYTES
            {
                out.push(range);
                continue;
            }
            let Some(gap) = Self::deepest(depths, range.start..range.end - 1) else {
                out.push(range);
                continue;
            };
            let next_start = gap + 1;
            stack.push(next_start..range.end);
            stack.push(range.start..next_start);
        }
    }

    /// Merges each block under 500 bytes into a neighbour: the one across the gap with the
    /// smaller depth score, the left one on a tie, leaving out a neighbour the merge would take
    /// over 8000 bytes; a block with neither, or the only block, stays.
    fn merge_small(&self, pieces: &[BodyPiece], blocks: Vec<Range<usize>>) -> Vec<Range<usize>> {
        let mut settled: Vec<Range<usize>> = Vec::with_capacity(blocks.len());
        let mut rest: VecDeque<Range<usize>> = blocks.into();
        let Some(mut current) = rest.pop_front() else {
            return settled;
        };
        loop {
            let is_alone = settled.is_empty() && rest.is_empty();
            if !is_alone
                && BodyPiece::span_bytes(pieces, current.clone()) < BLOCK_MERGE_THRESHOLD_BYTES
            {
                let left = settled
                    .last()
                    .filter(|before| {
                        BodyPiece::span_bytes(pieces, before.start..current.end)
                            <= BLOCK_SPLIT_THRESHOLD_BYTES
                    })
                    .and_then(|before| self.depths.get(before.end - 1));
                let right = rest
                    .front()
                    .filter(|after| {
                        BodyPiece::span_bytes(pieces, current.start..after.end)
                            <= BLOCK_SPLIT_THRESHOLD_BYTES
                    })
                    .and_then(|_| self.depths.get(current.end - 1));
                match (left, right) {
                    (Some(&left_depth), Some(&right_depth)) if right_depth < left_depth => {
                        if let Some(after) = rest.pop_front() {
                            current = current.start..after.end;
                            continue;
                        }
                    }
                    (None, Some(_)) => {
                        if let Some(after) = rest.pop_front() {
                            current = current.start..after.end;
                            continue;
                        }
                    }
                    (Some(_), Some(_) | None) => {
                        if let Some(before) = settled.pop() {
                            current = before.start..current.end;
                            continue;
                        }
                    }
                    (None, None) => {}
                }
            }
            settled.push(current);
            let Some(next) = rest.pop_front() else {
                break;
            };
            current = next;
        }
        settled
    }
}

/// Children of one node in a [`MaxGapTree`]; [`MaxGapTree::NONE`] marks an absent child.
#[derive(Debug, Clone, Copy)]
struct GapNode {
    left: u32,
    right: u32,
}

/// One pending sub-block on the explicit traversal stack of [`MaxGapTree::split_block`], using
/// local piece offsets relative to the block being split.
#[derive(Debug, Clone, Copy)]
struct TreeWork {
    start: u32,
    end: u32,
    node: u32,
}

/// Stack operation counts from building and traversing a [`MaxGapTree`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TreeCounts {
    pushes: usize,
    pops: usize,
    visits: usize,
    max_stack: usize,
}

/// Max Cartesian tree over one oversized block's gaps.
///
/// Monotone-stack construction pops only on strictly greater depth (`depth > top`), so every
/// subtree's root is the leftmost gap achieving the maximum depth in that subtree's interval.
struct MaxGapTree {
    nodes: Vec<GapNode>,
    root: u32,
}

impl MaxGapTree {
    const NONE: u32 = u32::MAX;

    fn new() -> Self {
        Self {
            nodes: Vec::new(),
            root: Self::NONE,
        }
    }

    /// Builds the max Cartesian tree over `depths` using an explicit monotone stack. Every gap
    /// enters and leaves `spine` at most once (total O(K) time and O(K) auxiliary space).
    fn build(&mut self, depths: &[f32], spine: &mut Vec<u32>) -> TreeCounts {
        self.nodes.clear();
        self.root = Self::NONE;
        spine.clear();
        let mut counts = TreeCounts::default();
        if depths.is_empty() {
            return counts;
        }
        self.nodes.reserve(depths.len());
        for (index, &depth) in depths.iter().enumerate() {
            let Ok(current) = u32::try_from(index) else {
                break;
            };
            let mut last_popped = Self::NONE;
            while let Some(&top) = spine.last() {
                // Pop strictly greater only so equal depths keep the leftmost index above.
                if depths
                    .get(top as usize)
                    .is_some_and(|&top_depth| depth > top_depth)
                {
                    spine.pop();
                    counts.pops += 1;
                    last_popped = top;
                } else {
                    break;
                }
            }
            self.nodes.push(GapNode {
                left: last_popped,
                right: Self::NONE,
            });
            if let Some(&parent) = spine.last() {
                if let Some(parent_node) = self.nodes.get_mut(parent as usize) {
                    parent_node.right = current;
                }
            } else {
                self.root = current;
            }
            spine.push(current);
            counts.pushes += 1;
            counts.max_stack = counts.max_stack.max(spine.len());
        }
        counts
    }

    /// Traverses the built tree with an explicit stack, emitting left-to-right ranges once a
    /// sub-block fits within [`BLOCK_SPLIT_THRESHOLD_BYTES`] or is a single piece.
    fn split_block(
        &self,
        pieces: &[BodyPiece],
        block: Range<usize>,
        stack: &mut Vec<TreeWork>,
        out: &mut Vec<Range<usize>>,
    ) -> TreeCounts {
        stack.clear();
        let mut counts = TreeCounts::default();
        let Ok(piece_count) = u32::try_from(block.len()) else {
            out.push(block);
            return counts;
        };
        let base = block.start;
        let mut current = TreeWork {
            start: 0,
            end: piece_count,
            node: self.root,
        };
        loop {
            let global_start = base + current.start as usize;
            let global_end = base + current.end as usize;
            if current.end - current.start < 2
                || current.node == Self::NONE
                || BodyPiece::span_bytes(pieces, global_start..global_end)
                    <= BLOCK_SPLIT_THRESHOLD_BYTES
            {
                out.push(global_start..global_end);
                let Some(next) = stack.pop() else {
                    break;
                };
                counts.pops += 1;
                current = next;
                continue;
            }
            let gap = current.node;
            let Some(&node) = self.nodes.get(gap as usize) else {
                out.push(global_start..global_end);
                let Some(next) = stack.pop() else {
                    break;
                };
                counts.pops += 1;
                current = next;
                continue;
            };
            counts.visits += 1;
            stack.push(TreeWork {
                start: gap + 1,
                end: current.end,
                node: node.right,
            });
            counts.pushes += 1;
            counts.max_stack = counts.max_stack.max(stack.len());
            current = TreeWork {
                start: current.start,
                end: gap + 1,
                node: node.left,
            };
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::layout::body::BLOCK_SPLIT_THRESHOLD_BYTES;
    use crate::document::layout::body::body_piece::{BodyPiece, GapKind};
    use crate::document::layout::lines::{LineNumber, LineRange};

    use super::{CARTESIAN_TREE_MIN_PIECES, GapDepths, MaxGapTree};

    fn make_pieces(sizes: &[u64], similarities: &[f32], suppress_all: bool) -> Vec<BodyPiece> {
        let mut pieces = Vec::with_capacity(sizes.len());
        let mut offset = 0u64;
        let mut line = 1u32;
        for (index, &len) in sizes.iter().enumerate() {
            let lines = LineRange::from(LineNumber::new(line).unwrap());
            let bytes =
                ByteRange::new(ByteOffset::new(offset), ByteOffset::new(offset + len)).unwrap();
            let mut piece = BodyPiece::new(lines, bytes);
            if suppress_all {
                piece.set_gap(GapKind::SuppressTopicCut);
            }
            if let Some(&sim) = similarities.get(index) {
                piece.set_similarity(sim);
            }
            pieces.push(piece);
            offset += len + 1;
            line += 2;
        }
        pieces
    }

    fn split_by_linear_reference(pieces: &[BodyPiece], depths: &[f32]) -> Vec<Range<usize>> {
        let mut stack = Vec::new();
        let mut out = Vec::new();
        GapDepths::split_block_linear(pieces, depths, 0..pieces.len(), &mut stack, &mut out);
        out
    }

    #[test]
    fn cartesian_tree_matches_linear_split_on_equal_increasing_decreasing_and_ties() {
        let patterns: [(&str, Vec<f32>); 5] = [
            ("equal_zero", vec![0.0; 120]),
            ("equal_half", vec![0.5; 120]),
            (
                "strictly_increasing",
                (0u16..120).map(|i| f32::from(i) * 0.01).collect(),
            ),
            (
                "strictly_decreasing",
                (0u16..120).rev().map(|i| f32::from(i) * 0.01).collect(),
            ),
            (
                "peaks_valleys_and_ties",
                (0..120)
                    .map(|i| match i % 7 {
                        0 | 3 => 0.5,
                        1 | 5 => 0.2,
                        2 | 4 => 0.8,
                        _ => 0.0,
                    })
                    .collect(),
            ),
        ];

        for (label, depths) in patterns {
            let piece_count = depths.len() + 1;
            let sizes: Vec<u64> = (0..piece_count)
                .map(|i| match i % 5 {
                    0 => 400,
                    1 => 1200,
                    2 => 2500,
                    3 => 4100,
                    _ => 700,
                })
                .collect();
            let pieces = make_pieces(&sizes, &vec![0.5; depths.len()], true);
            let expected = split_by_linear_reference(&pieces, &depths);

            let mut tree = MaxGapTree::new();
            let mut spine = Vec::new();
            let build_counts = tree.build(&depths, &mut spine);
            let mut work_stack = Vec::new();
            let mut actual = Vec::new();
            let split_counts =
                tree.split_block(&pieces, 0..pieces.len(), &mut work_stack, &mut actual);

            assert_eq!(actual, expected, "pattern {label}");
            // Every gap enters the monotone stack exactly once and leaves at most once.
            assert_eq!(build_counts.pushes, depths.len(), "pattern {label}");
            assert!(build_counts.pops <= depths.len(), "pattern {label}");
            assert!(build_counts.max_stack <= depths.len(), "pattern {label}");
            assert!(split_counts.visits <= depths.len(), "pattern {label}");
            assert!(split_counts.max_stack <= depths.len(), "pattern {label}");
            assert_eq!(tree.nodes.len(), depths.len(), "pattern {label}");
        }
    }

    #[test]
    fn threshold_boundary_around_cartesian_min_pieces_matches_reference() {
        for count in [
            CARTESIAN_TREE_MIN_PIECES - 1,
            CARTESIAN_TREE_MIN_PIECES,
            CARTESIAN_TREE_MIN_PIECES + 1,
            CARTESIAN_TREE_MIN_PIECES + 2,
        ] {
            let sizes = vec![600u64; count];
            let sims = vec![0.5f32; count - 1];
            let pieces = make_pieces(&sizes, &sims, true);
            let depths = GapDepths::from_pieces(&pieces);
            assert!(BodyPiece::span_bytes(&pieces, 0..count) > BLOCK_SPLIT_THRESHOLD_BYTES);
            let whole = 0..count;
            let split = depths.split_large(&pieces, &[whole]);
            let expected = split_by_linear_reference(&pieces, &depths.depths);
            assert_eq!(split, expected, "count={count}");
        }
    }

    #[test]
    fn equal_depth_large_block_runs_in_linear_stack_operations() {
        let count = 2000;
        let sizes = vec![100u64; count];
        let depths = vec![0.5f32; count - 1];
        let pieces = make_pieces(&sizes, &vec![0.5; count - 1], true);

        let mut tree = MaxGapTree::new();
        let mut spine = Vec::new();
        let build = tree.build(&depths, &mut spine);
        let mut stack = Vec::new();
        let mut out = Vec::new();
        let split = tree.split_block(&pieces, 0..count, &mut stack, &mut out);

        // Equal depths keep leftmost root -> 0 pops during build, max traversal stack == 1.
        assert_eq!(build.pushes, count - 1);
        assert_eq!(build.pops, 0);
        assert_eq!(split.max_stack, 1);
        assert!(split.visits < count);
        assert_eq!(out, split_by_linear_reference(&pieces, &depths));
    }

    /// A small generator of pseudo-random numbers, the same sequence for the same seed.
    struct XorShift64(u64);

    impl XorShift64 {
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, count: u64) -> u64 {
            self.next() % count
        }
    }

    /// A body of pieces drawn from `seed`, a blank line between each two: sizes on both sides
    /// of 500, 2000 and 8000 bytes, similarities from a few values, and both gap shapes.
    fn random_body(seed: u64, max_pieces: u64) -> Vec<BodyPiece> {
        const SIMILARITIES: [f32; 6] = [0.0, 0.1, 0.3, 0.6, 0.9, 1.0];
        let mut draws = XorShift64(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let count = 1 + draws.below(max_pieces);
        let mut body = Vec::new();
        let mut offset = 0;
        let mut line = 1;
        for index in 0..count {
            let byte_len = match draws.below(4) {
                0 => 20 + draws.below(480),
                1 => 500 + draws.below(1500),
                2 => 2000 + draws.below(3000),
                _ => 5000 + draws.below(4000),
            };
            let line_count = 1 + u32::try_from(draws.below(5)).unwrap();
            let similarity = SIMILARITIES[usize::try_from(draws.below(6)).unwrap()];
            let gap = if draws.below(4) == 0 {
                GapKind::SuppressTopicCut
            } else {
                GapKind::Ordinary
            };
            let line_range = LineRange::new(
                LineNumber::new(line).unwrap(),
                LineNumber::new(line + line_count - 1).unwrap(),
            )
            .unwrap();
            let byte_range =
                ByteRange::new(ByteOffset::new(offset), ByteOffset::new(offset + byte_len))
                    .unwrap();
            let mut piece = BodyPiece::new(line_range, byte_range);
            piece.set_gap(gap);
            if index + 1 < count {
                piece.set_similarity(similarity);
            }
            body.push(piece);
            offset += byte_len + 1;
            line += line_count + 1;
        }
        body
    }

    fn reference_bytes(body: &[BodyPiece], range: Range<usize>) -> u64 {
        let pieces = &body[range];
        pieces
            .iter()
            .map(|piece| piece.end() - piece.start())
            .sum::<u64>()
            + (pieces.len() - 1) as u64
    }

    fn cut_by_rescanning(body: &[BodyPiece]) -> Vec<Range<usize>> {
        if body.is_empty() {
            return Vec::new();
        }
        let whole = 0..body.len();
        if reference_bytes(body, whole.clone()) <= 2000 {
            return vec![whole];
        }
        let depths = GapDepths::from_pieces(body);
        let depths = &depths.depths;
        let mut start = 0;
        let mut blocks = Vec::new();
        for (gap, piece) in body.iter().enumerate() {
            let Some(&depth) = depths.get(gap) else {
                break;
            };
            if depth >= 0.2 && piece.gap() != GapKind::SuppressTopicCut {
                let next_start = gap + 1;
                blocks.push(start..next_start);
                start = next_start;
            }
        }
        blocks.push(start..body.len());
        split_until_stable(body, depths, blocks)
    }

    fn split_until_stable(
        body: &[BodyPiece],
        depths: &[f32],
        mut blocks: Vec<Range<usize>>,
    ) -> Vec<Range<usize>> {
        loop {
            let mut changed = false;
            let mut next = Vec::with_capacity(blocks.len());
            for range in blocks {
                if range.len() >= 2
                    && reference_bytes(body, range.clone()) > 8000
                    && let Some(gap) = GapDepths::deepest(depths, range.start..range.end - 1)
                {
                    let next_start = gap + 1;
                    next.push(range.start..next_start);
                    next.push(next_start..range.end);
                    changed = true;
                    continue;
                }
                next.push(range);
            }
            blocks = next;
            if !changed {
                break;
            }
        }
        merge_until_stable(body, depths, blocks)
    }

    fn merge_until_stable(
        body: &[BodyPiece],
        depths: &[f32],
        mut blocks: Vec<Range<usize>>,
    ) -> Vec<Range<usize>> {
        loop {
            let mut changed = false;
            let mut index = 0;
            while index < blocks.len() {
                let Some(current) = blocks.get(index).cloned() else {
                    break;
                };
                if blocks.len() == 1 || reference_bytes(body, current.clone()) >= 500 {
                    index += 1;
                    continue;
                }
                let left = index.checked_sub(1).and_then(|previous| {
                    let before = blocks.get(previous).cloned()?;
                    if reference_bytes(body, before.start..current.end) > 8000 {
                        return None;
                    }
                    before
                        .end
                        .checked_sub(1)
                        .and_then(|gap| depths.get(gap).copied())
                });
                let right = blocks.get(index + 1).cloned().and_then(|after| {
                    if reference_bytes(body, current.start..after.end) > 8000 {
                        return None;
                    }
                    current
                        .end
                        .checked_sub(1)
                        .and_then(|gap| depths.get(gap).copied())
                });
                let merges_right = match (left, right) {
                    (Some(left_depth), Some(right_depth)) => right_depth < left_depth,
                    (Some(_), None) => false,
                    (None, Some(_)) => true,
                    (None, None) => {
                        index += 1;
                        continue;
                    }
                };
                if merges_right {
                    let after = blocks.remove(index + 1);
                    if let Some(slot) = blocks.get_mut(index) {
                        *slot = current.start..after.end;
                    }
                    changed = true;
                    continue;
                }
                let Some(previous) = index.checked_sub(1) else {
                    index += 1;
                    continue;
                };
                let before = blocks.remove(previous);
                if let Some(slot) = blocks.get_mut(previous) {
                    *slot = before.start..current.end;
                }
                index = previous;
                changed = true;
            }
            if !changed {
                break;
            }
        }
        blocks
    }

    #[test]
    fn cut_makes_the_cuts_of_rescanning_until_nothing_changes() {
        for seed in 1..=500 {
            let body = random_body(seed, 40);
            assert_eq!(
                GapDepths::cut(&body),
                cut_by_rescanning(&body),
                "seed {seed}"
            );
        }
        // Larger bodies (up to 120 pieces) exercising the max Cartesian tree path end to end.
        for seed in 501..=700 {
            let body = random_body(seed, 120);
            assert_eq!(
                GapDepths::cut(&body),
                cut_by_rescanning(&body),
                "seed {seed}"
            );
        }
    }
}
