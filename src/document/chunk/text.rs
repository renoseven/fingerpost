// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The text of a chunk.

use std::borrow::Cow;
use std::ops::Range;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::encoding::FileEncoding;

use super::newline::{self, BytePositions, Newline};
use super::{Chunk, TextStorage};

/// The text of a chunk, borrowing it: the own bytes and overlap read on past them, without
/// the line read before them and without a byte order mark at the start of the file. A read
/// buffer of valid UTF-8 is sliced as it is; anything else is the chunk's decode buffer.
#[derive(Debug, Clone, Copy)]
pub struct ChunkText<'a> {
    chunk: &'a Chunk<'a>,
    text: &'a str,
}

impl<'a> ChunkText<'a> {
    /// The text of `chunk`.
    #[must_use]
    pub fn new(chunk: &'a Chunk<'a>) -> Self {
        Self {
            chunk,
            text: chunk.full_text(),
        }
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &'a str {
        self.text
    }

    /// The chunk this text borrows.
    #[must_use]
    pub fn chunk(&self) -> &'a Chunk<'a> {
        self.chunk
    }

    /// The byte indexes of `\n` inside `range` of the text, relative to `range.start`, walked
    /// once with `memchr_iter`.
    pub fn line_feeds(&self, range: Range<usize>) -> impl Iterator<Item = usize> + 'a {
        let slice = self.text.get(range).unwrap_or_default().as_bytes();
        Newline::line_feeds(slice)
    }

    /// Puts the byte indexes of `\n` inside `range` of the text, relative to `range.start`, in
    /// `positions`, emptied first, walked once a block at a time; `positions` grows only for
    /// more of them than it has held.
    pub fn line_feeds_into(&self, range: Range<usize>, positions: &mut Vec<usize>) {
        let slice = self.text.get(range).unwrap_or_default().as_bytes();
        Newline::line_feeds_into(slice, positions);
    }

    /// The line anchor of the first NUL (`\0`) in the text of the chunk's own bytes past the
    /// file's first [`FileEncoding::HEAD_LEN`] bytes, which the binary check already looked
    /// at, or `None` when there is none.
    #[must_use]
    pub fn unexpected_nul_line_anchor(&self) -> Option<ByteOffset> {
        self.nul_line_anchor_from(ByteOffset::new(FileEncoding::HEAD_LEN as u64))
    }

    /// The line anchor, as [`ChunkText::nul_line_anchor`] gives it, of the first NUL (`\0`)
    /// in the text of the chunk's own bytes whose anchor is at or past `after`, an offset in
    /// the file, or `None` when none is. The anchor tells the NUL's line, not the bytes to cut.
    #[must_use]
    pub fn nul_line_anchor_from(&self, after: ByteOffset) -> Option<ByteOffset> {
        let own = self
            .text
            .get(..self.chunk.own_text_len())
            .unwrap_or(self.text)
            .as_bytes();
        match self.chunk.storage() {
            TextStorage::Exact => {
                let text_offset = self.chunk.text_file_offset();
                let skip = after.offset_from(text_offset).unwrap_or(0).min(own.len());
                let slice = own.get(skip..)?;
                newline::find_nul(slice)
                    .map(|relative| text_offset.saturating_add((skip + relative) as u64))
            }
            TextStorage::Decoded { .. } => BytePositions::nuls(own)
                .map(|index| self.nul_line_anchor(index))
                .find(|&offset| offset >= after),
        }
    }

    /// A file offset on the line that holds byte `index` of the text, for telling that line.
    /// In text borrowed from the read buffer this is the byte itself, so it can place a word
    /// in its line; decoded text does not map back to bytes, so it is the start of the line
    /// that holds `index`.
    #[must_use]
    pub fn offset_for_line_lookup(&self, index: usize) -> ByteOffset {
        let chunk = self.chunk;
        match chunk.storage() {
            TextStorage::Exact => chunk.text_file_offset().add_usize(index),
            TextStorage::Decoded { .. } => {
                let line = chunk.line_after_text_index(index);
                line.checked_sub(1)
                    .and_then(|line| chunk.line_start(line))
                    .map_or(chunk.byte_range().start(), |start| start.offset)
            }
        }
    }

    /// The bytes in the file that `range`, a range of the text, is taken to come from, a
    /// candidate for a cut that [`ChunkText::decode_range`] has to confirm before it is cut.
    /// In text borrowed from the read buffer they are the bytes themselves. In decoded text
    /// each end is the start of the line that holds it, past a byte order mark, plus the bytes
    /// the text of that line before it was decoded from. In UTF-8 that did not decode, those
    /// are counted in the line's own bytes, each U+FFFD standing for the bytes it replaced. In
    /// any other encoding they are the bytes that text takes encoded again, in ISO-2022-JP
    /// from the character set the line was decoded from; encoding again need not give back the
    /// file's bytes, as a redundant escape sequence in the file shows. `None` when `range` is
    /// not in the text, when an end of text borrowed from the read buffer falls inside a
    /// character, or when UTF-8 bytes do not decode to the text of their line.
    #[must_use]
    pub fn candidate_file_range(&self, range: Range<usize>) -> Option<ByteRange> {
        if range.start > range.end {
            return None;
        }
        if let TextStorage::Decoded { lossy, encoding } = self.chunk.storage() {
            let start_line_idx = self
                .chunk
                .line_after_text_index(range.start)
                .checked_sub(1)?;
            let end_line_idx = self.chunk.line_after_text_index(range.end).checked_sub(1)?;
            if start_line_idx == end_line_idx
                && let Some(line) = self.chunk.line_start(start_line_idx)
            {
                let before = self.text.get(line.text_index..range.start)?;
                let spanned = self.text.get(range.start..range.end)?;
                let line_offset = if line.text_index == 0 {
                    self.chunk.text_file_offset()
                } else {
                    line.offset
                };
                let (start_len, span_len) = if lossy {
                    let from = line_offset.offset_from(self.chunk.file_offset())?;
                    let line_bytes = self.chunk.buffered_bytes().get(from..)?;
                    let start_len = Self::utf8_source_len(line_bytes, before)?;
                    let through = Self::utf8_source_len(
                        line_bytes,
                        self.text.get(line.text_index..range.end)?,
                    )?;
                    (start_len, through.checked_sub(start_len)?)
                } else if let Some(state) = self.chunk.line_state(start_line_idx) {
                    let mut encoder = state.encoder();
                    (encoder.encoded_len(before), encoder.encoded_len(spanned))
                } else {
                    (encoding.encoded_len(before), encoding.encoded_len(spanned))
                };
                let start_off = line_offset.checked_add_usize(start_len)?;
                let end_off = start_off.checked_add_usize(span_len)?;
                return ByteRange::new(start_off, end_off);
            }
        }
        ByteRange::new(
            self.source_offset_for_cut(range.start)?,
            self.source_offset_for_cut(range.end)?,
        )
    }

    /// The text the bytes `bytes` decode to, decoded again from the read buffer instead of
    /// looked up in the text, so that it shows what writing over those bytes takes out. Valid
    /// UTF-8 is borrowed from the buffer. In an encoding without escape sequences they are
    /// decoded on their own, a byte order mark among them as U+FEFF. In ISO-2022-JP they are
    /// decoded from the start of the line that holds their first byte, in the character set
    /// that line was decoded from, a line at a time, and the text of that line's bytes before
    /// them is taken off. `None` when they are not all in the read buffer past a byte order
    /// mark at the start of the file, when valid UTF-8 bytes start or end inside a character,
    /// or when in ISO-2022-JP the text of the bytes before them does not start the text
    /// through them.
    #[must_use]
    pub fn decode_range(&self, bytes: ByteRange) -> Option<Cow<'a, str>> {
        let chunk = self.chunk;
        let buffer = chunk.buffered_bytes();
        let text_offset = chunk.text_file_offset();
        if bytes.start() < text_offset {
            return None;
        }
        let to_index = |offset: ByteOffset| offset.offset_from(chunk.file_offset());
        let start = to_index(bytes.start())?;
        let end = to_index(bytes.end())?;
        let raw = buffer.get(start..end)?;
        let TextStorage::Decoded { encoding, .. } = chunk.storage() else {
            let text_start = start.checked_sub(chunk.text_start_index())?;
            let text_end = end.checked_sub(chunk.text_start_index())?;
            return self.text.get(text_start..text_end).map(Cow::Borrowed);
        };
        let line_idx = chunk
            .line_starts_up_to_file_offset(bytes.start())
            .checked_sub(1);
        let Some((line, state)) = line_idx.and_then(|idx| {
            let line = chunk.line_start(idx)?;
            let state = chunk.line_state(idx)?;
            Some((line, state))
        }) else {
            let mut text = String::new();
            encoding.decode_keeping_bom_into(raw, &mut text);
            return Some(Cow::Owned(text));
        };
        let line_start = to_index(line.offset.max(text_offset))?;
        let mut before = String::new();
        state.decode_into(buffer.get(line_start..start)?, &mut before);
        let mut through = String::new();
        state.decode_lines_into(buffer.get(line_start..end)?, &mut through);
        if !through.starts_with(before.as_str()) {
            return None;
        }
        through.drain(..before.len());
        Some(Cow::Owned(through))
    }

    /// The byte index in the text that file offset `offset` looks up, the inverse of
    /// [`ChunkText::offset_for_line_lookup`] at the start of a line; the first line starts at
    /// 0, a byte order mark aside. Text borrowed from the read buffer maps every offset, so an
    /// offset inside a line gives an index inside that line. Decoded text knows only the line
    /// starts it recorded while decoding, so there `offset` has to be one of them. `None` when
    /// the index is past the text, or in decoded text no recorded line starts at `offset`.
    /// Empty text still maps the start of the first line, and the end of that empty text, to 0.
    #[must_use]
    pub fn lookup_text_byte_index(&self, offset: ByteOffset) -> Option<usize> {
        let chunk = self.chunk;
        let index = match chunk.storage() {
            TextStorage::Exact => {
                let own_start = chunk.byte_range().start();
                if offset < own_start {
                    return None;
                }
                if own_start == ByteOffset::ZERO
                    && offset > ByteOffset::ZERO
                    && offset < ByteOffset::ZERO.add_usize(chunk.bom_len())
                {
                    return None;
                }
                let index = offset.offset_from(chunk.file_offset())?;
                if index < chunk.text_start_index() {
                    // The first line of a file with a BOM starts at file offset 0.
                    if own_start == ByteOffset::ZERO && offset == ByteOffset::ZERO {
                        0
                    } else {
                        return None;
                    }
                } else {
                    index - chunk.text_start_index()
                }
            }
            TextStorage::Decoded { .. } => chunk.decoded_line_text_index(offset)?,
        };
        (index <= self.text.len()).then_some(index)
    }

    /// A file offset on the line of a NUL at byte `index` of the text, which the 8192-byte
    /// check judges the NUL by. In text borrowed from the read buffer this is the byte itself.
    /// Decoded text looks up the next line's recorded offset directly without re-encoding: the
    /// line's newline starts `unit_len` bytes before the next line's start, or at the last
    /// byte of the chunk's own bytes for a final line without a newline.
    #[must_use]
    fn nul_line_anchor(&self, index: usize) -> ByteOffset {
        let chunk = self.chunk;
        let next_line_idx = chunk.line_after_text_index(index);
        if let Some(next) = chunk.line_start(next_line_idx) {
            let unit_len = chunk.newline().unit_len() as u64;
            return next.offset.saturating_sub(unit_len);
        }
        let end = chunk.byte_range().end();
        if let Some(last_byte) = end.checked_sub(1) {
            last_byte
        } else {
            self.offset_for_line_lookup(index)
        }
    }

    /// The file offset byte `index` of the text is taken to come from, as
    /// [`ChunkText::candidate_file_range`] gives an end of a candidate cut.
    fn source_offset_for_cut(&self, index: usize) -> Option<ByteOffset> {
        let chunk = self.chunk;
        let text_offset = chunk.text_file_offset();
        match chunk.storage() {
            TextStorage::Exact => {
                if !self.text.is_char_boundary(index) {
                    return None;
                }
                text_offset.checked_add_usize(index)
            }
            TextStorage::Decoded { lossy, encoding } => {
                let line_idx = chunk.line_after_text_index(index).checked_sub(1)?;
                let line = chunk.line_start(line_idx)?;
                let before = self.text.get(line.text_index..index)?;
                let line_offset = if line.text_index == 0 {
                    text_offset
                } else {
                    line.offset
                };
                let before_len = if lossy {
                    let from = line_offset.offset_from(chunk.file_offset())?;
                    let line_bytes = chunk.buffered_bytes().get(from..)?;
                    Self::utf8_source_len(line_bytes, before)?
                } else {
                    match chunk.line_state(line_idx) {
                        Some(state) => state.encoded_len(before),
                        None => encoding.encoded_len(before),
                    }
                };
                line_offset.checked_add_usize(before_len)
            }
        }
    }

    /// How many of `bytes`, UTF-8 that may not all decode, `text` was decoded from, read from
    /// their start: each valid stretch is its own bytes, and each U+FFFD the bytes of the
    /// sequence it replaced, cut as the decoder cuts them. `None` when the bytes do not
    /// decode to `text` there, or `text` ends inside the bytes of one U+FFFD.
    fn utf8_source_len(bytes: &[u8], text: &str) -> Option<usize> {
        let mut rest = text;
        let mut len = 0;
        for piece in bytes.utf8_chunks() {
            let valid = piece.valid();
            if valid.starts_with(rest) {
                return Some(len + rest.len());
            }
            rest = rest.strip_prefix(valid)?;
            len += valid.len();
            if piece.invalid().is_empty() {
                break;
            }
            rest = rest.strip_prefix(char::REPLACEMENT_CHARACTER)?;
            len += piece.invalid().len();
        }
        rest.is_empty().then_some(len)
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::{ChunkFile, utf8};

    use super::ChunkText;

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    /// Runs `check` on the text of `bytes` in `encoding`, read as one chunk.
    #[track_caller]
    fn with_chunk_text<T>(
        bytes: &[u8],
        encoding: &str,
        check: impl FnOnce(ChunkText<'_>) -> T,
    ) -> T {
        let encoding: FileEncoding = encoding.parse().unwrap();
        let file = ChunkFile::write(bytes, encoding);
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        check(lease.text())
    }

    #[test]
    fn utf8_line_lookup_places_a_word_inside_its_line_and_a_cut_keeps_to_characters() {
        // `—` is bytes 3..6 and `alpha` starts at byte 7, as in the text.
        with_chunk_text("€— alpha\nZ\n".as_bytes(), "utf-8", |text| {
            assert_eq!(text.offset_for_line_lookup(7), ByteOffset::new(7));
            assert_eq!(text.offset_for_line_lookup(4), ByteOffset::new(4));
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(7)), Some(7));
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(4)), Some(4));
            assert_eq!(text.candidate_file_range(3..6), Some(byte_range(3, 6)));
            assert_eq!(text.candidate_file_range(4..6), None);
            assert_eq!(text.candidate_file_range(3..5), None);
        });
    }

    #[test]
    fn utf16_line_lookup_is_the_line_start_while_a_cut_is_inside_the_line() {
        // Past the mark and the nine characters of line 1, line 2 starts at byte 20.
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend("ab alpha\ncd\n".encode_utf16().flat_map(u16::to_le_bytes));
        with_chunk_text(&bytes, "utf-16le", |text| {
            assert_eq!(text.as_str(), "ab alpha\ncd\n");
            assert_eq!(text.offset_for_line_lookup(10), ByteOffset::new(20));
            assert_eq!(text.offset_for_line_lookup(9), ByteOffset::new(20));
            assert_eq!(text.candidate_file_range(10..11), Some(byte_range(22, 24)));
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(20)), Some(9));
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(22)), None);
        });
    }

    #[test]
    fn lookup_rejects_an_offset_in_the_previous_line_or_inside_the_byte_order_mark() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"alpha\nbeta\n");
        let file = ChunkFile::write(&bytes, utf8());
        let pool = ChunkPool::new();
        let reader = file.reader();
        let first = reader
            .read_scan(byte_range(0, 6), 0, DecodingState::INITIAL, &pool)
            .unwrap();
        let text = first.text();
        assert_eq!(text.as_str(), "alpha\n");
        assert_eq!(text.lookup_text_byte_index(ByteOffset::new(0)), Some(0));
        assert_eq!(text.lookup_text_byte_index(ByteOffset::new(1)), None);
        assert_eq!(text.lookup_text_byte_index(ByteOffset::new(3)), Some(0));
        let second = reader
            .read_scan(
                byte_range(6, u64::try_from(bytes.len()).unwrap()),
                0,
                DecodingState::INITIAL,
                &pool,
            )
            .unwrap();
        assert_eq!(second.previous_line(), b"\xEF\xBB\xBFalpha\n");
        let text = second.text();
        assert_eq!(text.lookup_text_byte_index(ByteOffset::new(4)), None);
        assert_eq!(text.lookup_text_byte_index(ByteOffset::new(9)), Some(0));
    }

    #[test]
    fn nul_on_a_decoded_last_line_without_a_newline_is_anchored_at_its_last_byte() {
        // 4100 GBK characters of two bytes and a newline, then `x`, NUL, `y`: the NUL is byte
        // 8202 and the file ends at 8204.
        let mut bytes = [0xd6, 0xd0].repeat(4100);
        bytes.extend_from_slice(b"\nx\0y");
        with_chunk_text(&bytes, "gbk", |text| {
            assert_eq!(
                text.unexpected_nul_line_anchor(),
                Some(ByteOffset::new(8203))
            );
        });
        bytes.push(b'\n');
        with_chunk_text(&bytes, "gbk", |text| {
            assert_eq!(
                text.unexpected_nul_line_anchor(),
                Some(ByteOffset::new(8204))
            );
        });
        // Text borrowed from the read buffer anchors a NUL at its own byte.
        let mut utf8 = b"x".repeat(8200);
        utf8.extend_from_slice(b"\na\0b");
        with_chunk_text(&utf8, "utf-8", |text| {
            assert_eq!(
                text.unexpected_nul_line_anchor(),
                Some(ByteOffset::new(8202))
            );
        });
    }

    #[test]
    fn iso_2022_jp_candidate_past_a_redundant_escape_is_not_the_bytes_read_back() {
        // `ESC ( B` before `b` switches to ASCII where the line already is: encoding `a`
        // again takes one byte, so `b` is put at byte 1, while the file has it at byte 7.
        with_chunk_text(b"\x1b(Ba\x1b(Bb\n", "iso-2022-jp", |text| {
            assert_eq!(text.as_str(), "ab\n");
            let candidate = text.candidate_file_range(1..2).unwrap();
            assert_eq!(candidate, byte_range(1, 2));
            assert_ne!(text.decode_range(candidate).as_deref(), Some("b"));
            assert_eq!(text.decode_range(byte_range(7, 8)).as_deref(), Some("b"));
        });
    }

    /// The bytes of the first `needle` in the text of `bytes` in `encoding`, read as one
    /// chunk, after checking that the text is `text`.
    #[track_caller]
    fn candidate_file_range_of(
        bytes: &[u8],
        encoding: &str,
        text: &str,
        needle: &str,
    ) -> ByteRange {
        with_chunk_text(bytes, encoding, |chunk_text| {
            assert_eq!(chunk_text.as_str(), text);
            let start = text.find(needle).unwrap();
            chunk_text
                .candidate_file_range(start..start + needle.len())
                .unwrap()
        })
    }

    #[test]
    fn bom_only_file_has_empty_text_and_rejects_offsets_inside_the_mark() {
        with_chunk_text(&[0xEF, 0xBB, 0xBF], "utf-8", |text| {
            assert_eq!(text.as_str(), "");
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(0)), Some(0));
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(1)), None);
            assert_eq!(text.lookup_text_byte_index(ByteOffset::new(3)), Some(0));
        });
    }

    #[test]
    fn utf8_range_is_the_bytes_themselves() {
        let bytes = "€— alpha\n".as_bytes();
        assert_eq!(
            candidate_file_range_of(bytes, "utf-8", "€— alpha\n", "alpha"),
            byte_range(7, 12)
        );
    }

    #[test]
    fn utf16_range_starts_past_the_byte_order_mark() {
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend("ab alpha\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(
            candidate_file_range_of(&bytes, "utf-16le", "ab alpha\n", "alpha"),
            byte_range(8, 18)
        );
    }

    #[test]
    fn range_across_lines_ends_on_the_last_line() {
        let bytes: Vec<u8> = "ab\ncd ef\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(
            candidate_file_range_of(&bytes, "utf-16le", "ab\ncd ef\n", "b\ncd"),
            byte_range(2, 10)
        );
    }

    #[test]
    fn iso_2022_jp_line_goes_on_in_the_state_the_line_before_leaves() {
        // Line 1 switches to JIS X 0208 and does not switch back, so line 2 starts in it.
        let bytes = b"\x1b$BF|\nK\\\x1b(B x\n";
        assert_eq!(
            candidate_file_range_of(bytes, "iso-2022-jp", "日\n本 x\n", "x"),
            byte_range(12, 13)
        );
    }

    #[test]
    fn iso_2022_jp_newline_after_katakana_ends_the_line() {
        // Line 1 stays in halfwidth katakana, where ASCII does not decode.
        let bytes = b"\x1b(I1\nab\n";
        assert_eq!(
            candidate_file_range_of(bytes, "iso-2022-jp", "\u{ff71}\n\u{fffd}\u{fffd}\n", "\n"),
            byte_range(4, 5)
        );
    }

    #[test]
    fn lossy_utf8_range_counts_the_bytes_each_replacement_stands_for() {
        // One byte decodes to the three of U+FFFD: `a` is byte 1, not byte 3 on line 2.
        let bytes = b"\xffa\nZ\n";
        assert_eq!(
            candidate_file_range_of(bytes, "utf-8", "\u{fffd}a\nZ\n", "a"),
            byte_range(1, 2)
        );
        assert_eq!(
            candidate_file_range_of(b"a\xff\nZ\n", "utf-8", "a\u{fffd}\nZ\n", "a"),
            byte_range(0, 1)
        );
        // An incomplete sequence of two bytes is one U+FFFD.
        assert_eq!(
            candidate_file_range_of(b"x\xe2\x82 ab\n", "utf-8", "x\u{fffd} ab\n", "ab"),
            byte_range(4, 6)
        );
    }

    #[test]
    fn lossy_utf8_range_keeps_a_real_replacement_character_at_its_three_bytes() {
        let bytes = b"\xff\n\xef\xbf\xbd ab\n";
        assert_eq!(
            candidate_file_range_of(bytes, "utf-8", "\u{fffd}\n\u{fffd} ab\n", "ab"),
            byte_range(6, 8)
        );
    }

    /// The text the bytes `start..end` of `bytes` in `encoding`, read as one chunk, decode
    /// to again.
    #[track_caller]
    fn decoded(bytes: &[u8], encoding: &str, start: u64, end: u64) -> Option<String> {
        with_chunk_text(bytes, encoding, |chunk_text| {
            chunk_text
                .decode_range(byte_range(start, end))
                .map(Cow::into_owned)
        })
    }

    #[test]
    fn decoded_bytes_are_the_bytes_themselves_and_not_the_text_at_their_offsets() {
        assert_eq!(decoded(b"ab\ncd\n", "utf-8", 3, 5).as_deref(), Some("cd"));
        assert_eq!(decoded("€—\n".as_bytes(), "utf-8", 1, 3), None);
        assert_eq!(decoded(b"\xffa\nZ\n", "utf-8", 3, 4).as_deref(), Some("Z"));
        assert_eq!(
            decoded(b"\xffa\nZ\n", "utf-8", 0, 2).as_deref(),
            Some("\u{fffd}a")
        );
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend("ab\ncd\n".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decoded(&utf16, "utf-16le", 0, 4), None);
        assert_eq!(decoded(&utf16, "utf-16le", 4, 10).as_deref(), Some("b\nc"));
    }

    #[test]
    fn iso_2022_jp_bytes_are_decoded_in_the_state_their_line_starts_in() {
        // Line 2 goes on in JIS X 0208, so its first two bytes are U+672C.
        let bytes = b"\x1b$BF|\nK\\\x1b(B x\n";
        assert_eq!(
            decoded(bytes, "iso-2022-jp", 6, 8).as_deref(),
            Some("\u{672c}")
        );
        assert_eq!(
            decoded(bytes, "iso-2022-jp", 0, 13).as_deref(),
            Some("\u{65e5}\n\u{672c} x")
        );
        assert_eq!(decoded(bytes, "iso-2022-jp", 7, 8), None);
    }
}
