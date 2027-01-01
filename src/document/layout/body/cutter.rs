// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The streaming state machine that cuts one section's own body into blocks from its lines handed
//! to it in order: paragraph accumulation, oversized paragraph splitting, gap classification,
//! topic scoring, staged block naming, and block assembly.

use std::ops::Range;

use crate::base::byte::ByteRange;
use crate::document::format::{FileFormat, LineKind};
use crate::document::layout::lines::{LineIndex, LineNumber, LineRange};

use super::block_name::{BlockName, NAME_MAX_BYTES};
use super::body_piece::{BodyPiece, GapKind};
use super::gap_depths::GapDepths;
use super::paragraph_splitter::ParagraphSplitter;
use super::topic_scorer::{PieceProgress, TopicScorer};
use super::{BLOCK_SPLIT_THRESHOLD_BYTES, BodyBlock, BodyBlocks};

/// Modest initial capacities for a fresh body so large bodies do not over-allocate upfront while
/// small bodies still finish without reallocation.
const INITIAL_PARAGRAPH_LINES_CAP: usize = 64;
const INITIAL_PARAGRAPH_TEXT_CAP: usize = 8 * 1024;
const INITIAL_PIECES_CAP: usize = 256;

/// High-water marks above which reusable scratch buffers shrink back between paragraphs/bodies.
const RETAINED_PARAGRAPH_LINES_MAX: usize = 1024;
const RETAINED_PARAGRAPH_TEXT_MAX: usize = 64 * 1024;
const RETAINED_PIECES_MAX: usize = 4096;
const RETAINED_NAME_TEXT_MAX: usize = 64 * 1024;

/// One line of a body, handed to [`BodyBlockCutter::push`] in line order: it borrows the text it
/// was read in.
#[derive(Debug, Clone, Copy)]
pub struct BodyLine<'a> {
    /// Its number.
    pub number: LineNumber,
    /// Its byte range in the file, its newline included.
    pub bytes: ByteRange,
    /// Its kind, from the layout.
    pub kind: LineKind,
    /// Its decoded text, without its newline and the carriage return of a CRLF.
    pub text: &'a str,
}

/// The outer span of a section's own body from its first body-content line through its last,
/// with its byte range in the file, as [`BodyBlockCutter::set_whole_body`] takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyParagraphSpan {
    /// The lines from the first body-content line through the last.
    pub lines: LineRange,
    /// The file byte range from the first line's start through the last line's ending.
    pub bytes: ByteRange,
}

impl BodyParagraphSpan {
    /// Finds the outer span of body-content lines within `body` using `index`, scanning inward
    /// from both ends; `None` when `body` contains no body-content line.
    #[must_use]
    pub fn from_lines(body: LineRange, index: LineIndex<'_>) -> Option<Self> {
        let holds = |number: &u32| {
            LineNumber::new(*number).is_some_and(|line| index.line_kind(line).is_body_content())
        };
        let (first, last) = (body.start().as_u32(), body.end().as_u32());
        let first = LineNumber::new((first..=last).find(holds)?)?;
        let last = (first.as_u32()..=last)
            .rev()
            .find(holds)
            .and_then(LineNumber::new)
            .unwrap_or(first);
        let lines = LineRange::new(first, last)?;
        let bytes = index.byte_range(lines)?;
        Some(Self { lines, bytes })
    }

    /// The bytes of the span in the file.
    #[must_use]
    pub const fn byte_len(&self) -> u64 {
        self.bytes.len()
    }
}

/// Whether a [`BodyBlockCutter`] extracts the text of each block's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockNameMode {
    /// Each block's name text is extracted.
    Extract,
    /// Only where each name lies is kept; its text is not extracted.
    /// Tests and callers that only need ranges still construct this.
    #[cfg_attr(not(test), allow(dead_code))]
    Skip,
}

/// Whether [`BodyBlockCutter::start`] measures the topic similarity of a body's gaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicScoringMode {
    /// The body may span more than 2000 bytes, which only then is cut by topic: the gaps are
    /// measured.
    Measure,
    /// The body is one block whatever its topics: no gap is measured.
    Skip,
}

/// A piece's name staged during paragraph accumulation; if [`BlockNameMode::Extract`] is active,
/// `staged_text` points into [`BodyBlockCutter::piece_name_text`] and is only copied into
/// [`BodyBlocks`] in [`BodyBlockCutter::finish`] for blocks whose first piece survives cutting.
#[derive(Debug, Clone)]
struct StagedPieceName {
    name: BlockName,
    staged_text: Option<Range<usize>>,
}

/// The streaming state machine that cuts one section's own body into blocks.
///
/// It is handed the body's lines in order and keeps no more text than the paragraph being built:
/// a paragraph over 8000 bytes is split into pieces when it ends, each piece's terms are scored
/// and its name staged, and each gap's topic similarity is measured as soon as the pieces after
/// it reach 1000 bytes. When the body ends, [`BodyBlockCutter::finish`] cuts the pieces into
/// blocks and transfers only the surviving block names into [`BodyBlocks`]. It reuses its
/// buffers across bodies while shrinking back after oversized paragraphs or bodies.
pub struct BodyBlockCutter {
    format: FileFormat,
    extracts_names: bool,
    /// Whether the gaps' topic similarity is measured.
    measures_topics: bool,
    /// Set if lines arrive out of monotonic order so `finish` reports an internal error instead
    /// of panicking or silently dropping blocks.
    invalid_order: bool,
    /// The lines of the paragraph being built.
    paragraph: Vec<ParagraphLine>,
    /// Their text, without their endings, one after another.
    paragraph_text: String,
    /// Reusable splitter for paragraphs exceeding [`BLOCK_SPLIT_THRESHOLD_BYTES`].
    splitter: ParagraphSplitter,
    /// Reusable scratch vector for piece ranges returned by `splitter.split_into`.
    piece_ranges: Vec<Range<usize>>,
    /// The pieces of the body so far.
    pieces: Vec<BodyPiece>,
    /// Staged name for each piece, parallel to `pieces`.
    piece_names: Vec<Option<StagedPieceName>>,
    /// Staging arena for extracted piece name text so merged pieces never leave dead bytes in
    /// `self.blocks.names`.
    piece_name_text: String,
    /// The kind of the first line of the last piece, and whether its last line leads on to the
    /// next, for the shape of the gap after it.
    last_piece: Option<(LineKind, bool)>,
    topic_scorer: TopicScorer,
    blocks: BodyBlocks,
}

impl BodyBlockCutter {
    /// A cutter for `format`, extracting each block's name as `naming` says.
    #[must_use]
    pub fn new(format: FileFormat, naming: BlockNameMode) -> Self {
        Self {
            format,
            extracts_names: naming == BlockNameMode::Extract,
            measures_topics: false,
            invalid_order: false,
            paragraph: Vec::new(),
            paragraph_text: String::new(),
            splitter: ParagraphSplitter::new(),
            piece_ranges: Vec::new(),
            pieces: Vec::new(),
            piece_names: Vec::new(),
            piece_name_text: String::new(),
            last_piece: None,
            topic_scorer: TopicScorer::default(),
            blocks: BodyBlocks::default(),
        }
    }

    /// Whether this cutter extracts each block's name text.
    #[must_use]
    pub fn extracts_names(&self) -> bool {
        self.extracts_names
    }

    /// Starts a new body of `lines` lines spanning `len` bytes in the file; `topics` says
    /// whether the topic similarity of its gaps is measured.
    pub fn start(&mut self, topics: TopicScoringMode, lines: usize, len: u64) {
        let measures_topics = topics == TopicScoringMode::Measure;
        self.measures_topics = measures_topics;
        self.invalid_order = false;
        self.clear_paragraph_buffers();
        self.pieces.clear();
        self.piece_names.clear();
        self.piece_name_text.clear();
        self.last_piece = None;
        self.blocks.clear();
        self.shrink_body_buffers();

        if lines > 0 || len > 0 {
            let paragraph_lines = lines.min(INITIAL_PARAGRAPH_LINES_CAP);
            let paragraph_bytes = usize::try_from(len).map_or(INITIAL_PARAGRAPH_TEXT_CAP, |len| {
                len.min(INITIAL_PARAGRAPH_TEXT_CAP)
            });
            let piece_cap = lines.min(INITIAL_PIECES_CAP);
            self.paragraph.reserve(paragraph_lines);
            self.paragraph_text.reserve(paragraph_bytes);
            self.pieces.reserve(piece_cap);
            self.piece_names.reserve(piece_cap);
            if self.extracts_names {
                let name_cap = piece_cap.min(64).saturating_mul(NAME_MAX_BYTES);
                self.piece_name_text.reserve(name_cap);
            }
        }
        if measures_topics {
            self.topic_scorer.reset(lines, len);
        } else {
            self.topic_scorer.reset(0, 0);
        }
    }

    /// Takes in the next line of the body.
    pub fn push(&mut self, line: &BodyLine<'_>) {
        if line.kind.is_body_content() {
            if let Some(previous) = self.paragraph.last()
                && (line.number < previous.number || line.bytes.start() < previous.bytes.start())
            {
                self.invalid_order = true;
            }
            let start = self.paragraph_text.len();
            self.paragraph_text.push_str(line.text);
            self.paragraph.push(ParagraphLine {
                number: line.number,
                bytes: line.bytes,
                kind: line.kind,
                text_range: start..self.paragraph_text.len(),
            });
        } else {
            self.close_paragraph();
        }
    }

    /// Ends the body and cuts its blocks: the last paragraph ends, remaining gaps are scored,
    /// pieces are cut into blocks, and each block's name is transferred with its bytes into
    /// [`BodyBlocks`].
    ///
    /// # Panics
    ///
    /// Panics if lines were pushed out of monotonic order or a block's line/byte range or name
    /// arena offset cannot be represented.
    #[track_caller]
    pub fn finish(&mut self) -> &BodyBlocks {
        self.close_paragraph();
        assert!(
            !self.invalid_order,
            "body lines were pushed out of monotonic order"
        );
        if self.measures_topics {
            self.topic_scorer
                .advance(&mut self.pieces, PieceProgress::Finished);
        }
        let cuts = GapDepths::cut(&self.pieces);
        let total_name_bytes: usize = if self.extracts_names {
            cuts.iter()
                .filter_map(|range| self.piece_names.get(range.start)?.as_ref())
                .filter_map(|staged| staged.staged_text.as_ref().map(Range::len))
                .sum()
        } else {
            0
        };
        self.blocks.reserve_for_blocks(cuts.len(), total_name_bytes);
        for range in cuts {
            let last = range
                .end
                .checked_sub(1)
                .unwrap_or_else(|| panic!("block cut produced an empty piece range"));
            let (Some(&first_piece), Some(&last_piece)) =
                (self.pieces.get(range.start), self.pieces.get(last))
            else {
                panic!("block cut produced an out-of-bounds piece index");
            };
            let lines = LineRange::new(first_piece.first_line(), last_piece.last_line())
                .unwrap_or_else(|| panic!("body block ends before its first line"));
            let bytes = ByteRange::new(first_piece.bytes().start(), last_piece.bytes().end())
                .unwrap_or_else(|| panic!("body block ends before its first byte"));
            let (name, text) = match self.piece_names.get(range.start).and_then(Option::as_ref) {
                Some(staged) => {
                    let slice = staged
                        .staged_text
                        .as_ref()
                        .and_then(|span| self.piece_name_text.get(span.clone()));
                    (Some(staged.name), slice)
                }
                None => (None, None),
            };
            self.blocks.push_block(lines, bytes, name, text);
        }
        &self.blocks
    }

    /// Sets the result to one whole-body block from `span` without running topic scoring or
    /// splitting, or to zero blocks when `span` is `None`. No name is taken.
    pub fn set_whole_body(&mut self, span: Option<BodyParagraphSpan>) -> &BodyBlocks {
        self.blocks.clear();
        if let Some(span) = span {
            self.blocks.reserve_for_blocks(1, 0);
            self.blocks
                .push_unnamed_block(BodyBlock::new(span.lines, span.bytes, None));
        }
        &self.blocks
    }

    /// Stages a copy of `stored`, names included, when the scan already extracted them.
    pub fn stage_blocks(&mut self, stored: &BodyBlocks) {
        self.blocks = stored.clone();
    }

    /// Stages a copy of `stored`'s blocks into this cutter's result buffer with all name arena
    /// offsets cleared so callers can fill names from the file without ever reusing stale
    /// indices from `stored`'s buffer.
    pub fn stage_blocks_without_names(&mut self, stored: &BodyBlocks) -> &mut BodyBlocks {
        self.blocks
            .copy_without_names_from(stored, self.extracts_names);
        &mut self.blocks
    }

    /// The blocks of the last body cut.
    #[must_use]
    pub fn blocks(&self) -> &BodyBlocks {
        &self.blocks
    }

    /// Takes the blocks of the last body cut out of this cutter.
    #[must_use]
    pub fn take_blocks(&mut self) -> BodyBlocks {
        std::mem::take(&mut self.blocks)
    }

    /// Ends the paragraph being built, if any: splits it into pieces when it spans more than
    /// 8000 bytes, classifies each gap, stages each piece's name, scores its terms, and advances
    /// completed topic windows.
    fn close_paragraph(&mut self) {
        if self.paragraph.is_empty() {
            return;
        }
        if self.split_oversized_paragraph() {
            let count = self.piece_ranges.len();
            for index in 0..count {
                if let Some(range) = self.piece_ranges.get(index).cloned() {
                    self.add_piece(range);
                }
            }
        } else {
            self.add_piece(0..self.paragraph.len());
        }
        if self.measures_topics {
            self.topic_scorer
                .advance(&mut self.pieces, PieceProgress::Ongoing);
        }
        self.clear_paragraph_buffers();
    }

    /// Splits the paragraph being built into `self.piece_ranges` when it spans more than 8000
    /// bytes. Returns `false` when the paragraph stays a single piece (`0..self.paragraph.len()`).
    fn split_oversized_paragraph(&mut self) -> bool {
        let span = match (self.paragraph.first(), self.paragraph.last()) {
            (Some(first), Some(last)) => last
                .bytes
                .end()
                .saturating_distance_from(first.bytes.start()),
            _ => 0,
        };
        if span <= BLOCK_SPLIT_THRESHOLD_BYTES {
            return false;
        }
        let Ok(count) = u32::try_from(self.paragraph.len()) else {
            return false;
        };
        self.splitter.clear();
        for (index, line) in (0..count).zip(&self.paragraph) {
            let text = self
                .paragraph_text
                .get(line.text_range.clone())
                .unwrap_or_default();
            if let Some(indent) = ParagraphSplitter::indent(text) {
                self.splitter.record_line(index, indent);
            }
        }
        let paragraph = &self.paragraph;
        self.splitter.split_into(
            paragraph.len(),
            |index| {
                paragraph
                    .get(index)
                    .map_or_else(ByteRange::default, |line| line.bytes)
            },
            &mut self.piece_ranges,
        );
        true
    }

    /// Adds the piece of the lines `range` of the paragraph being built.
    fn add_piece(&mut self, range: Range<usize>) {
        let (Some(first), Some(last)) = (
            self.paragraph.get(range.start),
            range
                .end
                .checked_sub(1)
                .and_then(|last| self.paragraph.get(last)),
        ) else {
            return;
        };
        let first_number = first.number;
        let first_kind = first.kind;
        let first_start = first.bytes.start();
        let last_number = last.number;
        let last_end = last.bytes.end();
        let last_leads_on = GapKind::is_lead_in(self.line_text(last));

        let (Some(lines), Some(bytes)) = (
            LineRange::new(first_number, last_number),
            ByteRange::new(first_start, last_end),
        ) else {
            self.invalid_order = true;
            return;
        };
        if let Some(previous_piece) = self.pieces.last()
            && (first_number < previous_piece.last_line()
                || first_start.as_u64() < previous_piece.start())
        {
            self.invalid_order = true;
        }
        if let Some((prev_kind, leads_on)) = self.last_piece
            && let Some(previous) = self.pieces.last_mut()
        {
            previous.set_gap(GapKind::classify(prev_kind, leads_on, first_kind));
        }
        self.last_piece = Some((first_kind, last_leads_on));
        let staged_name = self.stage_piece_name(range.clone());
        self.piece_names.push(staged_name);
        if self.measures_topics {
            let paragraph_lines = self.paragraph.get(range).unwrap_or_default();
            let text = &self.paragraph_text;
            self.topic_scorer.push_piece(
                paragraph_lines
                    .iter()
                    .map(|line| text.get(line.text_range.clone()).unwrap_or_default()),
            );
        }
        self.pieces.push(BodyPiece::new(lines, bytes));
    }

    /// Locates and stages the name of the piece of the lines `range`: its first line that gives
    /// one, writing extracted bytes into `self.piece_name_text` only after validating offsets.
    fn stage_piece_name(&mut self, range: Range<usize>) -> Option<StagedPieceName> {
        let (line_number, line_text_start, span) =
            self.paragraph.get(range)?.iter().find_map(|line| {
                let text = self.line_text(line);
                let span = BlockName::locate(self.format, line.kind, text)?;
                Some((line.number, line.text_range.start, span))
            })?;
        let start = u32::try_from(span.byte_range.start).ok()?;
        let end = u32::try_from(span.byte_range.end).ok()?;
        let staged_text = if self.extracts_names {
            let slice = self.paragraph_text.get(
                line_text_start + span.byte_range.start..line_text_start + span.byte_range.end,
            )?;
            let arena_start = self.piece_name_text.len();
            self.piece_name_text.push_str(slice);
            Some(arena_start..self.piece_name_text.len())
        } else {
            None
        };
        Some(StagedPieceName {
            name: BlockName::new(line_number, start, end, span.is_shortened),
            staged_text,
        })
    }

    /// The text of `line`, a line of the paragraph being built.
    fn line_text(&self, line: &ParagraphLine) -> &str {
        self.paragraph_text
            .get(line.text_range.clone())
            .unwrap_or_default()
    }

    /// Clears per-paragraph scratch buffers and shrinks them if a giant paragraph inflated them.
    fn clear_paragraph_buffers(&mut self) {
        self.paragraph.clear();
        self.paragraph_text.clear();
        self.piece_ranges.clear();
        self.splitter.clear();
        if self.paragraph.capacity() > RETAINED_PARAGRAPH_LINES_MAX {
            self.paragraph.shrink_to(RETAINED_PARAGRAPH_LINES_MAX);
        }
        if self.paragraph_text.capacity() > RETAINED_PARAGRAPH_TEXT_MAX {
            self.paragraph_text.shrink_to(RETAINED_PARAGRAPH_TEXT_MAX);
        }
        if self.piece_ranges.capacity() > RETAINED_PARAGRAPH_LINES_MAX {
            self.piece_ranges.shrink_to(RETAINED_PARAGRAPH_LINES_MAX);
        }
    }

    /// Shrinks per-body buffers if a previous giant body inflated them.
    fn shrink_body_buffers(&mut self) {
        if self.pieces.capacity() > RETAINED_PIECES_MAX {
            self.pieces.shrink_to(RETAINED_PIECES_MAX);
        }
        if self.piece_names.capacity() > RETAINED_PIECES_MAX {
            self.piece_names.shrink_to(RETAINED_PIECES_MAX);
        }
        if self.piece_name_text.capacity() > RETAINED_NAME_TEXT_MAX {
            self.piece_name_text.shrink_to(RETAINED_NAME_TEXT_MAX);
        }
    }
}

impl std::fmt::Debug for BodyBlockCutter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BodyBlockCutter")
            .field("format", &self.format)
            .field("extracts_names", &self.extracts_names)
            .finish_non_exhaustive()
    }
}

/// A line of the paragraph being built: its number, its file byte range, its kind, and where its
/// text lies in `paragraph_text`.
#[derive(Debug, Clone)]
struct ParagraphLine {
    number: LineNumber,
    bytes: ByteRange,
    kind: LineKind,
    text_range: Range<usize>,
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};

    use super::*;

    fn padded(text: &str, bytes: usize) -> String {
        format!("{text}{}\n", " ".repeat(bytes - text.len() - 1))
    }

    fn build<'a>(cutter: &'a mut BodyBlockCutter, lines: &[&str]) -> &'a BodyBlocks {
        let len = lines.iter().map(|line| line.len() as u64).sum();
        cutter.start(TopicScoringMode::Measure, lines.len(), len);
        let mut start = 100;
        for (number, &with_ending) in (1..).zip(lines) {
            let text = with_ending.strip_suffix('\n').unwrap();
            let kind = if text.trim().is_empty() {
                LineKind::Blank
            } else if text.starts_with("# ") {
                LineKind::Heading
            } else {
                LineKind::Text
            };
            let end = start + with_ending.len() as u64;
            cutter.push(&BodyLine {
                number: LineNumber::new(number).unwrap(),
                bytes: ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap(),
                kind,
                text,
            });
            start = end;
        }
        cutter.finish()
    }

    fn assert_blocks(blocks: &BodyBlocks, expected: &[(u32, u32, &str, u64)]) {
        assert_eq!(blocks.as_slice().len(), expected.len());
        for (block, &(first, last, name, bytes)) in blocks.as_slice().iter().zip(expected) {
            assert_eq!(block.line_range().start().as_u32(), first);
            assert_eq!(block.line_range().end().as_u32(), last);
            assert_eq!(block.name().unwrap().line().as_u32(), first);
            assert_eq!(blocks.name_text(block), Some(name));
            assert_eq!(block.byte_len(), bytes);
        }
    }

    #[test]
    fn size_thresholds_are_not_hard_limits() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        let single = padded("Single.", 9000);
        assert_blocks(build(&mut cutter, &[&single]), &[(1, 1, "Single.", 9000)]);

        let first = padded("First. Intro:", 5000);
        let second = padded("Second.", 5000);
        let blocks = build(&mut cutter, &[&first, "\n", &second]);
        assert_blocks(blocks, &[(1, 1, "First.", 5000), (3, 3, "Second.", 5000)]);
        assert_eq!(cutter.pieces[0].gap(), GapKind::SuppressTopicCut);

        let edge = padded("Edge.", 8000);
        let blocks = build(&mut cutter, &[&edge, "\n", "Tiny.\n", "\n", &edge]);
        assert_blocks(
            blocks,
            &[
                (1, 1, "Edge.", 8000),
                (3, 3, "Tiny.", 6),
                (5, 5, "Edge.", 8000),
            ],
        );
    }

    #[test]
    fn numbered_article_gap_is_ordinary_and_does_not_force_a_cut() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        let first = padded("Intro.", 1000);
        let next = padded("第一条", 1000);
        let blocks = build(&mut cutter, &[&first, "\n", &next]);
        assert_blocks(blocks, &[(1, 3, "Intro.", 2001)]);
        assert_eq!(cutter.pieces[0].gap(), GapKind::Ordinary);
    }

    #[test]
    fn whole_body_and_size_cuts_include_intervening_whitespace() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        let first = padded("A.", 500);
        let middle = padded("A.", 498);
        for bytes in [999, 1000, 1001] {
            let last = padded("B.", bytes);
            let blocks = build(&mut cutter, &[&first, "\n", &middle, "\n", &last]);
            if bytes <= 1000 {
                assert_blocks(blocks, &[(1, 5, "A.", 1000 + bytes as u64)]);
            } else {
                assert_blocks(blocks, &[(1, 3, "A.", 999), (5, 5, "B.", 1001)]);
            }
        }
        for bytes in [6999, 7000, 7001] {
            let blank = padded("", bytes);
            let blocks = build(&mut cutter, &[&first, &blank, &first]);
            if bytes <= 7000 {
                assert_blocks(blocks, &[(1, 3, "A.", 1000 + bytes as u64)]);
            } else {
                assert_blocks(blocks, &[(1, 1, "A.", 500), (3, 3, "A.", 500)]);
            }
        }
    }

    #[test]
    fn blocks_exclude_heading_and_outer_blanks_and_restart_for_each_body() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        assert_blocks(build(&mut cutter, &["# Title\n"]), &[]);
        let lines = [
            "# New\n",
            "\n",
            "Start.\n",
            "next\n",
            &padded("end", 4000),
            &padded("Last.", 5000),
            "\n",
        ];
        assert_blocks(
            build(&mut cutter, &lines),
            &[(3, 5, "Start.", 4012), (6, 6, "Last.", 5000)],
        );
        assert_blocks(build(&mut cutter, &["Fresh.\n"]), &[(1, 1, "Fresh.", 7)]);
    }

    #[test]
    fn topic_windows_stop_at_exactly_1000_file_bytes() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        for bytes in [999, 1000, 1001] {
            let expected = if bytes < 1000 {
                std::f32::consts::FRAC_1_SQRT_2
            } else {
                0.0
            };
            let middle = padded("B.", bytes);
            let blank = padded("", bytes - 6);
            for lines in [
                &["A.\n", "\n", &middle, "\n", "A.\n"][..],
                &["A.\n", "\n", "B.\n", &blank, "B.\n", "\n", "A.\n"][..],
            ] {
                build(&mut cutter, lines);
                let pieces = &cutter.pieces;
                let end = pieces.len() - 1;
                assert_eq!(BodyPiece::span_bytes(pieces, 1..end), bytes as u64);
                assert_eq!(BodyPiece::span_bytes(pieces, end..end), 0);
                for gap in [0, end - 1] {
                    assert!((pieces[gap].similarity().unwrap() - expected).abs() < f32::EPSILON);
                }
            }
        }
    }

    #[test]
    fn set_whole_body_take_blocks_and_stage_without_names_preserve_invariants() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        assert_eq!(cutter.set_whole_body(None).as_slice(), []);

        let span = BodyParagraphSpan {
            lines: LineRange::new(LineNumber::FIRST, LineNumber::new(3).unwrap()).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(0), ByteOffset::new(42)).unwrap(),
        };
        let whole = cutter.set_whole_body(Some(span));
        assert_eq!(whole.as_slice().len(), 1);
        assert_eq!(whole.as_slice()[0].line_range(), span.lines);
        assert_eq!(whole.as_slice()[0].byte_len(), 42);
        assert_eq!(whole.as_slice()[0].name(), None);

        // Build a named BodyBlocks, take it, then stage_blocks_without_names into a fresh cutter.
        build(&mut cutter, &["Alpha.\n", "\n", "Beta.\n"]);
        let taken = cutter.take_blocks();
        assert_eq!(taken.as_slice().len(), 1);
        assert_eq!(taken.name_text(&taken.as_slice()[0]), Some("Alpha."));
        assert_eq!(cutter.blocks().as_slice(), []);

        let mut other = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let staged = other.stage_blocks_without_names(&taken);
        assert_eq!(staged.as_slice().len(), 1);
        assert_eq!(staged.name_text(&staged.as_slice()[0]), None);
        staged.extract_name(0, "Alpha.");
        assert_eq!(staged.name_text(&staged.as_slice()[0]), Some("Alpha."));
        assert_eq!(*staged, taken);
    }

    #[test]
    #[should_panic(expected = "body lines were pushed out of monotonic order")]
    fn non_monotonic_lines_panic() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Skip);
        cutter.start(TopicScoringMode::Skip, 2, 20);
        cutter.push(&BodyLine {
            number: LineNumber::new(5).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(50), ByteOffset::new(60)).unwrap(),
            kind: LineKind::Text,
            text: "second",
        });
        cutter.push(&BodyLine {
            number: LineNumber::new(2).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(10), ByteOffset::new(20)).unwrap(),
            kind: LineKind::Text,
            text: "first",
        });
        let _ = cutter.finish();
    }

    #[test]
    fn oversized_all_blank_fenced_paragraph_is_split_not_dropped() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Skip);
        let line_count = 100u32;
        let blank_line = " ".repeat(100);
        let total = u64::from(line_count) * 101;
        cutter.start(TopicScoringMode::Measure, line_count as usize, total);
        for i in 0..line_count {
            let start = u64::from(i) * 101;
            cutter.push(&BodyLine {
                number: LineNumber::new(i + 1).unwrap(),
                bytes: ByteRange::new(ByteOffset::new(start), ByteOffset::new(start + 101))
                    .unwrap(),
                kind: LineKind::Code,
                text: &blank_line,
            });
        }
        let blocks = cutter.finish();
        assert_ne!(blocks.as_slice(), []);
        assert_eq!(
            blocks.as_slice().first().unwrap().line_range().start(),
            LineNumber::FIRST
        );
        assert_eq!(
            blocks.as_slice().last().unwrap().line_range().end(),
            LineNumber::new(line_count).unwrap()
        );
    }

    #[test]
    fn oversized_paragraph_buffers_shrink_back_after_closing() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Skip);
        cutter.start(TopicScoringMode::Skip, 1, 100);
        let huge = "a".repeat(RETAINED_PARAGRAPH_TEXT_MAX * 3);
        cutter.push(&BodyLine {
            number: LineNumber::FIRST,
            bytes: ByteRange::new(ByteOffset::new(0), ByteOffset::new(huge.len() as u64)).unwrap(),
            kind: LineKind::Text,
            text: &huge,
        });
        assert!(cutter.paragraph_text.capacity() > RETAINED_PARAGRAPH_TEXT_MAX * 2);
        let _ = cutter.finish();
        assert!(cutter.paragraph_text.capacity() <= RETAINED_PARAGRAPH_TEXT_MAX * 2);
    }
}
