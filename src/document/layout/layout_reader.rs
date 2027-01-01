// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading lines back from the file by where the layout says they are, and the blocks of a
//! section's own body worked out from the lines read back.

use std::path::Path;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::checksum::ChecksumError;
use crate::document::chunk::{
    Chunk, ChunkLease, ChunkPool, ChunkReader, OwnedLines, RetainedChunkTexts,
};
use crate::document::encoding::LineTerminator;

use super::body::{BodyBlockCutter, BodyBlocks, BodyLine, BodyParagraphSpan, TopicScoringMode};
use super::lines::{LineRange, RollingHash};
use super::read_location::ReadLocation;
use super::sections::{Heading, Section};
use crate::error::Error;

use super::Layout;

/// Maximum gap between block-name lines merged into a single read.
const BLOCK_NAME_JOIN_GAP_BYTES: u64 = 16 * 1024;

/// The most bytes between two planned line runs that [`LineWindows`] reads at once, those
/// between included: 4 KiB. Copying that many costs about as much as another read.
const WINDOW_JOIN_GAP_LEN: u64 = 4 * 1024;

/// The longest stretch [`LineWindows`] reads at once for several planned runs: 1 MiB, the
/// smallest chunk a long file is scanned in. A longer run is read alone.
const WINDOW_STRETCH_MAX_LEN: u64 = 1024 * 1024;

/// Reads runs of lines back from the file after the scan: borrows the chunk reader and the
/// chunk pool of the document and keeps nothing else.
#[derive(Debug, Clone, Copy)]
pub struct LayoutReader<'a> {
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
}

impl<'a> LayoutReader<'a> {
    /// The reader of the file of `reader`, reading into chunks of `pool`.
    #[must_use]
    pub fn new(reader: &'a ChunkReader, pool: &'a ChunkPool) -> Self {
        Self { reader, pool }
    }

    /// The path the file was opened by.
    #[must_use]
    pub fn path(&self) -> &'a Path {
        self.reader.path()
    }

    /// Reads the lines of `location` back, checks that they are the lines the scan saw, and
    /// hands them to `copy`, whose result it returns. The chunk they were read into goes back
    /// to the pool before this returns.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] if the read comes up short, as
    /// when the file was cut shorter, or the lines read are not the ones the scan saw, and
    /// [`ChecksumError::Read`] for any other read error.
    pub fn read_text_with<T>(
        &self,
        location: &ReadLocation,
        copy: impl FnOnce(&str) -> T,
    ) -> Result<T, Error> {
        Ok(self.reader.read_lines_with(
            location.byte_range(),
            location.read_start(),
            self.pool,
            |text| location.matches_line_hash(text).then(|| copy(text)),
        )?)
    }

    /// Reads the lines of `location`, a location of `layout`, into one buffer they own,
    /// allocated once at the length of that read as [`Layout::decoded_sizes`] works it out,
    /// and checks that they are the lines the scan saw.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] if the read comes up short or
    /// the lines read are not the ones the scan saw, and [`ChecksumError::Read`] for any other read
    /// error.
    pub fn read_owned_lines(
        &self,
        layout: &Layout,
        location: &ReadLocation,
    ) -> Result<OwnedLines, Error> {
        layout.require_prefix_hashes();
        layout.require_written();
        let bounds = layout.decoded_sizes(location);
        Ok(self.reader.read_owned_lines(
            location.byte_range(),
            location.read_start(),
            bounds.decoded_bytes(),
            bounds.prefix_decoded_bytes(),
            self.pool,
            |text| location.matches_line_hash(text),
        )?)
    }

    /// Reads the lines of `location` as [`Self::read_owned_lines`] does, taking them from
    /// `retained` when that text holds the range and the lines hash as the scan recorded.
    /// The chunk lease does not leave this call.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::read_owned_lines`].
    pub fn read_owned_lines_or_retained(
        &self,
        layout: &Layout,
        location: &ReadLocation,
        retained: Option<&RetainedChunkTexts>,
    ) -> Result<OwnedLines, Error> {
        if let Some(retained) = retained
            && let Some(read) = retained.copy_lines(location.byte_range())
            && location.matches_line_hash(read.as_str())
        {
            layout.require_prefix_hashes();
            layout.require_written();
            return Ok(read);
        }
        self.read_owned_lines(layout, location)
    }

    /// The rolling hash of `heading`'s line, read back without a line table: what a sparse
    /// layout needs for a parent heading it did not index.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] if the read comes up short or
    /// the trimmed line no longer matches `heading.text()`, and [`ChecksumError::Read`] for any
    /// other read error.
    pub fn hash_heading_line(&self, heading: &Heading) -> Result<RollingHash, Error> {
        let text = self
            .reader
            .read_line_starting_at(heading.offset(), self.pool)?;
        if text.trim() != heading.text() {
            return Err(self.reader.changed_error().into());
        }
        Ok(RollingHash::hash_line(&text))
    }

    /// Reads one line in `bytes` back, decoding from `read_start`, and checks that its rolling
    /// hash matches `expected_hash`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] if the read comes up short or
    /// the line no longer hashes to `expected_hash`, and [`ChecksumError::Read`] for any other read
    /// error.
    pub fn read_line(
        &self,
        bytes: ByteRange,
        read_start: ByteOffset,
        expected_hash: RollingHash,
    ) -> Result<String, Error> {
        Ok(self
            .reader
            .read_lines_with(bytes, read_start, self.pool, |text| {
                (RollingHash::hash_lines(text) == expected_hash).then(|| text.to_owned())
            })?)
    }

    /// Reads the lines in `bytes` back after the file has already been checked against chunk
    /// checksums.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] if the read comes up short, and
    /// [`ChecksumError::Read`] for any other read error.
    pub fn read_line_after_file_check(
        &self,
        bytes: ByteRange,
        read_start: ByteOffset,
    ) -> Result<String, Error> {
        Ok(self
            .reader
            .read_lines_with(bytes, read_start, self.pool, |text| Some(text.to_owned()))?)
    }

    /// Reads the bytes needed to decode `lines` of `layout` from the nearest line at or before
    /// them that starts in the initial decoding state.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with `ChecksumError::Changed` when the lines read back are
    /// not the lines the scan saw or the file ended before them, and with `ChecksumError::Read`
    /// for any other read error. A same-length rewrite of those lines is thus reported as a
    /// changed file instead of the wrong encoding.
    ///
    /// # Panics
    ///
    /// Panics when `layout` has no prefix-hash column or no decoding range for `lines`.
    #[track_caller]
    pub fn read_decoding_chunk(
        &self,
        layout: &Layout,
        lines: LineRange,
    ) -> Result<ChunkLease<'a>, Error> {
        layout.require_prefix_hashes();
        let range = layout.require_decoding_range(lines);
        let lease = self.reader.read(range, self.pool)?;
        if !layout.holds_lines_of(&lease, lines) {
            return Err(self.reader.changed_error().into());
        }
        Ok(lease)
    }

    /// A reader of the lines of `runs`, runs of lines of `layout` in line order, that reads
    /// those lying close together from the file at once and lends each run its own chunk.
    ///
    /// # Panics
    ///
    /// Panics when `layout` has no line values to check what is read against, or no decoding
    /// range for one of `runs`.
    #[must_use]
    #[track_caller]
    pub fn line_windows(
        &self,
        layout: &'a Layout,
        runs: impl IntoIterator<Item = LineRange>,
    ) -> LineWindows<'a> {
        LineWindows::new(layout, self.reader, self.pool, runs)
    }

    /// Reads the lines of `location`, a location of `layout`, as a search takes a chunk of the
    /// file: they are the chunk's own, decoded from where the location starts decoding, and
    /// `overlap` bytes are read on past them, through the end of the line those reach.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] when the own lines read are not
    /// those the scan saw or the file ends before them, and [`ChecksumError::Read`] for any other
    /// read error.
    pub fn read_search_chunk(
        &self,
        layout: &Layout,
        location: &ReadLocation,
        overlap: usize,
    ) -> Result<ChunkLease<'a>, Error> {
        layout.require_prefix_hashes();
        let own_end = location.byte_range().end();
        let own = ByteRange::new(location.read_start().min(own_end), own_end)
            .unwrap_or_else(|| panic!("lines end before they start"));
        let end = layout.end_of_line_reached(own_end, overlap);
        let lease = self.reader.read_through(own, end, self.pool)?;
        if !location.is_in(&lease.text()) {
            return Err(self.reader.changed_error().into());
        }
        Ok(lease)
    }

    /// The blocks of the own body of `section`, cut by `cutter`, worked out now from the lines
    /// read back for them. For a body spanning at most 2000 bytes the line kinds alone
    /// suffice unless names are requested. For a body already cut during the plain text
    /// scan only the lines that supply the names are read.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`] when the lines read are not the
    /// lines the scan saw, and [`ChecksumError::Read`] when they cannot be read.
    pub fn read_body_blocks<'c>(
        &self,
        section: &Section<'_>,
        cutter: &'c mut BodyBlockCutter,
    ) -> Result<&'c BodyBlocks, Error> {
        self.read_body_blocks_limited(section, cutter, None)
    }

    /// Like [`Self::read_body_blocks`], but when names are read back for already-cut root
    /// blocks, extracts names for at most the first `max_named_blocks` blocks so a byte-capped
    /// outline skips disk reads for blocks that can never fit.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::read_body_blocks`].
    pub fn read_body_blocks_limited<'c>(
        &self,
        section: &Section<'_>,
        cutter: &'c mut BodyBlockCutter,
        max_named_blocks: Option<usize>,
    ) -> Result<&'c BodyBlocks, Error> {
        let layout = section.layout();
        if section.heading().is_none()
            && let Some(stored) = layout.root_blocks()
        {
            let extracts_names = cutter.extracts_names();
            if extracts_names && stored.has_extracted_names() {
                cutter.stage_blocks(stored);
                return Ok(cutter.blocks());
            }
            let blocks = cutter.stage_blocks_without_names(stored);
            if extracts_names {
                self.read_block_names(layout, blocks, max_named_blocks)?;
            }
            return Ok(cutter.blocks());
        }
        let Some(paragraph_span) = section
            .body_lines()
            .and_then(|body| BodyParagraphSpan::from_lines(body, layout.line_index()))
        else {
            return Ok(cutter.set_whole_body(None));
        };
        let topics = if BodyBlocks::is_whole_body(paragraph_span.byte_len()) {
            if !cutter.extracts_names() {
                return Ok(cutter.set_whole_body(Some(paragraph_span)));
            }
            TopicScoringMode::Skip
        } else {
            TopicScoringMode::Measure
        };
        cutter.start(
            topics,
            paragraph_span.lines.line_count() as usize,
            paragraph_span.byte_len(),
        );
        self.read_lines_into(layout, paragraph_span.lines, cutter)?;
        Ok(cutter.finish())
    }

    /// Reads the lines `lines` of `layout` back, one chunk of the scan at a time, and hands
    /// them to `cutter` in order.
    fn read_lines_into(
        &self,
        layout: &Layout,
        lines: LineRange,
        cutter: &mut BodyBlockCutter,
    ) -> Result<(), Error> {
        layout.require_prefix_hashes();
        for location in &layout.locations(lines) {
            self.read_text_with(location, |text| {
                Self::push_text_lines(layout, text, location.line_range(), cutter);
            })?;
        }
        Ok(())
    }

    /// Hands the lines of one location to the cutter.
    fn push_text_lines(
        layout: &Layout,
        text: &str,
        wanted: LineRange,
        cutter: &mut BodyBlockCutter,
    ) {
        let mut chunk = layout.chunk(wanted.start().as_u32());
        for (number, with_ending) in wanted.numbers().zip(text.split_inclusive('\n')) {
            let raw_number = number.as_u32();
            if !chunk.is_some_and(|c| c.has_line(raw_number)) {
                chunk = layout.chunk(raw_number);
            }
            let Some(found) = chunk.filter(|c| c.has_line(raw_number)) else {
                panic!("the layout has no row for a line it located");
            };
            let Some(bytes) =
                ByteRange::new(found.line_start(raw_number), found.line_end(raw_number))
            else {
                panic!("the layout has a reversed byte range for a body line");
            };
            cutter.push(&BodyLine {
                number,
                bytes,
                kind: found.kind(raw_number),
                text: LineTerminator::strip(with_ending),
            });
        }
    }

    /// Reads back the lines the names of `blocks`, blocks of `layout` kept by its scan, are
    /// taken from, advancing by chunk and merging nearby lines within [`BLOCK_NAME_JOIN_GAP_BYTES`]
    /// into one read without allocating per-block location tables.
    fn read_block_names(
        &self,
        layout: &Layout,
        blocks: &mut BodyBlocks,
        max_named_blocks: Option<usize>,
    ) -> Result<(), Error> {
        let block_count = max_named_blocks.map_or(blocks.as_slice().len(), |limit| {
            limit.min(blocks.as_slice().len())
        });
        if !blocks.as_slice()[..block_count]
            .iter()
            .any(|block| block.name().is_some())
        {
            return Ok(());
        }
        layout.require_prefix_hashes();
        let mut current_chunk = layout.chunk(1);
        let mut block_index = 0;
        while block_index < block_count {
            let Some(first_line) = blocks
                .as_slice()
                .get(block_index)
                .and_then(|block| block.name().map(|name| name.line().as_u32()))
            else {
                block_index += 1;
                continue;
            };
            if !current_chunk.is_some_and(|chunk| chunk.has_line(first_line)) {
                current_chunk = layout.chunk(first_line);
            }
            let Some(chunk) = current_chunk.filter(|chunk| chunk.has_line(first_line)) else {
                block_index += 1;
                continue;
            };
            let mut batch_last_line = first_line;
            let mut batch_last_end = chunk.line_end(first_line);
            let mut scan = block_index + 1;
            while scan < block_count {
                let Some(next_line) = blocks
                    .as_slice()
                    .get(scan)
                    .and_then(|block| block.name().map(|name| name.line().as_u32()))
                else {
                    scan += 1;
                    continue;
                };
                if !chunk.has_line(next_line) || next_line < batch_last_line {
                    break;
                }
                if next_line > batch_last_line {
                    let gap = chunk.line_start(next_line).distance_from(batch_last_end);
                    if gap.is_none_or(|gap| gap > BLOCK_NAME_JOIN_GAP_BYTES) {
                        break;
                    }
                    batch_last_line = next_line;
                    batch_last_end = chunk.line_end(next_line);
                }
                scan += 1;
            }
            let Some(location) = layout.location_in_chunk(chunk, first_line, batch_last_line)
            else {
                block_index = scan;
                continue;
            };
            let loc_start = location.line_range().start().as_u32();
            self.read_text_with(&location, |text| {
                let mut next = block_index;
                for (number, line_text) in (loc_start..).zip(text.split_inclusive('\n')) {
                    while next < scan {
                        let Some(wanted) = blocks
                            .as_slice()
                            .get(next)
                            .and_then(|block| block.name().map(|name| name.line().as_u32()))
                        else {
                            next += 1;
                            continue;
                        };
                        if wanted < number {
                            next += 1;
                            continue;
                        }
                        if wanted != number {
                            break;
                        }
                        blocks.extract_name(next, LineTerminator::strip(line_text));
                        next += 1;
                    }
                    if next >= scan {
                        break;
                    }
                }
            })?;
            block_index = scan;
        }
        Ok(())
    }
}

/// Reads runs of lines of one layout back, those planned beforehand that lie close together
/// at once. How the file is read decides nothing about a run: its chunk holds the bytes from
/// where its decoding starts through its last line, decoded from its own start in the initial
/// state and checked to be the lines the scan saw.
#[derive(Debug)]
pub struct LineWindows<'a> {
    layout: &'a Layout,
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
    /// The stretches to read, in file order.
    stretches: Vec<ByteRange>,
    /// The stretch read last.
    held: Option<ReadWindow<'a>>,
    /// The range outside every stretch read last; does not push out the stretch held, which
    /// planned ranges after it still need.
    aside: Option<ReadWindow<'a>>,
}

impl<'a> LineWindows<'a> {
    /// The reader of `runs`, runs of lines of `layout` in line order, from the file of
    /// `reader`. Reads nothing yet.
    ///
    /// # Panics
    ///
    /// Panics when `layout` has no line values to check what is read against, or no decoding
    /// range for one of `runs`.
    #[must_use]
    #[track_caller]
    pub fn new(
        layout: &'a Layout,
        reader: &'a ChunkReader,
        pool: &'a ChunkPool,
        runs: impl IntoIterator<Item = LineRange>,
    ) -> Self {
        layout.require_prefix_hashes();
        let mut windows = Self {
            layout,
            reader,
            pool,
            stretches: Vec::new(),
            held: None,
            aside: None,
        };
        for lines in runs {
            windows.plan(layout.require_decoding_range(lines));
        }
        windows
    }

    /// The chunk of `lines` that [`LayoutReader::read_decoding_chunk`] gives, whether they
    /// were planned or not.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`LayoutReader::read_decoding_chunk`].
    pub fn read_decoding_chunk(&mut self, lines: LineRange) -> Result<Chunk<'_>, Error> {
        let bytes = self.layout.require_decoding_range(lines);
        let is_held = self.held.as_ref().is_some_and(|held| held.holds(bytes));
        let window = if is_held {
            &self.held
        } else if let Some(stretch) = self.stretch_around(bytes) {
            // Drop the previous lease before acquiring the next stretch so its buffer can be reused.
            self.held = None;
            self.held = Some(ReadWindow::read(self.reader, self.pool, stretch)?);
            &self.held
        } else {
            self.aside = None;
            self.aside = Some(ReadWindow::read(self.reader, self.pool, bytes)?);
            &self.aside
        };
        let Some(raw) = window.as_ref().and_then(|window| window.slice(bytes)) else {
            panic!("a stretch read does not hold the range asked");
        };
        let chunk = Chunk::from_exact_bytes(raw, bytes, self.reader.encoding());
        if !self.layout.holds_lines_of(&chunk, lines) {
            return Err(self.reader.changed_error().into());
        }
        Ok(chunk)
    }

    fn plan(&mut self, range: ByteRange) {
        if let Some(last) = self.stretches.last_mut()
            && let Some(joined) = Self::join(*last, range)
        {
            *last = joined;
            return;
        }
        self.stretches.push(range);
    }

    fn join(stretch: ByteRange, next: ByteRange) -> Option<ByteRange> {
        let gap = next.start().saturating_distance_from(stretch.end());
        ByteRange::new(stretch.start(), next.end().max(stretch.end()))
            .filter(|joined| gap <= WINDOW_JOIN_GAP_LEN && joined.len() <= WINDOW_STRETCH_MAX_LEN)
    }

    fn stretch_around(&self, bytes: ByteRange) -> Option<ByteRange> {
        let after = self
            .stretches
            .partition_point(|stretch| stretch.start() <= bytes.start());
        after
            .checked_sub(1)
            .and_then(|index| self.stretches.get(index))
            .copied()
            .filter(|stretch| bytes.end() <= stretch.end())
    }
}

/// The raw bytes of one stretch read into a buffer of the pool.
#[derive(Debug)]
struct ReadWindow<'p> {
    lease: ChunkLease<'p>,
    bytes: ByteRange,
}

impl<'p> ReadWindow<'p> {
    fn read(
        reader: &ChunkReader,
        pool: &'p ChunkPool,
        bytes: ByteRange,
    ) -> Result<Self, ChecksumError> {
        let lease = reader.read_raw(bytes, pool)?;
        Ok(Self { lease, bytes })
    }

    fn holds(&self, bytes: ByteRange) -> bool {
        self.bytes.start() <= bytes.start() && bytes.end() <= self.bytes.end()
    }

    fn slice(&self, bytes: ByteRange) -> Option<&[u8]> {
        let start = bytes.start().offset_from(self.bytes.start())?;
        let end = bytes.end().offset_from(self.bytes.start())?;
        self.lease.buffered_bytes().get(start..end)
    }
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::io::{Seek, SeekFrom, Write};
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::{ChunkFile, numbered_file_bytes, numbered_line, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::ScanPlan;
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::lines::{LineNumber, LineRange, RollingHash};
    use crate::document::layout::{ChunkSelection, LayoutOptions, LayoutScanner, LineCounter};

    use crate::error::Error;

    use super::{LayoutReader, LineWindows, WINDOW_JOIN_GAP_LEN, WINDOW_STRETCH_MAX_LEN};

    #[test]
    fn read_text_returns_the_location_lines_until_the_file_changes() {
        let bytes = numbered_file_bytes();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("lines.txt");
        std::fs::write(&path, &bytes).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let seam = layout.chunks.get(1).unwrap().byte_start();
        let before = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap();
        let after = layout.line_index().line_number(seam).unwrap();
        let locations = layout.locations(LineRange::new(before, after).unwrap());
        assert_eq!(locations.len(), 2);
        let layout_reader = LayoutReader::new(&reader, &pool);
        for location in &locations {
            let text = layout_reader
                .read_text_with(location, str::to_owned)
                .unwrap();
            let mut expected = String::new();
            let range = location.line_range();
            for number in range.start().as_u32()..=range.end().as_u32() {
                expected.push_str(&numbered_line(number));
            }
            assert_eq!(text, expected);
        }
        let location = locations.first().unwrap();
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(location.byte_range().start().as_u64()))
            .unwrap();
        file.write_all(b"M").unwrap();
        file.sync_all().unwrap();
        let error = layout_reader
            .read_text_with(location, str::to_owned)
            .unwrap_err();
        match error {
            Error::Checksum(ChecksumError::Changed { path: error_path }) => {
                assert_eq!(error_path, path);
            }
            other => {
                panic!("expected Error::Checksum(ChecksumError::Changed), got {other:?}")
            }
        }
    }

    #[test]
    fn file_of_only_a_utf8_bom_reads_back_as_the_scan_saw_it() {
        let file = ChunkFile::write(&[0xEF, 0xBB, 0xBF], utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        assert_eq!(layout.line_count(), 1);
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        let all = LineRange::first_lines(LineNumber::new(1).unwrap());
        let locations = layout.locations(all);
        assert_eq!(locations.len(), 1);
        let text = layout_reader
            .read_text_with(&locations[0], str::to_owned)
            .unwrap();
        assert_eq!(text, "");
        let owned = layout_reader
            .read_owned_lines(&layout, &locations[0])
            .unwrap();
        assert_eq!(owned.as_str(), "");
    }

    #[test]
    fn owned_lines_are_the_lines_read_back() {
        let iso = FileEncoding::from_str("iso-2022-jp").unwrap();
        let gbk = FileEncoding::from_str("gbk").unwrap();
        let samples = [
            (b"alpha\r\nbeta\r\ngamma\r\n".to_vec(), utf8()),
            (
                {
                    let mut bytes = vec![0xEF, 0xBB, 0xBF];
                    bytes.extend_from_slice(b"alpha\r\nend");
                    bytes
                },
                utf8(),
            ),
            (crate::document::fixture::encode_bytes(gbk, "甲\r\n乙"), gbk),
            (
                crate::document::fixture::encode_bytes(iso, "alpha\r\n日\n"),
                iso,
            ),
        ];
        for (encoded, encoding) in samples {
            let file = ChunkFile::write(&encoded, encoding);
            let pool = ChunkPool::new();
            let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
            let options = LayoutOptions {
                format: FileFormat::Plain,
                plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
            };
            let layout =
                LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                    .scan(options)
                    .unwrap();
            let layout_reader = LayoutReader::new(file.reader(), &pool);
            let all = LineRange::first_lines(LineNumber::new(layout.line_count()).unwrap());
            for location in layout.locations(all) {
                let raw = layout_reader
                    .read_text_with(&location, str::to_owned)
                    .unwrap();
                assert_eq!(
                    raw.len() as u64,
                    layout.decoded_bytes(location.line_range()),
                    "{encoding}"
                );
                let owned = layout_reader.read_owned_lines(&layout, &location).unwrap();
                assert_eq!(owned.as_str(), raw, "{encoding}");
            }
        }
    }

    #[test]
    fn read_line_detects_same_length_modification_by_hash() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("line.txt");
        let original = "alpha-line\nbeta-line\n";
        std::fs::write(&path, original).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        let pool = ChunkPool::new();
        let layout_reader = LayoutReader::new(&reader, &pool);
        let bytes = ByteRange::new(ByteOffset::new(0), ByteOffset::new(11)).unwrap();
        let expected_hash = RollingHash::hash_lines("alpha-line\n");
        let read = layout_reader
            .read_line(bytes, ByteOffset::new(0), expected_hash)
            .unwrap();
        assert_eq!(read, "alpha-line\n");

        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        file.write_all(b"omega-line\n").unwrap();
        file.sync_all().unwrap();
        let error = layout_reader
            .read_line(bytes, ByteOffset::new(0), expected_hash)
            .unwrap_err();
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
    }

    #[test]
    fn read_decoding_chunk_rejects_a_same_length_rewrite() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("line.txt");
        std::fs::write(&path, "alpha KEEP\n").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let layout_reader = LayoutReader::new(&reader, &pool);
        let lines = LineRange::first_lines(LineNumber::new(1).unwrap());
        let read = layout_reader.read_decoding_chunk(&layout, lines).unwrap();
        assert_eq!(read.text().as_str(), "alpha KEEP\n");
        drop(read);
        std::fs::write(&path, "omega KEEP\n").unwrap();
        let error = layout_reader
            .read_decoding_chunk(&layout, lines)
            .unwrap_err();
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
        assert!(
            !error.to_string().contains("bytes there are not"),
            "{error}"
        );
    }

    /// The layout has no row for the line: nothing was read, so nothing says the file changed.
    #[test]
    #[should_panic(expected = "the layout has no bytes for the lines to read")]
    fn line_the_layout_does_not_have_panics() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("line.txt");
        std::fs::write(&path, "only\n").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let _ = LayoutReader::new(&reader, &pool)
            .read_decoding_chunk(&layout, LineRange::from(LineNumber::new(9).unwrap()));
    }

    #[test]
    #[should_panic(expected = "the scan plan built no prefix-hash column")]
    fn scan_without_prefix_hashes_cannot_read_owned_lines() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("line.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::OUTPUT_BYTES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let location = layout.locations(LineRange::first_lines(LineNumber::new(1).unwrap()));
        let layout_reader = LayoutReader::new(&reader, &pool);
        let Some(location) = location.first() else {
            panic!("locations must still name the line when prefix hashes are missing");
        };
        let _ = layout_reader.read_owned_lines(&layout, location);
    }

    #[test]
    #[should_panic(expected = "the scan plan built no written column")]
    fn scan_without_written_bytes_cannot_size_owned_lines() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("line.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let location = layout.locations(LineRange::first_lines(LineNumber::new(2).unwrap()))[0];
        let _ = LayoutReader::new(&reader, &pool).read_owned_lines(&layout, &location);
    }

    #[test]
    fn read_block_names_matches_fresh_extract_across_joined_and_separated_reads() {
        use crate::document::layout::body::{BlockNameMode, BodyBlockCutter};

        // Build a plain-text document with two blocks near each other (within 16 KiB) and a
        // third block separated by > 16 KiB so both joined and separate reads are exercised.
        let mut content = String::new();
        content.push_str("Alpha block.\n\n");
        for _ in 0..40 {
            content.push_str("padding line for first block area\n");
        }
        content.push_str("\nBeta block.\n\n");
        for _ in 0..600 {
            content.push_str("far filler line exceeding sixteen kilobytes of gap between blocks\n");
        }
        content.push_str("\nGamma block.\n");

        let file = ChunkFile::write(content.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::ROOT_BLOCKS,
        };
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        let layout_reader = LayoutReader::new(file.reader(), &pool);

        let mut root_cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let from_root = layout_reader
            .read_body_blocks(&layout.root(), &mut root_cutter)
            .unwrap()
            .clone();
        assert_ne!(from_root.as_slice(), []);
        assert_eq!(
            from_root.name_text(&from_root.as_slice()[0]),
            Some("Alpha block.")
        );

        let parallel_options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES,
        };
        let parallel_layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(parallel_options)
                .unwrap();
        let mut fresh_cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let from_fresh = layout_reader
            .read_body_blocks(&parallel_layout.root(), &mut fresh_cutter)
            .unwrap();
        assert_eq!(from_root, *from_fresh);
    }

    #[test]
    fn read_block_names_skips_unindexed_leading_block_without_dropping_following_names() {
        use crate::document::format::LineKind;
        use crate::document::layout::body::{
            BlockNameMode, BodyBlockCutter, BodyLine, TopicScoringMode,
        };

        let mut md = String::from("# First\n\n");
        let first_body = format!("First block.{}\n", " ".repeat(5000));
        let second_body = format!("Second block.{}\n", " ".repeat(5000));
        md.push_str(&first_body);
        md.push_str("\n# Second\n\n");
        md.push_str(&second_body);
        let md_file = ChunkFile::write(md.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let count_report = LineCounter::new(md_file.reader(), &pool, &worker_pool)
            .count(
                Some(0),
                false,
                |_| ChunkSelection {
                    finding: (),
                    file_offsets: Vec::new(),
                },
                |(), _| {},
            )
            .unwrap();
        let selected_options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let second_body_line = LineNumber::new(7).unwrap();
        let selected_layout = LayoutScanner::new(
            md_file.reader(),
            &pool,
            &worker_pool,
            &ScanScratchPool::new(),
        )
        .scan_sections(selected_options, &[second_body_line], &count_report.summary)
        .unwrap();
        assert!(selected_layout.chunk(3).is_none());
        assert!(selected_layout.chunk(7).is_some());

        let mut two_blocks = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Skip);
        two_blocks.start(TopicScoringMode::Measure, 7, md.len() as u64);
        let first_start = "# First\n\n".len() as u64;
        let first_end = first_start + first_body.len() as u64;
        let second_start = md.find("Second block.").unwrap() as u64;
        let second_end = md.len() as u64;
        two_blocks.push(&BodyLine {
            number: LineNumber::new(3).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(first_start), ByteOffset::new(first_end))
                .unwrap(),
            kind: LineKind::Text,
            text: first_body.trim_end_matches('\n'),
        });
        two_blocks.push(&BodyLine {
            number: LineNumber::new(4).unwrap(),
            bytes: ByteRange::new(ByteOffset::new(first_end), ByteOffset::new(first_end + 1))
                .unwrap(),
            kind: LineKind::Blank,
            text: "",
        });
        two_blocks.push(&BodyLine {
            number: second_body_line,
            bytes: ByteRange::new(ByteOffset::new(second_start), ByteOffset::new(second_end))
                .unwrap(),
            kind: LineKind::Text,
            text: second_body.trim_end_matches('\n'),
        });
        let mut blocks = two_blocks.finish().clone();
        assert_eq!(blocks.as_slice().len(), 2);
        let md_reader = LayoutReader::new(md_file.reader(), &pool);
        md_reader
            .read_block_names(&selected_layout, &mut blocks, None)
            .unwrap();
        assert_eq!(blocks.name_text(&blocks.as_slice()[0]), None);
        assert_eq!(
            blocks.name_text(&blocks.as_slice()[1]),
            Some("Second block.")
        );
    }

    fn line_range(first: u32, last: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(first).unwrap(),
            LineNumber::new(last).unwrap(),
        )
        .unwrap()
    }

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    #[test]
    fn line_windows_join_stretches_up_to_gap_and_max_length() {
        let gap = WINDOW_JOIN_GAP_LEN;
        assert_eq!(
            LineWindows::join(byte_range(0, 10), byte_range(10 + gap, 20 + gap)),
            Some(byte_range(0, 20 + gap))
        );
        assert_eq!(
            LineWindows::join(byte_range(0, 10), byte_range(11 + gap, 21 + gap)),
            None
        );
        let half = WINDOW_STRETCH_MAX_LEN / 2;
        assert!(LineWindows::join(byte_range(0, half), byte_range(half, half + half)).is_some());
        assert!(
            LineWindows::join(byte_range(0, half), byte_range(half, half + half + 1)).is_none()
        );
    }

    #[test]
    fn line_windows_runs_that_start_decoding_earlier_match_alone_reads() {
        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        let file = ChunkFile::write(b"a\x1b$BF|\nK\\\nF|\x1b(B x\nplain\nlast\n", iso);
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(LayoutOptions {
                    format: FileFormat::Plain,
                    plan: ScanPlan::PREFIX_HASHES,
                })
                .unwrap();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        let planned = [line_range(1, 1), line_range(3, 3), line_range(5, 5)];
        let mut windows = layout_reader.line_windows(&layout, planned);
        for run in [
            line_range(1, 1),
            line_range(2, 2),
            line_range(3, 3),
            line_range(3, 4),
            line_range(5, 5),
        ] {
            let alone = layout_reader.read_decoding_chunk(&layout, run).unwrap();
            let chunk = windows.read_decoding_chunk(run).unwrap();
            assert_eq!(chunk.byte_range(), alone.byte_range(), "{run:?}");
            assert_eq!(chunk.text().as_str(), alone.text().as_str(), "{run:?}");
            assert!(!chunk.text().as_str().contains('\u{fffd}'), "{run:?}");
        }
    }

    #[test]
    fn line_windows_fail_only_on_rewritten_runs_and_panic_past_end() {
        let file = ChunkFile::write(b"one\ntwo\nthree\nfour\n", utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(LayoutOptions {
                    format: FileFormat::Plain,
                    plan: ScanPlan::PREFIX_HASHES,
                })
                .unwrap();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        std::fs::write(file.reader().path(), b"one\nTWO\nthree\nFOUR\n").unwrap();
        let mut windows = layout_reader.line_windows(
            &layout,
            [line_range(1, 1), line_range(3, 3), line_range(4, 4)],
        );
        assert!(windows.read_decoding_chunk(line_range(1, 1)).is_ok());
        assert!(windows.read_decoding_chunk(line_range(3, 3)).is_ok());
        let error = windows.read_decoding_chunk(line_range(4, 4)).unwrap_err();
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
        let past = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = layout_reader.line_windows(&layout, [line_range(9, 9)]);
        }));
        assert!(past.is_err());
    }
}
