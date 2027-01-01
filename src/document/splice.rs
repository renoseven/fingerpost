// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The edit to write into the file, as data: the splice of the new text into the lines it
//! replaces, in the file's encoding, and the cuts it is made of.

mod encodable_text;
mod file_splicer;
mod replace;
mod writer;

pub use encodable_text::EncodableText;
pub use file_splicer::{FileSplice, FileSplicer};

use std::ops::Range;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::Chunk;
use crate::document::encoding::{FileEncoding, Iso2022JpState, Iso2022JpStitcher, LineTerminator};

/// One cut of a splice, as data: the bytes of the file it takes out, the new text it puts in
/// their place, and the ending each line break of the new text is written with.
#[derive(Debug, Clone, Copy)]
pub struct SpliceCut<'a> {
    /// The bytes taken out.
    pub bytes: ByteRange,
    /// The new text, checked to be one the file's encoding writes.
    pub new_text: EncodableText<'a>,
    /// The ending of a line break of the new text.
    pub line_terminator: LineTerminator,
}

/// The edit to write into the file, as data. A cut is the bytes of the old file one edit takes
/// out; the old lines are the whole lines that hold the cuts, `replaced_byte_range` in the old
/// file. Those lines after the edit are kept twice: encoded in the file's encoding, as they are
/// written, and decoded, as they are echoed. `new_text_ranges` index the decoded text only: the
/// UTF-8 bytes of each cut's new text there, not bytes of the old file or of the encoded lines.
/// Exact UTF-8 keeps one string: the encoded bytes are that string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Splice {
    replaced_byte_range: ByteRange,
    lines: SpliceLines,
    new_text_ranges: Vec<Range<usize>>,
}

impl Splice {
    /// Splices the new text of each of `cuts` in place of its bytes in `chunk`.
    ///
    /// `chunk` holds the lines of the cuts, read exactly from the read start through the end
    /// of the last line. The cuts are checked once: at least one, the same encoding as the
    /// chunk, in file order, none overlapping, each inside the chunk's own bytes and not
    /// inside a leading byte order mark. Each new text has each `\r\n`
    /// turned into `\n`, then each `\n` into its cut's line terminator, and is encoded in
    /// that encoding. The lines after the edit are the first line up to the first cut, each
    /// new text with the bytes between one cut and the next after it, and the rest from the
    /// end of the last cut; a byte order mark at the start of the file stays. Their bytes
    /// are written in one buffer as they are put together, each new text encoded straight
    /// into it, and so is their text. Only in ISO-2022-JP are escape sequences added at the
    /// seams, so that each new text starts and the old text goes on in the character set
    /// each is in; in any other encoding the bytes outside the cuts stay byte for byte.
    ///
    /// # Panics
    ///
    /// Panics if there is no cut, the cuts do not share the chunk's encoding, a cut is not inside
    /// the chunk's own bytes, a cut starts inside a leading byte order mark, the cuts overlap, or
    /// the cuts are out of order.
    #[must_use]
    #[track_caller]
    pub fn new(cuts: &[SpliceCut<'_>], chunk: &Chunk<'_>) -> Self {
        let cuts = ValidatedCuts::new(cuts, chunk);
        let encoding = cuts.encoding();
        let own = chunk.byte_range();
        let line_start = cuts.line_start();
        let stitched = if encoding.is_stateful() {
            Self::build_lines_iso_2022_jp(chunk, &cuts)
        } else {
            Self::build_lines(chunk, &cuts)
        };
        let first_line = own
            .start()
            .checked_add_usize(line_start)
            .unwrap_or_else(|| panic!("a splice offset overflowed"));
        let replaced_byte_range = ByteRange::new(first_line, own.end())
            .unwrap_or_else(|| panic!("a splice starts past the lines read for it"));
        let lines = if encoding.is_utf8()
            && stitched.encoded_lines.as_slice() == stitched.text.as_bytes()
        {
            SpliceLines::Exact(stitched.text)
        } else {
            SpliceLines::Split {
                encoded_lines: stitched.encoded_lines,
                text: stitched.text,
            }
        };
        Self {
            replaced_byte_range,
            lines,
            new_text_ranges: stitched.new_text_ranges,
        }
    }

    /// The new lines, written in place of the replaced lines, in the file's encoding.
    #[must_use]
    pub fn encoded_lines(&self) -> &[u8] {
        match &self.lines {
            SpliceLines::Exact(text) => text.as_bytes(),
            SpliceLines::Split { encoded_lines, .. } => encoded_lines,
        }
    }

    /// This splice as a raw [`FileSplice`] for [`FileSplicer`].
    #[must_use]
    pub fn as_file_splice(&self) -> FileSplice<'_> {
        FileSplice {
            range: self.replaced_byte_range,
            replacement: self.encoded_lines(),
        }
    }

    /// The new lines decoded: the text of [`Splice::encoded_lines`].
    #[must_use]
    pub fn text(&self) -> &str {
        match &self.lines {
            SpliceLines::Exact(text) | SpliceLines::Split { text, .. } => text,
        }
    }

    /// Where the new text of each cut is in [`Splice::text`], in the order of the cuts, as
    /// UTF-8 byte ranges of that decoded text; an echo finds the lines it shows by them.
    #[must_use]
    pub fn new_text_ranges(&self) -> &[Range<usize>] {
        &self.new_text_ranges
    }

    /// The lines after the edit in an encoding without escape sequences: the own bytes from
    /// `line_start` to the first cut, each new text with its line breaks written as its
    /// cut's line terminator and the own bytes up to the next cut after it, and the own bytes
    /// after the last cut; and their text.
    fn build_lines(chunk: &Chunk<'_>, cuts: &ValidatedCuts<'_>) -> SplicedLines {
        let raw = chunk.as_bytes();
        let encoding = cuts.encoding();
        let line_start = cuts.line_start();
        let indexed = cuts.indexed();
        let new_len: usize = indexed
            .iter()
            .map(|cut| encoded_new_len(cut.cut.new_text.as_str(), cut.cut.line_terminator))
            .sum();
        let len = raw.len().saturating_sub(line_start) + new_len;
        let mut stitched = SplicedLines {
            encoded_lines: Vec::with_capacity(len),
            text: String::with_capacity(len),
            new_text_ranges: Vec::with_capacity(indexed.len()),
        };
        let mut kept_from = line_start;
        for cut in indexed {
            let kept = kept_from..cut.range.start;
            stitched
                .encoded_lines
                .extend_from_slice(raw.get(kept.clone()).unwrap_or_default());
            chunk.decode_own_into(encoding, kept, &mut stitched.text);
            let text_start = stitched.text.len();
            cut.cut.new_text.normalize_and_encode_into(
                cut.cut.line_terminator,
                &mut stitched.text,
                &mut stitched.encoded_lines,
            );
            stitched
                .new_text_ranges
                .push(text_start..stitched.text.len());
            kept_from = cut.range.end;
        }
        stitched
            .encoded_lines
            .extend_from_slice(raw.get(kept_from..).unwrap_or_default());
        chunk.decode_own_into(encoding, kept_from..raw.len(), &mut stitched.text);
        stitched
    }

    /// The lines after the edit in ISO-2022-JP, and their text, stitched by
    /// [`Iso2022JpStitcher`] so seam escapes are minimal and never meet.
    fn build_lines_iso_2022_jp(chunk: &Chunk<'_>, cuts: &ValidatedCuts<'_>) -> SplicedLines {
        let raw = chunk.as_bytes();
        let line_start = cuts.line_start();
        let indexed = cuts.indexed();
        let new_len: usize = indexed
            .iter()
            .map(|cut| {
                Iso2022JpState::CHAR_MAX_LEN
                    + encoded_new_len(cut.cut.new_text.as_str(), cut.cut.line_terminator)
            })
            .sum();
        let mut stitched = SplicedLines {
            encoded_lines: Vec::with_capacity(raw.len().saturating_sub(line_start) + new_len),
            text: String::with_capacity(raw.len().saturating_sub(line_start) + new_len),
            new_text_ranges: Vec::with_capacity(indexed.len()),
        };
        let mut iso_stitcher = Iso2022JpStitcher::new(raw, line_start);
        for (index, cut) in indexed.iter().enumerate() {
            let next_start = indexed.get(index + 1).map(|next| next.range.start);
            let range = iso_stitcher.push_replacement(
                cut.range.clone(),
                next_start,
                &mut stitched.encoded_lines,
                &mut stitched.text,
                |text| {
                    cut.cut
                        .new_text
                        .append_text_with_terminator(cut.cut.line_terminator, text);
                },
            );
            stitched.new_text_ranges.push(range);
        }
        iso_stitcher.finish(&mut stitched.encoded_lines, &mut stitched.text);
        stitched
    }
}

/// The new lines of a splice: one UTF-8 string when the encoded bytes are that text, otherwise
/// the encoded bytes and the decoded text separately.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SpliceLines {
    Exact(String),
    Split {
        encoded_lines: Vec<u8>,
        text: String,
    },
}

/// How many bytes a new text may take after its line breaks are written as `line_terminator`.
fn encoded_new_len(text: &str, line_terminator: LineTerminator) -> usize {
    match line_terminator {
        LineTerminator::Lf => text.len(),
        LineTerminator::Crlf => text.len().saturating_mul(2),
    }
}

/// Cuts that a splice can apply: at least one, the same encoding as the chunk, in file order,
/// none overlapping, each inside the chunk's own bytes and not inside a leading byte order
/// mark. Only [`ValidatedCuts::new`] makes one, so [`Splice`] consumes a value that already
/// holds those constraints. A single cut stays on the stack; more than one go in a `Vec`.
#[derive(Debug)]
struct ValidatedCuts<'a> {
    encoding: FileEncoding,
    indexed: IndexedCuts<'a>,
    line_start: usize,
}

impl<'a> ValidatedCuts<'a> {
    /// Checks `cuts` against `chunk`.
    ///
    /// # Panics
    ///
    /// Panics if there is no cut, the cuts do not share the chunk's encoding, a cut is outside the
    /// chunk's own bytes, a cut starts inside a leading byte order mark, the cuts overlap, or the
    /// cuts are out of order.
    #[track_caller]
    fn new(cuts: &[SpliceCut<'a>], chunk: &Chunk<'_>) -> Self {
        let Some(first) = cuts.first() else {
            panic!("a splice has no cut");
        };
        let encoding = first.new_text.encoding();
        assert!(
            encoding == chunk.encoding()
                && cuts.iter().all(|cut| cut.new_text.encoding() == encoding),
            "the cuts of a splice do not share the file encoding"
        );
        let own = chunk.byte_range();
        let raw = chunk.as_bytes();
        let to_index = |offset: ByteOffset| {
            offset
                .offset_from(own.start())
                .filter(|&index| index <= raw.len())
        };
        let bom_len = if own.start() == ByteOffset::ZERO {
            encoding.bom_len(raw)
        } else {
            0
        };
        let mut indexed = None;
        let mut after = bom_len;
        let mut previous_start = None;
        for cut in cuts {
            let (Some(start), Some(end)) = (to_index(cut.bytes.start()), to_index(cut.bytes.end()))
            else {
                panic!("a cut is outside the lines read for it");
            };
            assert!(start >= bom_len, "a cut starts inside the byte order mark");
            assert!(
                previous_start.is_none_or(|previous| start >= previous),
                "the cuts of a splice are out of order"
            );
            assert!(start >= after, "the cuts of a splice overlap");
            let range = start..end;
            after = range.end;
            previous_start = Some(start);
            let indexed_cut = ChunkCut { range, cut: *cut };
            indexed = Some(match indexed {
                None => IndexedCuts::One(indexed_cut),
                Some(IndexedCuts::One(first)) => {
                    let mut many = Vec::with_capacity(cuts.len());
                    many.push(first);
                    many.push(indexed_cut);
                    IndexedCuts::Many(many)
                }
                Some(IndexedCuts::Many(mut many)) => {
                    many.push(indexed_cut);
                    IndexedCuts::Many(many)
                }
            });
        }
        let Some(indexed) = indexed else {
            panic!("a splice has no cut");
        };
        let line_start = indexed
            .as_slice()
            .first()
            .map_or(0, |cut| chunk.own_line_start(cut.range.start));
        Self {
            encoding,
            indexed,
            line_start,
        }
    }

    fn encoding(&self) -> FileEncoding {
        self.encoding
    }

    fn indexed(&self) -> &[ChunkCut<'a>] {
        self.indexed.as_slice()
    }

    fn line_start(&self) -> usize {
        self.line_start
    }
}

/// The indexed cuts of a splice: one stays inline, several share a heap buffer.
#[derive(Debug)]
enum IndexedCuts<'a> {
    One(ChunkCut<'a>),
    Many(Vec<ChunkCut<'a>>),
}

impl<'a> IndexedCuts<'a> {
    fn as_slice(&self) -> &[ChunkCut<'a>] {
        match self {
            Self::One(cut) => std::slice::from_ref(cut),
            Self::Many(cuts) => cuts,
        }
    }
}

/// A cut of a splice with its bytes as indexes into the chunk's own bytes.
#[derive(Debug, Clone)]
struct ChunkCut<'a> {
    range: Range<usize>,
    cut: SpliceCut<'a>,
}

/// The new lines a splice puts together: their bytes in the file's encoding, their decoded
/// text, and where each new text is in that text, as UTF-8 byte ranges.
#[derive(Debug)]
struct SplicedLines {
    encoded_lines: Vec<u8>,
    text: String,
    new_text_ranges: Vec<Range<usize>>,
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::FileEncoding;
    use crate::document::encoding::LineTerminator;
    use crate::document::fixture::{ChunkFile, utf8};

    use super::{EncodableText, Splice, SpliceCut};

    const ESC: u8 = 0x1b;

    /// The one cut of `new_text` in place of `bytes`, its line breaks written as LF.
    fn lf_cut(bytes: ByteRange, new_text: EncodableText<'_>) -> [SpliceCut<'_>; 1] {
        [SpliceCut {
            bytes,
            new_text,
            line_terminator: LineTerminator::Lf,
        }]
    }

    fn iso_2022_jp() -> FileEncoding {
        "iso-2022-jp".parse().unwrap()
    }

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    fn is_escape(bytes: &[u8]) -> bool {
        matches!(
            bytes,
            [ESC, b'(', b'B' | b'J' | b'I'] | [ESC, b'$', b'B' | b'@']
        )
    }

    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    fn is_halfwidth_katakana(c: char) -> bool {
        ('\u{FF61}'..='\u{FF9F}').contains(&c)
    }

    #[track_caller]
    fn assert_no_adjacent_escapes(bytes: &[u8]) {
        let mut index = 0;
        while index < bytes.len() {
            let Some(end) = index.checked_add(3) else {
                break;
            };
            let Some(candidate) = bytes.get(index..end) else {
                break;
            };
            if is_escape(candidate) {
                assert_ne!(
                    bytes.get(end).copied(),
                    Some(ESC),
                    "adjacent escapes at {index} in {bytes:?}"
                );
                index = end;
            } else {
                index += 1;
            }
        }
    }

    struct IsoLine {
        bytes: Vec<u8>,
        replaced_start: usize,
        replaced_end: usize,
    }

    #[track_caller]
    fn iso_line(text: &str, prefix: &str, replaced: &str) -> IsoLine {
        let encoding = iso_2022_jp();
        let mut through_text = String::with_capacity(prefix.len() + replaced.len());
        through_text.push_str(prefix);
        through_text.push_str(replaced);
        assert!(
            text.starts_with(&through_text),
            "{text:?} does not start with {through_text:?}"
        );
        let bytes = crate::document::fixture::encode_bytes(encoding, text);
        let before = crate::document::fixture::encode_bytes(encoding, prefix);
        let through = crate::document::fixture::encode_bytes(encoding, &through_text);
        assert!(
            bytes.starts_with(&through),
            "line {bytes:?} does not start with {through:?}"
        );
        assert!(
            through.starts_with(&before),
            "through {through:?} does not start with {before:?}"
        );
        let delta = through.get(before.len()..).unwrap_or_default();
        let replaced_start = if is_escape(delta.get(..3).unwrap_or_default()) {
            before.len().checked_add(3).unwrap()
        } else {
            before.len()
        };
        let replaced_end = through.len();
        assert!(replaced_start <= replaced_end && replaced_end <= bytes.len());
        IsoLine {
            bytes,
            replaced_start,
            replaced_end,
        }
    }

    fn outside(line: &IsoLine) -> (&[u8], &[u8]) {
        let prefix_end = line
            .replaced_start
            .checked_sub(3)
            .filter(|&start| {
                line.bytes
                    .get(start..line.replaced_start)
                    .is_some_and(is_escape)
            })
            .unwrap_or(line.replaced_start);
        let prefix = line.bytes.get(..prefix_end).unwrap_or_default();
        let suffix = line.bytes.get(line.replaced_end..).unwrap_or_default();
        (prefix, suffix)
    }

    #[track_caller]
    fn splice_line(line: &IsoLine, new_text: &str) -> Splice {
        let encoding = iso_2022_jp();
        let file = ChunkFile::write(&line.bytes, encoding);
        let pool = ChunkPool::new();
        let len = u64::try_from(line.bytes.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        let replaced_range = byte_range(
            u64::try_from(line.replaced_start).unwrap(),
            u64::try_from(line.replaced_end).unwrap(),
        );
        let text = EncodableText::new(encoding, new_text).unwrap();
        Splice::new(&lf_cut(replaced_range, text), &lease)
    }

    #[track_caller]
    fn assert_iso(line: &IsoLine, new_text: &str, expected: &str) -> Splice {
        let encoding = iso_2022_jp();
        let splice = splice_line(line, new_text);
        let decoded = encoding.decode(splice.encoded_lines());
        assert_eq!(decoded, expected);
        assert!(!decoded.contains('\u{FFFD}'), "{decoded:?}");
        assert_eq!(splice.text(), expected);
        let encoded = splice.encoded_lines();
        let (prefix, suffix) = outside(line);
        assert_eq!(encoded.get(..prefix.len()), Some(prefix), "{encoded:?}");
        let suffix_at = encoded.len().checked_sub(suffix.len());
        assert_eq!(
            suffix_at.and_then(|at| encoded.get(at..)),
            Some(suffix),
            "{encoded:?}"
        );
        assert_no_adjacent_escapes(encoded);
        splice
    }

    #[track_caller]
    fn assert_halfwidth_line(
        original: &str,
        prefix: &str,
        replaced: &str,
        new_text: &str,
        expected: &str,
    ) {
        assert!(new_text.chars().any(is_halfwidth_katakana));
        assert!(expected.chars().any(is_halfwidth_katakana));
        assert!(!expected.contains('\u{30A2}'));
        let splice = assert_iso(&iso_line(original, prefix, replaced), new_text, expected);
        let decoded = iso_2022_jp().decode(splice.encoded_lines());
        assert!(decoded.chars().any(is_halfwidth_katakana), "{decoded:?}");
        assert!(!decoded.contains('\u{30A2}'), "{decoded:?}");
    }

    #[test]
    fn utf8_splice_replaces_the_span() {
        let encoding = utf8();
        let original = b"hello world\n";
        assert_eq!(original.get(6..11), Some(b"world".as_slice()));
        let file = ChunkFile::write(original, encoding);
        let pool = ChunkPool::new();
        let len = u64::try_from(original.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        let new_text = EncodableText::new(encoding, "there").unwrap();
        let splice = Splice::new(&lf_cut(byte_range(6, 11), new_text), &lease);
        assert_eq!(splice.encoded_lines(), b"hello there\n");
        assert_eq!(splice.text(), "hello there\n");
        assert_eq!(splice.new_text_ranges(), std::slice::from_ref(&(6..11)));
    }

    /// Splices `cuts`, each `(start, end, new text, CRLF or not)`, into the whole of
    /// `original`, read in `encoding`.
    fn splice_cuts(
        original: &[u8],
        encoding: FileEncoding,
        cuts: &[(u64, u64, &str, bool)],
    ) -> Splice {
        let file = ChunkFile::write(original, encoding);
        let pool = ChunkPool::new();
        let len = u64::try_from(original.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        let cuts: Vec<SpliceCut<'_>> = cuts
            .iter()
            .map(|&(start, end, text, crlf)| SpliceCut {
                bytes: byte_range(start, end),
                new_text: EncodableText::new(encoding, text).unwrap(),
                line_terminator: if crlf {
                    LineTerminator::Crlf
                } else {
                    LineTerminator::Lf
                },
            })
            .collect();
        Splice::new(&cuts, &lease)
    }

    #[test]
    fn several_cuts_keep_the_bytes_between_them_and_their_own_endings() {
        let original = b"one two\r\nthree\nfour five\n";
        let splice = splice_cuts(
            original,
            utf8(),
            &[
                (4, 7, "2\nb", true),
                (15, 19, "4", false),
                (20, 24, "", false),
            ],
        );
        assert_eq!(splice.encoded_lines(), b"one 2\r\nb\r\nthree\n4 \n");
        assert_eq!(splice.text(), "one 2\r\nb\r\nthree\n4 \n");
        let text = splice.text();
        let new_texts: Vec<&str> = splice
            .new_text_ranges()
            .iter()
            .map(|range| &text[range.clone()])
            .collect();
        assert_eq!(new_texts, ["2\r\nb", "4", ""]);
    }

    #[test]
    fn cuts_missing_out_of_order_or_outside_the_lines_panic() {
        let assert_panics = |cuts: &[(u64, u64, &str, bool)], expected: &str| {
            let payload =
                std::panic::catch_unwind(|| splice_cuts(b"one two\n", utf8(), cuts)).unwrap_err();
            let message = payload
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                .unwrap_or_default();
            assert!(message.contains(expected), "{message}");
        };
        assert_panics(&[], "a splice has no cut");
        assert_panics(
            &[(4, 7, "x", false), (0, 3, "y", false)],
            "the cuts of a splice are out of order",
        );
        assert_panics(
            &[(4, 9, "x", false)],
            "a cut is outside the lines read for it",
        );
        assert_panics(
            &[(4, 7, "x", false), (6, 8, "y", false)],
            "the cuts of a splice overlap",
        );
    }

    #[test]
    #[should_panic(expected = "the cuts of a splice do not share the file encoding")]
    fn mixed_cut_encodings_are_rejected() {
        let original = b"hello world\n";
        let file = ChunkFile::write(original, utf8());
        let pool = ChunkPool::new();
        let len = u64::try_from(original.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        let utf16: FileEncoding = "utf-16le".parse().unwrap();
        let cuts = [
            SpliceCut {
                bytes: byte_range(0, 5),
                new_text: EncodableText::new(utf8(), "there").unwrap(),
                line_terminator: LineTerminator::Lf,
            },
            SpliceCut {
                bytes: byte_range(6, 11),
                new_text: EncodableText::new(utf16, "world").unwrap(),
                line_terminator: LineTerminator::Lf,
            },
        ];
        let _ = Splice::new(&cuts, &lease);
    }

    #[test]
    #[should_panic(expected = "the cuts of a splice do not share the file encoding")]
    fn cut_of_another_encoding_than_the_chunk_is_rejected() {
        let original = b"hello world\n";
        let file = ChunkFile::write(original, utf8());
        let pool = ChunkPool::new();
        let len = u64::try_from(original.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        let utf16: FileEncoding = "utf-16le".parse().unwrap();
        let cuts = [SpliceCut {
            bytes: byte_range(6, 11),
            new_text: EncodableText::new(utf16, "there").unwrap(),
            line_terminator: LineTerminator::Lf,
        }];
        let _ = Splice::new(&cuts, &lease);
    }

    /// The bytes of `original` with each cut replaced, from the last cut to the first, without
    /// ISO-2022-JP seam escapes.
    fn reference_bytes(
        original: &[u8],
        encoding: FileEncoding,
        cuts: &[(u64, u64, &str, bool)],
    ) -> Vec<u8> {
        let mut bytes = original.to_vec();
        for &(start, end, text, crlf) in cuts.iter().rev() {
            let terminator = if crlf {
                LineTerminator::Crlf
            } else {
                LineTerminator::Lf
            };
            let mut decoded = String::new();
            let mut encoded = Vec::new();
            EncodableText::new(encoding, text)
                .unwrap()
                .normalize_and_encode_into(terminator, &mut decoded, &mut encoded);
            let start = usize::try_from(start).unwrap();
            let end = usize::try_from(end).unwrap();
            bytes.splice(start..end, encoded);
        }
        bytes
    }

    #[track_caller]
    fn assert_matches_reference(
        original: &[u8],
        encoding: FileEncoding,
        cuts: &[(u64, u64, &str, bool)],
    ) {
        let splice = splice_cuts(original, encoding, cuts);
        let mut expected = original.to_vec();
        let replaced = splice.as_file_splice().range;
        let start = usize::try_from(replaced.start().as_u64()).unwrap();
        let end = usize::try_from(replaced.end().as_u64()).unwrap();
        expected.splice(start..end, splice.encoded_lines().iter().copied());
        assert_eq!(expected, reference_bytes(original, encoding, cuts));
        assert_eq!(encoding.decode(splice.encoded_lines()), splice.text());
    }

    #[test]
    fn utf8_bom_crlf_and_a_last_line_without_a_newline_match_the_reference_bytes() {
        let bom = b"\xef\xbb\xbfhello world\n";
        assert_matches_reference(bom, utf8(), &[(9, 14, "there", false)]);
        let splice = splice_cuts(bom, utf8(), &[(9, 14, "there", false)]);
        assert_eq!(
            splice.encoded_lines().get(..3),
            Some(b"\xef\xbb\xbf".as_slice())
        );

        let crlf = b"one two\r\nthree\r\n";
        assert_matches_reference(crlf, utf8(), &[(4, 7, "2\nb", true)]);

        let no_newline = b"hello world";
        assert_matches_reference(no_newline, utf8(), &[(6, 11, "there", false)]);
        let splice = splice_cuts(no_newline, utf8(), &[(6, 11, "there", false)]);
        assert_eq!(splice.encoded_lines(), b"hello there");
        assert!(!splice.encoded_lines().ends_with(b"\n"));
    }

    #[test]
    #[should_panic(expected = "a cut starts inside the byte order mark")]
    fn cut_inside_the_byte_order_mark_panics() {
        let bom = b"\xef\xbb\xbfhello\n";
        let _ = splice_cuts(bom, utf8(), &[(0, 3, "", false)]);
    }

    #[test]
    fn iso_2022_jp_encoded_lines_match_the_kept_bytes_and_the_new_text() {
        let encoding = iso_2022_jp();
        let original = crate::document::fixture::encode_bytes(encoding, "日本語 and 東京都\n");
        let splice = splice_cuts(
            &original,
            encoding,
            &[(5, 7, "A", false), (22, 24, "大阪", false)],
        );
        assert_eq!(encoding.decode(splice.encoded_lines()), splice.text());
        assert_eq!(splice.text(), "日A語 and 東大阪都\n");
        let mut file = original;
        let replaced = splice.as_file_splice().range;
        let start = usize::try_from(replaced.start().as_u64()).unwrap();
        let end = usize::try_from(replaced.end().as_u64()).unwrap();
        file.splice(start..end, splice.encoded_lines().iter().copied());
        assert_eq!(encoding.decode(&file), "日A語 and 東大阪都\n");
    }

    #[test]
    fn iso_2022_jp_cuts_each_go_on_in_their_own_character_set() {
        let encoding = iso_2022_jp();
        let original = crate::document::fixture::encode_bytes(encoding, "日本語 and 東京都\n");
        assert_eq!(original.get(..3), Some(b"\x1b$B".as_slice()));
        assert_eq!(original.get(9..17), Some(b"\x1b(B and ".as_slice()));
        assert_eq!(original.get(17..20), Some(b"\x1b$B".as_slice()));
        assert_eq!(encoding.decode(original.get(..7).unwrap()), "日本");
        assert_eq!(encoding.decode(original.get(17..24).unwrap()), "東京");
        let splice = splice_cuts(
            &original,
            encoding,
            &[(5, 7, "A", false), (22, 24, "大阪", false)],
        );
        let decoded = encoding.decode(splice.encoded_lines());
        assert_eq!(decoded, "日A語 and 東大阪都\n");
        assert_eq!(splice.text(), "日A語 and 東大阪都\n");
        assert_no_adjacent_escapes(splice.encoded_lines());
    }

    #[test]
    fn iso_2022_jp_keeps_a_redundant_escape_outside_the_cut() {
        // `ESC ( B` before `cd` switches to ASCII where the line already is. It is kept, and
        // a new text that ends in JIS X 0208 right before it gets no escape of its own.
        let original = b"ab\x1b(Bcd\n";
        let encoding = iso_2022_jp();
        let splice = splice_cuts(original, encoding, &[(0, 1, "X", false)]);
        assert_eq!(splice.encoded_lines(), b"Xb\x1b(Bcd\n");
        assert_eq!(splice.text(), "Xbcd\n");
        let splice = splice_cuts(original, encoding, &[(1, 2, "日", false)]);
        assert_eq!(splice.encoded_lines(), b"a\x1b$BF|\x1b(Bcd\n");
        assert_eq!(splice.text(), "a日cd\n");
        assert_no_adjacent_escapes(splice.encoded_lines());
    }

    #[test]
    fn iso_2022_jp_keeps_an_outside_halfwidth_katakana_run() {
        let line = iso_line("\u{FF71}abc日本語\u{FF72}", "\u{FF71}abc", "日本");
        let (prefix, suffix) = outside(&line);
        assert!(
            contains_bytes(prefix, b"\x1b(I"),
            "prefix has no ESC ( I: {prefix:?}"
        );
        assert!(
            contains_bytes(suffix, b"\x1b(I"),
            "suffix has no ESC ( I: {suffix:?}"
        );
        assert_iso(&line, "東京", "\u{FF71}abc東京語\u{FF72}");
    }

    #[test]
    fn iso_2022_jp_absorbs_the_escape_before_the_span() {
        let line = iso_line("abc日本語", "abc", "日本");
        let escape_at = line.replaced_start.checked_sub(3).unwrap();
        assert_eq!(
            line.bytes.get(escape_at..line.replaced_start),
            Some(b"\x1b$B".as_slice())
        );
        assert_ne!(line.bytes.get(line.replaced_start).copied(), Some(ESC));
        assert_iso(&line, "東京", "abc東京語");
    }

    #[test]
    fn iso_2022_jp_keeps_a_suffix_that_starts_with_an_escape() {
        let line = iso_line("A日本", "", "A");
        let suffix = line.bytes.get(line.replaced_end..).unwrap_or_default();
        assert_eq!(suffix.get(..3), Some(b"\x1b$B".as_slice()));
        assert_iso(&line, "あ", "あ日本");
    }

    #[test]
    fn iso_2022_jp_accepts_empty_new_text() {
        let line = iso_line("abc日本語", "abc", "日本");
        assert_iso(&line, "", "abc語");
    }

    #[test]
    fn iso_2022_jp_escapes_to_ascii_before_ascii_text() {
        let line = iso_line("日本語", "日", "本");
        assert_eq!(line.bytes.get(..3), Some(b"\x1b$B".as_slice()));
        let splice = assert_iso(&line, "A", "日A語");
        let encoded = splice.encoded_lines();
        assert!(
            contains_bytes(encoded, b"\x1b(BA"),
            "expected ESC ( B before A, got {encoded:?}"
        );
    }

    #[test]
    fn iso_2022_jp_new_text_is_only_halfwidth_katakana() {
        let new_text = "\u{FF71}\u{FF72}";
        assert!(new_text.chars().all(is_halfwidth_katakana));
        assert_halfwidth_line("x..y", "x", "..", new_text, "x\u{FF71}\u{FF72}y");
    }

    #[test]
    fn iso_2022_jp_puts_halfwidth_katakana_between_fullwidth_and_ascii() {
        assert_halfwidth_line("x..y", "x", "..", "東\u{FF71}A", "x東\u{FF71}Ay");
    }

    #[test]
    fn iso_2022_jp_puts_halfwidth_katakana_next_to_a_fullwidth_character() {
        assert_halfwidth_line("x..y", "x", "..", "東\u{FF71}", "x東\u{FF71}y");
    }
}
