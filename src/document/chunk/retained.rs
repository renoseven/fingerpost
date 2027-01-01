// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Chunk text kept from one search, so the lines written out can be cut from it.

use crate::base::byte::{ByteOffset, ByteRange};

use super::{ChunkText, OwnedLines};

/// The text of the chunks one search already read, in file order. A line run that sits inside
/// one chunk is cut from that text; a run that does not is absent, and the caller reads it
/// from the file. This is one call's copy and is not shared.
#[derive(Debug)]
pub struct RetainedChunkTexts {
    chunks: Vec<RetainedChunk>,
}

impl RetainedChunkTexts {
    /// `chunks` in file order, as the search read them.
    #[must_use]
    pub fn new(chunks: Vec<RetainedChunk>) -> Self {
        Self { chunks }
    }

    /// A copy of the decoded text of `bytes` when one retained chunk holds the whole range, as
    /// the search read it: a carriage return stays, and a last line without a newline stays
    /// without one. `None` when the range is not inside one chunk, or its ends are not on
    /// the text.
    #[must_use]
    pub fn copy_lines(&self, bytes: ByteRange) -> Option<OwnedLines> {
        let index = self
            .chunks
            .partition_point(|chunk| chunk.own.end() < bytes.start());
        let chunk = self.chunks.get(index)?;
        chunk.copy_lines(bytes)
    }
}

/// One chunk's own text, as the search saw it, and where that text sits in the file.
#[derive(Debug)]
pub struct RetainedChunk {
    text: String,
    own: ByteRange,
    mapping: RetainedMapping,
}

impl RetainedChunk {
    /// The own text of `chunk_text`, excluding any overlap read past the chunk's own bytes.
    /// Valid UTF-8 maps byte for byte past a byte order mark; anything else is taken from the
    /// line starts the chunk recorded while decoding.
    #[must_use]
    pub fn new(chunk_text: &ChunkText<'_>) -> Self {
        let chunk = chunk_text.chunk();
        let own = chunk.byte_range();
        let mapping = if chunk.has_exact_utf8_text() {
            RetainedMapping::Exact {
                offset: own.start().add_usize(chunk.bom_len()),
            }
        } else {
            RetainedMapping::Decoded {
                bounds: Self::line_bounds(chunk_text),
            }
        };
        let own_text = chunk_text
            .as_str()
            .get(..chunk.own_text_len())
            .unwrap_or(chunk_text.as_str());
        Self {
            text: own_text.to_owned(),
            own,
            mapping,
        }
    }

    /// How many bytes this retained chunk holds, text and decoded line bounds together.
    #[must_use]
    pub fn reserved_bytes(&self) -> usize {
        let bounds = match &self.mapping {
            RetainedMapping::Exact { .. } => 0,
            RetainedMapping::Decoded { bounds } => bounds
                .len()
                .saturating_mul(size_of::<(ByteOffset, usize)>()),
        };
        self.text.len().saturating_add(bounds)
    }

    /// The line starts of a decoded chunk, and the end of its last own line.
    fn line_bounds(chunk_text: &ChunkText<'_>) -> Vec<(ByteOffset, usize)> {
        let chunk = chunk_text.chunk();
        let own = chunk.byte_range();
        let mut bounds = Vec::with_capacity(chunk.decoded_own_line_count().saturating_add(1));
        for line in chunk.decoded_own_lines() {
            let Some(file_start) = own.start().checked_add_usize(line.raw.start) else {
                return Vec::new();
            };
            bounds.push((file_start, line.text.start));
        }
        if let Some((_, last_text)) = bounds.last().copied() {
            let last_end = chunk.own_text_len();
            if last_end >= last_text {
                bounds.push((own.end(), last_end));
            }
        } else if chunk.own_text_len() == 0 {
            bounds.push((own.end(), 0));
        }
        bounds
    }

    /// A copy of `bytes` of the file, cut from this chunk.
    fn copy_lines(&self, bytes: ByteRange) -> Option<OwnedLines> {
        if !self.own.contains_range(bytes) {
            return None;
        }
        let text_start = self.index_in_text(bytes.start())?;
        let text_end = self.index_in_text(bytes.end())?;
        if text_start > text_end {
            return None;
        }
        let text = self.text.get(text_start..text_end)?.to_owned();
        let len = text.len();
        Some(OwnedLines::new(text, 0, len))
    }

    /// Where `offset` falls in `text`. An exact chunk maps the bytes; a byte order mark
    /// at the start of the file is before the text, so the first line starts at 0. A decoded
    /// chunk only maps a line boundary it recorded.
    fn index_in_text(&self, offset: ByteOffset) -> Option<usize> {
        let index = match &self.mapping {
            RetainedMapping::Exact {
                offset: text_offset,
            } => {
                if offset < *text_offset {
                    if offset == self.own.start() && offset == ByteOffset::ZERO {
                        0
                    } else {
                        return None;
                    }
                } else {
                    offset.offset_from(*text_offset)?
                }
            }
            RetainedMapping::Decoded { bounds } => {
                let at = bounds.partition_point(|bound| bound.0 < offset);
                let bound = bounds.get(at)?;
                if bound.0 != offset {
                    return None;
                }
                bound.1
            }
        };
        (index <= self.text.len()).then_some(index)
    }
}

/// How a retained chunk maps file offsets to indexes in `text`.
#[derive(Debug)]
enum RetainedMapping {
    /// `text` is the file's own bytes; `offset` is the file offset of `text[0]`.
    Exact { offset: ByteOffset },
    /// Each own line's start, then the end of the last line, as `(file offset, index in text)`.
    Decoded { bounds: Vec<(ByteOffset, usize)> },
}

#[cfg(test)]
mod tests {
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::{ChunkFile, utf8};

    use super::{RetainedChunk, RetainedChunkTexts};

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    fn retain(bytes: &[u8], encoding: FileEncoding) -> RetainedChunkTexts {
        let file = ChunkFile::write(bytes, encoding);
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let lease = file.reader().read(byte_range(0, len), &pool).unwrap();
        RetainedChunkTexts::new(vec![RetainedChunk::new(&lease.text())])
    }

    #[test]
    fn retained_utf8_text_copies_a_line_inside_the_chunk() {
        let retained = retain(b"hello\nworld\n", utf8());
        let copied = retained.copy_lines(byte_range(0, 6)).unwrap();
        assert_eq!(copied.as_str(), "hello\n");
        assert!(retained.copy_lines(byte_range(0, 20)).is_none());
        assert_eq!(
            retained.copy_lines(byte_range(1, 6)).unwrap().as_str(),
            "ello\n"
        );
    }

    #[test]
    fn retained_utf8_skips_the_byte_order_mark_and_maps_from_the_first_text_byte() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"hello\n");
        let retained = retain(&bytes, utf8());
        let copied = retained.copy_lines(byte_range(3, 9)).unwrap();
        assert_eq!(copied.as_str(), "hello\n");
        assert_eq!(retained.copy_lines(byte_range(0, 3)).unwrap().as_str(), "");
        assert!(retained.copy_lines(byte_range(1, 3)).is_none());
    }

    #[test]
    fn retained_decoded_text_copies_only_recorded_line_boundaries() {
        let gbk: FileEncoding = "gbk".parse().unwrap();
        let bytes = crate::document::fixture::encode_bytes(gbk, "甲\n乙\n");
        let retained = retain(&bytes, gbk);
        let copied = retained.copy_lines(byte_range(0, 3)).unwrap();
        assert_eq!(copied.as_str(), "甲\n");
        assert!(retained.copy_lines(byte_range(1, 3)).is_none());
    }

    #[test]
    fn empty_scan_chunk_retains_empty_text() {
        let file = ChunkFile::write(b"hello\n", utf8());
        let pool = ChunkPool::new();
        let lease = file
            .reader()
            .read_scan(byte_range(6, 6), 0, DecodingState::INITIAL, &pool)
            .unwrap();
        let retained = RetainedChunk::new(&lease.text());
        assert_eq!(retained.reserved_bytes(), 0);
        let texts = RetainedChunkTexts::new(vec![retained]);
        assert!(texts.copy_lines(byte_range(6, 6)).is_some());
    }
}
