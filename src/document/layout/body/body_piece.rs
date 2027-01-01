// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Body pieces: a paragraph of a body or a piece of an oversized paragraph, which lines and file
//! bytes make it up, and the shape of the gap between one piece and the next.

use std::ops::Range;

use crate::base::byte::ByteRange;
use crate::document::format::LineKind;
use crate::document::layout::lines::{LineNumber, LineRange};

/// A paragraph of a body as the cutter takes it: a run of body-content lines between blank lines
/// and headings, or a piece of one split because it exceeded 8000 bytes. It keeps where the run
/// lies in lines and bytes, and what cutting blocks needs of the gap after it, not its text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BodyPiece {
    lines: LineRange,
    bytes: ByteRange,
    /// The shape of the gap between this piece and the next, once the next one is known;
    /// [`GapKind::Ordinary`] until then.
    gap: GapKind,
    /// The topic similarity between this piece and the next, once it is measured; `None` until
    /// then and when the body's gaps are not measured.
    similarity: Option<f32>,
}

impl BodyPiece {
    /// A body piece spanning `lines` and `bytes` in the file, with an ordinary gap and no
    /// measured similarity yet.
    #[must_use]
    pub const fn new(lines: LineRange, bytes: ByteRange) -> Self {
        Self {
            lines,
            bytes,
            gap: GapKind::Ordinary,
            similarity: None,
        }
    }

    /// File bytes spanned by the half-open range of piece indexes, including whitespace between
    /// pieces. An empty range spans no bytes.
    #[must_use]
    pub fn span_bytes(pieces: &[Self], range: Range<usize>) -> u64 {
        let span = pieces.get(range).unwrap_or_default();
        match (span.first(), span.last()) {
            (Some(first), Some(last)) => last.end().saturating_sub(first.start()),
            _ => 0,
        }
    }

    /// The first line of this piece.
    #[must_use]
    pub fn first_line(self) -> LineNumber {
        self.lines.start()
    }

    /// The last line of this piece.
    #[must_use]
    pub fn last_line(self) -> LineNumber {
        self.lines.end()
    }

    /// The file byte range of this piece, from its first line's start through its last line's
    /// ending.
    #[must_use]
    pub const fn bytes(self) -> ByteRange {
        self.bytes
    }

    /// Where this piece starts in the file.
    #[must_use]
    pub const fn start(self) -> u64 {
        self.bytes.start().as_u64()
    }

    /// Where this piece ends in the file: just past its last line's ending.
    #[must_use]
    pub const fn end(self) -> u64 {
        self.bytes.end().as_u64()
    }

    /// The shape of the gap after this piece.
    #[must_use]
    pub const fn gap(self) -> GapKind {
        self.gap
    }

    /// Sets the shape of the gap after this piece.
    pub fn set_gap(&mut self, gap: GapKind) {
        self.gap = gap;
    }

    /// The topic similarity across the gap after this piece, if measured.
    #[must_use]
    pub const fn similarity(self) -> Option<f32> {
        self.similarity
    }

    /// Sets the topic similarity across the gap after this piece.
    pub fn set_similarity(&mut self, similarity: f32) {
        self.similarity = Some(similarity);
    }
}

/// Whether the gap between a piece and the next suppresses topic cuts. Size cuts ignore this
/// shape.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum GapKind {
    /// The two pieces go together, so topic cuts skip this gap: the first ends with a colon,
    /// `:` or `：`, leading into the second; or the first is ordinary text and the second code
    /// or a table it introduces.
    SuppressTopicCut,
    /// Any other gap, open to topic cuts.
    #[default]
    Ordinary,
}

impl GapKind {
    /// Classifies the gap from the first line kinds `previous_first` and `next_first` of the
    /// two adjacent pieces, together with `leads_on` from [`Self::is_lead_in`] on the previous
    /// piece's last line.
    #[must_use]
    pub fn classify(previous_first: LineKind, leads_on: bool, next_first: LineKind) -> Self {
        if leads_on {
            return Self::SuppressTopicCut;
        }
        let introduced = matches!(
            next_first,
            LineKind::FenceMarker | LineKind::Code | LineKind::Table
        );
        if previous_first == LineKind::Text && introduced {
            return Self::SuppressTopicCut;
        }
        Self::Ordinary
    }

    /// Whether a piece whose last line reads `line_text` leads on to the next one: the line
    /// ends with a colon, ASCII `:` or U+FF1A, trailing whitespace aside.
    #[must_use]
    pub fn is_lead_in(line_text: &str) -> bool {
        line_text.trim_end().ends_with([':', '：'])
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::format::LineKind;
    use crate::document::layout::lines::{LineNumber, LineRange};

    use super::{BodyPiece, GapKind};

    fn piece(start_line: u32, end_line: u32, start_byte: u64, end_byte: u64) -> BodyPiece {
        let lines = LineRange::new(
            LineNumber::new(start_line).unwrap(),
            LineNumber::new(end_line).unwrap(),
        )
        .unwrap();
        let bytes = ByteRange::new(ByteOffset::new(start_byte), ByteOffset::new(end_byte)).unwrap();
        BodyPiece::new(lines, bytes)
    }

    #[test]
    fn last_line_and_end_never_overflow_at_u32_max() {
        let max_line = LineNumber::new(u32::MAX).unwrap();
        let single = BodyPiece::new(
            LineRange::from(max_line),
            ByteRange::new(ByteOffset::new(u64::MAX - 10), ByteOffset::new(u64::MAX)).unwrap(),
        );
        assert_eq!(single.first_line(), max_line);
        assert_eq!(single.last_line(), max_line);
        assert_eq!(single.end() - single.start(), 10);
        assert_eq!(single.end(), u64::MAX);
    }

    #[test]
    fn span_bytes_includes_intervening_bytes_and_handles_empty_ranges() {
        let pieces = [piece(1, 2, 10, 50), piece(4, 4, 55, 80)];
        assert_eq!(BodyPiece::span_bytes(&pieces, 0..0), 0);
        assert_eq!(BodyPiece::span_bytes(&pieces, 2..2), 0);
        assert_eq!(BodyPiece::span_bytes(&pieces, 0..1), 40);
        assert_eq!(BodyPiece::span_bytes(&pieces, 0..2), 70);
    }

    #[test]
    fn gap_classify_suppresses_only_lead_ins_and_text_introducing_code_or_table() {
        assert!(GapKind::is_lead_in("Intro:"));
        assert!(GapKind::is_lead_in("说明：   \t"));
        assert!(!GapKind::is_lead_in("Intro."));
        assert!(!GapKind::is_lead_in(""));

        // Lead-in colon suppresses regardless of line kinds.
        assert_eq!(
            GapKind::classify(LineKind::ListItem, true, LineKind::Text),
            GapKind::SuppressTopicCut
        );
        // Ordinary text introducing fence, code, or table suppresses.
        for introduced in [LineKind::FenceMarker, LineKind::Code, LineKind::Table] {
            assert_eq!(
                GapKind::classify(LineKind::Text, false, introduced),
                GapKind::SuppressTopicCut
            );
            // Non-text before code/table does not suppress.
            assert_eq!(
                GapKind::classify(LineKind::ListItem, false, introduced),
                GapKind::Ordinary
            );
        }
        // Bold, thematic break, list-to-text, and text-to-text are all ordinary.
        for (prev, next) in [
            (LineKind::Text, LineKind::Text),
            (LineKind::Text, LineKind::ThematicBreak),
            (LineKind::Text, LineKind::Bold),
            (LineKind::ListItem, LineKind::Text),
            (LineKind::Code, LineKind::Text),
            (LineKind::FenceMarker, LineKind::Text),
        ] {
            assert_eq!(GapKind::classify(prev, false, next), GapKind::Ordinary);
        }
    }
}
