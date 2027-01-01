// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The count of a file, a pass over it that does not classify its lines: it counts them,
//! notes a NUL and reports lines to the caller, chunk by chunk on the threads of the pool,
//! joined in file order.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::worker::WorkerPool;
use crate::document::checksum::RangeHash;
use crate::document::chunk::{Chunk, ChunkPool, ChunkReader, ChunkText};
use crate::document::encoding::{DecodingState, FileEncoding, LineTerminator};

use super::lines::{LineNumber, RollingHash};
use crate::error::Error;

use super::{MAX_LINE_COUNT, check_line_count};

/// What the pass found, apart from the lines it reported.
#[derive(Debug, Clone)]
pub struct LineCountSummary {
    /// The lines of the file.
    pub line_count: u32,
    /// Whether every line has a newline.
    pub ends_with_newline: bool,
    /// A file offset on the line of the first NUL after the file's first 8192 bytes.
    pub unexpected_nul_line_anchor: Option<ByteOffset>,
    /// The line of that NUL.
    pub unexpected_nul_line: Option<LineNumber>,
    /// The checksum of each chunk's own bytes, in chunk order, covering the file.
    pub checksums: Vec<RangeHash>,
}

/// One own line of a chunk, borrowed from the chunk for the report.
#[derive(Debug, Clone, Copy)]
pub struct CountedLine<'a> {
    /// The line's index among the own lines of its chunk, from 0.
    pub chunk_line_index: u32,
    /// The line's bytes in the file, a byte order mark on the first line included.
    pub raw: &'a [u8],
    /// Where `raw` is in the file.
    pub bytes: ByteRange,
    /// The line as text, through its newline when it has one, without a byte order mark.
    pub text_with_ending: &'a str,
    /// How the line ends; `None` when it has no newline.
    pub terminator: Option<LineTerminator>,
    /// Whether this line was decoded from the encoding's initial state.
    pub starts_initial: bool,
}

impl CountedLine<'_> {
    /// The line's byte range in the file.
    #[must_use]
    pub fn byte_range(&self) -> ByteRange {
        self.bytes
    }

    /// The rolling hash of this line's text, as a scan records it in the line table.
    #[must_use]
    pub fn line_hash(&self) -> RollingHash {
        RollingHash::hash_line(self.text_with_ending)
    }

    /// Whether byte `offset` of the file falls in this line.
    #[must_use]
    fn contains(&self, offset: ByteOffset) -> bool {
        self.bytes.start() <= offset && offset < self.bytes.end()
    }
}

/// What the text closure of [`LineCounter::count`] gives for one chunk: what it found
/// in the chunk, and the file offsets, in order, whose lines the count reports.
#[derive(Debug)]
pub struct ChunkSelection<T> {
    /// What the closure found in the chunk.
    pub finding: T,
    /// The file offsets whose lines are reported, in order.
    pub file_offsets: Vec<ByteOffset>,
}

/// What [`LineCounter::count`] gives: the count of the whole file, and what the
/// closures gave for each chunk, in chunk order.
#[derive(Debug)]
pub struct LineCountReport<T> {
    /// What the pass found over the whole file.
    pub summary: LineCountSummary,
    /// One finding per chunk, in chunk order.
    pub chunks: Vec<ChunkFinding<T>>,
}

/// What the closures of [`LineCounter::count`] found in one chunk, whose lines they saw by
/// their index among the chunk's own lines, from 0, with the lines of the file before the
/// chunk: line `i` of the chunk is line `lines_before + i + 1` of the file.
#[derive(Debug)]
pub struct ChunkFinding<T> {
    /// How many lines of the file come before the chunk.
    pub lines_before: u32,
    /// What the closures gave for the chunk.
    pub finding: T,
}

impl<T> ChunkFinding<T> {
    /// The file line number of the line at `index` among this chunk's own lines, from 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] if the number does not fit.
    #[inline]
    pub fn file_line_number(&self, index: u32, reader: &ChunkReader) -> Result<LineNumber, Error> {
        let number = check_line_count(
            reader.path(),
            u64::from(self.lines_before) + u64::from(index) + 1,
        )?;
        Ok(LineNumber::new(number).unwrap_or(LineNumber::FIRST))
    }
}

/// The count of a file: reads the chunks of a [`ChunkReader`] by position into chunks of a
/// [`ChunkPool`], cut as a scan on the threads of a [`WorkerPool`] cuts them, and counts their
/// lines on those threads without classifying them.
#[derive(Debug, Clone, Copy)]
pub struct LineCounter<'a> {
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
    worker_pool: &'a WorkerPool,
}

impl<'a> LineCounter<'a> {
    /// The count of the file of `reader`, reading into chunks of `pool` on the threads of
    /// `worker_pool`.
    #[must_use]
    pub fn new(reader: &'a ChunkReader, pool: &'a ChunkPool, worker_pool: &'a WorkerPool) -> Self {
        Self {
            reader,
            pool,
            worker_pool,
        }
    }

    /// Counts the lines of the file, each chunk read on `overlap` bytes past its own, handing
    /// each chunk's text to `on_text` and, in a chunk that is not valid UTF-8, each of its
    /// lines, by its index in the chunk, to `on_line` with what `on_text` found in that chunk.
    /// The lines of a valid UTF-8 chunk are counted in one walk over its newlines. `on_text`
    /// also gives the file offsets, in order, whose lines that walk should report; any other
    /// line of the chunk is not reported. A chunk that is not valid UTF-8 still reports each
    /// of its lines. The chunks are the cuts a scan on the threads of the worker pool reads,
    /// counted on those threads and joined in file order, so the count and each chunk's lines
    /// are the same on any number of threads. On one thread, and in a stateful encoding, whose
    /// chunks decode from the state the one before them leaves, the chunks are counted one
    /// after another on this thread. With `None` for `overlap`, search and count the
    /// whole file in one buffer. This pass builds no line table. `keep_checksums` hashes
    /// each chunk's own bytes into `LineCountSummary::checksums`; a later scan that must
    /// prove it saw the same bytes asks for them, and a brief find does not.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the error of reading a chunk, [`Error::TooManyLines`] when the file has
    /// more lines than it may, or [`ChecksumError::Changed`](crate::error::ChecksumError::Changed) when two adjacent chunks do not
    /// join.
    pub fn count<T, F, G>(
        &self,
        overlap: Option<usize>,
        keep_checksums: bool,
        on_text: F,
        on_line: G,
    ) -> Result<LineCountReport<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> ChunkSelection<T> + Sync,
        G: Fn(&mut T, CountedLine<'_>) + Sync,
    {
        let Self {
            reader,
            pool,
            worker_pool,
        } = *self;
        let count = |chunk: &Chunk<'_>, decoding: DecodingState| {
            let text = chunk.text();
            let ChunkSelection {
                mut finding,
                file_offsets,
            } = on_text(&text);
            let mut part = CountState::new(reader);
            part.decoding = decoding;
            part.count_chunk(chunk, text, &file_offsets, &mut |line| {
                on_line(&mut finding, line);
            })?;
            Ok::<_, Error>((part, finding))
        };
        let Some(overlap) = overlap else {
            let chunk = reader.read_all(pool)?;
            let joint = chunk.joint();
            let checksum = keep_checksums.then(|| chunk.checksum());
            let (part, finding) = count(&chunk, DecodingState::INITIAL)?;
            reader.verify_joints([joint])?;
            let mut summary = part.finish();
            summary.checksums = checksum.into_iter().collect();
            return Ok(LineCountReport {
                summary,
                chunks: vec![ChunkFinding {
                    lines_before: 0,
                    finding,
                }],
            });
        };
        let nominals = reader.nominal_ranges(reader.split_thread_count(worker_pool));
        let line_count = AtomicU64::new(0);
        let count_chunk = |nominal: ByteRange, decoding: DecodingState| {
            let chunk = reader.read_scan(nominal, overlap, decoding, pool)?;
            let joint = chunk.joint();
            let checksum = keep_checksums.then(|| chunk.checksum());
            count(&chunk, decoding).map(|(part, finding)| (part, finding, joint, checksum))
        };
        let serial = reader.encoding().is_stateful() || worker_pool.threads().get() < 2;
        let parts = if serial {
            let mut parts = Vec::with_capacity(nominals.len());
            let mut decoding = DecodingState::INITIAL;
            for nominal in nominals {
                let (part, finding, joint, checksum) = count_chunk(nominal, decoding)?;
                decoding = part.decoding;
                let total = line_count.fetch_add(u64::from(part.line_count), Ordering::Relaxed)
                    + u64::from(part.line_count);
                check_line_count(reader.path(), total)?;
                parts.push((part, finding, joint, checksum));
            }
            parts
        } else {
            let Some(parts) = worker_pool.try_map_until_stopped(
                &nominals,
                |&nominal, batch| -> Result<_, Error> {
                    let counted = count_chunk(nominal, DecodingState::INITIAL)?;
                    let total = line_count
                        .fetch_add(u64::from(counted.0.line_count), Ordering::Relaxed)
                        + u64::from(counted.0.line_count);
                    if total > u64::from(MAX_LINE_COUNT) {
                        batch.stop();
                    }
                    Ok(counted)
                },
            )?
            else {
                check_line_count(reader.path(), line_count.load(Ordering::Relaxed))?;
                panic!("a chunk was skipped before the line limit");
            };
            parts
        };
        let mut pass = CountState::new(reader);
        let mut chunks = Vec::with_capacity(parts.len());
        let mut joints = Vec::with_capacity(parts.len());
        let mut checksums = Vec::with_capacity(parts.len());
        for (part, finding, joint, checksum) in parts {
            chunks.push(ChunkFinding {
                lines_before: pass.line_count,
                finding,
            });
            joints.push(joint);
            if let Some(checksum) = checksum {
                checksums.push(checksum);
            }
            pass.join(&part)?;
            check_line_count(reader.path(), u64::from(pass.line_count))?;
        }
        reader.verify_joints(joints)?;
        let mut summary = pass.finish();
        summary.checksums = checksums;
        Ok(LineCountReport { summary, chunks })
    }
}

/// Whether the last own line of a valid UTF-8 chunk has no newline: empty own text still
/// counts one line when the raw bytes are not empty, as a file of only a BOM does.
fn last_own_line_is_unterminated(own: &[u8], raw: &[u8]) -> bool {
    own.last().map_or(!raw.is_empty(), |&byte| byte != b'\n')
}

/// The lines and flags gathered so far.
struct CountState<'a> {
    reader: &'a ChunkReader,
    encoding: FileEncoding,
    decoding: DecodingState,
    line_count: u32,
    ends_with_newline: bool,
    unexpected_nul_line_anchor: Option<ByteOffset>,
    /// The index of the line `unexpected_nul_line_anchor` is on among the lines counted, from
    /// 0.
    unexpected_nul_index: Option<u32>,
}

impl<'a> CountState<'a> {
    /// A pass that has read nothing of `reader`.
    fn new(reader: &'a ChunkReader) -> Self {
        Self {
            reader,
            encoding: reader.encoding(),
            decoding: DecodingState::INITIAL,
            line_count: 0,
            ends_with_newline: true,
            unexpected_nul_line_anchor: None,
            unexpected_nul_index: None,
        }
    }

    /// Takes in `after`, a pass over the chunks right after the ones this pass counted, with
    /// only the line count, the newlines and the NUL asked of either.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] when the two together have more lines than a file may.
    fn join(&mut self, after: &Self) -> Result<(), Error> {
        if self.unexpected_nul_line_anchor.is_none() {
            self.unexpected_nul_line_anchor = after.unexpected_nul_line_anchor;
            self.unexpected_nul_index = after
                .unexpected_nul_index
                .and_then(|index| self.line_count.checked_add(index));
        }
        self.line_count = check_line_count(
            self.reader.path(),
            u64::from(self.line_count) + u64::from(after.line_count),
        )?;
        self.ends_with_newline &= after.ends_with_newline;
        Ok(())
    }

    /// Counts the own lines of `chunk`, whose text is `text`, and flags and reports them. A
    /// valid UTF-8 chunk is counted in one walk over its newlines, and only the lines that
    /// hold an offset in `file_offsets` are reported.
    fn count_chunk<F>(
        &mut self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        file_offsets: &[ByteOffset],
        on_line: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut(CountedLine<'_>),
    {
        let own_text_len = chunk.own_text_len();
        self.record_unexpected_nul(text);
        if chunk.has_exact_utf8_text() {
            self.count_utf8_lines(chunk, text, own_text_len, file_offsets, on_line)?;
        } else {
            self.count_decoded_lines(chunk, text, on_line)?;
        }
        check_line_count(self.reader.path(), u64::from(self.line_count))?;
        Ok(())
    }

    /// Notes a NUL in `text`, the text of a chunk, when this pass has not seen one yet.
    fn record_unexpected_nul(&mut self, text: ChunkText<'_>) {
        if self.unexpected_nul_line_anchor.is_none() {
            self.unexpected_nul_line_anchor = text.unexpected_nul_line_anchor();
        }
    }

    /// Counts the own lines of a valid UTF-8 `chunk`, whose text is `text` and whose own
    /// lines' text is `own_text_len` long, in one walk over its newlines: how many there are,
    /// whether the last ends and the line of a NUL. `file_offsets` are in order. A line
    /// that holds one is reported once; a place past the chunk's own bytes is left for the
    /// next chunk. A line with no place is not reported. Without a place or a NUL to find, the
    /// newlines are only counted.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] when the file has more lines than it may.
    fn count_utf8_lines<F>(
        &mut self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        own_text_len: usize,
        file_offsets: &[ByteOffset],
        on_line: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut(CountedLine<'_>),
    {
        let nul_index = self.nul_text_index(chunk, text, own_text_len);
        let text_indexes = TextIndexCursor::new(text, own_text_len, file_offsets);
        if text_indexes.is_empty() && nul_index.is_none() {
            return self.count_utf8_newlines(chunk, text, own_text_len);
        }
        self.walk_utf8_lines(chunk, text, own_text_len, text_indexes, nul_index, on_line)
    }

    /// Where in `text`, the text of `chunk`, the NUL this pass noted is, when its line is not
    /// known yet and it falls in the chunk's own text, `own_text_len` long.
    fn nul_text_index(
        &self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        own_text_len: usize,
    ) -> Option<usize> {
        self.unexpected_nul_line_anchor.and_then(|nul| {
            (self.unexpected_nul_index.is_none() && nul >= chunk.byte_range().start())
                .then(|| text.lookup_text_byte_index(nul))
                .flatten()
                .filter(|index| *index < own_text_len)
        })
    }

    /// Counts the own lines of a valid UTF-8 `chunk` by its newlines alone, and whether the
    /// last ends, as [`CountState::count_utf8_lines`] does when it reports none.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] when the file has more lines than it may.
    fn count_utf8_newlines(
        &mut self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        own_text_len: usize,
    ) -> Result<(), Error> {
        let raw = chunk.as_bytes();
        let own = text
            .as_str()
            .as_bytes()
            .get(..own_text_len)
            .unwrap_or_default();
        let feeds = text.line_feeds(0..own_text_len).count();
        let unterminated = last_own_line_is_unterminated(own, raw);
        let added = (feeds + usize::from(unterminated)) as u64;
        self.line_count = check_line_count(
            self.reader.path(),
            u64::from(self.line_count).saturating_add(added),
        )?;
        if unterminated {
            self.ends_with_newline = false;
        }
        Ok(())
    }

    /// Walks the own lines of a valid UTF-8 `chunk` as [`CountState::count_utf8_lines`] does,
    /// reporting each line that holds one of `text_indexes`, consuming them, and noting the
    /// line of the NUL at `nul_index` of `text`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] when the file has more lines than it may.
    fn walk_utf8_lines<F>(
        &mut self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        own_text_len: usize,
        mut text_indexes: TextIndexCursor,
        nul_index: Option<usize>,
        on_line: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut(CountedLine<'_>),
    {
        let source = Utf8Text::new(chunk, text);
        let raw = source.raw;
        let own = source
            .body
            .as_bytes()
            .get(..own_text_len)
            .unwrap_or_default();
        let own_end = chunk.byte_range().end();
        let mut line_start = 0;
        let mut produced = 0u64;
        let mut nul_at = None;
        let holds_nul =
            |start: usize, end: usize| nul_index.is_some_and(|index| index >= start && index < end);
        for nl in text.line_feeds(0..own_text_len) {
            let line_end = nl + 1;
            if nul_at.is_none() && holds_nul(line_start, line_end) {
                nul_at = Some(produced);
            }
            if text_indexes.consume_line_indexes(line_start, line_end) {
                let cut = Utf8LineBounds {
                    start: line_start,
                    text_end: line_end,
                    file_end: source.own_start.add_usize(source.bom_len + line_end),
                    terminator: Some(LineTerminator::from_lf(own, line_start, nl)),
                };
                self.report_line_at(source, cut, produced, on_line)?;
            }
            line_start = line_end;
            produced += 1;
        }
        let unterminated = last_own_line_is_unterminated(own, raw);
        if unterminated {
            if nul_at.is_none() && holds_nul(line_start, own_text_len) {
                nul_at = Some(produced);
            }
            if text_indexes.consume_line_indexes(line_start, own_text_len) {
                let cut = Utf8LineBounds {
                    start: line_start,
                    text_end: own_text_len,
                    file_end: own_end,
                    terminator: None,
                };
                self.report_line_at(source, cut, produced, on_line)?;
            }
            produced += 1;
            self.ends_with_newline = false;
        }
        if let Some(before) = nul_at {
            self.unexpected_nul_index = u32::try_from(before)
                .ok()
                .and_then(|index| self.line_count.checked_add(index));
        }
        self.line_count = check_line_count(
            self.reader.path(),
            u64::from(self.line_count).saturating_add(produced),
        )?;
        Ok(())
    }

    /// Reports the line `cut` of `text`, `produced` own lines of the chunk coming before it.
    fn report_line_at<'line, F>(
        &self,
        text: Utf8Text<'line>,
        cut: Utf8LineBounds,
        produced: u64,
        on_line: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut(CountedLine<'line>),
    {
        let total = u64::from(self.line_count).saturating_add(produced);
        let index = check_line_count(self.reader.path(), total)?;
        on_line(text.line(index, cut));
        Ok(())
    }

    /// The own lines of a decoded `chunk`.
    fn count_decoded_lines<F>(
        &mut self,
        chunk: &Chunk<'_>,
        text: ChunkText<'_>,
        on_line: &mut F,
    ) -> Result<(), Error>
    where
        F: FnMut(CountedLine<'_>),
    {
        let body = text.as_str();
        let raw = chunk.as_bytes();
        let own_start = chunk.byte_range().start();
        for decoded in chunk.decoded_own_lines() {
            let raw_range = decoded.raw;
            let with_ending = body.get(decoded.text).unwrap_or_default();
            let terminator = LineTerminator::trailing(with_ending);
            let bytes = raw.get(raw_range.clone()).unwrap_or_default();
            self.report(
                CountedLine {
                    chunk_line_index: self.next_index()?,
                    raw: bytes,
                    bytes: ByteRange::new(
                        own_start.add_usize(raw_range.start),
                        own_start.add_usize(raw_range.end),
                    )
                    .unwrap_or_default(),
                    text_with_ending: with_ending,
                    terminator,
                    starts_initial: true,
                },
                on_line,
            );
        }
        Ok(())
    }

    /// The index of the line after the ones counted so far, from 0.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`] when that line would be past the most a file may have.
    #[inline]
    fn next_index(&self) -> Result<u32, Error> {
        check_line_count(self.reader.path(), u64::from(self.line_count) + 1)?;
        Ok(self.line_count)
    }

    /// Flags and reports `line`, then counts it.
    fn report<F>(&mut self, mut line: CountedLine<'_>, on_line: &mut F)
    where
        F: FnMut(CountedLine<'_>),
    {
        line.starts_initial = self.decoding.is_initial();
        let index = line.chunk_line_index;
        if line.terminator.is_none() {
            self.ends_with_newline = false;
        }
        if self.unexpected_nul_index.is_none()
            && let Some(nul) = self.unexpected_nul_line_anchor
            && line.contains(nul)
        {
            self.unexpected_nul_index = Some(index);
        }
        if self.encoding.is_stateful() {
            self.decoding = self.encoding.end_state(line.raw, self.decoding);
        }
        on_line(line);
        self.line_count = index + 1;
    }

    /// The count from what was counted.
    fn finish(self) -> LineCountSummary {
        LineCountSummary {
            line_count: self.line_count,
            ends_with_newline: self.ends_with_newline,
            unexpected_nul_line_anchor: self.unexpected_nul_line_anchor,
            unexpected_nul_line: self
                .unexpected_nul_index
                .and_then(|index| index.checked_add(1))
                .and_then(LineNumber::new),
            checksums: Vec::new(),
        }
    }
}

/// The indexes in a chunk's text, in order, of the places whose lines a count reports, and the
/// first of them that the lines walked so far have not consumed.
struct TextIndexCursor {
    text_indexes: Vec<usize>,
    next: usize,
}

impl TextIndexCursor {
    /// The indexes in `text`, the chunk's text, of those of `file_offsets`, in order, that
    /// fall in its own text, `own_text_len` long.
    fn new(text: ChunkText<'_>, own_text_len: usize, file_offsets: &[ByteOffset]) -> Self {
        let mut text_indexes = Vec::with_capacity(file_offsets.len());
        for &offset in file_offsets {
            let Some(index) = text.lookup_text_byte_index(offset) else {
                continue;
            };
            if index < own_text_len {
                text_indexes.push(index);
            }
        }
        Self {
            text_indexes,
            next: 0,
        }
    }

    /// Whether there is no index.
    fn is_empty(&self) -> bool {
        self.text_indexes.is_empty()
    }

    /// Consumes the indexes before `end`, the end of the line `start..end` of the text, the
    /// lines before it walked, and returns whether one of them falls in that line. Indexes
    /// before `start`, which no line walked held, are skipped; an index at `end` is left
    /// for the line that starts there.
    #[inline]
    fn consume_line_indexes(&mut self, start: usize, end: usize) -> bool {
        let text_indexes = &self.text_indexes;
        let mut next = self.next;
        if text_indexes.get(next).is_none_or(|&index| index >= end) {
            return false;
        }
        while text_indexes.get(next).is_some_and(|&index| index < start) {
            next += 1;
        }
        let before = next;
        while text_indexes.get(next).is_some_and(|&index| index < end) {
            next += 1;
        }
        self.next = next;
        next > before
    }
}

/// The text of a valid UTF-8 chunk whose lines a count reports, and where its bytes are in
/// the file.
#[derive(Clone, Copy)]
struct Utf8Text<'a> {
    /// The chunk's text, from after a byte order mark.
    body: &'a str,
    /// The chunk's own bytes, a byte order mark included.
    raw: &'a [u8],
    /// The bytes of the byte order mark before the text; 0 without one.
    bom_len: usize,
    /// Where the chunk's own bytes start in the file.
    own_start: ByteOffset,
}

impl<'a> Utf8Text<'a> {
    /// The text `text` of `chunk`.
    fn new(chunk: &'a Chunk<'_>, text: ChunkText<'a>) -> Self {
        Self {
            body: text.as_str(),
            raw: chunk.as_bytes(),
            bom_len: chunk.bom_len(),
            own_start: chunk.byte_range().start(),
        }
    }

    /// The own line at `index` among the chunk's own lines, at `cut`: the first line starts at
    /// the start of the own bytes, a byte order mark included.
    #[inline]
    fn line(self, index: u32, cut: Utf8LineBounds) -> CountedLine<'a> {
        let raw_start = if cut.start == 0 {
            0
        } else {
            self.bom_len + cut.start
        };
        let raw_end = self.bom_len + cut.text_end;
        CountedLine {
            chunk_line_index: index,
            raw: self.raw.get(raw_start..raw_end).unwrap_or_default(),
            bytes: ByteRange::new(self.own_start.add_usize(raw_start), cut.file_end)
                .unwrap_or_default(),
            text_with_ending: self.body.get(cut.start..cut.text_end).unwrap_or_default(),
            terminator: cut.terminator,
            starts_initial: true,
        }
    }
}

/// Where one own line of a valid UTF-8 chunk is: where it starts and ends in the chunk's text,
/// its newline included, where its bytes end in the file, and how it ends.
#[derive(Clone, Copy)]
struct Utf8LineBounds {
    start: usize,
    text_end: usize,
    file_end: ByteOffset,
    terminator: Option<LineTerminator>,
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;
    use std::num::NonZeroUsize;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::base::byte::ByteOffset;
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkReader};
    use crate::document::encoding::LineTerminator;
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::lines::LineNumber;
    use crate::document::layout::{LayoutOptions, LayoutScanner};
    use crate::document::layout::{ScanPlan, ScanScratchPool};
    use crate::error::Error;

    use super::{ChunkSelection, CountedLine, LineCountSummary, LineCounter, TextIndexCursor};

    fn cursor(text_indexes: &[usize]) -> TextIndexCursor {
        TextIndexCursor {
            text_indexes: text_indexes.to_vec(),
            next: 0,
        }
    }

    #[test]
    fn line_consumes_every_index_in_it_once() {
        let mut indexes = cursor(&[2, 3, 9]);
        assert!(indexes.consume_line_indexes(0, 10));
        assert_eq!(indexes.next, 3);
        assert!(!indexes.consume_line_indexes(10, 20));
        assert_eq!(indexes.next, 3);
    }

    #[test]
    fn index_at_the_end_of_a_line_is_left_for_the_next_line() {
        let mut indexes = cursor(&[10]);
        assert!(!indexes.consume_line_indexes(0, 10));
        assert_eq!(indexes.next, 0);
        assert!(indexes.consume_line_indexes(10, 20));
        assert_eq!(indexes.next, 1);
    }

    #[test]
    fn last_line_without_a_line_feed_consumes_through_the_end_of_the_text() {
        let mut indexes = cursor(&[12, 15]);
        assert!(!indexes.consume_line_indexes(0, 10));
        assert!(indexes.consume_line_indexes(10, 16));
        assert_eq!(indexes.next, 2);
        assert!(!indexes.consume_line_indexes(16, 16));
    }

    #[test]
    fn consecutive_lines_skip_earlier_indexes_and_consume_their_own() {
        let mut indexes = cursor(&[1, 12, 13, 25, 27]);
        assert!(indexes.consume_line_indexes(0, 10));
        assert!(indexes.consume_line_indexes(10, 20));
        assert_eq!(indexes.next, 3);
        assert!(!indexes.consume_line_indexes(20, 24));
        assert_eq!(indexes.next, 3);
        assert!(indexes.consume_line_indexes(24, 30));
        assert_eq!(indexes.next, 5);
        let mut indexes = cursor(&[1, 25]);
        assert!(!indexes.consume_line_indexes(10, 20));
        assert_eq!(indexes.next, 1);
        assert!(indexes.consume_line_indexes(20, 30));
        let mut indexes = cursor(&[1, 15]);
        assert!(indexes.consume_line_indexes(10, 20));
        assert_eq!(indexes.next, 2);
    }

    /// The lines a count of `text` reports, by number, when `file_offsets` are asked for.
    fn reported_lines(text: &str, file_offsets: &[u64]) -> Vec<u32> {
        let file = ChunkFile::write(text.as_bytes(), FileEncoding::from_str("utf-8").unwrap());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let counted = LineCounter::new(file.reader(), &pool, &worker_pool)
            .count(
                Some(0),
                true,
                |_| ChunkSelection {
                    finding: Vec::new(),
                    file_offsets: file_offsets.iter().copied().map(ByteOffset::new).collect(),
                },
                |lines: &mut Vec<u32>, line| lines.push(line.chunk_line_index + 1),
            )
            .unwrap();
        counted
            .chunks
            .into_iter()
            .flat_map(|chunk| chunk.finding)
            .collect()
    }

    #[test]
    fn count_reports_each_line_that_holds_an_offset_once() {
        let text = "ab\ncd\nef";
        assert_eq!(reported_lines(text, &[0, 1, 2, 3, 7]), [1, 2, 3]);
        assert_eq!(reported_lines(text, &[2]), [1]);
        assert_eq!(reported_lines(text, &[3]), [2]);
        assert_eq!(reported_lines(text, &[6, 7]), [3]);
        assert_eq!(reported_lines(text, &[8]), [0u32; 0]);
        assert_eq!(reported_lines("ab\ncd\n", &[5, 6]), [2]);
    }

    #[test]
    fn counting_matches_a_scan() {
        let text = "alpha\r\nbeta\ngamma";
        let file = ChunkFile::write(text.as_bytes(), FileEncoding::from_str("utf-8").unwrap());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let (_, summary) = examined(reader, &pool, 1);
        let layout = LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(LayoutOptions {
                format: FileFormat::Plain,
                plan: ScanPlan::FILE_HASH,
            })
            .unwrap();
        assert_eq!(summary.line_count, layout.line_count());
        assert!(!summary.ends_with_newline);
    }

    /// What a line reported to the caller says, with its number in the file.
    type ReportedLine = (u32, u64, u64, String, Option<LineTerminator>, bool);

    fn seen(number: u32, line: &CountedLine<'_>) -> ReportedLine {
        (
            number,
            line.bytes.start().as_u64(),
            line.bytes.end().as_u64(),
            line.text_with_ending.to_owned(),
            line.terminator,
            line.starts_initial,
        )
    }

    /// The lines [`LineCounter::count`] reports on `threads` threads when every line of every
    /// chunk is selected, numbered in the file from each chunk's lines before, and its count;
    /// each chunk's lines follow the ones before it.
    fn examined(
        reader: &ChunkReader,
        pool: &ChunkPool,
        threads: usize,
    ) -> (Vec<ReportedLine>, LineCountSummary) {
        let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
        let counted = LineCounter::new(reader, pool, &worker_pool)
            .count(
                Some(0),
                true,
                |text| {
                    let own_text_len = text.chunk().own_text_len();
                    let offsets = if own_text_len == 0 {
                        Vec::new()
                    } else {
                        std::iter::once(0)
                            .chain(text.line_feeds(0..own_text_len).map(|nl| nl + 1))
                            .take_while(|&index| index < own_text_len)
                            .map(|index| text.offset_for_line_lookup(index))
                            .collect()
                    };
                    ChunkSelection {
                        finding: Vec::new(),
                        file_offsets: offsets,
                    }
                },
                |lines: &mut Vec<ReportedLine>, line| {
                    lines.push(seen(line.chunk_line_index + 1, &line));
                },
            )
            .unwrap();
        assert_eq!(counted.chunks.len(), reader.nominal_count(threads));
        let mut lines = Vec::new();
        for chunk in counted.chunks {
            assert_eq!(chunk.lines_before, u32::try_from(lines.len()).unwrap());
            for (local, (number, start, end, with_ending, terminator, starts_initial)) in
                (1..).zip(chunk.finding)
            {
                assert_eq!(number, local);
                let number = chunk.lines_before + local;
                lines.push((number, start, end, with_ending, terminator, starts_initial));
            }
        }
        (lines, counted.summary)
    }

    /// The count of `reader` on `threads` threads, each chunk read on `overlap` bytes, after
    /// checking that a full scan reads the same NUL and the same line of it.
    #[track_caller]
    fn count_as_scanned(
        reader: &ChunkReader,
        pool: &ChunkPool,
        threads: usize,
        overlap: usize,
    ) -> LineCountSummary {
        let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
        let summary = LineCounter::new(reader, pool, &worker_pool)
            .count(
                Some(overlap),
                true,
                |_| ChunkSelection {
                    finding: (),
                    file_offsets: Vec::new(),
                },
                |(), _| {},
            )
            .unwrap()
            .summary;
        let layout = LayoutScanner::new(reader, pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(
                LayoutOptions {
                    format: FileFormat::Plain,
                    plan: ScanPlan::FILE_HASH,
                },
                overlap,
                |_| (),
            )
            .unwrap()
            .layout;
        assert_eq!(summary.line_count, layout.line_count(), "{threads} threads");
        assert_eq!(
            summary.unexpected_nul_line_anchor, layout.unexpected_nul_line_anchor,
            "{threads} threads"
        );
        assert_eq!(
            summary.unexpected_nul_line,
            layout.unexpected_nul_line(),
            "{threads} threads"
        );
        summary
    }

    #[test]
    fn nul_past_the_raw_length_of_gbk_text_is_found_as_the_scan_finds_it() {
        // 4100 CJK characters (U+4E2D, two GBK bytes each), a NUL and a newline: 8202 bytes,
        // 12302 decoded, the NUL at 12300.
        let mut bytes = [0xd6, 0xd0].repeat(4100);
        bytes.extend_from_slice(b"\0\n");
        let file = ChunkFile::write(&bytes, FileEncoding::from_str("gbk").unwrap());
        let pool = ChunkPool::new();
        let summary = count_as_scanned(file.reader(), &pool, 1, 0);
        assert!(summary.unexpected_nul_line_anchor.is_some());
        assert_eq!(summary.unexpected_nul_line, LineNumber::new(1));
    }

    #[test]
    fn nul_on_a_gbk_last_line_without_a_newline_is_on_that_line_as_the_scan_finds_it() {
        // The NUL is byte 8202 of 8204; its line is anchored at its last byte.
        let mut bytes = [0xd6, 0xd0].repeat(4100);
        bytes.extend_from_slice(b"\nx\0y");
        let file = ChunkFile::write(&bytes, FileEncoding::from_str("gbk").unwrap());
        let pool = ChunkPool::new();
        let summary = count_as_scanned(file.reader(), &pool, 1, 0);
        assert_eq!(
            summary.unexpected_nul_line_anchor,
            Some(ByteOffset::new(8203))
        );
        assert_eq!(summary.unexpected_nul_line, LineNumber::new(2));
        assert!(!summary.ends_with_newline);
    }

    #[test]
    fn nul_past_the_raw_length_of_utf16_text_is_found_as_the_scan_finds_it() {
        // A byte order mark, 4099 CJK characters (U+4E2D), a NUL and a newline: 8204 bytes,
        // 12299 decoded, the NUL at 12297. Past the mark the bytes are 8202 long, one whole
        // character of the text.
        let mut bytes = vec![0xff, 0xfe];
        bytes.extend(
            "\u{4e2d}"
                .repeat(4099)
                .encode_utf16()
                .flat_map(u16::to_le_bytes),
        );
        bytes.extend("\0\n".encode_utf16().flat_map(u16::to_le_bytes));
        let file = ChunkFile::write(&bytes, FileEncoding::from_str("utf-16le").unwrap());
        let pool = ChunkPool::new();
        let summary = count_as_scanned(file.reader(), &pool, 1, 0);
        assert!(summary.unexpected_nul_line_anchor.is_some());
        assert_eq!(summary.unexpected_nul_line, LineNumber::new(1));
    }

    #[test]
    fn file_of_only_a_utf8_bom_counts_as_one_unterminated_line() {
        let file = ChunkFile::write(
            &[0xEF, 0xBB, 0xBF],
            FileEncoding::from_str("utf-8").unwrap(),
        );
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let counted = LineCounter::new(file.reader(), &pool, &worker_pool)
            .count(
                Some(0),
                true,
                |_| ChunkSelection {
                    finding: (),
                    file_offsets: vec![ByteOffset::ZERO],
                },
                |(), line| {
                    assert_eq!(line.chunk_line_index, 0);
                    assert_eq!(line.text_with_ending, "");
                    assert!(line.terminator.is_none());
                },
            )
            .unwrap();
        assert_eq!(counted.summary.line_count, 1);
        assert!(!counted.summary.ends_with_newline);
    }

    #[test]
    fn nul_in_the_overlap_of_a_chunk_is_found_in_the_next_chunk_as_the_scan_finds_it() {
        let line: Vec<u8> = "a line of the file\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let mut bytes = vec![0xff, 0xfe];
        while bytes.len() < 9 * 1024 * 1024 {
            bytes.extend_from_slice(&line);
        }
        let encoding = FileEncoding::from_str("utf-16le").unwrap();
        let pool = ChunkPool::new();
        let second_start = {
            let file = ChunkFile::write(&bytes, encoding);
            let reader = file.reader();
            let nominal = reader.nominal_ranges(1)[1];
            let chunk = reader
                .read_scan(nominal, 0, DecodingState::INITIAL, &pool)
                .unwrap();
            usize::try_from(chunk.byte_range().start().as_u64()).unwrap()
        };
        // The first character of the second chunk's first line becomes a NUL.
        bytes[second_start] = 0;
        let nul_line = (second_start - 2) / line.len() + 1;
        let file = ChunkFile::write(&bytes, encoding);
        let reader = file.reader();
        for threads in [1, 4] {
            for overlap in [0, 300, 256 * 1024] {
                let summary = count_as_scanned(reader, &pool, threads, overlap);
                assert_eq!(
                    summary.unexpected_nul_line,
                    LineNumber::new(u32::try_from(nul_line).unwrap()),
                    "{threads} threads, overlap {overlap}"
                );
            }
        }
    }

    #[track_caller]
    fn assert_same_count(left: &LineCountSummary, right: &LineCountSummary) {
        assert_eq!(left.line_count, right.line_count);
        assert_eq!(left.ends_with_newline, right.ends_with_newline);
        assert_eq!(
            left.unexpected_nul_line_anchor,
            right.unexpected_nul_line_anchor
        );
        assert_eq!(left.unexpected_nul_line, right.unexpected_nul_line);
    }

    fn nine_mib_utf8_with_nul() -> String {
        let mut text = String::new();
        let mut number = 0;
        while text.len() < 9 * 1024 * 1024 {
            number += 1;
            let ending = if number % 5 == 0 { "\r\n" } else { "\n" };
            let _ = write!(text, "line {number} €— of the file{ending}");
            if number == 200_000 {
                text.push_str("a \0 past the start\r\n");
            }
        }
        text
    }

    #[test]
    fn chunks_counted_on_threads_report_each_line_as_the_count_in_order() {
        let mut text = nine_mib_utf8_with_nul();
        text.push_str("last €— without a newline");
        let file = ChunkFile::write(text.as_bytes(), FileEncoding::from_str("utf-8").unwrap());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let (in_order, summary) = examined(reader, &pool, 1);
        assert!(!summary.ends_with_newline);
        assert_eq!(summary.unexpected_nul_line, LineNumber::new(200_001));
        assert_eq!(in_order.len(), usize::try_from(summary.line_count).unwrap());
        for threads in [1, 2, 4] {
            assert!(reader.nominal_count(threads) > 1);
            let (in_chunks, chunked) = examined(reader, &pool, threads);
            assert_same_count(&chunked, &summary);
            assert_eq!(in_chunks.len(), in_order.len(), "{threads} threads");
            for (left, right) in in_chunks.iter().zip(&in_order) {
                assert_eq!(left, right, "{threads} threads");
            }
        }
    }

    #[test]
    fn count_reports_only_the_lines_of_chunks_that_are_not_valid_utf8() {
        let text = nine_mib_utf8_with_nul();
        let mut bytes = text.into_bytes();
        bytes.extend_from_slice(b"not \xff valid\r\n");
        bytes.extend_from_slice("last €— without a newline".as_bytes());
        let file = ChunkFile::write(&bytes, FileEncoding::from_str("utf-8").unwrap());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let (in_order, summary) = examined(reader, &pool, 1);
        assert!(summary.unexpected_nul_line.is_some());
        for threads in [1, 2, 4] {
            assert!(reader.nominal_count(threads) > 1);
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let counted = LineCounter::new(reader, &pool, &worker_pool)
                .count(
                    Some(0),
                    true,
                    |text| ChunkSelection {
                        finding: (text.chunk().has_exact_utf8_text(), Vec::new()),
                        file_offsets: Vec::new(),
                    },
                    |finding: &mut (bool, Vec<ReportedLine>), line| {
                        finding.1.push(seen(line.chunk_line_index + 1, &line));
                    },
                )
                .unwrap();
            assert_same_count(&counted.summary, &summary);
            let ends: Vec<u32> = counted
                .chunks
                .iter()
                .skip(1)
                .map(|chunk| chunk.lines_before)
                .chain([summary.line_count])
                .collect();
            let (mut exact, mut decoded) = (0, 0);
            for (chunk, end) in counted.chunks.into_iter().zip(ends) {
                let (is_valid_utf8, lines) = chunk.finding;
                if is_valid_utf8 {
                    exact += 1;
                    assert!(lines.is_empty(), "{threads} threads");
                    continue;
                }
                decoded += 1;
                let before = usize::try_from(chunk.lines_before).unwrap();
                let end = usize::try_from(end).unwrap();
                let expected: Vec<ReportedLine> = in_order[before..end]
                    .iter()
                    .map(|line| {
                        let mut line = line.clone();
                        line.0 -= chunk.lines_before;
                        line
                    })
                    .collect();
                assert_eq!(lines, expected, "{threads} threads");
            }
            assert!(exact > 0 && decoded > 0, "{threads} threads");
        }
    }

    #[test]
    fn chunks_of_a_stateful_encoding_start_in_the_state_the_one_before_left() {
        let ascii = "ascii text ".repeat(40);
        let mut bytes = Vec::new();
        while bytes.len() < 9 * 1024 * 1024 {
            bytes.extend_from_slice(b"\x1b$B\x30\x21\n\x30\x21\x1b(B");
            bytes.extend_from_slice(ascii.as_bytes());
            bytes.extend_from_slice(b"\r\n");
        }
        let encoding = FileEncoding::from_str("iso-2022-jp").unwrap();
        assert!(encoding.is_stateful());
        let file = ChunkFile::write(&bytes, encoding);
        let reader = file.reader();
        let pool = ChunkPool::new();
        let (in_order, summary) = examined(reader, &pool, 1);
        assert!(in_order.iter().any(|line| !line.5));
        let (in_chunks, chunked) = examined(reader, &pool, 4);
        assert_same_count(&chunked, &summary);
        assert_eq!(in_chunks, in_order);
    }

    /// One line for each byte: ten chunks of 4 MiB on one thread, of which four pass the limit.
    #[test]
    fn count_past_the_line_limit_starts_no_other_chunk() {
        const CHUNK_LEN: usize = 4 * 1024 * 1024;
        let file = ChunkFile::write(&vec![b'\n'; 10 * CHUNK_LEN], utf8());
        let chunk_reads = AtomicUsize::new(0);
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let error = LineCounter::new(file.reader(), &pool, &worker_pool)
            .count(
                Some(0),
                true,
                |_| {
                    chunk_reads.fetch_add(1, Ordering::SeqCst);
                    ChunkSelection {
                        finding: (),
                        file_offsets: Vec::new(),
                    }
                },
                |(), _| {},
            )
            .unwrap_err();
        assert!(matches!(error, Error::TooManyLines { .. }), "{error:?}");
        let most = super::MAX_LINE_COUNT as usize / CHUNK_LEN + 1;
        assert_eq!(chunk_reads.load(Ordering::SeqCst), most, "chunks read");
    }
}
