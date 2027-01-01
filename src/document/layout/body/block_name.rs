// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Block naming: which line and byte span of a block's first piece supply its name, and how a
//! long name is shortened to its first sentence and at most 40 columns.

use std::ops::Range;

use crate::document::format::{FileFormat, LineKind};
use crate::document::layout::lines::LineNumber;

/// The most columns a block's name takes before it is shortened: 40. An ASCII character is one
/// column, any other character two.
const NAME_MAX_COLUMNS: usize = 40;

/// The most bytes a name's text takes: 40 columns of characters of up to four bytes for two
/// columns, or one byte for one.
pub const NAME_MAX_BYTES: usize = NAME_MAX_COLUMNS * 2;

/// The fewest columns a shortened name keeps when it is cut after a space or a mark that
/// separates clauses: 20.
const NAME_BREAK_MIN_COLUMNS: usize = 20;

/// Where a block's name is: the line of the block's first piece it is taken from, the byte range
/// of that line's text it is, whether a `…` goes after it, and where its text is inside its
/// owning [`BodyBlocks`](super::BodyBlocks) arena once taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockName {
    line: LineNumber,
    /// Where the part starts in the line's text, without its ending.
    start: u32,
    /// Where the part ends in the line's text.
    end: u32,
    is_shortened: bool,
    /// Where the name's text is in the owning `BodyBlocks::names`; `None` until taken.
    text: Option<(u32, u32)>,
}

impl BlockName {
    /// Creates a block name without extracted text in any arena.
    #[must_use]
    pub const fn new(line: LineNumber, start: u32, end: u32, is_shortened: bool) -> Self {
        Self {
            line,
            start,
            end,
            is_shortened,
            text: None,
        }
    }

    /// The name a line of `kind` reading `line_text`, without its line ending, gives a block in
    /// `format`, as where it lies in the line: its [`FileFormat::block_name_source`], trimmed,
    /// and shortened to its first sentence and at most 40 columns, without the `…` a shortened
    /// name ends with, and whether it was shortened; `None` when the line gives no name or a
    /// blank one. [`FileFormat::block_name_source`] takes markup off the start of the line
    /// only, so its text ends the line.
    #[must_use]
    pub fn locate(format: FileFormat, kind: LineKind, line_text: &str) -> Option<BlockNameSpan> {
        let text = format.block_name_source(kind, line_text)?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (kept, is_shortened) = Self::shortened_part(trimmed);
        let start = line_text.len().saturating_sub(text.trim_start().len());
        Some(BlockNameSpan {
            byte_range: start..start + kept.len(),
            is_shortened,
        })
    }

    /// The line the name is taken from.
    #[must_use]
    pub const fn line(&self) -> LineNumber {
        self.line
    }

    /// Whether the name was shortened, so that a `…` goes after its text.
    #[must_use]
    pub const fn is_shortened(&self) -> bool {
        self.is_shortened
    }

    /// The byte range within the source line's text, without its ending.
    #[must_use]
    pub const fn line_byte_range(&self) -> Range<usize> {
        self.start as usize..self.end as usize
    }

    /// The byte range within the owning `BodyBlocks::names` arena, if extracted.
    #[must_use]
    pub const fn text_range(&self) -> Option<Range<usize>> {
        match self.text {
            Some((start, end)) => Some(start as usize..end as usize),
            None => None,
        }
    }

    /// Records the byte range in the owning `BodyBlocks::names` arena.
    pub fn set_text_range(&mut self, start: u32, end: u32) {
        self.text = Some((start, end));
    }

    /// Returns a copy with its arena text range cleared so indices cannot be reused across
    /// buffers.
    #[must_use]
    pub const fn without_text(self) -> Self {
        Self { text: None, ..self }
    }

    /// What a name keeps of `text`, and whether a `…` goes after it: the first sentence, which
    /// ends at the first `。！？.!?` or at the end of the text, a `.` with a digit on each side,
    /// as in `v1.2`, not ending it; shortened when it is wider than 40 columns: after the last
    /// whitespace or mark of `、，,;；：:` that ends between column 20 and column 40, or else
    /// after column 40. Computed in a single pass.
    fn shortened_part(text: &str) -> (&str, bool) {
        let mut previous = None;
        let mut chars = text.char_indices().peekable();
        let mut columns = 0;
        let mut cut = None;
        while let Some((index, c)) = chars.next() {
            let width = if c.is_ascii() { 1 } else { 2 };
            if columns + width > NAME_MAX_COLUMNS {
                return (text.get(..cut.unwrap_or(index)).unwrap_or_default(), true);
            }
            columns += width;
            let next = chars.peek().map(|&(_, next)| next);
            let is_decimal_point = c == '.'
                && previous.is_some_and(|previous: char| previous.is_ascii_digit())
                && next.is_some_and(|next| next.is_ascii_digit());
            if matches!(c, '。' | '！' | '？' | '.' | '!' | '?') && !is_decimal_point {
                return (text.get(..index + c.len_utf8()).unwrap_or(text), false);
            }
            // A long name is preferably cut after whitespace or one of `、，,;；：:`.
            if (NAME_BREAK_MIN_COLUMNS..=NAME_MAX_COLUMNS).contains(&columns)
                && (c.is_whitespace() || matches!(c, '、' | '，' | ',' | ';' | '；' | '：' | ':'))
            {
                cut = Some(index + c.len_utf8());
            }
            previous = Some(c);
        }
        (text, false)
    }
}

/// The byte range of a line's text a block's name is, as [`BlockName::locate`] gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockNameSpan {
    /// Where the part lies in the line's text, without its ending.
    pub byte_range: Range<usize>,
    /// Whether the part was shortened, so that a `…` goes after it.
    pub is_shortened: bool,
}

#[cfg(test)]
mod tests {
    use crate::document::format::{FileFormat, LineKind};

    use super::{BlockName, NAME_BREAK_MIN_COLUMNS, NAME_MAX_COLUMNS};

    /// Two-pass reference implementation to verify single-pass equivalence.
    fn reference_shortened_part(text: &str) -> (&str, bool) {
        let mut previous = None;
        let mut chars = text.char_indices().peekable();
        let mut sentence = text;
        let mut columns = 0;
        while let Some((index, c)) = chars.next() {
            let width = if c.is_ascii() { 1 } else { 2 };
            if columns + width > NAME_MAX_COLUMNS {
                break;
            }
            columns += width;
            let next = chars.peek().map(|&(_, next)| next);
            let is_decimal_point = c == '.'
                && previous.is_some_and(|previous: char| previous.is_ascii_digit())
                && next.is_some_and(|next| next.is_ascii_digit());
            if matches!(c, '。' | '！' | '？' | '.' | '!' | '?') && !is_decimal_point {
                sentence = text.get(..index + c.len_utf8()).unwrap_or(text);
                break;
            }
            previous = Some(c);
        }
        let mut columns = 0;
        let mut cut = None;
        for (index, c) in sentence.char_indices() {
            let width = if c.is_ascii() { 1 } else { 2 };
            if columns + width > NAME_MAX_COLUMNS {
                return (
                    sentence.get(..cut.unwrap_or(index)).unwrap_or_default(),
                    true,
                );
            }
            columns += width;
            if (NAME_BREAK_MIN_COLUMNS..=NAME_MAX_COLUMNS).contains(&columns)
                && (c.is_whitespace() || matches!(c, '、' | '，' | ',' | ';' | '；' | '：' | ':'))
            {
                cut = Some(index + c.len_utf8());
            }
        }
        (sentence, false)
    }

    #[test]
    fn single_pass_shortened_part_matches_two_pass_reference() {
        let cases = [
            "Short sentence.",
            "Install v1.2 now. More words follow.",
            "No punctuation and short",
            &"a".repeat(40),
            &"a".repeat(41),
            &format!("{} {}", "a".repeat(19), "b".repeat(25)),
            &format!("{} {}", "a".repeat(20), "b".repeat(25)),
            &format!("{} {}", "a".repeat(39), "b".repeat(5)),
            &format!("{} {}", "a".repeat(40), "b".repeat(5)),
            &format!("{}、{}.", "a".repeat(19), "b".repeat(30)),
            &format!("{}，{}.", "甲".repeat(10), "乙".repeat(20)),
            &format!("{}。{}", "甲".repeat(19), "乙".repeat(10)),
            &format!("{}。{}", "甲".repeat(20), "乙".repeat(10)),
            &format!("{}v1.2 {}", "a".repeat(35), "b".repeat(10)),
            &format!("{}: {}.", "a".repeat(22), "b".repeat(30)),
            &format!("{}；{}", "甲".repeat(10), "乙".repeat(20)),
            &"甲".repeat(21),
            &format!("{}甲", "a".repeat(39)),
        ];
        for case in cases {
            assert_eq!(
                BlockName::shortened_part(case),
                reference_shortened_part(case),
                "mismatch for {case:?}"
            );
        }
    }

    #[test]
    fn locate_skips_fence_and_blank_and_strips_list_marker() {
        assert_eq!(
            BlockName::locate(FileFormat::Markdown, LineKind::FenceMarker, "```rust"),
            None
        );
        assert_eq!(
            BlockName::locate(FileFormat::Markdown, LineKind::Text, "   \t  "),
            None
        );
        let line = "  - First item. Second.";
        let span = BlockName::locate(FileFormat::Markdown, LineKind::ListItem, line).unwrap();
        assert_eq!(&line[span.byte_range], "First item.");
        assert!(!span.is_shortened);
    }
}
