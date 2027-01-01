// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Comparing a piece of text with candidates by the characters they share in order, the way
//! Python's `difflib.SequenceMatcher` with `autojunk=False` finds its matching blocks.

use std::mem;

/// Sentinel meaning a character does not occur in the indexed text.
const MISSING_KEY: u32 = u32::MAX;

/// An immutable character index of one piece of text, shareable across threads: compares the
/// text against candidates one by one using a caller-supplied [`FuzzyScratch`], counting how
/// many characters a candidate shares with it in order (the sum of the matching blocks
/// `difflib` gives with the text as its first sequence and the candidate as its second).
/// Characters are Unicode scalar values, as Python counts them.
#[derive(Debug, Clone)]
pub struct FuzzyIndex {
    /// Direct key index for ASCII bytes, or [`MISSING_KEY`] when absent.
    ascii_keys: [u32; 128],
    /// Each character of the text once, in ascending order.
    keys: Vec<char>,
    /// Where the positions of each key start in `positions`, with the end of the last one
    /// after them.
    starts: Vec<usize>,
    /// The positions in the text of each key's character, key by key, ascending within one.
    /// Its length equals the character count of the indexed text.
    positions: Vec<usize>,
}

impl FuzzyIndex {
    /// Builds the character index of `text`.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let mut sorted: Vec<(char, usize)> = text
            .chars()
            .enumerate()
            .map(|(position, c)| (c, position))
            .collect();
        sorted.sort_unstable();
        let mut ascii_keys = [MISSING_KEY; 128];
        let mut keys = Vec::new();
        let mut starts = Vec::new();
        let mut positions = Vec::with_capacity(sorted.len());
        for (c, position) in sorted {
            if keys.last() != Some(&c) {
                let key_index = keys.len();
                if c.is_ascii()
                    && let Ok(key) = u32::try_from(key_index)
                {
                    ascii_keys[c as usize] = key;
                }
                keys.push(c);
                starts.push(positions.len());
            }
            positions.push(position);
        }
        starts.push(positions.len());
        Self {
            ascii_keys,
            keys,
            starts,
            positions,
        }
    }

    /// The number of characters of the indexed text.
    #[must_use]
    pub fn char_count(&self) -> usize {
        self.positions.len()
    }

    /// Allocates a [`FuzzyScratch`] sized for this index.
    #[must_use]
    pub fn scratch(&self) -> FuzzyScratch {
        let mut scratch = FuzzyScratch::default();
        scratch.ensure_for(self);
        scratch
    }

    /// Bounds how many characters `candidate` can share with the indexed text in order and
    /// counts `candidate`'s characters in one pass, without copying `candidate` into a buffer.
    /// Call [`FuzzyCandidate::shared_chars`] on the returned handle only when the bound
    /// passes pruning.
    #[must_use]
    pub fn prepare<'i, 's, 'c>(
        &'i self,
        scratch: &'s mut FuzzyScratch,
        candidate: &'c str,
    ) -> FuzzyCandidate<'i, 's, 'c> {
        scratch.ensure_counts(self.keys.len());
        let mut candidate_char_count = 0;
        let mut max_shared_chars = 0;
        for c in candidate.chars() {
            candidate_char_count += 1;
            if let Some(key) = self.key_index(c)
                && let (Some(count), Some(&start), Some(&end)) = (
                    scratch.counts.get_mut(key),
                    self.starts.get(key),
                    self.starts.get(key + 1),
                )
            {
                if *count == 0 {
                    scratch.counts_set.push(key);
                }
                if *count < end - start {
                    max_shared_chars += 1;
                }
                *count += 1;
            }
        }
        for key in scratch.counts_set.drain(..) {
            if let Some(slot) = scratch.counts.get_mut(key) {
                *slot = 0;
            }
        }
        FuzzyCandidate {
            index: self,
            scratch,
            candidate,
            candidate_char_count,
            max_shared_chars,
        }
    }

    /// Looks up `c`'s key index in O(1) for ASCII characters and binary search otherwise.
    #[inline]
    fn key_index(&self, c: char) -> Option<usize> {
        if c.is_ascii() {
            let entry = self.ascii_keys[c as usize];
            return (entry != MISSING_KEY).then_some(entry as usize);
        }
        self.keys.binary_search(&c).ok()
    }
}

/// Reusable mutable working buffers for comparing candidates against one or more
/// [`FuzzyIndex`] instances without reallocating per candidate or per chunk.
#[derive(Debug, Default, Clone)]
pub struct FuzzyScratch {
    /// How many times each key occurs in the candidate currently being bounded.
    counts: Vec<usize>,
    /// Keys whose entry in `counts` was incremented during [`FuzzyIndex::prepare`], to reset.
    counts_set: Vec<usize>,
    /// Each character of an accepted candidate mapped once to its key index or [`MISSING_KEY`].
    candidate_keys: Vec<u32>,
    /// For the candidate character before the current one, the length of the common run that
    /// ends with it and with each position of the text; 0 where none ends.
    previous: Vec<usize>,
    /// The same for the current candidate character.
    current: Vec<usize>,
    /// The positions set in `previous`, to clear.
    previous_set: Vec<usize>,
    /// The positions set in `current`, to clear.
    current_set: Vec<usize>,
    /// The parts of the text and the candidate still to look for a matching block in.
    stack: Vec<SearchRange>,
}

impl FuzzyScratch {
    /// Creates an empty reusable scratch buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensures `counts` has at least `key_count` zeroed slots.
    fn ensure_counts(&mut self, key_count: usize) {
        if self.counts.len() < key_count {
            self.counts.resize(key_count, 0);
        }
    }

    /// Ensures all scratch tables have at least the length needed for `index`.
    fn ensure_for(&mut self, index: &FuzzyIndex) {
        self.ensure_counts(index.keys.len());
        let text_len = index.char_count();
        if self.previous.len() < text_len {
            self.previous.resize(text_len, 0);
        }
        if self.current.len() < text_len {
            self.current.resize(text_len, 0);
        }
    }

    /// Clears every position written into `previous` so the all-zero invariant holds.
    fn clear_previous(&mut self) {
        for position in self.previous_set.drain(..) {
            if let Some(slot) = self.previous.get_mut(position) {
                *slot = 0;
            }
        }
    }
}

/// One candidate prepared against a [`FuzzyIndex`] and [`FuzzyScratch`]. Exposes the cheap
/// character-multiset upper bound and candidate character count before consuming `self` to
/// compute the exact ordered shared character count, enforcing call order at compile time.
#[derive(Debug)]
pub struct FuzzyCandidate<'i, 's, 'c> {
    index: &'i FuzzyIndex,
    scratch: &'s mut FuzzyScratch,
    candidate: &'c str,
    candidate_char_count: usize,
    max_shared_chars: usize,
}

impl FuzzyCandidate<'_, '_, '_> {
    /// The number of Unicode scalar values in this candidate.
    #[must_use]
    pub fn candidate_char_count(&self) -> usize {
        self.candidate_char_count
    }

    /// The upper bound on how many characters this candidate can share with the indexed text
    /// in order: how many of its characters the text has, each counted at most as often as
    /// the text has it.
    #[must_use]
    pub fn max_shared_chars(&self) -> usize {
        self.max_shared_chars
    }

    /// How many characters this candidate shares with the indexed text in order: the sizes
    /// of the matching blocks `difflib` finds, added up. A block is the longest run the two
    /// share in the parts still open, the one that starts first in the text and then first
    /// in the candidate among runs as long; the parts before it and after it are looked in
    /// again.
    #[must_use]
    pub fn shared_chars(self) -> usize {
        let text_len = self.index.char_count();
        if text_len == 0 || self.candidate_char_count == 0 || self.max_shared_chars == 0 {
            return 0;
        }
        self.scratch.ensure_for(self.index);
        self.scratch.candidate_keys.clear();
        self.scratch
            .candidate_keys
            .extend(self.candidate.chars().map(|c| {
                self.index
                    .key_index(c)
                    .and_then(|key| u32::try_from(key).ok())
                    .unwrap_or(MISSING_KEY)
            }));
        self.scratch.stack.clear();
        self.scratch.stack.push(SearchRange {
            text_start: 0,
            text_end: text_len,
            candidate_start: 0,
            candidate_end: self.scratch.candidate_keys.len(),
        });
        let mut total = 0;
        while let Some(range) = self.scratch.stack.pop() {
            let block = longest_block(self.index, self.scratch, range);
            if block.len == 0 {
                continue;
            }
            total += block.len;
            if range.text_start < block.text_start && range.candidate_start < block.candidate_start
            {
                self.scratch.stack.push(SearchRange {
                    text_end: block.text_start,
                    candidate_end: block.candidate_start,
                    ..range
                });
            }
            let text_after = block.text_start + block.len;
            let candidate_after = block.candidate_start + block.len;
            if text_after < range.text_end && candidate_after < range.candidate_end {
                self.scratch.stack.push(SearchRange {
                    text_start: text_after,
                    candidate_start: candidate_after,
                    ..range
                });
            }
        }
        total
    }
}

/// A part of the text and a part of the candidate to look for a matching block in.
#[derive(Debug, Clone, Copy)]
struct SearchRange {
    text_start: usize,
    text_end: usize,
    candidate_start: usize,
    candidate_end: usize,
}

/// A run of characters the text and the candidate share: where it starts in each, and how
/// many characters it has.
#[derive(Debug, Clone, Copy)]
struct MatchingBlock {
    text_start: usize,
    candidate_start: usize,
    len: usize,
}

/// The longest block the text and the candidate share within `range`; one of length 0 at
/// the start of `range` when they share none. Of blocks as long, the one that starts first
/// in the text, then first in the candidate.
fn longest_block(
    index: &FuzzyIndex,
    scratch: &mut FuzzyScratch,
    range: SearchRange,
) -> MatchingBlock {
    let mut best = MatchingBlock {
        text_start: range.text_start,
        candidate_start: range.candidate_start,
        len: 0,
    };
    for at in range.candidate_start..range.candidate_end {
        let Some(&raw_key) = scratch.candidate_keys.get(at) else {
            break;
        };
        let places = if raw_key == MISSING_KEY {
            &[][..]
        } else {
            let key = raw_key as usize;
            index
                .starts
                .get(key)
                .zip(index.starts.get(key + 1))
                .and_then(|(&start, &end)| index.positions.get(start..end))
                .unwrap_or_default()
        };
        let first = places.partition_point(|&position| position < range.text_start);
        let tail = places.get(first..).unwrap_or_default();
        let count = tail.partition_point(|&position| position < range.text_end);
        for &position in tail.get(..count).unwrap_or_default() {
            let before = if position > range.text_start {
                scratch
                    .previous
                    .get(position - 1)
                    .copied()
                    .unwrap_or_default()
            } else {
                0
            };
            let len = before + 1;
            if let Some(slot) = scratch.current.get_mut(position) {
                *slot = len;
                scratch.current_set.push(position);
            }
            let text_start = position + 1 - len;
            let candidate_start = at + 1 - len;
            if len > best.len
                || (len == best.len
                    && (text_start, candidate_start) < (best.text_start, best.candidate_start))
            {
                best = MatchingBlock {
                    text_start,
                    candidate_start,
                    len,
                };
            }
        }
        scratch.clear_previous();
        mem::swap(&mut scratch.previous, &mut scratch.current);
        mem::swap(&mut scratch.previous_set, &mut scratch.current_set);
    }
    scratch.clear_previous();
    best
}

#[cfg(test)]
mod tests {
    use super::{FuzzyIndex, FuzzyScratch};

    fn shared(text: &str, candidate: &str) -> (usize, usize, usize) {
        let index = FuzzyIndex::new(text);
        let mut scratch = index.scratch();
        let prepared = index.prepare(&mut scratch, candidate);
        let max_shared = prepared.max_shared_chars();
        let cand_chars = prepared.candidate_char_count();
        let exact = prepared.shared_chars();
        assert!(exact <= max_shared, "{text:?} vs {candidate:?}");
        (max_shared, cand_chars, exact)
    }

    #[test]
    fn empty_inputs_share_zero_characters() {
        assert_eq!(shared("", ""), (0, 0, 0));
        assert_eq!(shared("", "abc"), (0, 3, 0));
        assert_eq!(shared("abc", ""), (0, 0, 0));
    }

    #[test]
    fn ascii_and_non_ascii_binary_search_match_difflib_blocks() {
        // Identical ASCII and non-ASCII strings.
        assert_eq!(shared("abxcd", "abxcd"), (5, 5, 5));
        assert_eq!(shared("αβγδεζ", "αβγδεζ"), (6, 6, 6));
        // Mixed Latin + Greek + Cyrillic exercises binary-search key lookup.
        let (max_shared, cand_chars, exact) = shared("éüαβγд", "éüβγδд");
        assert_eq!(cand_chars, 6);
        assert_eq!(max_shared, 5);
        assert_eq!(exact, 5);
        // Reversed characters share multiset bound 4, ordered blocks only 1.
        assert_eq!(shared("abcd", "dcba"), (4, 4, 1));
    }

    #[test]
    fn repeated_characters_cap_multiset_upper_bound_and_follow_difflib_tie_breaking() {
        // "aa" has only two 'a's, so "aaaaa" cannot exceed max_shared = 2.
        assert_eq!(shared("aa", "aaaaa"), (2, 5, 2));
        // Tie-breaking: "ab_cd" vs "cd_ab": longest block is "ab" (len 2, starts first in text
        // at 0) rather than "cd" (len 2, starts at 3), leaving "_" unmatched after "ab" and "cd"
        // before "ab" -> total 2.
        assert_eq!(shared("ab_cd", "cd_ab"), (5, 5, 2));
        // Same-length runs in candidate pick earliest candidate start so right tail remains.
        assert_eq!(shared("abx", "ab_abx"), (3, 6, 3));
    }

    #[test]
    fn scratch_reuses_cleanly_across_rejected_and_accepted_candidates_and_indices() {
        let short = FuzzyIndex::new("alpha");
        let long = FuzzyIndex::new("alpha beta gamma αβ");
        let mut scratch = FuzzyScratch::new();

        // Rejected candidate (prepared without calling shared_chars) must not leak counts.
        {
            let rejected = short.prepare(&mut scratch, "alpha alpha");
            assert_eq!(rejected.max_shared_chars(), 5);
            assert_eq!(rejected.candidate_char_count(), 11);
        }

        // Next candidate on same index must see clean counts.
        let next = short.prepare(&mut scratch, "zzzzz");
        assert_eq!(next.max_shared_chars(), 0);
        assert_eq!(next.shared_chars(), 0);

        // Same scratch grows cleanly for a longer index.
        let prepared = long.prepare(&mut scratch, "alpha gamma αβ");
        assert_eq!(prepared.max_shared_chars(), 14);
        assert_eq!(prepared.shared_chars(), 14);

        // Reusing on the shorter index again still gives exact counts.
        let again = short.prepare(&mut scratch, "alhpa");
        assert_eq!(again.max_shared_chars(), 5);
        assert_eq!(again.shared_chars(), 4);
    }
}
