// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The reader of chunks: opens the file and reads line-aligned chunks from it by position,
//! lends decoded lines to a callback without leaking the pool lease, and reads raw chunks for
//! searches that already know the bytes are valid UTF-8.

use std::io;
use std::path::{Path, PathBuf};
use std::thread;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::worker::WorkerPool;
use crate::document::checksum::{ChecksumError, FileVerifier};
use crate::document::encoding::{
    DecodingState, DetectionSample, FileEncoding, HeadDetection, Iso2022JpState, LineTerminator,
    WindowCollector,
};
use crate::error::Error;
use crate::fs::{self, FileMetadata, FileStamp, FsIdentity};

use super::boundary::{LineBoundaryCache, LineBoundaryFinder};
use super::newline::Newline;
use super::{
    CHUNK_MAX_NOMINAL_LEN, CHUNK_MIN_NOMINAL_LEN, CHUNK_SPLIT_MIN_LEN, Chunk, ChunkJoint,
    ChunkLease, ChunkPool, OwnedLines, ReadIndexes, buffer_len,
};

/// Step size for incremental encoding-detection reads past the first 8192 bytes: 1 MiB,
/// the detection window, so a long ASCII prefix is not split into many short reads.
const SAMPLE_STEP_LEN: usize = FileEncoding::DETECTION_WINDOW_LEN;

/// The reader of chunks. It owns the opened regular file handle together with its path,
/// open-time metadata, settled encoding, newline unit, and line-boundary cache. It stores no
/// checksum.
#[derive(Debug)]
pub struct ChunkReader {
    path: PathBuf,
    handle: std::fs::File,
    metadata: FileMetadata,
    entry_identity: FsIdentity,
    encoding: FileEncoding,
    specified_encoding: Option<FileEncoding>,
    newline: Newline,
    boundaries: LineBoundaryCache,
}

impl ChunkReader {
    /// Wraps an already-opened regular file handle (`path`, `handle`, `metadata`, `entry_identity`)
    /// and settles its encoding: `encoding` if given, otherwise detected from the start of the
    /// file using up to `threads` threads for long ASCII prefixes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] when reading the file fails or it changes during open,
    /// and [`Error::Encoding`] for a binary file.
    pub fn from_file(
        path: PathBuf,
        handle: std::fs::File,
        metadata: FileMetadata,
        entry_identity: FsIdentity,
        encoding: Option<FileEncoding>,
        threads: usize,
    ) -> Result<Self, Error> {
        let source = DetectionSource {
            path: &path,
            handle: &handle,
            len: metadata.stamp().len(),
            threads,
        };
        let settled = source.detect(encoding)?;
        Ok(Self {
            path,
            handle,
            metadata,
            entry_identity,
            encoding: settled,
            specified_encoding: encoding,
            newline: Newline::new(settled),
            boundaries: LineBoundaryCache::new(),
        })
    }

    /// The path the file was given by, for output and errors.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The underlying OS file handle.
    #[must_use]
    pub fn handle(&self) -> &std::fs::File {
        &self.handle
    }

    /// The file metadata observed at open: its identity and stamp.
    #[must_use]
    pub fn metadata(&self) -> FileMetadata {
        self.metadata
    }

    /// The identity of the path entry itself at open (without following a final symbolic link).
    #[must_use]
    pub fn entry_identity(&self) -> FsIdentity {
        self.entry_identity
    }

    /// The stamp of the file at open: its length and times, read with its identity.
    #[must_use]
    pub fn stamp(&self) -> FileStamp {
        self.metadata.stamp()
    }

    /// The encoding settled at open.
    #[must_use]
    pub fn encoding(&self) -> FileEncoding {
        self.encoding
    }

    /// The encoding explicitly specified when opening the file, if any; `None` when detected.
    #[must_use]
    pub fn specified_encoding(&self) -> Option<FileEncoding> {
        self.specified_encoding
    }

    /// The number of nominal ranges for `threads` threads, at least 1.
    #[must_use]
    pub fn nominal_count(&self, threads: usize) -> usize {
        let count = self.len().div_ceil(self.nominal_len(threads).max(1)).max(1);
        usize::try_from(count)
            .unwrap_or_else(|_| panic!("the file has more chunks than can be counted"))
    }

    /// The thread count that splits this file: 1 when the file is one chunk or building the
    /// thread pool has failed, otherwise the planned thread count without building the pool.
    #[must_use]
    pub fn split_thread_count(&self, worker_pool: &WorkerPool) -> usize {
        if self.len() < CHUNK_SPLIT_MIN_LEN {
            1
        } else {
            worker_pool.active_threads().get()
        }
    }

    /// The nominal ranges for `threads` threads, in file order, one after another from 0 to the
    /// length at open. Only the read window grows with the overlap: line starts must stay close
    /// to their chunk's start.
    #[must_use]
    pub fn nominal_ranges(&self, threads: usize) -> Vec<ByteRange> {
        let nominal_len = self.nominal_len(threads);
        let count = self.len().div_ceil(nominal_len.max(1)).max(1);
        let count = usize::try_from(count)
            .unwrap_or_else(|_| panic!("the file has more chunks than can be counted"));
        let mut ranges = Vec::with_capacity(count);
        let mut start = 0;
        loop {
            let end = start + nominal_len.min(self.len() - start);
            let Some(range) = ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)) else {
                panic!("a nominal range ends before it starts");
            };
            ranges.push(range);
            if end == self.len() {
                return ranges;
            }
            start = end;
        }
    }

    /// Reads one haystack for a search that needs the whole file. This buffer is not a
    /// scan chunk: the layout is still built from the nominal ranges.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkReader::read`].
    pub fn read_all<'p>(&self, pool: &'p ChunkPool) -> Result<ChunkLease<'p>, ChecksumError> {
        let Some(bytes) = ByteRange::new(ByteOffset::new(0), ByteOffset::new(self.len())) else {
            panic!("the file ends before it starts");
        };
        self.read(bytes, pool)
    }

    /// Reads `bytes`, a line-aligned range, into a chunk from `pool`, exactly: the whole range
    /// is the chunk's own bytes, with no line before them and nothing read on past them.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the file is now shorter and [`ChecksumError::Read`]
    /// for any other read error.
    ///
    /// # Panics
    ///
    /// Panics if the range ends past the length at open.
    pub fn read<'p>(
        &self,
        bytes: ByteRange,
        pool: &'p ChunkPool,
    ) -> Result<ChunkLease<'p>, ChecksumError> {
        self.read_through(bytes, bytes.end(), pool)
    }

    /// Reads `bytes`, a line-aligned range, into a chunk from `pool` as its own bytes, with no
    /// line before them, and on past them through `end`, the end of a line, as the overlap.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkReader::read`], for the range through `end`.
    pub fn read_through<'p>(
        &self,
        bytes: ByteRange,
        end: ByteOffset,
        pool: &'p ChunkPool,
    ) -> Result<ChunkLease<'p>, ChecksumError> {
        let Some(through) = ByteRange::new(bytes.start(), end) else {
            panic!("a chunk ends before it starts");
        };
        self.assert_inside(through);
        let mut lease = pool.take();
        self.fill(
            &mut lease,
            ReadBounds {
                previous_start: bytes.start(),
                own: bytes,
                end,
            },
            DecodingState::INITIAL,
        )?;
        Ok(lease)
    }

    /// Reads `bytes` into the read buffer of a chunk from `pool` and takes none of them as its
    /// own: they are lent from there range by range.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkReader::read`].
    pub fn read_raw<'p>(
        &self,
        bytes: ByteRange,
        pool: &'p ChunkPool,
    ) -> Result<ChunkLease<'p>, ChecksumError> {
        self.assert_inside(bytes);
        let len = buffer_len(bytes.start(), bytes.end());
        let mut lease = pool.take();
        self.read_into(lease.prepare_buffer(bytes.start(), len), bytes.start())?;
        Ok(lease)
    }

    /// Reads the chunk of the scan whose nominal range is `nominal` into a chunk from `pool`,
    /// finding its line boundaries the same way every chunk does, so that chunks read in
    /// parallel meet without seeing each other.
    ///
    /// The own bytes start at 0 for a chunk whose nominal range starts at 0, and otherwise
    /// just past the first newline at or after the nominal start. They end just past the
    /// first newline at or after the nominal end, or at the end of the file: a line that
    /// starts before the nominal end stays whole in this chunk. When the first newline is past
    /// the nominal end, the own bytes are empty, at that point. Before them the chunk also
    /// reads the line that ends where they start; after them, `overlap` more bytes and on
    /// through the newline that ends that stretch, or to the end of the file. The text is
    /// decoded from `decoding`, the state the lines before the own bytes leave.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkReader::read`], for the nominal range.
    pub fn read_scan<'p>(
        &self,
        nominal: ByteRange,
        overlap: usize,
        decoding: DecodingState,
        pool: &'p ChunkPool,
    ) -> Result<ChunkLease<'p>, ChecksumError> {
        self.assert_inside(nominal);
        let mut lease = pool.take();
        let bounds = self.scan_bounds(&mut lease, nominal, overlap, true)?;
        self.fill(&mut lease, bounds, decoding)?;
        Ok(lease)
    }

    /// Reads the chunk of `nominal` for a scan, as [`ChunkReader::read_scan`] does, and checks
    /// that its own bytes are valid UTF-8.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the chunk's own bytes are not valid UTF-8, and the
    /// errors of [`ChunkReader::read_scan`].
    pub fn read_scan_exact_utf8<'p>(
        &self,
        nominal: ByteRange,
        overlap: usize,
        pool: &'p ChunkPool,
    ) -> Result<ChunkLease<'p>, ChecksumError> {
        let mut lease = pool.take();
        self.assert_inside(nominal);
        let bounds = self.scan_bounds(&mut lease, nominal, overlap, true)?;
        let indexes = self.read_bounds(&mut lease, bounds)?;
        let text = lease
            .buffered_bytes()
            .get(indexes.own_start..)
            .unwrap_or_default();
        let text = if bounds.own.start() == ByteOffset::ZERO {
            text.get(self.encoding.bom_len(text)..).unwrap_or_default()
        } else {
            text
        };
        if FileEncoding::validate_utf8(text).is_none() {
            return Err(self.changed_error());
        }
        lease.set_own_bytes(
            bounds.own,
            indexes,
            self.encoding,
            self.newline,
            DecodingState::INITIAL,
        );
        Ok(lease)
    }

    /// The decoded text of the line that starts at `start`, without its newline.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkReader::read`].
    pub fn read_line_starting_at(
        &self,
        start: ByteOffset,
        pool: &ChunkPool,
    ) -> Result<String, ChecksumError> {
        let file_end = ByteOffset::new(self.len());
        let end = {
            let mut lease = pool.take();
            let mut finder = LineBoundaryFinder::new(
                &self.boundaries,
                |buffer: &mut [u8], offset| self.read_into(buffer, offset),
                &mut lease,
                self.len(),
                self.newline,
            );
            if start >= file_end {
                file_end
            } else {
                finder.find_line_end(start + 1)?.unwrap_or(file_end)
            }
        };
        let Some(bytes) = ByteRange::new(start, end) else {
            panic!("a line ends before it starts");
        };
        self.read_lines_with(bytes, start, pool, |lines| {
            Some(LineTerminator::strip(lines).to_owned())
        })
    }

    /// Reads the lines in `bytes` back after the scan, from `read_start`, the start of the line
    /// to decode from, through the end of `bytes`, into a chunk leased from `pool`, decodes them,
    /// and passes only the lines in `bytes` to `use_lines`. The chunk goes back to `pool` as soon
    /// as `use_lines` returns. A `read_start` past the start of `bytes` is taken as the start of
    /// `bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the read comes up short or `use_lines` returns
    /// `None`, and [`ChecksumError::Read`] for any other read error.
    pub fn read_lines_with<T>(
        &self,
        bytes: ByteRange,
        read_start: ByteOffset,
        pool: &ChunkPool,
        use_lines: impl FnOnce(&str) -> Option<T>,
    ) -> Result<T, ChecksumError> {
        let read_start = read_start.min(bytes.start());
        let Some(range) = ByteRange::new(read_start, bytes.end()) else {
            panic!("lines end before they start");
        };
        let lease = self.read(range, pool)?;
        let skipped = buffer_len(read_start, bytes.start());
        let start = lease.own_text_index(skipped);
        let text = lease.text();
        let Some(lines) = text.as_str().get(start..) else {
            return Err(self.changed_error());
        };
        use_lines(lines).ok_or_else(|| self.changed_error())
    }

    /// Reads the bytes from `read_start` through the end of `bytes` into one buffer the lines
    /// returned own, allocated once at the length of that read; no chunk of `pool` is kept.
    /// UTF-8 that is valid throughout is those bytes, read into a buffer of the pool, checked
    /// with `simdutf8` and copied: `String::from_utf8` would check again with the standard
    /// library, slower than the copy on text that is mostly not ASCII. Any other text is
    /// decoded into one buffer without re-reading the file: `decoded_len` is the length of
    /// that text, a byte order mark not counted, and `lines_text_index` is where in it the
    /// lines of `bytes` start, the lines read before them being there so a stateful encoding
    /// decodes from its initial state. A byte order mark at the start of the file is left
    /// out of the buffer on every encoding. `is_unchanged` sees only the lines of `bytes`.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the read comes up short or `is_unchanged` returns
    /// false, and [`ChecksumError::Read`] for any other read error.
    pub fn read_owned_lines(
        &self,
        bytes: ByteRange,
        read_start: ByteOffset,
        decoded_len: u64,
        lines_text_index: u64,
        pool: &ChunkPool,
        is_unchanged: impl FnOnce(&str) -> bool,
    ) -> Result<OwnedLines, ChecksumError> {
        self.assert_inside(bytes);
        let decoded_len = buffer_len(ByteOffset::ZERO, ByteOffset::new(decoded_len));
        let lines_text_index = buffer_len(ByteOffset::ZERO, ByteOffset::new(lines_text_index));
        let start = read_start.min(bytes.start());
        let len = buffer_len(start, bytes.end());
        let mut lease = pool.take();
        self.read_into(lease.prepare_buffer(start, len), start)?;
        if self.encoding.is_utf8()
            && let Some(valid) = FileEncoding::validate_utf8(lease.buffered_bytes())
        {
            let text = if start == ByteOffset::ZERO {
                let bom_len = self.encoding.bom_len(valid.as_bytes());
                valid.get(bom_len..).unwrap_or_default().to_owned()
            } else {
                valid.to_owned()
            };
            drop(lease);
            return self.check_owned_lines(text, lines_text_index, is_unchanged);
        }
        self.decode_owned_lines(lease, start, decoded_len, lines_text_index, is_unchanged)
    }

    /// Checks that each of `joints`, those of chunks in file order, joins the next one, as
    /// [`ChunkReader::verify_joint`] checks two, and that they cover the file from 0 to the
    /// length at open. Empty chunks stay in the list: a line that starts in an earlier chunk
    /// can leave a later one with no own bytes, and skipping it would miss a rewrite that
    /// moved that line. Reads nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] at the first two chunks that do not join, or when the
    /// joints do not cover the file.
    pub fn verify_joints(
        &self,
        joints: impl IntoIterator<Item = ChunkJoint>,
    ) -> Result<(), ChecksumError> {
        let mut joints = joints.into_iter();
        let Some(mut before) = joints.next() else {
            return if self.len() == 0 {
                Ok(())
            } else {
                Err(self.changed_error())
            };
        };
        if before.byte_range().start() != ByteOffset::ZERO {
            return Err(self.changed_error());
        }
        for after in joints {
            self.verify_joint(&before, &after)?;
            before = after;
        }
        if before.byte_range().end().as_u64() != self.len() {
            return Err(self.changed_error());
        }
        Ok(())
    }

    /// Checks that each of `joints`, those of reads in file order, joins the next one. Unlike
    /// [`ChunkReader::verify_joints`], the reads need not cover the whole file: a section
    /// scanned again is a run of parts, not the file's chunks.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] at the first two reads that do not join.
    pub fn verify_joined(
        &self,
        joints: impl IntoIterator<Item = ChunkJoint>,
    ) -> Result<(), ChecksumError> {
        let mut joints = joints.into_iter();
        let Some(mut before) = joints.next() else {
            return Ok(());
        };
        for after in joints {
            self.verify_joint(&before, &after)?;
            before = after;
        }
        Ok(())
    }

    /// A [`FileVerifier`] bound to this reader's path, handle, and open-time stamp.
    #[must_use]
    pub fn verifier(&self) -> FileVerifier<'_> {
        FileVerifier::new(&self.path, &self.handle, self.metadata.stamp())
    }

    /// The error of the file changing during the call.
    #[cold]
    #[must_use]
    pub fn changed_error(&self) -> ChecksumError {
        ChecksumError::changed(&self.path)
    }

    /// The length of the file at open.
    #[must_use]
    fn len(&self) -> u64 {
        self.metadata.stamp().len()
    }

    /// The length of every nominal range but the last for `threads` threads: that of the whole
    /// file for one shorter than 8 MiB, otherwise `clamp(len / (threads × 4), 1 MiB, 4 MiB)`.
    fn nominal_len(&self, threads: usize) -> u64 {
        if self.len() < CHUNK_SPLIT_MIN_LEN {
            self.len()
        } else {
            Self::nominal_chunk_len(self.len(), threads)
        }
    }

    /// The nominal chunk size for a file of `file_len` bytes scanned on `threads` threads:
    /// `clamp(file_len / (threads × 4), 1 MiB, 4 MiB)`.
    fn nominal_chunk_len(file_len: u64, threads: usize) -> u64 {
        let divisor = (threads.max(1) as u64).saturating_mul(4);
        (file_len / divisor).clamp(CHUNK_MIN_NOMINAL_LEN, CHUNK_MAX_NOMINAL_LEN)
    }

    /// Where the chunk of the scan whose nominal range is `nominal`, within the length at open,
    /// reads, with `overlap` bytes past its own bytes. Reads into `chunk` as scratch.
    fn scan_bounds(
        &self,
        chunk: &mut Chunk<'_>,
        nominal: ByteRange,
        overlap: usize,
        need_previous_line: bool,
    ) -> Result<ReadBounds, ChecksumError> {
        let mut finder = LineBoundaryFinder::new(
            &self.boundaries,
            |buffer: &mut [u8], offset| self.read_into(buffer, offset),
            chunk,
            self.len(),
            self.newline,
        );
        let file_end = ByteOffset::new(self.len());
        let own_start = if nominal.start() == ByteOffset::ZERO {
            ByteOffset::ZERO
        } else {
            finder.find_line_end(nominal.start())?.unwrap_or(file_end)
        };
        let own_end = if nominal.end() >= file_end {
            file_end.max(own_start)
        } else {
            finder
                .find_line_end(nominal.end())?
                .unwrap_or(file_end)
                .max(own_start)
        };
        let previous_start = if !need_previous_line || own_start == ByteOffset::ZERO {
            own_start
        } else {
            finder.find_line_start_before(own_start)?
        };
        let end = self.overlap_end(&mut finder, own_end, overlap as u64)?;
        let Some(own) = ByteRange::new(own_start, own_end) else {
            panic!("a chunk ends before it starts");
        };
        Ok(ReadBounds {
            previous_start,
            own,
            end,
        })
    }

    /// Reads the bytes of `bounds` into `chunk`, with `bounds.own` as its own bytes decoded
    /// from `decoding`.
    fn fill(
        &self,
        chunk: &mut Chunk<'_>,
        bounds: ReadBounds,
        decoding: DecodingState,
    ) -> Result<(), ChecksumError> {
        let indexes = self.read_bounds(chunk, bounds)?;
        chunk.set_own_bytes(bounds.own, indexes, self.encoding, self.newline, decoding);
        Ok(())
    }

    /// Reads the bytes of `bounds` into the read buffer of `chunk`, and gives where its
    /// stretches are in it.
    fn read_bounds(
        &self,
        chunk: &mut Chunk<'_>,
        bounds: ReadBounds,
    ) -> Result<ReadIndexes, ChecksumError> {
        let start = bounds.previous_start;
        let own_start = bounds.own.start();
        let indexes = ReadIndexes {
            own_start: buffer_len(start, own_start),
            own_end: buffer_len(start, bounds.own.end()),
        };
        let len = buffer_len(start, bounds.end);
        assert!(
            indexes.own_end <= len,
            "a chunk ends past what is read for it"
        );
        // A previous line that fits in one search window is already in this read. Cache only
        // a longer one, so later chunks that start on that same line do not walk it again.
        let previous_range =
            ByteRange::new(start, own_start).filter(|range| range.len() > 64 * 1024);
        if let Some(previous_range) = previous_range
            && let Some(cached) = self.boundaries.previous_line_bytes(previous_range)
        {
            let buffer = chunk.prepare_buffer(start, len);
            let (previous, rest) = buffer.split_at_mut(cached.len());
            previous.copy_from_slice(&cached);
            if !rest.is_empty() {
                self.read_into(rest, own_start)?;
            }
        } else {
            self.read_into(chunk.prepare_buffer(start, len), start)?;
            if let Some(previous_range) = previous_range {
                let previous = chunk
                    .buffered_bytes()
                    .get(..indexes.own_start)
                    .unwrap_or_default();
                self.boundaries.note_previous_line(previous_range, previous);
            }
        }
        Ok(indexes)
    }

    /// Where the bytes read on past the own bytes end: `own_end` when `overlap` is 0, otherwise
    /// just past the newline that ends the `overlap` bytes after `own_end`, or the length at
    /// open. Searches with `finder`.
    fn overlap_end<R>(
        &self,
        finder: &mut LineBoundaryFinder<'_, '_, '_, R>,
        own_end: ByteOffset,
        overlap: u64,
    ) -> Result<ByteOffset, ChecksumError>
    where
        R: Fn(&mut [u8], ByteOffset) -> Result<(), ChecksumError>,
    {
        if overlap == 0 {
            return Ok(own_end);
        }
        let file_end = ByteOffset::new(self.len());
        let overlap_target_end = own_end.saturating_add(overlap);
        if overlap_target_end >= file_end {
            return Ok(file_end);
        }
        let from = overlap_target_end
            .saturating_sub(self.newline.unit_len() as u64)
            .max(own_end);
        Ok(finder.find_line_end(from)?.unwrap_or(file_end))
    }

    /// Fills `buffer` with the bytes at file offset `offset`.
    fn read_into(&self, buffer: &mut [u8], offset: ByteOffset) -> Result<(), ChecksumError> {
        fs::read_exact_at(&self.handle, buffer, offset.as_u64())
            .map_err(|source| ChecksumError::from_io(&self.path, source))
    }

    /// Checks that `bytes` end within the length at open. Reads nothing.
    #[track_caller]
    fn assert_inside(&self, bytes: ByteRange) {
        assert!(
            bytes.end().as_u64() <= self.len(),
            "a range ends past the length of the file"
        );
    }

    /// `text` owned, with the checked lines at `lines_text_index`.
    fn check_owned_lines(
        &self,
        text: String,
        lines_text_index: usize,
        is_unchanged: impl FnOnce(&str) -> bool,
    ) -> Result<OwnedLines, ChecksumError> {
        let Some(lines) = text.get(lines_text_index..) else {
            return Err(self.changed_error());
        };
        if !is_unchanged(lines) {
            return Err(self.changed_error());
        }
        let end = text.len();
        Ok(OwnedLines::new(text, lines_text_index, end))
    }

    /// Decodes the already-read bytes in `lease`, starting at file offset `start`, into one
    /// buffer of `decoded_len` and checks the lines at `lines_text_index`.
    fn decode_owned_lines(
        &self,
        lease: ChunkLease<'_>,
        start: ByteOffset,
        decoded_len: usize,
        lines_text_index: usize,
        is_unchanged: impl FnOnce(&str) -> bool,
    ) -> Result<OwnedLines, ChecksumError> {
        let raw = lease.buffered_bytes();
        let raw = if start == ByteOffset::ZERO {
            let bom_len = self.encoding.bom_len(raw);
            raw.get(bom_len..).unwrap_or_default()
        } else {
            raw
        };
        let text = if self.encoding.is_stateful() {
            let mut text = String::new();
            text.reserve_exact(decoded_len.max(raw.len()));
            Iso2022JpState::Ascii.decode_lines_into(raw, &mut text);
            text
        } else {
            self.encoding
                .try_decode_stateless_keeping_bom(raw, decoded_len)
                .unwrap_or_else(|| panic!("stateless decoding refused a stateful encoding"))
        };
        drop(lease);
        self.check_owned_lines(text, lines_text_index, is_unchanged)
    }

    /// Checks that `after` follows `before`: it starts where `before` ends, and the line it read
    /// before its own bytes is the last line of `before`. Reads nothing.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the two chunks do not join.
    fn verify_joint(&self, before: &ChunkJoint, after: &ChunkJoint) -> Result<(), ChecksumError> {
        if before.is_followed_by(after) {
            Ok(())
        } else {
            Err(self.changed_error())
        }
    }
}

/// The file an open guesses the encoding of, read by position.
#[derive(Debug, Clone, Copy)]
struct DetectionSource<'a> {
    path: &'a Path,
    handle: &'a std::fs::File,
    len: u64,
    threads: usize,
}

impl DetectionSource<'_> {
    /// Settles the encoding from the start of the file.
    fn detect(self, encoding: Option<FileEncoding>) -> Result<FileEncoding, Error> {
        let mut head = [0_u8; FileEncoding::HEAD_LEN];
        let head = self.read_head(&mut head)?;
        self.finish(head, self.begin(head, encoding)?)
    }

    /// Reads the first bytes of the file into `head`, as many as it has, up to all of `head`.
    fn read_head(self, head: &mut [u8; FileEncoding::HEAD_LEN]) -> Result<&[u8], ChecksumError> {
        let head_len = usize::try_from(self.len).map_or(head.len(), |len| len.min(head.len()));
        let head = head.get_mut(..head_len).unwrap_or_default();
        self.read_exact_at(head, ByteOffset::ZERO)?;
        Ok(head)
    }

    /// What the first bytes `head` alone tell of the encoding.
    fn begin(self, head: &[u8], encoding: Option<FileEncoding>) -> Result<HeadDetection, Error> {
        let sample = if self.len <= head.len() as u64 {
            DetectionSample::whole_file(head)
        } else {
            DetectionSample::truncated(head)
        };
        FileEncoding::begin_detection(sample, encoding)
            .map_err(|rejection| rejection.into_encoding_error(self.path).into())
    }

    /// The encoding `detection` settled on `head`, or what reading on as far as it asks gives.
    fn finish(self, head: &[u8], detection: HeadDetection) -> Result<FileEncoding, Error> {
        let head_len = head.len() as u64;
        let rest = self.len.saturating_sub(head_len);
        match detection {
            HeadDetection::Ready(encoding) => Ok(encoding),
            HeadDetection::NeedNulPair => {
                let (next_pair, reaches_eof) = if rest >= 2 {
                    let mut pair = [0_u8; 2];
                    self.read_exact_at(&mut pair, ByteOffset::new(head_len))?;
                    (Some(pair), false)
                } else {
                    (None, true)
                };
                FileEncoding::finish_nul_detection(head, next_pair, reaches_eof)
                    .map_err(|rejection| rejection.into_encoding_error(self.path).into())
            }
            HeadDetection::NeedWindow(collector) => self.sample_window(head, head_len, collector),
        }
    }

    /// Reads the rest of the file into `collector` in 1 MiB steps.
    fn sample_window(
        self,
        head: &[u8],
        head_len: u64,
        mut collector: WindowCollector,
    ) -> Result<FileEncoding, Error> {
        let file_end = ByteOffset::new(self.len);
        let mut offset = ByteOffset::new(head_len);
        let rest = file_end.saturating_distance_from(offset);
        let buf_len =
            usize::try_from(rest).map_or(SAMPLE_STEP_LEN, |rest| rest.min(SAMPLE_STEP_LEN));
        let mut buf = vec![0_u8; buf_len];
        let mut checked_rest = false;
        while offset < file_end {
            let remaining = file_end - offset;
            let count = usize::try_from(remaining).map_or(buf.len(), |rest| rest.min(buf.len()));
            let slice = buf.get_mut(..count).unwrap_or_default();
            self.read_exact_at(slice, offset)?;
            offset = offset.add_usize(count);
            if collector.is_skipping_ascii() && slice.is_ascii() {
                if !checked_rest
                    && self.threads >= 2
                    && file_end.saturating_distance_from(offset) > SAMPLE_STEP_LEN as u64
                {
                    checked_rest = true;
                    if self.rest_is_ascii(offset, self.threads.min(8))? {
                        offset = file_end;
                        break;
                    }
                }
                continue;
            }
            if collector.feed(slice) {
                break;
            }
        }
        collector
            .finish(head, offset == file_end)
            .map_err(|rejection| rejection.into_encoding_error(self.path).into())
    }

    /// Whether every byte from `start` to the length at open is ASCII. Reads on `threads`
    /// threads, each its own slice of the rest of the file.
    fn rest_is_ascii(self, start: ByteOffset, threads: usize) -> Result<bool, ChecksumError> {
        let file_end = ByteOffset::new(self.len);
        let rest = file_end.saturating_distance_from(start);
        let piece = rest.div_ceil(threads as u64);
        thread::scope(|scope| {
            let mut joins = Vec::with_capacity(threads);
            for index in 0..threads {
                let offset = start.saturating_add(piece.saturating_mul(index as u64));
                if offset >= file_end {
                    break;
                }
                let end = offset.saturating_add(piece).min(file_end);
                joins.push(scope.spawn(move || self.range_is_ascii(offset, end)));
            }
            let mut all_ascii = true;
            for join in joins {
                match join.join() {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => all_ascii = false,
                    Ok(Err(error)) => return Err(error),
                    Err(_) => {
                        return Err(ChecksumError::Read {
                            path: self.path.to_path_buf(),
                            source: io::Error::other("an encoding detection thread panicked"),
                        });
                    }
                }
            }
            Ok(all_ascii)
        })
    }

    /// Whether the bytes in `[offset, end)` are ASCII.
    fn range_is_ascii(
        self,
        mut offset: ByteOffset,
        end: ByteOffset,
    ) -> Result<bool, ChecksumError> {
        let buf_len = usize::try_from(end.saturating_distance_from(offset))
            .map_or(SAMPLE_STEP_LEN, |len| len.min(SAMPLE_STEP_LEN));
        let mut buf = vec![0_u8; buf_len.max(1)];
        while offset < end {
            let remaining = end - offset;
            let count = usize::try_from(remaining).map_or(buf.len(), |rest| rest.min(buf.len()));
            let slice = buf.get_mut(..count).unwrap_or_default();
            self.read_exact_at(slice, offset)?;
            if !slice.is_ascii() {
                return Ok(false);
            }
            offset = offset.add_usize(count);
        }
        Ok(true)
    }

    fn read_exact_at(self, buf: &mut [u8], offset: ByteOffset) -> Result<(), ChecksumError> {
        fs::read_exact_at(self.handle, buf, offset.as_u64())
            .map_err(|source| ChecksumError::from_io(self.path, source))
    }
}

/// The bytes one read fills a chunk with, as file offsets in order.
#[derive(Debug, Clone, Copy)]
struct ReadBounds {
    /// Where the read starts: the line just before the own bytes (or `own.start()` on exact reads).
    previous_start: ByteOffset,
    /// The own bytes.
    own: ByteRange,
    /// Where the read ends, the overlap after the own bytes included.
    end: ByteOffset,
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};

    use tempfile::NamedTempFile;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::{ChunkJoint, ChunkPool};
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::{ChunkFile, utf8};

    use super::ChunkReader;

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    #[track_caller]
    fn assert_changed(error: &ChecksumError) {
        assert!(
            matches!(error, ChecksumError::Changed { .. }),
            "expected ChecksumError::Changed, got {error:?}"
        );
    }

    #[test]
    fn nominal_chunk_size_clamps_between_one_and_four_mib() {
        let mib = 1024 * 1024;
        let nominal = ChunkReader::nominal_chunk_len;
        assert_eq!(nominal(8 * mib, 1), 2 * mib);
        assert_eq!(nominal(8 * mib, 4), mib);
        assert_eq!(nominal(16 * mib, 1), 4 * mib);
        assert_eq!(nominal(16 * mib, 4), mib);
        assert_eq!(nominal(32 * mib, 4), 2 * mib);
        assert_eq!(nominal(64 * mib, 4), 4 * mib);
        assert_eq!(nominal(100 * mib, 4), 4 * mib);
        assert_eq!(nominal(100 * mib, 8), (100 * mib) / 32);
    }

    #[test]
    fn read_returns_the_chunk_to_the_pool() {
        let bytes = b"hello\n";
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let range = byte_range(0, u64::try_from(bytes.len()).unwrap());
        let capacity = {
            let lease = reader.read(range, &pool).unwrap();
            let capacity = lease.read_capacity();
            assert_ne!(capacity, 0);
            capacity
        };
        let returned = pool.take();
        assert_eq!(returned.read_capacity(), capacity);
    }

    #[test]
    fn reused_chunk_does_not_leak_bytes_from_a_longer_read() {
        let longer = b"previous longer file content with trailing bytes\n";
        let shorter = b"short\n";
        let first = ChunkFile::write(longer, utf8());
        let second = ChunkFile::write(shorter, utf8());
        let pool = ChunkPool::new();
        let capacity = {
            let lease = first
                .reader()
                .read(byte_range(0, u64::try_from(longer.len()).unwrap()), &pool)
                .unwrap();
            assert_eq!(
                lease.text().as_str(),
                "previous longer file content with trailing bytes\n"
            );
            lease.read_capacity()
        };
        let lease = second
            .reader()
            .read(byte_range(0, u64::try_from(shorter.len()).unwrap()), &pool)
            .unwrap();
        assert_eq!(lease.read_capacity(), capacity);
        assert_eq!(lease.as_bytes(), shorter);
        assert_eq!(lease.text().as_str(), "short\n");
    }

    #[test]
    fn rejected_leased_lines_return_the_filled_chunk() {
        let bytes = b"hello\n";
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let range = byte_range(0, u64::try_from(bytes.len()).unwrap());
        let capacity = {
            let lease = reader.read(range, &pool).unwrap();
            let capacity = lease.read_capacity();
            assert_ne!(capacity, 0);
            capacity
        };
        let mut saw_text = false;
        let error = reader
            .read_lines_with(range, ByteOffset::new(0), &pool, |_| {
                saw_text = true;
                None::<()>
            })
            .unwrap_err();
        assert!(
            saw_text,
            "read_lines_with did not show the text to the check"
        );
        assert_changed(&error);
        let returned = pool.take();
        assert_eq!(returned.read_capacity(), capacity);
    }

    #[test]
    fn short_read_returns_the_allocated_chunk() {
        let written = b"hello\n";
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(written).unwrap();
        file.flush().unwrap();
        let reader =
            crate::document::fixture::open_chunk_reader(file.path(), Some(utf8())).unwrap();
        let len = reader.len();
        assert_eq!(len, u64::try_from(written.len()).unwrap());
        file.as_file_mut().set_len(0).unwrap();
        assert_eq!(file.as_file().metadata().unwrap().len(), 0);
        let pool = ChunkPool::new();
        let error = reader.read(byte_range(0, len), &pool).unwrap_err();
        assert_changed(&error);
        let returned = pool.take();
        let len_usize = usize::try_from(len).unwrap();
        assert!(
            returned.read_capacity() >= len_usize,
            "capacity {}, expected at least {len_usize}",
            returned.read_capacity()
        );
    }

    #[test]
    fn invalid_utf8_in_previous_line_does_not_affect_chunk_text() {
        let bytes = b"bad \xff line\ngood line\nmore\n";
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let chunk = reader
            .read_scan(byte_range(1, len), 0, DecodingState::INITIAL, &pool)
            .unwrap();
        assert_eq!(chunk.byte_range(), byte_range(11, len));
        assert_eq!(chunk.previous_line(), b"bad \xff line\n");
        assert!(chunk.has_exact_utf8_text());
        let text = chunk.text();
        assert_eq!(text.as_str(), "good line\nmore\n");
        assert_eq!(text.offset_for_line_lookup(5), ByteOffset::new(16));
        assert_eq!(text.candidate_file_range(5..9), Some(byte_range(16, 20)));
    }

    #[test]
    fn previous_line_is_only_the_line_before_the_own_bytes() {
        let file = ChunkFile::write(b"one\ntwo\nthree\n", utf8());
        let pool = ChunkPool::new();
        let chunk = file
            .reader()
            .read_scan(byte_range(4, 14), 0, DecodingState::INITIAL, &pool)
            .unwrap();
        assert_eq!(chunk.previous_line(), b"two\n");
        assert_eq!(chunk.as_bytes(), b"three\n");
    }

    /// The file is as it was: a range past its end is a mistake of the program, and running the
    /// call again would not help.
    #[test]
    fn range_past_the_length_at_open_panics() {
        let file = ChunkFile::write(b"alpha\n", utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let past = byte_range(0, 7);
        let calls: [Box<dyn FnOnce()>; 3] = [
            Box::new(|| {
                let _ = reader.read(past, &pool);
            }),
            Box::new(|| {
                let _ = reader.read_scan(past, 0, DecodingState::INITIAL, &pool);
            }),
            Box::new(|| {
                let _ = reader.read_owned_lines(past, ByteOffset::new(0), 6, 0, &pool, |_| true);
            }),
        ];
        for call in calls {
            assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)).is_err());
        }
    }

    #[test]
    fn text_is_decoded_when_the_own_bytes_are_not_utf8() {
        let bytes = b"good\n\xff bad\n";
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let chunk = reader.read(byte_range(0, len), &pool).unwrap();
        assert!(!chunk.has_exact_utf8_text());
        assert_eq!(chunk.text().as_str(), "good\n\u{fffd} bad\n");
        let lines = reader
            .read_lines_with(byte_range(5, len), ByteOffset::new(5), &pool, |text| {
                Some(text.to_owned())
            })
            .unwrap();
        assert_eq!(lines, "\u{fffd} bad\n");
    }

    #[test]
    fn open_reads_on_past_the_head_to_guess() {
        let gbk: FileEncoding = "gbk".parse().unwrap();
        let mib = 1024 * 1024;
        for start in [FileEncoding::HEAD_LEN, mib - 1, mib, 3 * mib / 2, 3 * mib] {
            let mut bytes = vec![b'a'; start - 1];
            bytes.push(b'\n');
            bytes.extend(crate::document::fixture::encode_bytes(gbk, "中文测试\n"));
            let mut file = NamedTempFile::new().unwrap();
            file.write_all(&bytes).unwrap();
            file.flush().unwrap();
            let guessed = crate::document::fixture::open_chunk_reader(file.path(), None).unwrap();
            let name = guessed.encoding().name();
            assert!(name == "GBK" || name == "gb18030", "at {start}: {name}");
            let specified =
                crate::document::fixture::open_chunk_reader(file.path(), Some(utf8())).unwrap();
            assert!(specified.encoding().is_utf8());
        }
    }

    #[test]
    fn long_ascii_prefix_does_not_use_up_the_detection_window() {
        let mib = 1024 * 1024;
        let mut bytes = vec![b'a'; 2 * mib - 1];
        bytes.extend_from_slice("é\n".as_bytes());
        bytes.resize(bytes.len() + mib / 2, b'a');
        let gbk: FileEncoding = "gbk".parse().unwrap();
        bytes.extend(crate::document::fixture::encode_bytes(
            gbk,
            &"中文测试\n".repeat(100),
        ));
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(&bytes).unwrap();
        let guessed = crate::document::fixture::open_chunk_reader(file.path(), None).unwrap();
        assert!(!guessed.encoding().is_utf8());
    }

    #[test]
    fn verify_joint_checks_the_boundary_and_the_previous_line() {
        let file = ChunkFile::write(b"", utf8());
        let reader = file.reader();
        let line = b"last\n";
        let before = ChunkJoint::new(byte_range(0, 10), b"", line);
        let after = ChunkJoint::new(byte_range(10, 20), line, b"next\n");
        reader.verify_joint(&before, &after).unwrap();

        let later = ChunkJoint::new(byte_range(12, 20), line, b"next\n");
        let error = reader.verify_joint(&before, &later).unwrap_err();
        assert_changed(&error);

        let other = ChunkJoint::new(byte_range(10, 20), b"other\n", b"next\n");
        let error = reader.verify_joint(&before, &other).unwrap_err();
        assert_changed(&error);
    }

    /// What reading every chunk of the scan of `bytes` in `encoding`, on one thread, with
    /// `overlap`, gives: for each chunk its own bytes, the length of the line before them, and
    /// the length of its text.
    type ScanReads = Vec<(u64, u64, usize, usize)>;

    #[track_caller]
    fn scan_reads(file: &ChunkFile, encoding: FileEncoding, overlap: usize) -> ScanReads {
        let reader =
            crate::document::fixture::open_chunk_reader(file.reader().path(), Some(encoding))
                .unwrap();
        let pool = ChunkPool::new();
        reader
            .nominal_ranges(1)
            .into_iter()
            .map(|range| {
                let chunk = reader
                    .read_scan(range, overlap, DecodingState::INITIAL, &pool)
                    .unwrap();
                (
                    chunk.byte_range().start().as_u64(),
                    chunk.byte_range().end().as_u64(),
                    chunk.previous_line().len(),
                    chunk.text().as_str().len(),
                )
            })
            .collect()
    }

    /// A line of `count` characters U+0A00 between two short lines. Each code unit of U+0A00
    /// holds the byte 0x0A off the newline's place in it, so only a whole code unit from the
    /// start of the file is a newline.
    fn wide_file(encoding: &str, count: usize) -> (ChunkFile, FileEncoding) {
        let encoding: FileEncoding = encoding.parse().unwrap();
        let mut text = "a\n".to_owned();
        text.extend(std::iter::repeat_n('\u{0a00}', count));
        text.push_str("\nend\n");
        let bytes = crate::document::fixture::encode_bytes(encoding, &text);
        (ChunkFile::write(&bytes, encoding), encoding)
    }

    #[test]
    fn utf16_and_utf32_newlines_are_found_at_whole_code_units() {
        let mib = 1024 * 1024;
        let (utf16, encoding) = wide_file("utf-16le", 5 * mib);
        let own = |previous, text| {
            vec![
                (0, 10_485_766, 0, 15_728_643 + text),
                (10_485_766, 10_485_766, 10_485_762, text),
                (10_485_766, 10_485_766, 10_485_762, text),
                (10_485_766, 10_485_774, 10_485_762, 4),
                (10_485_774, 10_485_774, previous, 0),
            ]
        };
        assert_eq!(scan_reads(&utf16, encoding, 0), own(8, 0));
        assert_eq!(scan_reads(&utf16, encoding, 100), own(8, 4));

        let (utf32, encoding) = wide_file("utf-32le", 2 * mib + 3);
        let own = |text| {
            vec![
                (0, 8_388_632, 0, 6_291_468 + text),
                (8_388_632, 8_388_632, 8_388_624, text),
                (8_388_632, 8_388_632, 8_388_624, text),
                (8_388_632, 8_388_648, 8_388_624, 4),
            ]
        };
        assert_eq!(scan_reads(&utf32, encoding, 0), own(0));
        assert_eq!(scan_reads(&utf32, encoding, 100), own(4));
    }

    #[test]
    fn tail_without_a_newline_is_walked_once() {
        let len = 8 * 1024 * 1024 + 1;
        let file = ChunkFile::write(&vec![b'a'; len], utf8());
        let mut expected = vec![(0, 8_388_609, 0, 8_388_609)];
        expected.extend([(8_388_609, 8_388_609, 8_388_609, 0); 4]);
        for overlap in [0, 100] {
            assert_eq!(scan_reads(&file, utf8(), overlap), expected, "{overlap}");
        }
    }

    #[test]
    fn long_line_ending_in_a_newline_is_walked_back_once() {
        let mut bytes = vec![b'a'; 9 * 1024 * 1024];
        bytes.push(b'\n');
        let file = ChunkFile::write(&bytes, utf8());
        let mut expected = vec![(0, 9_437_185, 0, 9_437_185)];
        expected.extend([(9_437_185, 9_437_185, 9_437_185, 0); 4]);
        for overlap in [0, 100] {
            assert_eq!(scan_reads(&file, utf8(), overlap), expected, "{overlap}");
        }
    }

    #[test]
    fn two_long_lines_keep_the_longest_backward_walk() {
        let mib = 1024 * 1024;
        let mut bytes = vec![b'a'; 5 * mib];
        bytes.push(b'\n');
        bytes.extend(vec![b'b'; 5 * mib]);
        bytes.push(b'\n');
        let file = ChunkFile::write(&bytes, utf8());
        let own = |overlap: usize| {
            vec![
                (0, 5_242_881, 0, 5_242_881 * overlap),
                (5_242_881, 5_242_881, 5_242_881, 5_242_881 * (overlap - 1)),
                (5_242_881, 10_485_762, 5_242_881, 5_242_881),
                (10_485_762, 10_485_762, 5_242_881, 0),
                (10_485_762, 10_485_762, 5_242_881, 0),
            ]
        };
        assert_eq!(scan_reads(&file, utf8(), 0), own(1));
        assert_eq!(scan_reads(&file, utf8(), 100), own(2));
    }

    #[test]
    fn failed_walk_wakes_the_others_and_leaves_the_chunk_in_the_pool() {
        let mib = 1024 * 1024;
        let written = vec![b'a'; 8 * mib + 1];
        let mut file = NamedTempFile::new().unwrap();
        file.write_all(&written).unwrap();
        file.flush().unwrap();
        let reader =
            crate::document::fixture::open_chunk_reader(file.path(), Some(utf8())).unwrap();
        let ranges = reader.nominal_ranges(1);
        let second = ranges[1];
        let cut = second.start().as_u64() + 100 * 1024;
        file.as_file_mut().set_len(cut).unwrap();
        let pool = ChunkPool::new();
        let threads = 8;
        let barrier = std::sync::Barrier::new(threads);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..threads {
                let sender = sender.clone();
                let (reader, pool, barrier) = (&reader, &pool, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let result = reader.read_scan(second, 0, DecodingState::INITIAL, pool);
                    sender.send(result.map(|_| ()).unwrap_err()).unwrap();
                });
            }
            for _ in 0..threads {
                let error = receiver
                    .recv_timeout(std::time::Duration::from_secs(60))
                    .unwrap();
                assert_changed(&error);
            }
        });
        let error = reader
            .read_scan(second, 0, DecodingState::INITIAL, &pool)
            .unwrap_err();
        assert_changed(&error);
        let returned = pool.take();
        assert!(returned.read_capacity() >= 64 * 1024);
        drop(returned);
        file.as_file_mut().seek(SeekFrom::Start(0)).unwrap();
        file.as_file_mut().write_all(&written).unwrap();
        file.flush().unwrap();
        let chunk = reader
            .read_scan(second, 0, DecodingState::INITIAL, &pool)
            .unwrap();
        let len = u64::try_from(written.len()).unwrap();
        assert_eq!(chunk.byte_range(), byte_range(len, len));
    }

    #[test]
    fn rejected_owned_lines_return_the_chunk_they_were_read_into() {
        let gbk: FileEncoding = "gbk".parse().unwrap();
        for (bytes, encoding) in [
            (b"alpha\nbeta\n".to_vec(), utf8()),
            (crate::document::fixture::encode_bytes(gbk, "甲\n乙\n"), gbk),
        ] {
            let file = ChunkFile::write(&bytes, encoding);
            let reader = file.reader();
            let pool = ChunkPool::new();
            let len = u64::try_from(bytes.len()).unwrap();
            let range = byte_range(0, len);
            let error = reader
                .read_owned_lines(range, ByteOffset::new(0), len, 0, &pool, |_| false)
                .unwrap_err();
            assert_changed(&error);
            let returned = pool.take();
            assert!(returned.read_capacity() >= bytes.len(), "{encoding}");
            drop(returned);
            let owned = reader
                .read_owned_lines(range, ByteOffset::new(0), len, 0, &pool, |_| true)
                .unwrap();
            assert_eq!(
                owned.as_str(),
                reader.read(range, &pool).unwrap().text().as_str()
            );
        }
    }

    #[test]
    fn read_owned_lines_decodes_iso_2022_jp_without_line_tables() {
        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        let bytes = b"\x1b$BF|\nK\\\x1b(B x\n";
        let file = ChunkFile::write(bytes, iso);
        let reader = file.reader();
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let owned = reader
            .read_owned_lines(
                byte_range(6, len),
                ByteOffset::new(0),
                12,
                "日\n".len() as u64,
                &pool,
                |lines| lines == "本 x\n",
            )
            .unwrap();
        assert_eq!(owned.as_str(), "本 x\n");
    }

    #[test]
    fn open_detects_utf8_from_head_window() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("utf8.md");
        std::fs::write(&path, "café résumé naïve\n".repeat(1500)).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        assert!(reader.encoding().is_utf8());
    }

    #[test]
    fn open_handles_a_split_utf16_surrogate_pair_at_head_boundary() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("wide.txt");
        let utf16le: FileEncoding = "utf-16le".parse().unwrap();
        let mut bytes = crate::document::fixture::encode_bytes(
            utf16le,
            &"a".repeat(FileEncoding::HEAD_LEN / 2 - 1),
        );
        bytes.extend_from_slice(&0xd83d_u16.to_le_bytes());
        bytes.extend_from_slice(&0xde00_u16.to_le_bytes());
        bytes.extend(crate::document::fixture::encode_bytes(utf16le, "\nmore\n"));
        std::fs::write(&path, &bytes).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        assert_eq!(reader.encoding(), utf16le);
    }

    #[test]
    fn open_detects_eof_past_head_for_non_utf8_trailing_byte() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("latin1.txt");
        let mut bytes = vec![b'a'; FileEncoding::HEAD_LEN + 512];
        bytes.extend_from_slice(b"caf\xe9");
        std::fs::write(&path, &bytes).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        assert!(!reader.encoding().is_utf8(), "{}", reader.encoding());
    }
}
