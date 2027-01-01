// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Topic similarity scoring for the gaps of one body, measured as the body's pieces come in: the
//! two windows of pieces slid from one gap to the next, the terms each piece has, and how terms
//! are extracted from lines.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasherDefault, Hasher};
use std::ops::Range;

use crate::document::layout::lines::RollingHash;

use super::body_piece::BodyPiece;

/// The bytes of pieces on each side of a gap whose terms its topic similarity compares: the
/// pieces next to the gap are taken one by one until they span 1000 bytes in the file.
const TOPIC_WINDOW_LEN: u64 = 1000;

/// Modest initial term-table reservation cap on `reset`.
const INITIAL_TERMS_CAP: usize = 4096;

/// Modest initial piece-ends reservation cap on `reset`.
const INITIAL_ENDS_CAP: usize = 128;

/// Modest initial window-counts reservation cap on `reset`.
const INITIAL_COUNTS_CAP: usize = 512;

/// Maximum retained capacities across bodies so one huge paragraph does not pin peak memory or
/// inflate later `HashMap::clear()` scans.
const RETAINED_TERMS_MAX: usize = 64 * 1024;
const RETAINED_ENDS_MAX: usize = 4096;
const RETAINED_COUNTS_MAX: usize = 2048;

/// The longest word lowered on the stack before it is hashed: 64 bytes.
const WORD_CAPACITY: usize = 64;

/// Whether a body has more pieces to come, as [`TopicScorer::advance`] takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceProgress {
    /// More pieces may come.
    Ongoing,
    /// The body has no more pieces.
    Finished,
}

/// Which window of a gap: the pieces on its left or on its right.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowSide {
    /// The pieces before the gap.
    Left,
    /// The pieces after the gap.
    Right,
}

/// How many pieces of each window of a gap have a term.
#[derive(Debug, Clone, Copy, Default)]
struct PieceCounts {
    left: u32,
    right: u32,
}

impl PieceCounts {
    /// The count of `window`, and that of the other window.
    fn counts_mut(&mut self, window: WindowSide) -> (&mut u32, u32) {
        match window {
            WindowSide::Left => (&mut self.left, self.right),
            WindowSide::Right => (&mut self.right, self.left),
        }
    }
}

/// The hasher of the term map, whose keys are already XXH3 hashes: it keeps the key.
#[derive(Debug, Clone, Copy, Default)]
struct IdentityHasher(u64);

impl Hasher for IdentityHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(byte);
        }
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

/// Sliding-window topic scorer over the gaps between pieces of one body.
///
/// Each piece's lines are fed atomically via [`TopicScorer::push_piece`]; a gap is scored as
/// soon as the pieces after it reach 1000 bytes or the body ends, and a piece's terms are
/// released once no window can take it again. Terms are ASCII words of letters, digits and `_`,
/// case aside, and pairs of letters outside ASCII next to each other, other characters between
/// them skipped; a window's terms are a set.
#[derive(Debug, Default)]
pub struct TopicScorer {
    /// For each term in a window, how many of its pieces have it.
    counts: HashMap<u64, PieceCounts, BuildHasherDefault<IdentityHasher>>,
    /// The distinct terms of the window before the gap.
    left: u32,
    /// The distinct terms of the window after the gap.
    right: u32,
    /// The distinct terms both windows have.
    common: u32,
    /// The terms of the pieces from `base` on, one piece's after another, each piece's sorted
    /// and without repeats, from `front` on; the terms of the piece being read come last.
    terms: Vec<u64>,
    /// Where the terms of each piece from `base` on end in `terms`.
    ends: VecDeque<usize>,
    /// Where the terms of piece `base` start in `terms`; those before are let go.
    front: usize,
    /// The piece whose terms come first from `front`.
    base: usize,
    /// The start of the left window and the exclusive end of the right window at the last gap
    /// measured.
    windows: Option<(usize, usize)>,
    /// The next gap to measure, the gap after piece `i` being `i`.
    next_gap: usize,
}

impl TopicScorer {
    /// Starts a new body of `lines` lines spanning `len` bytes in the file: no piece, no
    /// window. Shrinks tables back if a previous giant body inflated them, and reserves modest
    /// initial capacity when scoring is enabled (`lines > 0 || len > 0`).
    pub fn reset(&mut self, lines: usize, len: u64) {
        self.clear_windows();
        self.terms.clear();
        self.front = 0;
        self.ends.clear();
        self.base = 0;
        self.windows = None;
        self.next_gap = 0;

        if self.terms.capacity() > RETAINED_TERMS_MAX {
            self.terms.shrink_to(RETAINED_TERMS_MAX);
        }
        if self.ends.capacity() > RETAINED_ENDS_MAX {
            self.ends.shrink_to(RETAINED_ENDS_MAX);
        }
        if self.counts.capacity() > RETAINED_COUNTS_MAX {
            self.counts = HashMap::with_capacity_and_hasher(
                RETAINED_COUNTS_MAX,
                BuildHasherDefault::default(),
            );
        }

        if lines == 0 && len == 0 {
            return;
        }
        let span = usize::try_from(len)
            .map_or(INITIAL_TERMS_CAP * 2, |len| len.min(INITIAL_TERMS_CAP * 2));
        let terms_target = (span / 2 + lines.min(INITIAL_ENDS_CAP)).min(INITIAL_TERMS_CAP);
        self.terms.reserve(terms_target);
        self.ends.reserve(lines.min(INITIAL_ENDS_CAP));
        self.counts.reserve((span / 4).min(INITIAL_COUNTS_CAP));
    }

    /// Feeds all lines of one piece and finalizes its deduplicated sorted term list.
    pub fn push_piece<'a>(&mut self, lines: impl IntoIterator<Item = &'a str>) {
        let mut previous_letter = None;
        for text in lines {
            self.add_terms(text, &mut previous_letter);
        }
        self.end_piece();
    }

    /// Measures the gaps after `pieces`, the body's pieces so far, that can be measured now,
    /// setting their similarity: those whose window after them reaches 1000 bytes within the
    /// pieces given, and, once `progress` is [`PieceProgress::Finished`], all of them, the gap
    /// after the last piece having no similarity.
    pub fn advance(&mut self, pieces: &mut [BodyPiece], progress: PieceProgress) {
        let is_finished = progress == PieceProgress::Finished;
        loop {
            let gap = self.next_gap;
            if gap >= pieces.len() {
                return;
            }
            // The gap after this piece is the exclusive end of the left window.
            let boundary = gap + 1;
            if boundary >= pieces.len() {
                if !is_finished {
                    return;
                }
                self.clear_windows();
                self.windows = None;
                self.next_gap += 1;
                continue;
            }
            if !is_finished
                && BodyPiece::span_bytes(pieces, boundary..pieces.len()) < TOPIC_WINDOW_LEN
            {
                return;
            }
            let (mut left_start, mut right_end) = if let Some(windows) = self.windows {
                self.shift_right_to_left(gap);
                windows
            } else {
                self.clear_windows();
                let mut left_start = gap;
                while left_start > 0
                    && BodyPiece::span_bytes(pieces, left_start..boundary) < TOPIC_WINDOW_LEN
                {
                    left_start -= 1;
                }
                for piece in (left_start..boundary).rev() {
                    self.add(piece, WindowSide::Left);
                }
                (left_start, boundary)
            };
            while left_start < gap
                && BodyPiece::span_bytes(pieces, left_start + 1..boundary) >= TOPIC_WINDOW_LEN
            {
                self.remove(left_start, WindowSide::Left);
                self.evict(left_start);
                left_start += 1;
            }
            while right_end < pieces.len()
                && BodyPiece::span_bytes(pieces, boundary..right_end) < TOPIC_WINDOW_LEN
            {
                self.add(right_end, WindowSide::Right);
                right_end += 1;
            }
            if let Some(piece) = pieces.get_mut(gap) {
                piece.set_similarity(self.score());
            }
            self.windows = Some((left_start, right_end));
            self.next_gap += 1;
        }
    }

    /// Adds the terms of `text`, one line of a piece without its ending, to the terms of the
    /// piece being read; `previous_letter` is the last letter outside ASCII before it in the
    /// same piece, and is left as the last one in it.
    fn add_terms(&mut self, text: &str, previous_letter: &mut Option<char>) {
        let bytes = text.as_bytes();
        let mut index = 0;
        while let Some(&byte) = bytes.get(index) {
            if byte.is_ascii_alphanumeric() || byte == b'_' {
                let start = index;
                index += 1;
                while bytes
                    .get(index)
                    .is_some_and(|&next| next.is_ascii_alphanumeric() || next == b'_')
                {
                    index += 1;
                }
                if let Some(word) = bytes.get(start..index) {
                    self.terms.push(Self::hash_word(word));
                }
                continue;
            }
            if byte < 0x80 {
                index += 1;
                continue;
            }
            let Some(c) = text.get(index..).and_then(|rest| rest.chars().next()) else {
                break;
            };
            if (('\u{4E00}'..='\u{9FFF}').contains(&c) || c.is_alphabetic())
                && let Some(previous) = previous_letter.replace(c)
            {
                self.terms.push(Self::hash_letters(previous, c));
            }
            index += c.len_utf8();
        }
    }

    /// Ends the piece whose terms were appended last: they are sorted and repeats dropped.
    fn end_piece(&mut self) {
        let start = self.ends.back().copied().unwrap_or(self.front);
        let Some(piece) = self.terms.get_mut(start..) else {
            return;
        };
        piece.sort_unstable();
        let mut kept = 0;
        for read in 0..piece.len() {
            let term = piece[read];
            if kept == 0 || piece[kept - 1] != term {
                piece[kept] = term;
                kept += 1;
            }
        }
        self.terms.truncate(start + kept);
        self.ends.push_back(self.terms.len());
    }

    /// Where in `terms` the terms of piece `piece` are; `None` once they are let go, and before
    /// the piece is read.
    fn piece_range(&self, piece: usize) -> Option<Range<usize>> {
        let slot = piece.checked_sub(self.base)?;
        let start = match slot.checked_sub(1) {
            Some(before) => *self.ends.get(before)?,
            None => self.front,
        };
        Some(start..*self.ends.get(slot)?)
    }

    /// Takes piece `piece` into the window of `side`.
    fn add(&mut self, piece: usize, side: WindowSide) {
        let Some(range) = self.piece_range(piece) else {
            return;
        };
        for &term in self.terms.get(range).unwrap_or_default() {
            let count = self.counts.entry(term).or_default();
            let (side_count, other_count) = count.counts_mut(side);
            if *side_count == 0 {
                match side {
                    WindowSide::Left => self.left += 1,
                    WindowSide::Right => self.right += 1,
                }
                if other_count > 0 {
                    self.common += 1;
                }
            }
            *side_count += 1;
        }
    }

    /// Moves piece `piece` from the right window to the left, one lookup of each of its terms.
    fn shift_right_to_left(&mut self, piece: usize) {
        let Some(range) = self.piece_range(piece) else {
            return;
        };
        for &term in self.terms.get(range).unwrap_or_default() {
            let count = self.counts.entry(term).or_default();
            let left_before = count.left;
            let right_before = count.right;
            count.right = count.right.saturating_sub(1);
            count.left = count.left.saturating_add(1);
            if right_before > 0 && count.right == 0 {
                self.right -= 1;
            }
            if left_before == 0 {
                self.left += 1;
            }
            let both_before = left_before > 0 && right_before > 0;
            let both_after = count.left > 0 && count.right > 0;
            if both_before && !both_after {
                self.common -= 1;
            } else if !both_before && both_after {
                self.common += 1;
            }
        }
    }

    /// Takes piece `piece` out of the window of `side`, using a single hash probe when removing
    /// zero-count terms.
    fn remove(&mut self, piece: usize, side: WindowSide) {
        let Some(range) = self.piece_range(piece) else {
            return;
        };
        for &term in self.terms.get(range).unwrap_or_default() {
            let Entry::Occupied(mut entry) = self.counts.entry(term) else {
                continue;
            };
            let (side_count, other_count) = entry.get_mut().counts_mut(side);
            *side_count = side_count.saturating_sub(1);
            if *side_count > 0 {
                continue;
            }
            match side {
                WindowSide::Left => self.left -= 1,
                WindowSide::Right => self.right -= 1,
            }
            if other_count > 0 {
                self.common -= 1;
            } else {
                entry.remove();
            }
        }
    }

    /// Releases the terms of piece `piece`, the first whose terms are kept, once it has left
    /// both windows.
    fn evict(&mut self, piece: usize) {
        if piece != self.base {
            return;
        }
        if let Some(end) = self.ends.pop_front() {
            self.front = end;
        }
        self.base += 1;
        // Drop released terms from the front once they are half the table, so a long body
        // reuses the room made for it instead of growing the table unboundedly.
        if self.front > 0 && self.front >= self.terms.len() / 2 {
            self.terms.drain(..self.front);
            for end in &mut self.ends {
                *end -= self.front;
            }
            self.front = 0;
        }
    }

    /// Empties both windows; the queued piece terms stay.
    fn clear_windows(&mut self) {
        self.counts.clear();
        self.left = 0;
        self.right = 0;
        self.common = 0;
    }

    /// The cosine similarity of the two windows as they are: the terms both have, over the
    /// square root of the product of the terms each has, 0 when a window has none.
    fn score(&self) -> f32 {
        if self.left == 0 || self.right == 0 {
            return 0.0;
        }
        let product = Self::count_to_f32(self.left) * Self::count_to_f32(self.right);
        Self::count_to_f32(self.common) / product.sqrt()
    }

    /// `count` as an `f32`, exact below 2^24.
    fn count_to_f32(count: u32) -> f32 {
        let [b0, b1, b2, b3] = count.to_be_bytes();
        f32::from(u16::from_be_bytes([b0, b1])) * 65536.0 + f32::from(u16::from_be_bytes([b2, b3]))
    }

    /// The hash of a word term, `word` being ASCII letters, digits and `_`: the XXH3-64 of its
    /// bytes in lower case, so that case does not tell words apart. A word with a capital is
    /// lowered on the stack, or in a `Vec` when it is longer than [`WORD_CAPACITY`].
    fn hash_word(word: &[u8]) -> u64 {
        if !word.iter().any(u8::is_ascii_uppercase) {
            return RollingHash::hash_bytes(word);
        }
        let mut lowered = [0; WORD_CAPACITY];
        match lowered.get_mut(..word.len()) {
            Some(room) => {
                room.copy_from_slice(word);
                room.make_ascii_lowercase();
                RollingHash::hash_bytes(room)
            }
            None => RollingHash::hash_bytes(&word.to_ascii_lowercase()),
        }
    }

    /// The hash of the term of two letters outside ASCII next to each other, `first` before
    /// `second`: the XXH3-64 of their UTF-8 bytes.
    fn hash_letters(first: char, second: char) -> u64 {
        let mut bytes = [0; 8];
        let first_len = first.encode_utf8(&mut bytes).len();
        let second_len = bytes
            .get_mut(first_len..)
            .map_or(0, |rest| second.encode_utf8(rest).len());
        let pair = bytes.get(..first_len + second_len).unwrap_or_default();
        RollingHash::hash_bytes(pair)
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::layout::body::body_piece::BodyPiece;
    use crate::document::layout::lines::{LineNumber, LineRange};

    use super::{PieceProgress, RETAINED_COUNTS_MAX, TopicScorer, WORD_CAPACITY};

    fn piece(line: u32, start: u64, len: u64) -> BodyPiece {
        BodyPiece::new(
            LineRange::from(LineNumber::new(line).unwrap()),
            ByteRange::new(ByteOffset::new(start), ByteOffset::new(start + len)).unwrap(),
        )
    }

    #[test]
    fn cjk_bigrams_span_lines_within_a_piece_and_reset_between_pieces() {
        let mut scorer = TopicScorer::default();
        scorer.reset(4, 200);
        // Piece 0 has "甲" on line 1 and "乙" on line 2 -> bigram ("甲", "乙").
        scorer.push_piece(["甲", "乙"]);
        // Piece 1 has "甲乙" on one line -> identical bigram ("甲", "乙").
        scorer.push_piece(["甲乙"]);
        let mut pieces = [piece(1, 0, 100), piece(4, 101, 100)];
        scorer.advance(&mut pieces, PieceProgress::Finished);
        assert!((pieces[0].similarity().unwrap() - 1.0).abs() < f32::EPSILON);

        // Piece 0 ends with "甲", piece 1 starts with "乙": no cross-piece bigram.
        scorer.reset(2, 200);
        scorer.push_piece(["甲"]);
        scorer.push_piece(["乙"]);
        let mut separate = [piece(1, 0, 100), piece(3, 101, 100)];
        scorer.advance(&mut separate, PieceProgress::Finished);
        assert_eq!(separate[0].similarity(), Some(0.0));
    }

    #[test]
    fn long_uppercase_word_over_stack_capacity_matches_lowercase_word() {
        let upper = "A".repeat(WORD_CAPACITY + 16);
        let lower = "a".repeat(WORD_CAPACITY + 16);
        let mut scorer = TopicScorer::default();
        scorer.reset(2, 200);
        scorer.push_piece([upper.as_str()]);
        scorer.push_piece([lower.as_str()]);
        let mut pieces = [piece(1, 0, 100), piece(3, 101, 100)];
        scorer.advance(&mut pieces, PieceProgress::Finished);
        assert!((pieces[0].similarity().unwrap() - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn sliding_windows_evict_and_compact_and_reset_shrinks_huge_counts() {
        let mut scorer = TopicScorer::default();
        scorer.reset(0, 0);
        let mut pieces = Vec::new();
        let mut offset = 0u64;
        for i in 0..10u32 {
            // Each piece spans 600 bytes with distinct terms so evict() fires and compacts.
            let line = format!("word_{i}_a word_{i}_b word_{i}_c");
            scorer.push_piece([line.as_str()]);
            pieces.push(piece(i * 2 + 1, offset, 600));
            offset += 601;
            scorer.advance(&mut pieces, PieceProgress::Ongoing);
        }
        scorer.advance(&mut pieces, PieceProgress::Finished);
        assert!(scorer.base > 0, "earlier pieces must have been evicted");
        assert!(pieces[..9].iter().all(|p| p.similarity().is_some()));
        assert_eq!(pieces[9].similarity(), None);

        // Inflate counts with > RETAINED_COUNTS_MAX distinct terms in one piece and reset.
        let mut big_line = String::new();
        for i in 0..(RETAINED_COUNTS_MAX + 500) {
            use std::fmt::Write as _;
            write!(big_line, "t{i} ").unwrap();
        }
        scorer.reset(2, 100);
        scorer.push_piece([big_line.as_str()]);
        scorer.push_piece(["tail"]);
        let mut huge = [piece(1, 0, 1000), piece(3, 1001, 1000)];
        scorer.advance(&mut huge, PieceProgress::Finished);
        assert!(scorer.counts.capacity() > RETAINED_COUNTS_MAX);

        scorer.reset(0, 0);
        assert!(scorer.counts.capacity() <= RETAINED_COUNTS_MAX * 2);
    }
}
