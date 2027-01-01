// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headings: an entry of the finished file-level heading table, the per-chunk headings built
//! from a chunk's heading lines in one pass with their texts in one shared buffer, and the
//! normalization that headings, and the headings a caller requests, are compared by.

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU32;
use std::ops::Range;
use std::sync::Arc;

use unicode_normalization::{self, UnicodeNormalization};

use crate::base::byte::ByteOffset;
use crate::document::format::{FileFormat, Format, HeadingLevel};
use crate::document::layout::ScanPlan;
use crate::document::layout::lines::LineNumber;

/// An entry of a finished heading table: its line number and byte offset, its level, its
/// precomputed section end and parent index, its text, and the normalized text it is compared
/// by.
///
/// The text is kept in a buffer the headings of one chunk share, and so is the normalized
/// text when the scan worked it out; otherwise the heading normalizes its text each time it is
/// compared.
#[derive(Clone)]
pub struct Heading {
    line: LineNumber,
    offset: ByteOffset,
    level: HeadingLevel,
    /// Precomputed exclusive heading index where this heading's section ends in its table.
    section_heading_end: u32,
    /// Precomputed 1-based heading index of the immediate parent heading (`None` at top level).
    parent: Option<NonZeroU32>,
    /// The texts of the headings of the chunk the heading was scanned in.
    texts: Arc<str>,
    /// Where the heading's text is in `texts`.
    text: TextSpan,
    /// Where the text the heading is compared by is in `texts`: its own with the format's marks
    /// stripped, normalized when `is_normalized`.
    compared: TextSpan,
    /// Whether the scan normalized the text it is compared by; otherwise it is normalized each
    /// time.
    is_normalized: bool,
}

impl Heading {
    /// The number of the heading line.
    #[must_use]
    pub fn line_number(&self) -> LineNumber {
        self.line
    }

    /// Where the heading line starts in the file.
    #[must_use]
    pub fn offset(&self) -> ByteOffset {
        self.offset
    }

    /// The level of the heading.
    #[must_use]
    pub fn level(&self) -> HeadingLevel {
        self.level
    }

    /// The heading line with surrounding whitespace taken off, marks included, such as
    /// `## Daily use`.
    #[must_use]
    pub fn text(&self) -> &str {
        self.text.slice(&self.texts)
    }

    /// The text the heading is compared by: its marks stripped, then normalized, such as
    /// `daily use`. It is borrowed when the scan normalized it, or when normalizing changes
    /// nothing; otherwise it is normalized now.
    #[must_use]
    pub fn normalized(&self) -> Cow<'_, str> {
        let text = self.compared.slice(&self.texts);
        if self.is_normalized {
            Cow::Borrowed(text)
        } else {
            Heading::normalize(text)
        }
    }

    /// Precomputed exclusive heading index where this heading's section ends in its table.
    #[must_use]
    pub fn section_heading_end(&self) -> usize {
        self.section_heading_end as usize
    }

    /// Precomputed heading index of the immediate parent heading, or `None` for a top-level
    /// heading.
    #[must_use]
    pub fn parent_index(&self) -> Option<usize> {
        self.parent.map(|index| (index.get() - 1) as usize)
    }

    /// A copy of this heading placed on line `line` at byte `offset`, with tree links cleared
    /// for rebuilding by [`HeadingTableBuilder`](super::HeadingTableBuilder).
    #[must_use]
    pub fn to_position(&self, line: u32, offset: ByteOffset) -> Option<Self> {
        let mut copy = self.clone();
        copy.line = LineNumber::new(line)?;
        copy.offset = offset;
        copy.section_heading_end = 0;
        copy.parent = None;
        Some(copy)
    }

    /// Sets the precomputed section end and parent index during table finalization.
    pub fn set_tree_links(&mut self, section_heading_end: u32, parent: Option<NonZeroU32>) {
        self.section_heading_end = section_heading_end;
        self.parent = parent;
    }

    /// Sets the precomputed exclusive heading index where this heading's section ends.
    pub fn set_section_heading_end(&mut self, section_heading_end: u32) {
        self.section_heading_end = section_heading_end;
    }

    /// Whether this heading's raw text or NFKC-normalized text contains `'>'`.
    pub fn may_contain_angle_bracket(&self) -> bool {
        let raw = self.text();
        if raw.as_bytes().contains(&b'>') {
            return true;
        }
        if raw.is_ascii() || unicode_normalization::is_nfkc(raw) {
            return false;
        }
        if self.is_normalized {
            self.compared.slice(&self.texts).as_bytes().contains(&b'>')
        } else {
            raw.nfkc().any(|c| c == '>')
        }
    }

    /// Normalizes heading text for comparison, the part that is the same in every format:
    /// NFKC, then Unicode lowercase, then each run of whitespace made one space and whitespace
    /// at either end taken off. Text that is not already normalized is built in one string.
    /// The format's heading marks must already be stripped. Text that is already normalized
    /// comes back borrowed, so a caller can tell it needs no copy.
    #[must_use]
    pub fn normalize(text: &str) -> Cow<'_, str> {
        if Self::is_normalized(text) {
            return Cow::Borrowed(text);
        }
        let mut normalized = String::with_capacity(text.len());
        Self::write_normalized(text, &mut normalized);
        Cow::Owned(normalized)
    }

    /// Strips `format`'s heading marks from `text`, then runs [`Heading::normalize`].
    #[must_use]
    pub fn strip_and_normalize(format: FileFormat, text: &str) -> String {
        Self::normalize(format.strip_heading_marks(text)).into_owned()
    }

    /// The bytes of `whole` that `part` is, when `part` is a slice of it.
    fn range_within(whole: &str, part: &str) -> Option<Range<usize>> {
        let start = part.as_ptr().addr().checked_sub(whole.as_ptr().addr())?;
        let end = start.checked_add(part.len())?;
        (end <= whole.len()).then_some(start..end)
    }

    /// Whether [`Heading::normalize`] leaves `text` as it is: it is NFKC, has no character
    /// that lowercases to something else, and has no whitespace but single spaces between
    /// words.
    fn is_normalized(text: &str) -> bool {
        if text.is_ascii() {
            let mut after_space = true;
            for byte in text.bytes() {
                if is_ascii_unicode_whitespace(byte) {
                    if byte != b' ' || after_space {
                        return false;
                    }
                    after_space = true;
                } else if byte.is_ascii_uppercase() {
                    return false;
                } else {
                    after_space = false;
                }
            }
            return text.is_empty() || !after_space;
        }
        let mut after_space = true;
        for c in text.chars() {
            if c.is_whitespace() {
                if c != ' ' || after_space {
                    return false;
                }
                after_space = true;
            } else {
                let mut lowercase = c.to_lowercase();
                if lowercase.next() != Some(c) || lowercase.next().is_some() {
                    return false;
                }
                after_space = false;
            }
        }
        (text.is_empty() || !after_space) && unicode_normalization::is_nfkc(text)
    }

    /// Writes `text` normalized into `out` after `out`'s existing content.
    fn write_normalized(text: &str, out: &mut String) {
        let start = out.len();
        if text.is_ascii() {
            let mut pending_space = false;
            for byte in text.bytes() {
                if is_ascii_unicode_whitespace(byte) {
                    if out.len() > start {
                        pending_space = true;
                    }
                    continue;
                }
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(char::from(byte.to_ascii_lowercase()));
            }
            return;
        }
        // Stream NFKC + per-char lowercasing directly into `out`. Greek `'Σ'` (U+03A3) is the
        // only locale-independent context-sensitive lowercase mapping in Unicode; if it occurs
        // in the NFKC stream, delegate to `str::to_lowercase` for full UCD Case_Ignorable
        // handling and linear time.
        let mut pending_space = false;
        let mut saw_sigma = false;
        for c in text.nfkc() {
            if c == 'Σ' {
                saw_sigma = true;
                break;
            }
            for lower in c.to_lowercase() {
                Self::push_collapsed(out, start, lower, &mut pending_space);
            }
        }
        if saw_sigma {
            out.truncate(start);
            let composed: String = text.nfkc().collect();
            let mut pending_space = false;
            for lower in composed.to_lowercase().chars() {
                Self::push_collapsed(out, start, lower, &mut pending_space);
            }
        }
    }

    /// Appends `c` to `out`, making a run of whitespace one space and taking whitespace at
    /// either end of the segment starting at `start` off. `pending_space` is a space owed
    /// before the next word.
    fn push_collapsed(out: &mut String, start: usize, c: char, pending_space: &mut bool) {
        if c.is_whitespace() {
            if out.len() > start {
                *pending_space = true;
            }
            return;
        }
        if *pending_space {
            out.push(' ');
            *pending_space = false;
        }
        out.push(c);
    }
}

impl PartialEq for Heading {
    /// The same heading line, offset and level, text and normalized text, wherever the texts
    /// are kept.
    fn eq(&self, other: &Self) -> bool {
        self.line == other.line
            && self.offset == other.offset
            && self.level == other.level
            && self.text() == other.text()
            && self.normalized() == other.normalized()
    }
}
impl Eq for Heading {}

impl fmt::Debug for Heading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Heading")
            .field("line", &self.line)
            .field("offset", &self.offset)
            .field("level", &self.level)
            .field("text", &self.text())
            .field("compared", &self.compared)
            .finish_non_exhaustive()
    }
}

/// A heading collected during a single chunk's scan, before chunks are merged into a
/// [`HeadingTable`](super::HeadingTable): its line is the 0-based index in the chunk's line
/// table, and it carries no table-wide section end or parent links.
#[derive(Clone)]
pub struct ChunkHeading {
    index: u32,
    offset: ByteOffset,
    level: HeadingLevel,
    /// The texts of the headings of the chunk the heading was scanned in.
    texts: Arc<str>,
    /// Where the heading's text is in `texts`.
    text: TextSpan,
    /// Where the text the heading is compared by is in `texts`: its own with the format's marks
    /// stripped, normalized when `is_normalized`.
    compared: TextSpan,
    /// Whether the scan normalized the text it is compared by; otherwise it is normalized each
    /// time.
    is_normalized: bool,
}

impl ChunkHeading {
    /// Collects the headings of `lines` in a single pass, copying their trimmed texts (and
    /// normalized forms when `plan` includes [`ScanPlan::NORMALIZED_HEADINGS`]) into one
    /// buffer shared as a single `Arc<str>` once complete.
    ///
    /// # Panics
    ///
    /// Panics when that buffer takes 4 GiB or more.
    #[must_use]
    #[track_caller]
    pub fn from_lines<'a, M: Format>(
        lines: impl Iterator<Item = HeadingLine<'a>>,
        plan: ScanPlan,
    ) -> Vec<Self> {
        let mut lines = lines.peekable();
        if lines.peek().is_none() {
            return Vec::new();
        }
        let is_compared = plan.contains(ScanPlan::NORMALIZED_HEADINGS);
        let (lower, upper) = lines.size_hint();
        let hint = upper.unwrap_or(lower);
        let bytes_per_heading = if is_compared { 64 } else { 32 };
        let mut buffer = String::with_capacity(hint.saturating_mul(bytes_per_heading));
        let mut pending = Vec::with_capacity(hint);
        for line in lines {
            let trimmed = line.text.trim();
            let text_start = buffer.len();
            buffer.push_str(trimmed);
            let text = text_start..buffer.len();
            let stripped_slice = M::strip_heading_marks(trimmed);
            let stripped = if let Some(within) = Heading::range_within(trimmed, stripped_slice) {
                text.start + within.start..text.start + within.end
            } else if stripped_slice.is_empty() {
                text.end..text.end
            } else {
                let start = buffer.len();
                buffer.push_str(stripped_slice);
                start..buffer.len()
            };
            let compared = if !is_compared || Heading::is_normalized(stripped_slice) {
                stripped
            } else {
                let normalized_start = buffer.len();
                Heading::write_normalized(stripped_slice, &mut buffer);
                normalized_start..buffer.len()
            };
            pending.push(PendingHeading {
                index: line.index,
                offset: line.offset,
                level: line.level,
                text: TextSpan::new(text),
                compared: TextSpan::new(compared),
                is_normalized: is_compared,
            });
        }
        let texts: Arc<str> = Arc::from(buffer.as_str());
        drop(buffer);
        pending
            .into_iter()
            .map(|entry| Self {
                index: entry.index,
                offset: entry.offset,
                level: entry.level,
                texts: Arc::clone(&texts),
                text: entry.text,
                compared: entry.compared,
                is_normalized: entry.is_normalized,
            })
            .collect()
    }

    /// The index of the heading line in its chunk's line table, from 0.
    #[must_use]
    pub fn line_index(&self) -> u32 {
        self.index
    }

    /// The level of the heading.
    #[must_use]
    pub fn level(&self) -> HeadingLevel {
        self.level
    }

    /// Converts this chunk heading into a file-level [`Heading`] shifted by `lines_before`;
    /// `None` when the resulting line number would exceed `u32`. Tree links are filled in by
    /// [`HeadingTableBuilder::finish`](super::HeadingTableBuilder::finish).
    #[must_use]
    pub fn into_file_heading(self, lines_before: u32) -> Option<Heading> {
        let line = lines_before
            .checked_add(self.index)?
            .checked_add(1)
            .and_then(LineNumber::new)?;
        Some(Heading {
            line,
            offset: self.offset,
            level: self.level,
            section_heading_end: 0,
            parent: None,
            texts: self.texts,
            text: self.text,
            compared: self.compared,
            is_normalized: self.is_normalized,
        })
    }
}

impl PartialEq for ChunkHeading {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index
            && self.offset == other.offset
            && self.level == other.level
            && self.text.slice(&self.texts) == other.text.slice(&other.texts)
            && self.compared == other.compared
            && self.is_normalized == other.is_normalized
    }
}

impl Eq for ChunkHeading {}

impl fmt::Debug for ChunkHeading {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChunkHeading")
            .field("index", &self.index)
            .field("offset", &self.offset)
            .field("level", &self.level)
            .field("text", &self.text.slice(&self.texts))
            .field("compared", &self.compared)
            .finish_non_exhaustive()
    }
}

const _: () = assert!(size_of::<Heading>() <= 56);

const _: () = assert!(size_of::<ChunkHeading>() <= 48);

/// A piece of the buffer the headings of one chunk share, by byte offsets that take half the
/// room of a `Range<usize>`: a layout keeps them for every heading of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextSpan {
    start: u32,
    end: u32,
}

impl TextSpan {
    /// The span of `range`.
    ///
    /// # Panics
    ///
    /// Panics when it ends 4 GiB or more into the buffer.
    #[track_caller]
    fn new(range: Range<usize>) -> Self {
        match (u32::try_from(range.start), u32::try_from(range.end)) {
            (Ok(start), Ok(end)) => Self { start, end },
            _ => panic!("the headings of one chunk take 4 GiB or more"),
        }
    }

    /// The piece of `texts`.
    fn slice(self, texts: &str) -> &str {
        texts
            .get(self.start as usize..self.end as usize)
            .unwrap_or_default()
    }
}

/// Intermediate entry collected while filling the shared text buffer in a single pass,
/// before the shared `Arc<str>` is allocated.
struct PendingHeading {
    index: u32,
    offset: ByteOffset,
    level: HeadingLevel,
    text: TextSpan,
    /// Where the text the heading is compared by is in `texts`: its own with the format's marks
    /// stripped, normalized when `is_normalized`.
    compared: TextSpan,
    /// Whether the scan normalized the text it is compared by; otherwise it is normalized each
    /// time.
    is_normalized: bool,
}

/// A heading line of a chunk, as the scan hands it over for [`ChunkHeading::from_lines`]: the
/// index of the line in the chunk's line table, where it starts in the file, the level of the
/// heading, and its text without its line ending.
#[derive(Debug, Clone, Copy)]
pub struct HeadingLine<'a> {
    /// The index of the line in the chunk's line table, from 0.
    pub index: u32,
    /// Where the line starts in the file.
    pub offset: ByteOffset,
    /// The level of the heading.
    pub level: HeadingLevel,
    /// The text of the line without its line ending.
    pub text: &'a str,
}

/// Whether an ASCII byte is Unicode whitespace (`char::is_whitespace`).
/// Differs from `u8::is_ascii_whitespace` on vertical tab (`0x0B`).
fn is_ascii_unicode_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Arc;

    use super::{ChunkHeading, Heading, HeadingLine};

    fn chunk_text(heading: &ChunkHeading) -> &str {
        heading.text.slice(&heading.texts)
    }

    fn chunk_normalized(heading: &ChunkHeading) -> Cow<'_, str> {
        let text = heading.compared.slice(&heading.texts);
        if heading.is_normalized {
            Cow::Borrowed(text)
        } else {
            Heading::normalize(text)
        }
    }
    use crate::base::byte::ByteOffset;
    use crate::document::format::{
        ClassifiedLine, FileFormat, Format, HeadingLevel, LineClassification, LineKind,
        MarkdownFormat,
    };
    use crate::document::layout::ScanPlan;

    #[test]
    fn requested_heading_in_plain_text_keeps_a_hash() {
        let normalized = Heading::strip_and_normalize(FileFormat::Plain, "# title");
        assert!(normalized.contains('#'), "{normalized}");
    }

    #[test]
    fn requested_heading_in_markdown_loses_its_marks() {
        let normalized = Heading::strip_and_normalize(FileFormat::Markdown, "## Daily usage");
        assert!(!normalized.contains('#'), "{normalized}");
        assert!(normalized.contains("daily usage"), "{normalized}");
    }

    #[test]
    fn heading_normalize_folds_case_and_collapses_whitespace() {
        assert_eq!(Heading::normalize("  Foo   BAR ").as_ref(), "foo bar");
    }

    #[test]
    fn heading_normalize_applies_nfkc() {
        assert_eq!(Heading::normalize("\u{FB01}").as_ref(), "fi");
    }

    #[test]
    fn heading_normalize_leaves_normalized_text_unchanged() {
        for text in ["foo bar", "café"] {
            assert_eq!(Heading::normalize(text).as_ref(), text, "{text}");
        }
    }

    /// NFKC, then [`str::to_lowercase`], then whitespace collapsed, the reference
    /// [`Heading::normalize`] matches.
    fn reference(text: &str) -> String {
        use unicode_normalization::UnicodeNormalization;
        let composed: String = text.nfkc().collect();
        composed
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn heading_normalization_matches_lowercase_nfkc_with_collapsed_whitespace() {
        for text in [
            "  Foo   BAR ",
            "\u{FB01}",
            "ﬁle",
            "İstanbul",
            "Straße",
            "STRASSE",
            "A\t\nB",
            "A\x0bB",
            "  ",
            "ὈΔΥΣΣΕΎΣ",
            "ΣΊΣΥΦΟΣ",
            "Σ",
            "ΟΣ",
            "ΑΣ",
            "Α Σ Β",
            "Ο'Σ",
            "Σ.Α",
            "Α.Σ",
            "Ο\u{0301}Σ",
            "foo bar",
            "café",
        ] {
            assert_eq!(
                Heading::normalize(text).as_ref(),
                reference(text),
                "{text:?}"
            );
        }
    }

    #[test]
    fn ascii_fast_path_matches_reference_for_every_ascii_byte() {
        for byte in 0u8..=0x7f {
            let ch = char::from(byte);
            let sample = format!("a{ch}B");
            assert_eq!(
                Heading::normalize(&sample).as_ref(),
                reference(&sample),
                "byte=0x{byte:02x}"
            );
            let lone = ch.to_string();
            assert_eq!(
                Heading::normalize(&lone).as_ref(),
                reference(&lone),
                "lone byte=0x{byte:02x}"
            );
        }
    }

    #[test]
    fn headings_of_a_chunk_share_one_buffer_and_normalize_alike_either_way() {
        let texts = [
            ("  ## Foo   BAR ##  ", 2),
            ("# café", 1),
            ("Setext Title", 1),
            ("### \u{FB01}le", 3),
        ];
        let lines = texts
            .iter()
            .zip(0..)
            .map(|(&(text, level), index)| HeadingLine {
                index,
                offset: ByteOffset::new(u64::from(index) * 100),
                level: HeadingLevel::new(level).unwrap(),
                text,
            });
        let compared = ChunkHeading::from_lines::<MarkdownFormat>(
            lines.clone(),
            ScanPlan::NORMALIZED_HEADINGS,
        );
        let listed = ChunkHeading::from_lines::<MarkdownFormat>(lines, ScanPlan::HEADINGS);
        assert_eq!(compared.len(), texts.len());
        assert_eq!(listed.len(), texts.len());
        for (heading, &(text, _)) in compared.iter().zip(&texts) {
            assert!(Arc::ptr_eq(&heading.texts, &compared[0].texts));
            assert_eq!(chunk_text(heading), text.trim());
            assert!(
                matches!(chunk_normalized(heading), Cow::Borrowed(_)),
                "{text}"
            );
            assert_eq!(
                chunk_normalized(heading),
                Heading::strip_and_normalize(FileFormat::Markdown, text),
                "{text}"
            );
        }
        let normalized: Vec<_> = listed.iter().map(chunk_normalized).collect();
        assert_eq!(normalized, ["foo bar", "café", "setext title", "file"]);
        assert!(matches!(normalized[0], Cow::Owned(_)));
        assert!(matches!(normalized[1], Cow::Borrowed(_)));
    }

    #[test]
    fn from_lines_preserves_expanding_unicode_headings() {
        let texts = [
            ("## \u{0130}\u{0130} Title", 2),
            ("## \u{00BC}\u{00BD} Fraction", 2),
            ("## \u{3300}\u{3301} Square", 2),
            ("## \u{00A8}Diaeresis", 2),
        ];
        let lines = texts
            .iter()
            .zip(0..)
            .map(|(&(text, level), index)| HeadingLine {
                index,
                offset: ByteOffset::new(u64::from(index) * 64),
                level: HeadingLevel::new(level).unwrap(),
                text,
            });
        let headings =
            ChunkHeading::from_lines::<MarkdownFormat>(lines, ScanPlan::NORMALIZED_HEADINGS);
        assert_eq!(headings.len(), texts.len());
        for (heading, &(text, _)) in headings.iter().zip(&texts) {
            assert!(Arc::ptr_eq(&heading.texts, &headings[0].texts));
            assert_eq!(chunk_text(heading), text);
            assert!(matches!(chunk_normalized(heading), Cow::Borrowed(_)));
            assert_eq!(
                chunk_normalized(heading),
                Heading::strip_and_normalize(FileFormat::Markdown, text)
            );
        }
    }

    #[test]
    fn from_lines_handles_static_stripped_slices_without_keeping_raw_marks() {
        #[derive(Debug, Default, Clone, PartialEq, Eq)]
        struct StaticEmptyStripFormat;

        impl Format for StaticEmptyStripFormat {
            fn classify(&mut self, _line: &str) -> ClassifiedLine {
                ClassifiedLine::new(LineClassification::TEXT)
            }

            fn is_reset_by(_kind: LineKind) -> bool {
                false
            }

            fn strip_heading_marks(text: &str) -> &str {
                if text == "##" {
                    ""
                } else if text == "## static" {
                    "replaced"
                } else {
                    text
                }
            }

            fn block_name_source(_kind: LineKind, _line_text: &str) -> Option<&str> {
                None
            }
        }

        let lines = [
            HeadingLine {
                index: 0,
                offset: ByteOffset::new(0),
                level: HeadingLevel::new(2).unwrap(),
                text: "##",
            },
            HeadingLine {
                index: 1,
                offset: ByteOffset::new(10),
                level: HeadingLevel::new(2).unwrap(),
                text: "## static",
            },
        ];
        for plan in [ScanPlan::HEADINGS, ScanPlan::NORMALIZED_HEADINGS] {
            let headings =
                ChunkHeading::from_lines::<StaticEmptyStripFormat>(lines.into_iter(), plan);
            assert_eq!(chunk_text(&headings[0]), "##");
            assert_eq!(chunk_normalized(&headings[0]).as_ref(), "");
            assert_eq!(chunk_text(&headings[1]), "## static");
            assert_eq!(chunk_normalized(&headings[1]).as_ref(), "replaced");
        }
    }

    #[test]
    fn final_sigma_honors_non_ascii_case_ignorable_characters() {
        for text in [
            "Ο\u{2019}Σ",
            "ΟΣ\u{2019}Α",
            "Α\u{00AD}Σ",
            "Α\u{00B7}Σ",
            "Α\u{200D}Σ",
            "Α\u{02BC}Σ",
            "Α\u{1D6BA}",
            "Σ\u{2019}Α",
            "Α\u{00B4}Σ",
        ] {
            assert_eq!(
                Heading::normalize(text).as_ref(),
                reference(text),
                "{text:?}"
            );
        }
    }
}
