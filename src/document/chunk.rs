// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A chunk of the file, read by position and cut at newlines, or cut the same way from bytes
//! in memory: its raw bytes with the line before them and the overlap read on past them, its
//! text, its checksum and the two lines it joins its neighbours by, the pool that keeps chunks
//! for reuse, and the reader that fills them from the file.

mod boundary;
mod newline;
mod reader;
mod retained;
mod text;

pub use reader::ChunkReader;
pub use retained::{RetainedChunk, RetainedChunkTexts};
pub use text::ChunkText;

use std::mem;
use std::ops::Range;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::hash;
use crate::base::pool::{Lease, Pool, Reusable};
use crate::document::checksum::RangeHash;
use crate::document::encoding::{DecodingState, FileEncoding, Iso2022JpState, Utf8Prefix};

use newline::Newline;

/// The two lines a chunk joins its neighbours by: the range `[start, end)` of its own bytes,
/// the XXH3-64 of the line read before them, and the XXH3-64 of the last line of the own
/// bytes, its newline included. Only [`Chunk::joint`] makes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkJoint {
    bytes: ByteRange,
    previous_line_hash: u64,
    last_line_hash: u64,
}

impl ChunkJoint {
    /// Hashes `previous_line`, the raw line before the own bytes at `bytes` (empty when they
    /// start the file), and `last_line`, the raw last line of the own bytes (empty when there
    /// are none).
    #[must_use]
    pub fn new(bytes: ByteRange, previous_line: &[u8], last_line: &[u8]) -> Self {
        Self {
            bytes,
            previous_line_hash: hash::hash_64(previous_line),
            last_line_hash: hash::hash_64(last_line),
        }
    }

    /// Where the own bytes of this joint are in the file.
    #[must_use]
    pub fn byte_range(&self) -> ByteRange {
        self.bytes
    }

    /// Whether `after` starts where this chunk ends and the line it read before its own bytes
    /// is this chunk's last line.
    #[must_use]
    pub fn is_followed_by(&self, after: &Self) -> bool {
        self.bytes.end() == after.bytes.start() && self.last_line_hash == after.previous_line_hash
    }
}

/// Lines read back into a buffer they own, no chunk of the pool held: the buffer, and where
/// in it the lines that were checked against the scan are. Bytes before them were read so a
/// stateful encoding could be decoded, or are a byte order mark.
#[derive(Debug, Clone)]
pub struct OwnedLines {
    buffer: String,
    start: usize,
    end: usize,
}

impl OwnedLines {
    /// The buffer and where in it the checked lines are.
    #[must_use]
    pub fn new(buffer: String, start: usize, end: usize) -> Self {
        Self { buffer, start, end }
    }

    /// The lines that were checked.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.buffer.get(self.start..self.end).unwrap_or_default()
    }

    /// Where the checked lines start in the buffer.
    #[must_use]
    pub fn start(&self) -> usize {
        self.start
    }

    /// Where the checked lines end in the buffer.
    #[must_use]
    pub fn end(&self) -> usize {
        self.end
    }

    /// The buffer; [`OwnedLines::start`] and [`OwnedLines::end`] say where the checked lines
    /// are in it.
    #[must_use]
    pub fn into_buffer(self) -> String {
        self.buffer
    }
}

/// A file shorter than this, 8 MiB, is one chunk; a longer one is cut into chunks of
/// [`ChunkReader::nominal_chunk_len`].
const CHUNK_SPLIT_MIN_LEN: u64 = 8 * 1024 * 1024;

/// The smallest nominal size of a chunk of a file that is cut: 1 MiB.
const CHUNK_MIN_NOMINAL_LEN: u64 = 1024 * 1024;

/// The largest nominal size of a chunk of a file that is cut: 4 MiB.
const CHUNK_MAX_NOMINAL_LEN: u64 = CHUNK_MAX_NOMINAL_BYTES as u64;

/// [`CHUNK_MAX_NOMINAL_LEN`] as a length of bytes in memory.
const CHUNK_MAX_NOMINAL_BYTES: usize = 4 * 1024 * 1024;

/// A chunk whose read buffer, decode buffer, or line-start table has grown past this capacity,
/// twice the largest nominal size, is dropped instead of going back to the pool.
const CHUNK_BUFFER_MAX_CAPACITY: usize = 2 * CHUNK_MAX_NOMINAL_BYTES;

/// A line-aligned chunk of the file. A chunk read from the file owns its read buffer; one cut
/// from bytes in memory borrows them for `'b`. UTF-8 text is checked once, so later readers
/// borrow it without checking it again: borrowed bytes valid throughout are held as a string.
/// Owned bytes that `simdutf8` accepts are viewed as a string in place; the decode buffer
/// holds only text that is decoded. It does not borrow the pool.
///
/// The read buffer holds three stretches of the file in order: the line just before the
/// chunk's own bytes (empty when they start the file or on an exact read), the own bytes,
/// which start and end at a line boundary, and the overlap read on past them. Only the own
/// bytes count as the chunk: [`Chunk::as_bytes`], the checksum and the byte range cover them
/// alone; the joint takes only the line just before them and the last own line.
///
/// A newline is a line feed, the one of CRLF included; a lone carriage return stays in its
/// line. In UTF-8 and the other encodings that keep ASCII, it is the byte 0x0A; in UTF-16 and
/// UTF-32 it is the code unit U+000A of the file's byte order, at a whole code unit from the
/// start of the file.
#[derive(Debug)]
pub struct Chunk<'b> {
    /// The read buffer: the previous line, the own bytes, and the overlap; borrowed for a
    /// chunk cut from bytes in memory.
    bytes: ReadBuffer<'b>,
    /// The decode buffer: the text when the read buffer is not all valid UTF-8.
    decoded: String,
    /// Where each line of `decoded` starts, in the file and in the text.
    line_starts: Vec<DecodedLineStart>,
    /// In ISO-2022-JP, the character set each decoded line started in; empty otherwise.
    line_states: Vec<Iso2022JpState>,
    /// The file offset of `bytes[0]`.
    offset: ByteOffset,
    /// The chunk's own bytes in the file.
    own: ByteRange,
    /// The index in `bytes` where the own bytes start (also where the previous line ends).
    own_start: usize,
    /// The index in `bytes` where the own bytes end.
    own_end: usize,
    /// The index in `bytes` where the text starts: the own start, past a byte order mark at
    /// the start of the file.
    text_start: usize,
    /// How the text maps to the bytes.
    storage: TextStorage,
    /// The newline of the file's encoding.
    newline: Newline,
}

impl<'b> Chunk<'b> {
    /// The chunks of `bytes`, text in `encoding` held in memory whose first byte is at file
    /// offset `offset`, cut as the reader cuts a file that long: one chunk under 8 MiB,
    /// otherwise a chunk ending just past the first newline at or after every 4 MiB, a line
    /// that runs past one of them staying whole. Each borrows `bytes`. None reads a line before
    /// its own bytes; each reads on past them through the line after them, the first of the
    /// next chunk, so that its last line sees that line. Their text is borrowed from `bytes`
    /// when they are valid UTF-8 and decoded otherwise: the first chunk from `decoding`, the
    /// state at the start of `bytes`, and each later one from the state the one before
    /// leaves. Empty `bytes` give no chunk.
    #[must_use]
    pub fn cut(
        bytes: &'b [u8],
        offset: ByteOffset,
        encoding: FileEncoding,
        mut decoding: DecodingState,
    ) -> Vec<Self> {
        let newline = Newline::new(encoding);
        let line_end = |from: usize| {
            newline
                .find(bytes, offset, from)
                .map_or(bytes.len(), |start| start + newline.unit_len())
        };
        let mut ends = Vec::new();
        if bytes.len() as u64 >= CHUNK_SPLIT_MIN_LEN {
            let mut nominal_end = CHUNK_MAX_NOMINAL_BYTES;
            let mut searched_from = 0;
            while nominal_end < bytes.len() {
                let from = nominal_end.max(searched_from);
                if from >= bytes.len() {
                    break;
                }
                let end = line_end(from);
                searched_from = end;
                if end >= bytes.len() {
                    break;
                }
                if ends.last().is_none_or(|&last| last < end) {
                    ends.push(end);
                }
                nominal_end = end.max(nominal_end.saturating_add(CHUNK_MAX_NOMINAL_BYTES));
            }
        }
        if !bytes.is_empty() {
            ends.push(bytes.len());
        }
        let mut chunks = Vec::with_capacity(ends.len());
        let mut own_start = 0;
        for own_end in ends {
            let read_end = if own_end < bytes.len() {
                line_end(own_end)
            } else {
                own_end
            };
            let Some(file_start) = offset.checked_add_usize(own_start) else {
                break;
            };
            let Some(file_end) = offset.checked_add_usize(own_end) else {
                break;
            };
            let Some(own) = ByteRange::new(file_start, file_end) else {
                break;
            };
            let mut chunk = Self {
                bytes: ReadBuffer::from_borrowed(
                    bytes.get(own_start..read_end).unwrap_or_default(),
                ),
                offset: file_start,
                ..Self::default()
            };
            let indexes = ReadIndexes {
                own_start: 0,
                own_end: own_end - own_start,
            };
            chunk.set_own_bytes(own, indexes, encoding, newline, decoding);
            decoding = encoding.end_state(chunk.as_bytes(), decoding);
            chunks.push(chunk);
            own_start = own_end;
        }
        chunks
    }

    /// The chunk of `own` in `encoding`, borrowing `bytes`, the bytes of exactly that range:
    /// decoded from the initial state, with no line before them and nothing read on past them,
    /// as [`ChunkReader::read`] reads a range.
    #[must_use]
    pub fn from_exact_bytes(bytes: &'b [u8], own: ByteRange, encoding: FileEncoding) -> Self {
        let mut chunk = Self {
            bytes: ReadBuffer::from_borrowed(bytes),
            offset: own.start(),
            ..Self::default()
        };
        let indexes = ReadIndexes {
            own_start: 0,
            own_end: bytes.len(),
        };
        chunk.set_own_bytes(
            own,
            indexes,
            encoding,
            Newline::new(encoding),
            DecodingState::INITIAL,
        );
        chunk
    }

    /// The same decoded chunk with every file offset moved so its first own byte is at
    /// `new_start`. `None` when a first-file chunk that skipped a byte order mark would land
    /// away from the start of the file, or when an offset would overflow.
    #[must_use]
    pub fn placed_at(mut self, new_start: ByteOffset) -> Option<Self> {
        let old_start = self.own.start();
        if old_start == new_start {
            return Some(self);
        }
        if old_start == ByteOffset::ZERO || new_start == ByteOffset::ZERO {
            return None;
        }
        if let Some(delta) = new_start.distance_from(old_start) {
            self.offset = self.offset.checked_add(delta)?;
            let end = self.own.end().checked_add(delta)?;
            self.own = ByteRange::new(new_start, end)?;
            for start in &mut self.line_starts {
                start.offset = start.offset.checked_add(delta)?;
            }
        } else {
            let delta = old_start.distance_from(new_start)?;
            self.offset = self.offset.checked_sub(delta)?;
            let end = self.own.end().checked_sub(delta)?;
            self.own = ByteRange::new(new_start, end)?;
            for start in &mut self.line_starts {
                start.offset = start.offset.checked_sub(delta)?;
            }
        }
        Some(self)
    }

    /// A copy of this chunk with file offsets moved to `new_start`, keeping only the own
    /// bytes that end at `own_end` and the decoded text, so the bytes are not decoded again.
    /// `own_end` must be a line boundary of this chunk, at or after its first own byte. The
    /// copy owns its bytes, so it can outlive this chunk. `None` when [`Self::placed_at`]
    /// cannot move it.
    #[must_use]
    pub fn relocated_through(
        &self,
        own_end: ByteOffset,
        new_start: ByteOffset,
    ) -> Option<Chunk<'static>> {
        if own_end < self.own.start() || own_end > self.own.end() {
            return None;
        }
        let prefix_len = own_end.offset_from(self.own.start())?;
        let keep_all = prefix_len == self.as_bytes().len();
        let buffer_end = if keep_all {
            self.bytes.as_bytes().len()
        } else {
            self.own_start.checked_add(prefix_len)?
        };
        let kept = self.bytes.as_bytes().get(..buffer_end)?;
        let bytes = ReadBuffer::Owned {
            bytes: kept.to_vec(),
            len: kept.len(),
        };
        let own = ByteRange::new(self.own.start(), own_end)?;
        let decoded_end = if keep_all {
            self.decoded.len()
        } else {
            self.decoded_line_text_index(own_end)
                .unwrap_or(self.decoded.len())
        };
        let mut decoded = self.decoded.clone();
        decoded.truncate(decoded_end);
        let mut line_starts = self.line_starts.clone();
        if !keep_all {
            line_starts.retain(|start| start.offset < own_end);
        }
        let line_states = if keep_all {
            self.line_states.clone()
        } else {
            self.line_states
                .iter()
                .copied()
                .take(line_starts.len())
                .collect()
        };
        Chunk {
            bytes,
            decoded,
            line_starts,
            line_states,
            offset: self.offset,
            own,
            own_start: self.own_start,
            own_end: self.own_start.checked_add(prefix_len)?,
            text_start: self.text_start,
            storage: self.storage,
            newline: self.newline,
        }
        .placed_at(new_start)
    }

    /// The bytes last filled into the read buffer, before they are taken as the chunk's own
    /// bytes. The next fill replaces them.
    #[must_use]
    pub fn buffered_bytes(&self) -> &[u8] {
        self.bytes.as_bytes()
    }

    /// The chunk's own raw bytes: not the line before them, not the bytes read on past them.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes
            .as_bytes()
            .get(self.own_start..self.own_end)
            .unwrap_or_default()
    }

    /// Where the chunk's own bytes are in the file.
    #[must_use]
    pub fn byte_range(&self) -> ByteRange {
        self.own
    }

    /// The encoding the bytes were read as: UTF-8 when the text is the bytes themselves.
    #[must_use]
    pub fn encoding(&self) -> FileEncoding {
        match self.storage {
            TextStorage::Exact => FileEncoding::utf8(),
            TextStorage::Decoded { encoding, .. } => encoding,
        }
    }

    /// The raw line read just before the own bytes, its newline included: empty when they
    /// start the file or the chunk was read exactly.
    #[must_use]
    pub fn previous_line(&self) -> &[u8] {
        self.bytes
            .as_bytes()
            .get(..self.own_start)
            .unwrap_or_default()
    }

    /// The length of a leading byte order mark skipped at the start of the own bytes, 0 when
    /// none was skipped.
    #[must_use]
    pub fn bom_len(&self) -> usize {
        self.text_start - self.own_start
    }

    /// The length of the text of the own bytes, without a byte order mark: the own bytes
    /// themselves when the text is borrowed from them, otherwise up to where the decoded
    /// line after them starts, which may be longer or shorter than the bytes.
    #[must_use]
    pub fn own_text_len(&self) -> usize {
        match self.storage {
            TextStorage::Exact => self.own_end.saturating_sub(self.text_start),
            TextStorage::Decoded { .. } => self
                .decoded_line_text_index(self.own.end())
                .unwrap_or(self.decoded.len()),
        }
    }

    /// The index in [`Chunk::as_bytes`] where the line holding own byte `index` starts.
    #[must_use]
    pub fn own_line_start(&self, index: usize) -> usize {
        self.newline
            .rfind(self.as_bytes(), self.own.start(), index)
            .map_or(0, |start| start + self.newline.unit_len())
    }

    /// The text of the own bytes and of the overlap read on past them, without the line before
    /// them and without a byte order mark at the start of the file.
    #[must_use]
    pub fn text(&self) -> ChunkText<'_> {
        ChunkText::new(self)
    }

    /// Whether the bytes are valid UTF-8 in a UTF-8 file, so that the text is the bytes
    /// themselves, byte for byte, and not a decode buffer.
    #[must_use]
    pub fn has_exact_utf8_text(&self) -> bool {
        matches!(self.storage, TextStorage::Exact)
    }

    /// Where each own line of a decoded chunk is in its bytes and in its text, from the line
    /// starts recorded when the chunk was decoded, without scanning for newlines again.
    pub fn decoded_own_lines(&self) -> impl Iterator<Item = DecodedLine> + '_ {
        DecodedOwnLines {
            chunk: self,
            index: 0,
            exact_from: 0,
        }
    }

    /// The number of own lines of a decoded chunk, the lines
    /// [`Chunk::decoded_own_lines`] gives, from the line starts recorded when the chunk was
    /// decoded.
    #[must_use]
    pub fn decoded_own_line_count(&self) -> usize {
        self.decoded_own_lines().count()
    }

    /// Own line `index` of a decoded chunk, from the line starts recorded when the chunk was
    /// decoded; `None` when `index` is past the own lines.
    #[must_use]
    pub fn decoded_own_line(&self, index: usize) -> Option<DecodedLine> {
        let TextStorage::Decoded { .. } = self.storage else {
            return None;
        };
        let own_end = self.own.end();
        let entry = self.line_starts.get(index)?;
        if entry.offset >= own_end {
            return None;
        }
        let own_start = self.own.start();
        let own_len = self.own_end - self.own_start;
        let decoded_len = self.decoded.len();
        let raw_start = entry
            .offset
            .offset_from(own_start)
            .map_or(own_len, |len| len.min(own_len));
        let next = self.line_starts.get(index + 1);
        let raw_end = next.map_or(own_len, |next| {
            next.offset
                .offset_from(own_start)
                .map_or(own_len, |len| len.min(own_len))
        });
        let text_end = next.map_or(decoded_len, |next| next.text_index);
        Some(DecodedLine {
            raw: raw_start..raw_end,
            text: entry.text_index..text_end,
        })
    }

    /// The text range of each line read on past the own bytes of a decoded chunk, from the
    /// line starts recorded when the chunk was decoded.
    pub fn decoded_following_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let own_end = self.own.end();
        let decoded_len = self.decoded.len();
        let starts = &self.line_starts;
        let first = starts.partition_point(|entry| entry.offset < own_end);
        (first..starts.len()).filter_map(move |index| {
            let text_start = starts.get(index)?.text_index;
            let text_end = starts
                .get(index + 1)
                .map_or(decoded_len, |next| next.text_index);
            (text_start < text_end).then_some(text_start..text_end)
        })
    }

    /// Decodes the own bytes in `range` in `encoding` onto the end of `text`. A byte order
    /// mark is left out of the text only at the start of the file; anywhere else it is U+FEFF.
    pub fn decode_own_into(&self, encoding: FileEncoding, range: Range<usize>, text: &mut String) {
        let range_start = range.start;
        let starts_file = self.own.start() == ByteOffset::ZERO && range_start == 0;
        if matches!(self.storage, TextStorage::Exact) && encoding.is_utf8() {
            let bom = self.bom_len();
            let text_start = if starts_file {
                0
            } else {
                range_start.saturating_sub(bom)
            };
            let text_end = range.end.saturating_sub(bom);
            if let Some(slice) = self.full_text().get(text_start..text_end) {
                text.push_str(slice);
                return;
            }
        }
        let bytes = self.as_bytes().get(range).unwrap_or_default();
        let bytes = if starts_file {
            bytes.get(encoding.bom_len(bytes)..).unwrap_or_default()
        } else {
            bytes
        };
        if encoding.is_stateful() {
            self.state_at_own_index(range_start)
                .decode_into(bytes, text);
            return;
        }
        encoding.decode_keeping_bom_into(bytes, text);
    }

    /// The checked byte range of the chunk's own raw bytes, computed now: not the line read before
    /// them or the overlap read on past them.
    #[must_use]
    pub fn checksum(&self) -> RangeHash {
        RangeHash::from_bytes(self.own, self.as_bytes())
    }

    /// The two lines this chunk joins its neighbours by, hashed now: the line just before the
    /// own bytes and the last line of the own bytes, its newline included.
    #[must_use]
    pub fn joint(&self) -> ChunkJoint {
        let own = self.as_bytes();
        let last_line = if own.is_empty() {
            // A line that started earlier runs through this chunk: the next chunk still
            // reads that line before its own bytes.
            self.previous_line()
        } else {
            let last_line_start = self
                .newline
                .rfind(own, self.own.start(), own.len().saturating_sub(1))
                .map_or(0, |start| start + self.newline.unit_len());
            own.get(last_line_start..).unwrap_or_default()
        };
        ChunkJoint::new(self.own, self.previous_line(), last_line)
    }

    /// The text from the text start through the end of the overlap: borrowed from a borrowed
    /// read buffer of valid UTF-8, viewed in an owned buffer that `simdutf8` accepted, or in
    /// the decode buffer when the bytes were decoded.
    fn full_text(&self) -> &str {
        match (&self.bytes, self.storage) {
            (ReadBuffer::Text(text), _) => text.get(self.text_start..).unwrap_or_default(),
            (ReadBuffer::Owned { .. } | ReadBuffer::Borrowed(_), TextStorage::Exact) => {
                self.exact_utf8()
            }
            (ReadBuffer::Owned { .. } | ReadBuffer::Borrowed(_), TextStorage::Decoded { .. }) => {
                self.decoded.as_str()
            }
        }
    }

    /// The owned read buffer from the text start, as UTF-8.
    ///
    /// `storage` is [`TextStorage::Exact`] and the buffer holds owned bytes.
    /// [`Chunk::set_own_bytes`] sets that only after [`FileEncoding::validate_utf8`] has accepted
    /// this same slice.
    #[must_use]
    fn exact_utf8(&self) -> &str {
        let bytes = self
            .bytes
            .as_bytes()
            .get(self.text_start..)
            .unwrap_or_default();
        #[expect(
            unsafe_code,
            reason = "simdutf8 already accepted this slice as UTF-8; this skips only the standard library's second check of those same bytes"
        )]
        // SAFETY: `set_own_bytes` called `FileEncoding::validate_utf8` on this slice — the owned
        // read buffer from `text_start` through the active bytes — and it returned `Some`. That
        // check is `simdutf8`. This slice is that same range, no longer and no shorter. The
        // bytes are not written while the returned `&str` is alive: forming it borrows `self`,
        // and the next read replaces the buffer only through `&mut self`.
        unsafe {
            std::str::from_utf8_unchecked(bytes)
        }
    }

    /// The ISO-2022-JP state at own byte `own_index`, or ASCII when the chunk is not stateful.
    fn state_at_own_index(&self, own_index: usize) -> Iso2022JpState {
        if self.line_states.is_empty() {
            return Iso2022JpState::Ascii;
        }
        let file = self.own.start().add_usize(own_index);
        let after = self
            .line_starts
            .partition_point(|start| start.offset <= file);
        after
            .checked_sub(1)
            .and_then(|index| self.line_states.get(index).copied())
            .unwrap_or(Iso2022JpState::Ascii)
    }

    /// Resets logical fields to empty while keeping all owned buffer capacities for reuse.
    fn reset_metadata(&mut self, offset: ByteOffset) {
        self.offset = offset;
        self.decoded.clear();
        self.line_starts.clear();
        self.line_states.clear();
        self.own = ByteRange::default();
        self.own_start = 0;
        self.own_end = 0;
        self.text_start = 0;
        self.newline = Newline::LINE_FEED;
        self.storage = TextStorage::Decoded {
            lossy: false,
            encoding: FileEncoding::utf8(),
        };
    }

    /// Makes the read buffer `len` bytes long for the bytes at file offset `offset`, and
    /// returns it to be filled.
    fn prepare_buffer(&mut self, offset: ByteOffset, len: usize) -> &mut [u8] {
        self.reset_metadata(offset);
        self.bytes.prepare(len)
    }

    /// Records `own` at `indexes` in the filled read buffer, without decoding.
    fn set_own_range(
        &mut self,
        own: ByteRange,
        own_start: usize,
        own_end: usize,
        newline: Newline,
    ) {
        self.own = own;
        self.own_start = own_start;
        self.own_end = own_end;
        self.newline = newline;
    }

    /// Takes `own`, at `indexes.own_start..indexes.own_end` in the filled read buffer, as the
    /// chunk's own bytes, and sets up the text. In UTF-8 the text is checked once with
    /// `simdutf8`: a borrowed buffer is then held as a string, and an owned one that passes
    /// is viewed as a string in place. Any other text is decoded into the decode buffer, with
    /// the start of each decoded line; in ISO-2022-JP from `decoding`, the state at the start
    /// of the own bytes.
    fn set_own_bytes(
        &mut self,
        own: ByteRange,
        indexes: ReadIndexes,
        encoding: FileEncoding,
        newline: Newline,
        decoding: DecodingState,
    ) {
        self.set_own_range(own, indexes.own_start, indexes.own_end, newline);
        self.text_start = self.text_start_of(own, indexes.own_start, encoding);
        self.decoded.clear();
        self.line_starts.clear();
        self.line_states.clear();
        if encoding.is_utf8() {
            let is_valid_utf8 = match self.bytes.promote_borrowed_utf8() {
                Some(Utf8Prefix::Valid(_)) => true,
                Some(Utf8Prefix::InvalidAt(_)) => false,
                None => {
                    let text = self
                        .bytes
                        .as_bytes()
                        .get(self.text_start..)
                        .unwrap_or_default();
                    FileEncoding::validate_utf8(text).is_some()
                }
            };
            if is_valid_utf8 {
                self.storage = TextStorage::Exact;
                return;
            }
        }
        let text = self
            .bytes
            .as_bytes()
            .get(self.text_start..)
            .unwrap_or_default();
        self.storage = TextStorage::Decoded {
            lossy: encoding.is_utf8(),
            encoding,
        };
        let text_offset = self.offset.add_usize(self.text_start);
        self.line_starts
            .reserve((text.len() / 32).saturating_add(1));
        if encoding.is_stateful() {
            self.line_states
                .reserve((text.len() / 32).saturating_add(1));
            Self::decode_lines(
                text,
                text_offset,
                own.start(),
                decoding.iso_2022_jp(),
                &mut self.decoded,
                &mut self.line_starts,
                &mut self.line_states,
            );
        } else {
            encoding.decode_keeping_bom_into(text, &mut self.decoded);
            self.line_starts.push(DecodedLineStart {
                offset: own.start(),
                text_index: 0,
            });
            let unit_len = newline.unit_len();
            for (start, decoded) in newline
                .positions(text, text_offset)
                .zip(Newline::line_feeds(self.decoded.as_bytes()))
            {
                let from = start + unit_len;
                self.line_starts.push(DecodedLineStart {
                    offset: text_offset.add_usize(from),
                    text_index: decoded + 1,
                });
            }
        }
    }

    /// The index in the filled read buffer where the text of the own bytes `own`, at
    /// `own_start` in it, starts: past a byte order mark in `encoding` at the start of the
    /// file.
    fn text_start_of(&self, own: ByteRange, own_start: usize, encoding: FileEncoding) -> usize {
        if own.start() != ByteOffset::ZERO {
            return own_start;
        }
        let after_own_start = self.buffered_bytes().get(own_start..).unwrap_or_default();
        own_start + encoding.bom_len(after_own_start)
    }

    /// The index in the text where own byte `own_index` falls: inside a byte order mark at
    /// the start of the file it is 0. In decoded text a line start is looked up where the
    /// text was decoded; any other byte is the length of the own bytes before it decoded.
    fn own_text_index(&self, own_index: usize) -> usize {
        match self.storage {
            TextStorage::Exact => (self.own_start + own_index).saturating_sub(self.text_start),
            TextStorage::Decoded { encoding, .. } => {
                if self.own.start() == ByteOffset::ZERO && own_index < self.bom_len() {
                    return 0;
                }
                let file = self.own.start().add_usize(own_index);
                if let Some(index) = self.decoded_line_text_index(file) {
                    return index;
                }
                let mut text = String::new();
                self.decode_own_into(encoding, 0..own_index, &mut text);
                text.len()
            }
        }
    }

    /// The text index of a decoded line that starts at `offset`, if one was recorded.
    fn decoded_line_text_index(&self, offset: ByteOffset) -> Option<usize> {
        let after = self
            .line_starts
            .partition_point(|start| start.offset < offset);
        self.line_starts
            .get(after)
            .filter(|start| start.offset == offset)
            .map(|start| start.text_index)
    }

    /// The file offset of the text, past a byte order mark at the start of the file.
    fn text_file_offset(&self) -> ByteOffset {
        self.offset.add_usize(self.text_start)
    }

    /// The recorded start of decoded line `index`.
    fn line_start(&self, index: usize) -> Option<DecodedLineStart> {
        self.line_starts.get(index).copied()
    }

    /// The first recorded line whose text index is after `index`.
    fn line_after_text_index(&self, index: usize) -> usize {
        self.line_starts
            .partition_point(|start| start.text_index <= index)
    }

    /// How many recorded lines start at or before `offset`.
    fn line_starts_up_to_file_offset(&self, offset: ByteOffset) -> usize {
        self.line_starts
            .partition_point(|start| start.offset <= offset)
    }

    /// The ISO-2022-JP state line `index` started in.
    fn line_state(&self, index: usize) -> Option<Iso2022JpState> {
        self.line_states.get(index).copied()
    }

    fn storage(&self) -> TextStorage {
        self.storage
    }

    fn file_offset(&self) -> ByteOffset {
        self.offset
    }

    fn text_start_index(&self) -> usize {
        self.text_start
    }

    fn newline(&self) -> Newline {
        self.newline
    }

    /// Decodes `bytes`, ISO-2022-JP text at file offset `offset`, into `decoded` line by line,
    /// noting where each line starts in `line_starts` and its starting character set in
    /// `line_states`, the first at `first_line`.
    fn decode_lines(
        bytes: &[u8],
        offset: ByteOffset,
        first_line: ByteOffset,
        start: Iso2022JpState,
        decoded: &mut String,
        line_starts: &mut Vec<DecodedLineStart>,
        line_states: &mut Vec<Iso2022JpState>,
    ) {
        decoded.reserve(bytes.len());
        start.decode_lines_with(bytes, decoded, |from, text_index, state| {
            line_starts.push(DecodedLineStart {
                offset: if from == 0 {
                    first_line
                } else {
                    offset.add_usize(from)
                },
                text_index,
            });
            line_states.push(state);
        });
    }

    /// The capacity of the read buffer; 0 for bytes it borrows. The pool tests check that a
    /// chunk handed back keeps it.
    #[must_use]
    fn read_capacity(&self) -> usize {
        self.bytes.capacity()
    }

    /// Whether any owned buffer has grown past [`CHUNK_BUFFER_MAX_CAPACITY`].
    fn is_oversized(&self) -> bool {
        if !matches!(self.bytes, ReadBuffer::Owned { .. }) {
            return true;
        }
        let read = self.read_capacity();
        let decoded = self.decoded.capacity();
        let starts = self
            .line_starts
            .capacity()
            .saturating_mul(size_of::<DecodedLineStart>());
        let states = self
            .line_states
            .capacity()
            .saturating_mul(size_of::<Iso2022JpState>());
        read > CHUNK_BUFFER_MAX_CAPACITY
            || decoded > CHUNK_BUFFER_MAX_CAPACITY
            || starts > CHUNK_BUFFER_MAX_CAPACITY
            || states > CHUNK_BUFFER_MAX_CAPACITY
            || read
                .saturating_add(decoded)
                .saturating_add(starts)
                .saturating_add(states)
                > CHUNK_BUFFER_MAX_CAPACITY.saturating_mul(2)
    }
}

impl Reusable for Chunk<'static> {
    fn is_reusable(&self) -> bool {
        !self.is_oversized()
    }

    fn reset(&mut self) {
        self.reset_metadata(ByteOffset::ZERO);
        self.bytes.clear_len();
    }
}

impl Default for Chunk<'_> {
    /// An empty chunk with empty buffers.
    fn default() -> Self {
        Self {
            bytes: ReadBuffer::default(),
            decoded: String::new(),
            line_starts: Vec::new(),
            line_states: Vec::new(),
            offset: ByteOffset::ZERO,
            own: ByteRange::default(),
            own_start: 0,
            own_end: 0,
            text_start: 0,
            storage: TextStorage::Exact,
            newline: Newline::LINE_FEED,
        }
    }
}

/// How far an owned read buffer grows at a time while it stays within the pool cap: 64 KiB.
const READ_BUFFER_GROWTH: usize = 64 * 1024;

/// The read buffer of a chunk: owned bytes, borrowed bytes, or borrowed bytes already checked
/// as UTF-8 and held as a string. Owned for a chunk read from the file, borrowed for one cut
/// from bytes in memory.
#[derive(Debug)]
enum ReadBuffer<'b> {
    /// Bytes read from the file. Only the first `len` bytes belong to the current read; any
    /// bytes past `len` stay initialized from an earlier read so the next read does not zero
    /// them again.
    Owned { bytes: Vec<u8>, len: usize },
    /// Bytes borrowed from memory, not yet checked as UTF-8.
    Borrowed(&'b [u8]),
    /// Borrowed bytes checked to be valid UTF-8.
    Text(&'b str),
}

impl<'b> ReadBuffer<'b> {
    /// Borrowed bytes for a chunk cut from memory.
    fn from_borrowed(bytes: &'b [u8]) -> Self {
        Self::Borrowed(bytes)
    }

    /// The active bytes of the current read; nothing past `len` is ever returned.
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Owned { bytes, len } => bytes.get(..*len).unwrap_or(bytes),
            Self::Borrowed(bytes) => bytes,
            Self::Text(text) => text.as_bytes(),
        }
    }

    /// The capacity of an owned buffer; 0 for bytes it borrows.
    fn capacity(&self) -> usize {
        match self {
            Self::Owned { bytes, .. } => bytes.capacity(),
            Self::Borrowed(_) | Self::Text(_) => 0,
        }
    }

    /// Marks an owned buffer empty without discarding already-initialized backing storage.
    fn clear_len(&mut self) {
        if let Self::Owned { len, .. } = self {
            *len = 0;
        }
    }

    /// Prepares the buffer for a read of `len` bytes, reusing any already-initialized bytes
    /// without zeroing them, growing only when `len` exceeds the initialized length, and
    /// returning the `len`-byte slice to fill. Growth within the pool cap rounds up to
    /// [`READ_BUFFER_GROWTH`], so a one-byte overflow does not reallocate the whole buffer.
    fn prepare(&mut self, len: usize) -> &mut [u8] {
        let mut bytes = match mem::take(self) {
            Self::Owned { bytes, .. } => bytes,
            Self::Borrowed(borrowed) => borrowed.to_vec(),
            Self::Text(text) => text.as_bytes().to_vec(),
        };
        if len > bytes.len() {
            if len > bytes.capacity() {
                let target = if len <= CHUNK_BUFFER_MAX_CAPACITY {
                    len.div_ceil(READ_BUFFER_GROWTH)
                        .saturating_mul(READ_BUFFER_GROWTH)
                        .min(CHUNK_BUFFER_MAX_CAPACITY)
                        .max(len)
                } else {
                    len
                };
                bytes.reserve_exact(target.saturating_sub(bytes.len()));
            }
            bytes.resize(len, 0);
        }
        *self = Self::Owned { bytes, len };
        match self {
            Self::Owned { bytes, len } => bytes.get_mut(..*len).unwrap_or_default(),
            Self::Borrowed(_) | Self::Text(_) => &mut [],
        }
    }

    /// Checks borrowed bytes as UTF-8 once with `simdutf8`, copying nothing: valid bytes
    /// become a string, and invalid ones give the index where the first invalid sequence
    /// starts. Owned bytes are not checked here: `None`.
    fn promote_borrowed_utf8(&mut self) -> Option<Utf8Prefix<'b>> {
        match *self {
            Self::Text(text) => Some(Utf8Prefix::Valid(text)),
            Self::Owned { .. } => None,
            Self::Borrowed(bytes) => {
                let prefix = FileEncoding::check_utf8_prefix(bytes);
                if let Utf8Prefix::Valid(text) = prefix {
                    *self = Self::Text(text);
                }
                Some(prefix)
            }
        }
    }
}

impl Default for ReadBuffer<'_> {
    /// An empty owned buffer, which allocates nothing.
    fn default() -> Self {
        Self::Owned {
            bytes: Vec::new(),
            len: 0,
        }
    }
}

/// Where the own bytes sit in a filled read buffer.
#[derive(Debug, Clone, Copy)]
struct ReadIndexes {
    /// Where the own bytes start (and where the previous line ends).
    own_start: usize,
    /// Where the own bytes end (and where the overlap starts).
    own_end: usize,
}

/// How the text of a chunk maps to its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextStorage {
    /// The bytes from the text start, valid UTF-8, byte for byte. Borrowed bytes are held as
    /// a string. Owned bytes stay in the read buffer and are viewed as a string.
    Exact,
    /// Decoded into the decode buffer. `lossy` is set when the file is UTF-8 but these bytes
    /// are not valid UTF-8.
    Decoded {
        /// Whether a UTF-8 chunk was decoded with U+FFFD.
        lossy: bool,
        /// The encoding the bytes were decoded from.
        encoding: FileEncoding,
    },
}

/// The own lines of a chunk, as [`Chunk::decoded_own_lines`] walks them.
struct DecodedOwnLines<'a> {
    chunk: &'a Chunk<'a>,
    index: usize,
    exact_from: usize,
}

impl Iterator for DecodedOwnLines<'_> {
    type Item = DecodedLine;

    fn next(&mut self) -> Option<Self::Item> {
        match self.chunk.storage {
            TextStorage::Exact => {
                let own = self.chunk.own_text_len();
                if self.exact_from >= own {
                    return None;
                }
                let text = self.chunk.full_text().get(..own).unwrap_or_default();
                let rest = text.get(self.exact_from..)?;
                let end = rest
                    .as_bytes()
                    .iter()
                    .position(|&byte| byte == b'\n')
                    .map_or(own, |at| self.exact_from + at + 1);
                let line = DecodedLine {
                    raw: self.exact_from..end,
                    text: self.exact_from..end,
                };
                self.exact_from = end;
                Some(line)
            }
            TextStorage::Decoded { .. } => {
                let own_start = self.chunk.own.start();
                let own_end = self.chunk.own.end();
                let own_len = self.chunk.own_end - self.chunk.own_start;
                let decoded_len = self.chunk.decoded.len();
                let starts = &self.chunk.line_starts;
                let entry = starts.get(self.index)?;
                if entry.offset >= own_end {
                    return None;
                }
                let raw_start = entry
                    .offset
                    .offset_from(own_start)
                    .map_or(own_len, |len| len.min(own_len));
                let next = starts.get(self.index + 1);
                let raw_end = next.map_or(own_len, |next| {
                    next.offset
                        .offset_from(own_start)
                        .map_or(own_len, |len| len.min(own_len))
                });
                let text_end = next.map_or(decoded_len, |next| next.text_index);
                self.index += 1;
                Some(DecodedLine {
                    raw: raw_start..raw_end,
                    text: entry.text_index..text_end,
                })
            }
        }
    }
}

/// Where one own line of a decoded chunk is, as [`Chunk::decoded_own_lines`] gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedLine {
    /// The line's bytes in the chunk's own bytes, its newline included.
    pub raw: Range<usize>,
    /// The line's decoded text in the chunk's text, its newline included.
    pub text: Range<usize>,
}

/// Where a line of the decoded text starts.
#[derive(Debug, Clone, Copy)]
struct DecodedLineStart {
    /// The file offset of the line's first byte.
    offset: ByteOffset,
    /// The index in the decoded text of the line's first character.
    text_index: usize,
}

/// The number of bytes from offset `start` to offset `end`, as the length of a buffer.
///
/// # Panics
///
/// Panics if `end` is before `start` or no buffer can be that long.
#[must_use]
#[track_caller]
fn buffer_len(start: ByteOffset, end: ByteOffset) -> usize {
    let Some(len) = end.distance_from(start) else {
        panic!("a byte range ends before it starts");
    };
    usize::try_from(len).unwrap_or_else(|_| panic!("a byte range is longer than a buffer"))
}

/// Reusable pool of owned [`Chunk`] buffers owned by a `Fingerpost` instance.
pub type ChunkPool = Pool<Chunk<'static>>;

/// An RAII lease of a [`Chunk`] from a [`ChunkPool`].
pub type ChunkLease<'p> = Lease<'p, Chunk<'static>>;

#[cfg(test)]
mod tests {
    use crate::base::byte::ByteOffset;
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::utf8;

    use super::{CHUNK_MAX_NOMINAL_LEN, CHUNK_SPLIT_MIN_LEN, Chunk, DecodedLineStart, buffer_len};

    #[test]
    fn buffer_len_returns_range_distance() {
        assert_eq!(buffer_len(ByteOffset::new(3), ByteOffset::new(3)), 0);
        assert_eq!(buffer_len(ByteOffset::new(3), ByteOffset::new(10)), 7);
    }

    #[test]
    #[should_panic(expected = "a byte range ends before it starts")]
    fn buffer_len_panics_on_reversed_range() {
        let _ = buffer_len(ByteOffset::new(10), ByteOffset::new(3));
    }

    #[test]
    fn decoded_line_start_fits_in_sixteen_bytes() {
        assert_eq!(size_of::<DecodedLineStart>(), 16);
    }

    #[test]
    fn real_replacement_character_keeps_utf8_exact_and_a_bad_byte_makes_it_lossy() {
        let cut = |bytes: &[u8], encoding: FileEncoding| {
            let chunks = Chunk::cut(bytes, ByteOffset::new(0), encoding, DecodingState::INITIAL);
            let chunk = chunks.first().unwrap();
            let lossy = matches!(
                chunk.storage,
                super::TextStorage::Decoded { lossy: true, .. }
            );
            (
                chunk.has_exact_utf8_text(),
                lossy,
                chunk.text().as_str().to_owned(),
            )
        };
        let text = "a\u{fffd}b\n".to_owned();
        assert_eq!(cut(text.as_bytes(), utf8()), (true, false, text.clone()));
        assert_eq!(cut(b"a\xffb\n", utf8()), (false, true, text.clone()));
        // GB18030 writes U+FFFD as four bytes: decoded, and not UTF-8 to be lossy.
        let gb18030: FileEncoding = "gb18030".parse().unwrap();
        assert_eq!(cut(b"a\x84\x31\xa4\x37b\n", gb18030), (false, false, text));
    }

    #[test]
    fn short_bytes_are_one_chunk_and_no_bytes_are_none() {
        let bytes = b"alpha\nbeta\n";
        let chunks = Chunk::cut(bytes, ByteOffset::new(100), utf8(), DecodingState::INITIAL);
        assert_eq!(chunks.len(), 1);
        let chunk = chunks.first().unwrap();
        assert_eq!(chunk.as_bytes(), bytes);
        assert_eq!(chunk.byte_range().start().as_u64(), 100);
        assert_eq!(chunk.text().as_str(), "alpha\nbeta\n");
        assert_eq!(chunk.previous_line(), b"");
        assert_eq!(
            Chunk::cut(b"", ByteOffset::new(0), utf8(), DecodingState::INITIAL).len(),
            0
        );
    }

    #[test]
    fn long_bytes_are_cut_after_a_newline_and_read_on_through_the_next_line() {
        let line = b"a line of text that is sixty-three bytes long, then a newline.\n";
        let split_min = usize::try_from(CHUNK_SPLIT_MIN_LEN).unwrap();
        let nominal = usize::try_from(CHUNK_MAX_NOMINAL_LEN).unwrap();
        let mut bytes = Vec::new();
        while bytes.len() <= split_min + line.len() {
            bytes.extend_from_slice(line);
        }
        let chunks = Chunk::cut(&bytes, ByteOffset::new(0), utf8(), DecodingState::INITIAL);
        assert_eq!(chunks.len(), 3);
        let mut covered = 0;
        for (index, chunk) in chunks.iter().enumerate() {
            let own = chunk.byte_range();
            assert_eq!(own.start().as_u64(), covered);
            covered = own.end().as_u64();
            let own_end = usize::try_from(covered).unwrap();
            assert_eq!(bytes.get(own_end - 1), Some(&b'\n'));
            if index + 1 < chunks.len() {
                assert!(own_end >= nominal * (index + 1));
                assert!(own_end < nominal * (index + 1) + line.len());
                let next_line = std::str::from_utf8(line).unwrap();
                assert!(chunk.text().as_str().ends_with(next_line));
                assert_eq!(
                    chunk.text().as_str().len(),
                    chunk.as_bytes().len() + line.len()
                );
            } else {
                assert_eq!(chunk.text().as_str().len(), chunk.as_bytes().len());
            }
        }
        assert_eq!(covered, u64::try_from(bytes.len()).unwrap());
    }

    #[test]
    fn long_line_is_cut_once_at_its_newline_without_rescanning_earlier_nominal_ends() {
        let split_min = usize::try_from(CHUNK_SPLIT_MIN_LEN).unwrap();
        let mut bytes = vec![b'a'; split_min + 1];
        bytes.push(b'\n');
        bytes.extend_from_slice(b"tail\n");
        let chunks = Chunk::cut(&bytes, ByteOffset::new(0), utf8(), DecodingState::INITIAL);
        assert_eq!(chunks.len(), 2);
        let first = chunks.first().unwrap();
        assert_eq!(first.byte_range().end().as_u64(), (split_min + 2) as u64);
        assert_eq!(chunks.get(1).unwrap().as_bytes(), b"tail\n");
    }

    #[test]
    fn exact_utf8_gives_own_lines_instead_of_returning_none() {
        let chunks = Chunk::cut(
            b"alpha\nbeta\n",
            ByteOffset::new(0),
            utf8(),
            DecodingState::INITIAL,
        );
        let chunk = chunks.first().unwrap();
        assert!(chunk.has_exact_utf8_text());
        let lines: Vec<_> = chunk.decoded_own_lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(chunk.decoded_own_line_count(), 2);
        assert_eq!(lines.first().unwrap().text, 0..6);
    }

    #[test]
    fn decoded_own_text_index_maps_a_byte_order_mark_to_zero_and_keeps_iso_2022_jp_state() {
        let mut utf16 = vec![0xff, 0xfe];
        utf16.extend("ab\n".encode_utf16().flat_map(u16::to_le_bytes));
        let utf16le: FileEncoding = "utf-16le".parse().unwrap();
        let chunks = Chunk::cut(&utf16, ByteOffset::new(0), utf16le, DecodingState::INITIAL);
        let chunk = chunks.first().unwrap();
        assert!(!chunk.has_exact_utf8_text());
        assert_eq!(chunk.own_text_index(1), 0);
        assert_eq!(chunk.text().as_str(), "ab\n");

        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        let bytes = b"\x1b$BF|\nK\\\x1b(B x\n";
        let chunks = Chunk::cut(bytes, ByteOffset::new(0), iso, DecodingState::INITIAL);
        let chunk = chunks.first().unwrap();
        assert_eq!(chunk.text().as_str(), "日\n本 x\n");
        let mut decoded = String::new();
        chunk.decode_own_into(iso, 6..8, &mut decoded);
        assert_eq!(decoded, "本");
    }

    #[test]
    fn relocated_chunk_keeps_its_text_at_the_new_offset() {
        let bytes = b"alpha\nbeta\n";
        let chunks = Chunk::cut(bytes, ByteOffset::new(10), utf8(), DecodingState::INITIAL);
        let chunk = chunks.first().unwrap();
        let moved = chunk
            .relocated_through(chunk.byte_range().end(), ByteOffset::new(40))
            .unwrap();
        assert_eq!(moved.byte_range().start(), ByteOffset::new(40));
        assert_eq!(moved.text().as_str(), chunk.text().as_str());
        assert!(
            chunk
                .relocated_through(chunk.byte_range().end(), ByteOffset::new(0))
                .is_none()
        );
        let prefix = chunk
            .relocated_through(ByteOffset::new(16), ByteOffset::new(40))
            .unwrap();
        assert_eq!(prefix.byte_range().start(), ByteOffset::new(40));
        assert_eq!(prefix.text().as_str(), "alpha\n");
    }

    #[test]
    fn oversized_chunk_is_dropped_instead_of_going_back_to_the_pool() {
        let pool = super::ChunkPool::new();
        {
            let mut lease = pool.take();
            let _ = lease.prepare_buffer(ByteOffset::ZERO, 1);
            lease.decoded.reserve(super::CHUNK_BUFFER_MAX_CAPACITY + 1);
        }
        assert_eq!(pool.take().decoded.capacity(), 0);
    }
}
