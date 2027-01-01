// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The blocks of one section's own body, worked out from that body when needed: the blocks with
//! their lines, bytes, and names; the streaming cutter that builds them from body lines in order;
//! body pieces and gap shapes; oversized paragraph splitting; sliding-window topic scoring; and
//! linear-time gap-depth cutting via a max Cartesian tree.

mod block_name;
mod body_piece;
mod cutter;
mod gap_depths;
mod paragraph_splitter;
mod topic_scorer;

pub use block_name::BlockName;
pub use cutter::{BlockNameMode, BodyBlockCutter, BodyLine, BodyParagraphSpan, TopicScoringMode};

use crate::base::byte::ByteRange;

use super::lines::LineRange;

use block_name::NAME_MAX_BYTES;

/// The largest body that is one block whatever its topics: 2000 file bytes.
const WHOLE_BODY_MAX_LEN: u64 = 2000;

/// Try merging a smaller block into a neighbour if the result fits.
const BLOCK_MERGE_THRESHOLD_BYTES: u64 = 500;

/// Split larger paragraphs at line boundaries and larger blocks at gaps when possible.
const BLOCK_SPLIT_THRESHOLD_BYTES: u64 = 8000;

/// The blocks of one section's own body, in line order, as [`BodyBlockCutter`] cut them: each
/// block's lines and bytes, where its name is taken from, and — when names were extracted — the
/// name's text in the owning `names` arena. A body without body-content lines has no block.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BodyBlocks {
    blocks: Vec<BodyBlock>,
    /// The text of the surviving blocks' names, in block order; each extracted [`BlockName`]
    /// holds a byte range valid in this arena and never reused across buffers.
    names: String,
}

impl BodyBlocks {
    /// Whether a section's own body of `body_len` file bytes is one block whatever its topics:
    /// it is at most 2000 bytes.
    #[must_use]
    pub fn is_whole_body(body_len: u64) -> bool {
        body_len <= WHOLE_BODY_MAX_LEN
    }

    /// The blocks, in line order.
    #[must_use]
    pub fn as_slice(&self) -> &[BodyBlock] {
        &self.blocks
    }

    /// The text of the name of `block`, one of these blocks, without the `…` a shortened name
    /// ends with; `None` when the block has no name or names were not extracted.
    #[must_use]
    pub fn name_text(&self, block: &BodyBlock) -> Option<&str> {
        let range = block.name?.text_range()?;
        self.names.get(range)
    }

    /// Extracts the name text of the block at `index` from `line_text`, the text of the line
    /// the name is taken from without its ending, as read back. Does nothing for a block without
    /// a name.
    ///
    /// # Panics
    ///
    /// Panics if the recorded byte range does not fall on valid UTF-8 boundaries of `line_text` or
    /// if the name arena offset overflows `u32`.
    #[track_caller]
    pub fn extract_name(&mut self, index: usize, line_text: &str) {
        let Some(name) = self
            .blocks
            .get_mut(index)
            .and_then(|block| block.name.as_mut())
        else {
            return;
        };
        let Some(part) = line_text.get(name.line_byte_range()) else {
            panic!("block name byte range does not fall on the line read back");
        };
        let (start, end) = Self::checked_append_name(&mut self.names, part);
        name.set_text_range(start, end);
    }

    /// Whether every named block already holds its extracted name text.
    #[must_use]
    pub fn has_extracted_names(&self) -> bool {
        self.blocks
            .iter()
            .all(|block| block.name().is_none_or(|name| name.text_range().is_some()))
            && (!self.blocks.iter().any(|block| block.name().is_some()) || !self.names.is_empty())
    }

    /// Empties the blocks and name arena for the next body.
    fn clear(&mut self) {
        self.blocks.clear();
        self.names.clear();
    }

    /// Reserves room for `block_count` blocks and `name_bytes` bytes of name text.
    fn reserve_for_blocks(&mut self, block_count: usize, name_bytes: usize) {
        self.blocks.reserve(block_count);
        self.names.reserve(name_bytes);
    }

    /// Appends one unnamed block directly (used by [`BodyBlockCutter::set_whole_body`]).
    fn push_unnamed_block(&mut self, block: BodyBlock) {
        self.blocks.push(block);
    }

    /// Appends one block together with its optional name and extracted name text, checking arena
    /// offset bounds before mutating `self.names`.
    #[track_caller]
    fn push_block(
        &mut self,
        lines: LineRange,
        bytes: ByteRange,
        mut name: Option<BlockName>,
        name_text: Option<&str>,
    ) {
        if let (Some(block_name), Some(text)) = (&mut name, name_text) {
            let (start, end) = Self::checked_append_name(&mut self.names, text);
            block_name.set_text_range(start, end);
        }
        self.blocks.push(BodyBlock::new(lines, bytes, name));
    }

    /// Copies all blocks from `stored` into `self` with every [`BlockName`]'s arena range
    /// cleared so indices from `stored.names` are never reused in `self.names`.
    fn copy_without_names_from(&mut self, stored: &Self, reserve_names: bool) {
        self.clear();
        let count = stored.blocks.len();
        let name_bytes = if reserve_names {
            count.min(256).saturating_mul(NAME_MAX_BYTES)
        } else {
            0
        };
        self.reserve_for_blocks(count, name_bytes);
        for &block in &stored.blocks {
            self.blocks.push(block.without_name_text());
        }
    }

    /// Validates `u32` bounds before appending `part` to `names`.
    #[track_caller]
    fn checked_append_name(names: &mut String, part: &str) -> (u32, u32) {
        let start = names.len();
        let end = start
            .checked_add(part.len())
            .unwrap_or_else(|| panic!("block name arena length overflow"));
        let start_u32 =
            u32::try_from(start).unwrap_or_else(|_| panic!("block name arena offset exceeds u32"));
        let end_u32 =
            u32::try_from(end).unwrap_or_else(|_| panic!("block name arena offset exceeds u32"));
        names.push_str(part);
        (start_u32, end_u32)
    }
}

/// One block of a body: its lines, from its first piece's first line through its last piece's
/// last line, the blank lines between them included; its bytes in the file over the same lines;
/// and where its name is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BodyBlock {
    lines: LineRange,
    bytes: ByteRange,
    name: Option<BlockName>,
}

impl BodyBlock {
    /// Creates one block spanning `lines` and `bytes` with optional `name`.
    #[must_use]
    const fn new(lines: LineRange, bytes: ByteRange, name: Option<BlockName>) -> Self {
        Self { lines, bytes, name }
    }

    /// Returns a copy with any arena text range cleared from `name`.
    #[must_use]
    const fn without_name_text(self) -> Self {
        Self {
            name: match self.name {
                Some(name) => Some(name.without_text()),
                None => None,
            },
            ..self
        }
    }

    /// The lines of the block.
    #[must_use]
    pub const fn line_range(&self) -> LineRange {
        self.lines
    }

    /// The block's bytes in the file, as `bytes=` counts them: from the start of its first line
    /// through the end of its last, the blank lines between included.
    #[must_use]
    pub const fn byte_len(&self) -> u64 {
        self.bytes.len()
    }

    /// Where the block's name is taken from; `None` when no line of its first piece gives one.
    #[must_use]
    pub fn name(&self) -> Option<&BlockName> {
        self.name.as_ref()
    }

    /// Whether the block's name was shortened and is written with a `…` after it.
    #[must_use]
    pub fn has_shortened_name(&self) -> bool {
        self.name.as_ref().is_some_and(BlockName::is_shortened)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkReader};
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::{FileFormat, LineKind};
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutReader, LayoutScanner, LineNumber, LineRange, ScanPlan,
        ScanScratchPool, Section,
    };

    use super::{BlockNameMode, BodyBlock, BodyBlockCutter, BodyLine, TopicScoringMode};

    /// The layout of `file`, scanned as `markup` with `plan` on `threads` threads.
    fn scan(reader: &ChunkReader, markup: FileFormat, plan: ScanPlan, threads: usize) -> Layout {
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
        let options = LayoutOptions {
            format: markup,
            plan,
        };
        LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    fn lines(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    /// The lines of the blocks of the whole file's own body, the file of `bytes` read as
    /// `markup`.
    fn root_block_lines(bytes: &[u8], markup: FileFormat) -> Vec<LineRange> {
        let file = ChunkFile::write(bytes, utf8());
        let plan = ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES;
        let layout = scan(file.reader(), markup, plan, 1);
        let pool = ChunkPool::new();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        let mut cutter = BodyBlockCutter::new(markup, BlockNameMode::Skip);
        layout_reader
            .read_body_blocks(&layout.root(), &mut cutter)
            .unwrap()
            .as_slice()
            .iter()
            .map(BodyBlock::line_range)
            .collect()
    }

    /// The name of the first block of the Markdown file of `text` and a newline, as written:
    /// with its `…` when it was shortened.
    fn first_block_name(text: &str) -> String {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(b'\n');
        let file = ChunkFile::write(&bytes, utf8());
        let plan = ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES;
        let layout = scan(file.reader(), FileFormat::Markdown, plan, 1);
        let pool = ChunkPool::new();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Extract);
        let blocks = layout_reader
            .read_body_blocks(&layout.root(), &mut cutter)
            .unwrap();
        let block = blocks.as_slice().first().unwrap();
        let mut name = blocks.name_text(block).unwrap().to_owned();
        if block.has_shortened_name() {
            name.push('…');
        }
        name
    }

    fn columns(text: &str) -> usize {
        text.chars().map(|c| if c.is_ascii() { 1 } else { 2 }).sum()
    }

    struct TestDocument {
        bytes: Vec<u8>,
        next_line: u32,
    }

    impl TestDocument {
        fn new() -> Self {
            Self {
                bytes: Vec::new(),
                next_line: 1,
            }
        }

        fn line(&mut self, text: &str) -> u32 {
            let number = self.next_line;
            self.bytes.extend_from_slice(text.as_bytes());
            self.bytes.push(b'\n');
            self.next_line += 1;
            number
        }

        fn blank(&mut self) -> u32 {
            self.line("")
        }

        fn words(&mut self, word: &str, repeats: usize) -> u32 {
            self.line(&repeated(word, repeats))
        }

        fn words_ending(&mut self, word: &str, repeats: usize, ending: &str) -> u32 {
            let mut text = repeated(word, repeats);
            text.push_str(ending);
            self.line(&text)
        }

        fn len(&self) -> u64 {
            u64::try_from(self.bytes.len()).unwrap()
        }
    }

    fn repeated(word: &str, repeats: usize) -> String {
        let mut text = String::new();
        for index in 0..repeats {
            if index > 0 {
                text.push(' ');
            }
            text.push_str(word);
        }
        text
    }

    fn line_bytes(text: &str) -> u64 {
        u64::try_from(text.len()).unwrap() + 1
    }

    fn words_bytes(word: &str, repeats: usize) -> u64 {
        line_bytes(&repeated(word, repeats))
    }

    #[test]
    fn extract_mode_and_skip_plus_extract_name_produce_identical_body_blocks() {
        let mut doc = TestDocument::new();
        doc.words("alpha", 100);
        doc.blank();
        doc.words("alpha", 100);
        let file = ChunkFile::write(&doc.bytes, utf8());
        let layout = scan(file.reader(), FileFormat::Plain, ScanPlan::PREFIX_HASHES, 1);
        let pool = ChunkPool::new();
        let reader = LayoutReader::new(file.reader(), &pool);
        let mut extract_cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let extracted = reader
            .read_body_blocks(&layout.root(), &mut extract_cutter)
            .unwrap()
            .clone();

        let mut skip_cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Skip);
        let line1 = repeated("alpha", 100);
        let l1_len = line_bytes(&line1);
        skip_cutter.start(TopicScoringMode::Skip, 3, doc.len());
        skip_cutter.push(&BodyLine {
            number: LineNumber::FIRST,
            bytes: ByteRange::new(ByteOffset::new(0), ByteOffset::new(l1_len)).unwrap(),
            kind: LineKind::Text,
            text: &line1,
        });
        skip_cutter.push(&BodyLine {
            number: LineNumber::new(2).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(l1_len), ByteOffset::new(l1_len + 1)).unwrap(),
            kind: LineKind::Blank,
            text: "",
        });
        skip_cutter.push(&BodyLine {
            number: LineNumber::new(3).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(l1_len + 1), ByteOffset::new(doc.len())).unwrap(),
            kind: LineKind::Text,
            text: &line1,
        });
        let mut skipped = skip_cutter.finish().clone();
        skipped.extract_name(0, &line1);

        assert_eq!(extracted, skipped);
        assert_eq!(
            extracted.names.len(),
            extracted.name_text(&extracted.as_slice()[0]).unwrap().len()
        );
    }

    #[test]
    fn extract_name_rejects_mismatched_line_text_without_mutating_arena() {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Skip);
        cutter.start(TopicScoringMode::Skip, 1, 10);
        cutter.push(&BodyLine {
            number: LineNumber::FIRST,
            bytes: ByteRange::new(ByteOffset::new(0), ByteOffset::new(10)).unwrap(),
            kind: LineKind::Text,
            text: "HelloWorld",
        });
        let mut blocks = cutter.finish().clone();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            blocks.extract_name(0, "Hi");
        }));
        assert!(panic.is_err());
        assert_eq!(blocks.name_text(&blocks.as_slice()[0]), None);
        assert_eq!(blocks.names, "");
    }

    #[test]
    fn stage_blocks_without_names_never_reuses_old_arena_offsets() {
        let mut src = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        src.start(TopicScoringMode::Skip, 1, 10);
        src.push(&BodyLine {
            number: LineNumber::FIRST,
            bytes: ByteRange::new(ByteOffset::new(0), ByteOffset::new(6)).unwrap(),
            kind: LineKind::Text,
            text: "Alpha",
        });
        let stored = src.finish().clone();
        assert_eq!(stored.name_text(&stored.as_slice()[0]), Some("Alpha"));

        let mut dst = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let staged = dst.stage_blocks_without_names(&stored);
        assert_eq!(staged.name_text(&staged.as_slice()[0]), None);
        staged.names.push_str("ZZZZZ");
        assert_eq!(staged.name_text(&staged.as_slice()[0]), None);
    }

    #[test]
    fn small_body_is_one_block_from_the_line_kinds_alone() {
        let text = "# Title\n\nfirst paragraph\n\n- item\n- item\n\nlast words\n\n## Next\n";
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let layout = scan(file.reader(), FileFormat::Markdown, ScanPlan::HEADINGS, 1);
        let pool = ChunkPool::new();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        let section = Section::at_heading(&layout, 0).unwrap();
        let mut cutter = BodyBlockCutter::new(FileFormat::Markdown, BlockNameMode::Skip);
        let blocks: Vec<LineRange> = layout_reader
            .read_body_blocks(&section, &mut cutter)
            .unwrap()
            .as_slice()
            .iter()
            .map(BodyBlock::line_range)
            .collect();
        assert_eq!(blocks, [lines(3, 8)]);
        let next = Section::at_heading(&layout, 1).unwrap();
        assert_eq!(
            layout_reader
                .read_body_blocks(&next, &mut cutter)
                .unwrap()
                .as_slice(),
            []
        );
    }

    #[test]
    fn body_of_at_most_2000_bytes_is_one_block() {
        let mut doc = TestDocument::new();
        let start = doc.words("apple", 20);
        let between = doc.blank();
        let end = doc.words("apple", 20);
        let len = doc.len();
        assert!(len <= 2000, "{len}");
        assert!(between > start && between < end);
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(start, end)]
        );
    }

    #[test]
    fn two_topics_over_2000_bytes_are_cut_apart() {
        let mut doc = TestDocument::new();
        let left_start = doc.words("apple", 100);
        doc.blank();
        let left_end = doc.words("apple", 167);
        let between = doc.blank();
        let right_start = doc.words("zebra", 167);
        doc.blank();
        let right_end = doc.words("zebra", 100);
        let left_len = words_bytes("apple", 100) + 1 + words_bytes("apple", 167);
        let right_len = words_bytes("zebra", 167) + 1 + words_bytes("zebra", 100);
        assert!(left_len > 1000, "{left_len}");
        assert!(right_len > 1000, "{right_len}");
        assert!(doc.len() > 2000, "{}", doc.len());
        assert_eq!(doc.len(), left_len + 1 + right_len);
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(left_start, left_end), lines(right_start, right_end)]
        );
        assert!(between > left_end && between < right_start);
    }

    #[test]
    fn two_topics_of_at_most_2000_bytes_stay_one_block() {
        let mut doc = TestDocument::new();
        let start = doc.words("apple", 20);
        doc.blank();
        doc.words("apple", 20);
        doc.blank();
        doc.words("zebra", 20);
        doc.blank();
        let end = doc.words("zebra", 20);
        assert!(doc.len() <= 2000, "{}", doc.len());
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(start, end)]
        );
    }

    #[test]
    fn colon_ending_is_not_a_topic_cut() {
        let mut doc = TestDocument::new();
        let start = doc.words("apple", 100);
        doc.blank();
        let edge = doc.words_ending("apple", 167, ":");
        doc.blank();
        doc.words("zebra", 167);
        doc.blank();
        let end = doc.words("zebra", 100);
        let len = doc.len();
        assert!(len > 2000, "{len}");
        assert!(len <= 8000, "{len}");
        let edge_len = line_bytes(&format!("{}:", repeated("apple", 167)));
        assert!(words_bytes("apple", 100) + 1 + edge_len > 1000);
        assert_eq!(edge, start + 2);
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(start, end)]
        );
    }

    #[test]
    fn block_over_8000_bytes_is_split() {
        let mut doc = TestDocument::new();
        let first = doc.words("apple", 500);
        doc.blank();
        let second = doc.words("apple", 500);
        doc.blank();
        let third = doc.words("apple", 500);
        assert!(doc.len() > 8000, "{}", doc.len());
        assert!(words_bytes("apple", 500) <= 8000);
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(first, first), lines(second, third)]
        );
    }

    #[test]
    fn short_middle_block_merges_into_a_neighbour() {
        let mut doc = TestDocument::new();
        let left_start = doc.words("apple", 100);
        doc.blank();
        doc.words("apple", 167);
        doc.blank();
        let middle = doc.words("mango", 30);
        doc.blank();
        let right_start = doc.words("zebra", 167);
        doc.blank();
        let right_end = doc.words("zebra", 100);
        let left_len = words_bytes("apple", 100) + 1 + words_bytes("apple", 167);
        let middle_len = words_bytes("mango", 30);
        let right_len = words_bytes("zebra", 167) + 1 + words_bytes("zebra", 100);
        assert!(middle_len < 500, "{middle_len}");
        assert!(left_len + 1 + middle_len <= 8000);
        assert!(middle_len + 1 + right_len <= 8000);
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![lines(left_start, middle), lines(right_start, right_end)]
        );
    }

    #[test]
    fn short_middle_block_stays_when_both_merges_exceed_8000() {
        let mut doc = TestDocument::new();
        let left_start = doc.words("apple", 167);
        doc.blank();
        let left_end = doc.words("apple", 1107);
        doc.blank();
        let middle = doc.words("mango", 60);
        doc.blank();
        let right_start = doc.words("zebra", 1107);
        doc.blank();
        let right_end = doc.words("zebra", 167);
        let left_len = words_bytes("apple", 167) + 1 + words_bytes("apple", 1107);
        let middle_len = words_bytes("mango", 60);
        let right_len = words_bytes("zebra", 1107) + 1 + words_bytes("zebra", 167);
        assert!(middle_len < 500, "{middle_len}");
        assert!(left_len <= 8000 && right_len <= 8000);
        assert!(
            left_len + 1 + middle_len > 8000,
            "{}",
            left_len + 1 + middle_len
        );
        assert!(
            middle_len + 1 + right_len > 8000,
            "{}",
            middle_len + 1 + right_len
        );
        assert_eq!(
            root_block_lines(&doc.bytes, FileFormat::Plain),
            vec![
                lines(left_start, left_end),
                lines(middle, middle),
                lines(right_start, right_end),
            ]
        );
    }

    #[test]
    fn oversized_fenced_paragraph_is_split_at_its_blank_line() {
        let mut doc = TestDocument::new();
        let start = doc.line("```");
        for _ in 0..40 {
            doc.line(&"c".repeat(99));
        }
        let blank = doc.blank();
        for _ in 0..40 {
            doc.line(&"c".repeat(99));
        }
        let end = doc.line("```");
        assert_eq!(doc.len(), 8009);
        assert!(doc.len() > 8000);
        let blocks = root_block_lines(&doc.bytes, FileFormat::Markdown);
        assert_eq!(blocks.len(), 2, "{blocks:?}");
        let first = blocks.first().unwrap();
        let second = blocks.get(1).unwrap();
        assert_eq!(first.start().as_u32(), start);
        assert_eq!(first.end().as_u32() + 1, blank);
        assert_eq!(second.start().as_u32(), blank + 1);
        assert_eq!(second.end().as_u32(), end);
    }

    #[test]
    fn block_name_keeps_the_version_in_the_first_sentence() {
        let name = first_block_name("Install v1.2 now. More words follow.");
        assert!(name.contains("v1.2"), "{name}");
        assert!(name.contains("now"), "{name}");
        assert!(!name.contains("More"), "{name}");
        assert_eq!(name, "Install v1.2 now.");
    }

    #[test]
    fn block_name_wider_than_40_columns_breaks_before_the_ellipsis() {
        let spaced = format!("{} {}", "a".repeat(20), "b".repeat(25));
        assert!(columns(&spaced) > 40);
        let spaced_name = first_block_name(&spaced);
        assert_eq!(spaced_name, format!("{} …", "a".repeat(20)));
        assert!(spaced_name.ends_with('\u{2026}'));

        let marked = format!("{}、{}.", "a".repeat(19), "b".repeat(30));
        assert!(columns(&marked) > 40);
        let marked_name = first_block_name(&marked);
        let kept = marked_name.strip_suffix('\u{2026}').unwrap();
        assert_eq!(kept, format!("{}、", "a".repeat(19)));
        assert!((20..=40).contains(&columns(kept)), "{}", columns(kept));
        assert!(kept.ends_with('、'));

        let comma = format!("{}，{}.", "甲".repeat(10), "乙".repeat(20));
        assert!(columns(&comma) > 40);
        let comma_name = first_block_name(&comma);
        assert_eq!(
            comma_name.strip_suffix('\u{2026}').unwrap(),
            format!("{}，", "甲".repeat(10))
        );

        let colon = format!("{}: {}.", "a".repeat(22), "b".repeat(30));
        let colon_name = first_block_name(&colon);
        assert!(colon_name.ends_with('\u{2026}'));
        assert!(colon_name.strip_suffix('\u{2026}').unwrap().ends_with(": "));
    }
}
