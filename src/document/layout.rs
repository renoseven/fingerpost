// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The layout of a document: what a scan keeps of it without its text. Its lines, their
//! numbers, kinds and endings, and the columns of the line tables seen as one, their offsets
//! and their values; its headings and sections; the section a line is in; where to read a run
//! of lines back and how many bytes a line writes out; the plan of what a scan builds; the
//! scan that builds the layout from the file's chunks, in the format it is written in, in
//! parallel where the encoding allows, and splices new lines into it; reading lines back by
//! where they are, and the blocks of a section's own body worked out from its lines read back;
//! and the error of a scan that cannot finish.

mod body;
mod layout_reader;
mod line_counter;
mod lines;
mod read_location;
mod scanner;
mod sections;

pub use body::{BlockNameMode, BodyBlock, BodyBlockCutter, BodyBlocks};
pub use layout_reader::{LayoutReader, LineWindows};
pub use line_counter::{
    ChunkFinding, ChunkSelection, CountedLine, LineCountReport, LineCountSummary, LineCounter,
};
pub use lines::{
    LineEnding, LineHashes, LineIndex, LineNumber, LineRange, LineRangeSet, RollingHash,
    coalesce_sorted, covers_range, decoded_line_count, merge_ranges_in_place, merge_sorted_ranges,
    subtract_sorted, subtract_sorted_many,
};
pub use read_location::ReadLocation;
pub use scanner::{LayoutScanner, LayoutSplicer, LineReplacement, ScanScratchPool};
pub use sections::{Heading, HeadingSteps, HeadingTable, Section, SectionSummary};

use std::path::Path;

use bitflags::bitflags;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::checksum::RangeHash;
use crate::document::chunk::Chunk;
use crate::document::encoding::{FileEncoding, LineTerminator};
use crate::document::format::FileFormat;
use crate::error::Error;

use lines::ChunkLines;
use read_location::DecodedSizes;

/// The greatest number of lines a file may have: 16,777,215 (24 bits).
pub const MAX_LINE_COUNT: u32 = (1 << 24) - 1;

/// Checks that `line_count`, counted so far for `path`, is not over [`MAX_LINE_COUNT`], and
/// returns it as `u32`. Reads nothing.
///
/// # Errors
///
/// Returns [`Error::TooManyLines`] when it is over.
pub fn check_line_count(path: &Path, line_count: u64) -> Result<u32, Error> {
    u32::try_from(line_count)
        .ok()
        .filter(|&count| count <= MAX_LINE_COUNT)
        .ok_or_else(|| Error::TooManyLines {
            path: path.to_owned(),
            max_lines: MAX_LINE_COUNT,
        })
}

bitflags! {
    /// What a scan requests besides the line offsets and kinds. This chooses columns,
    /// not which lines are indexed: a section scan can build prefix hashes for the
    /// selected runs without ever folding a whole-file hash. Each column of the line
    /// tables is allocated once per chunk, at the chunk's line count. A part that needs
    /// another carries its bit: `NORMALIZED_HEADINGS` carries `HEADINGS`, and
    /// `PREFIX_HASHES` carries `FILE_HASH`. `LayoutReader::read_body_blocks` builds blocks on
    /// demand, except for plain text scanned with `ROOT_BLOCKS`.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
    pub struct ScanPlan: u16 {
        /// The heading table, the text of a chunk's headings in one buffer they share.
        const HEADINGS = 1;
        /// The normalized text of each heading, which headings are compared by, worked out in
        /// the scan; without it a heading normalizes its text when it is compared.
        const NORMALIZED_HEADINGS = (1 << 1) | Self::HEADINGS.bits();
        /// The lines that did not decode in the file's encoding.
        const MALFORMED_LINES = 1 << 6;
        /// Fold line hashes, giving a file hash only with whole-file coverage.
        const FILE_HASH = 1 << 7;
        /// The rolling hash of each chunk through each of its lines.
        const PREFIX_HASHES = (1 << 8) | Self::FILE_HASH.bits();
        /// The written column: the prefix sum of the bytes the lines write out.
        const OUTPUT_BYTES = 1 << 9;
        /// The checksum of each chunk's own bytes, taken when the chunk is first read.
        const CHECKSUMS = 1 << 10;
        /// The blocks of the whole file's own body cut in the scan's one pass, for a format
        /// without headings, plain text, whose one body is the whole file: the chunks are
        /// scanned in order and each line handed to the cutter of bodies as it is scanned. A
        /// format with headings ignores it; its bodies are read back when they are needed.
        const ROOT_BLOCKS = 1 << 11;
    }
}

/// A requested line range clipped to the file, ready to be intersected with the
/// chunk tables. Construction checks coverage: lines past the file, an empty file,
/// and a range that starts after it ends are empty. Columns are checked separately
/// when a query needs them.
#[derive(Debug, Clone, Copy)]
struct IndexedRange {
    first: u32,
    last: u32,
}

impl IndexedRange {
    /// The indexed window of `lines` on a file of `line_count` lines. Empty when the
    /// request misses the file.
    fn new(lines: LineRange, line_count: u32) -> Self {
        let first = lines.start().as_u32();
        let last = lines.end().as_u32().min(line_count);
        if first > last || line_count == 0 {
            Self { first: 1, last: 0 }
        } else {
            Self { first, last }
        }
    }

    fn is_empty(self) -> bool {
        self.first > self.last
    }
}

/// Which lines the tables cover, independently of the columns requested by `ScanPlan`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutCoverage {
    /// Every line, including the case of an empty file.
    WholeFile,
    /// Only the selected runs. There may be gaps before and between them. With no
    /// runs, `lines_after` counts the entire file.
    SelectedSections { lines_after: u32 },
}

/// The layout of a file: what one scan found in it. It is plain data: it owns its tables,
/// borrows no reader or thread pool, holds no chunk and copies no text. It has no public
/// constructor; only `LayoutScanner` and `LayoutSplicer` build one.
///
/// The line tables stay one per chunk, shared with the layouts spliced from this one; a line
/// is found by its chunk first, then within the chunk's table. Their columns are seen as one
/// through [`Layout::line_index`] and [`WholeFile::hashes`]; a column the scan plan did not ask for
/// is not there.
#[derive(Debug)]
pub struct Layout {
    /// The encoding the file was scanned in.
    encoding: FileEncoding,
    /// The format the file was scanned as.
    format: FileFormat,
    /// What the scan built.
    plan: ScanPlan,
    coverage: LayoutCoverage,
    /// The bytes of the byte order mark at the start of the file; 0 without one.
    bom_len: usize,
    /// Whether the file's first line opened a provisional block, one that is only a block when
    /// it is closed, and no line closed it, as
    /// [`crate::document::format::Format::is_unclosed_provisional_opener`] says: a Markdown file that
    /// starts with a `---` that no `---` closes.
    has_unclosed_opener: bool,
    /// How many lines end with LF alone.
    lf_count: u64,
    /// How many lines end with CRLF.
    crlf_count: u64,
    /// Whether the last line ends with a newline; set for a file without lines.
    ends_with_newline: bool,
    /// The value of all the file's lines, folded only for a whole-file scan with
    /// [`ScanPlan::FILE_HASH`].
    file_hash: RollingHash,
    /// The checksum of each chunk's own bytes, in file order, taken when the chunk was first
    /// read, when the plan asked for [`ScanPlan::CHECKSUMS`]; none for a spliced layout, whose
    /// file is not written yet.
    checksums: Vec<RangeHash>,
    /// The headings of the file, in line order, when they were built.
    headings: HeadingTable,
    /// The blocks of the whole file's own body, when the scan cut them in its one pass: a file
    /// without headings, plain text, scanned with [`ScanPlan::ROOT_BLOCKS`].
    root_blocks: Option<BodyBlocks>,
    /// The lines that do not start in the encoding's initial state, in order.
    non_initial_lines: Vec<LineNumber>,
    /// The lines that did not decode in the file's encoding, in order, when lines were built.
    malformed_lines: Vec<LineNumber>,
    /// A file offset on the line of the first NUL after the file's first 8192 bytes, as
    /// `ChunkText::unexpected_nul_line_anchor` gives it.
    unexpected_nul_line_anchor: Option<ByteOffset>,
    /// The line tables of the chunks, in file order.
    chunks: Vec<ChunkLines>,
}

impl Layout {
    /// The layout of a file without lines yet, in `encoding` and as `options` scans it, with
    /// room for the `chunk_count` chunks to be merged in.
    fn empty(
        encoding: FileEncoding,
        options: LayoutOptions,
        coverage: LayoutCoverage,
        chunk_count: usize,
    ) -> Self {
        Self {
            encoding,
            format: options.format,
            plan: options.plan,
            coverage,
            bom_len: 0,
            has_unclosed_opener: false,
            lf_count: 0,
            crlf_count: 0,
            ends_with_newline: true,
            file_hash: RollingHash::EMPTY,
            checksums: Vec::new(),
            headings: HeadingTable::default(),
            root_blocks: None,
            non_initial_lines: Vec::new(),
            malformed_lines: Vec::new(),
            unexpected_nul_line_anchor: None,
            chunks: Vec::with_capacity(chunk_count),
        }
    }

    /// Appends one scanned chunk's line table and per-chunk metadata at `lines_before`.
    /// Whole-file layouts accumulate line-ending counts and cross-chunk hashes.
    #[expect(
        clippy::too_many_arguments,
        reason = "centralizes Layout assembly from ChunkScanState without exposing raw fields"
    )]
    fn append_chunk(
        &mut self,
        lines: lines::LineTable,
        line_count: u32,
        lines_before: u32,
        own: ByteRange,
        lf_count: u64,
        crlf_count: u64,
        ends_with_newline: bool,
        bom_and_opener: Option<(usize, bool)>,
        unexpected_nul_line_anchor: Option<ByteOffset>,
        malformed: impl Iterator<Item = LineNumber>,
        non_initial: impl Iterator<Item = LineNumber>,
    ) {
        self.unexpected_nul_line_anchor = self
            .unexpected_nul_line_anchor
            .or(unexpected_nul_line_anchor);
        let base = if self.covers_whole_file() {
            self.lf_count += lf_count;
            self.crlf_count += crlf_count;
            let base = self.file_hash;
            self.file_hash = base.concat(lines.total_hash(), line_count);
            base
        } else {
            RollingHash::EMPTY
        };
        if let Some((bom_len, has_unclosed_opener)) = bom_and_opener {
            self.bom_len = bom_len;
            self.has_unclosed_opener = has_unclosed_opener;
        }
        let Some(chunk_lines) = ChunkLines::new(
            std::sync::Arc::new(lines),
            lines_before,
            own,
            base,
            u32::try_from(crlf_count).unwrap_or(u32::MAX),
        ) else {
            return;
        };
        self.ends_with_newline = ends_with_newline;
        self.malformed_lines.extend(malformed);
        self.non_initial_lines.extend(non_initial);
        self.chunks.push(chunk_lines);
    }

    /// Installs the finished heading table on this layout.
    fn set_headings(&mut self, headings: HeadingTable) {
        self.headings = headings;
    }

    /// Installs the whole-file checksums and root blocks produced by a full scan.
    fn set_whole_file_extras(
        &mut self,
        checksums: Vec<RangeHash>,
        root_blocks: Option<BodyBlocks>,
    ) {
        self.checksums = checksums;
        self.root_blocks = root_blocks;
    }

    /// Installs the blocks of a plain-text file's one body, cut again after a splice.
    fn set_root_blocks(&mut self, root_blocks: BodyBlocks) {
        self.root_blocks = Some(root_blocks);
        self.plan |= ScanPlan::ROOT_BLOCKS;
    }

    /// Finalizes a selected-sections layout with trailing line count and file-end newline flag.
    fn finish_selected_sections(&mut self, lines_after: u32, ends_with_newline: bool) {
        self.coverage = LayoutCoverage::SelectedSections { lines_after };
        self.ends_with_newline = ends_with_newline;
    }

    /// The encoding the file was scanned in.
    #[must_use]
    pub fn encoding(&self) -> &FileEncoding {
        &self.encoding
    }

    /// The format the file was scanned as.
    #[must_use]
    pub fn format(&self) -> FileFormat {
        self.format
    }

    /// Whether this layout built every column and table in `plan`.
    #[must_use]
    pub fn has_plan(&self, plan: ScanPlan) -> bool {
        self.plan.contains(plan)
    }

    /// Whether this layout guarantees coverage of every line, independently of the
    /// columns requested. A selection may happen to include every row without
    /// accumulating whole-file statistics.
    #[must_use]
    pub fn covers_whole_file(&self) -> bool {
        self.coverage == LayoutCoverage::WholeFile
    }

    /// Borrows the tables for operations that require whole-file coverage; `None` when this
    /// layout covers only selected sections.
    #[must_use]
    pub fn whole_file(&self) -> Option<WholeFile<'_>> {
        self.covers_whole_file()
            .then_some(WholeFile { layout: self })
    }

    /// Lightweight content version of a whole-file layout that carried [`ScanPlan::FILE_HASH`],
    /// used to decide whether an upgraded layout represents the same file bytes without keeping
    /// the older layout alive.
    #[must_use]
    pub fn content_version(&self) -> Option<LayoutVersion> {
        if !self.covers_whole_file() || !self.has_plan(ScanPlan::FILE_HASH) {
            return None;
        }
        let checksums = self
            .has_plan(ScanPlan::CHECKSUMS)
            .then(|| self.checksums.clone());
        Some(LayoutVersion {
            file_hash: self.file_hash,
            file_end: self.file_end(),
            line_count: self.line_count(),
            heading_count: self.headings.len(),
            unexpected_nul_line_anchor: self.unexpected_nul_line_anchor,
            checksums,
        })
    }

    /// Whether this layout agrees with an earlier scan `previous` on the file's content,
    /// without allocating. Always checks line count and unexpected-NUL line; when both scans
    /// cover the whole file, aligns with [`LayoutVersion::matches`] on file end, NUL anchor,
    /// heading count (when both built headings), file hash, and chunk checksums.
    #[must_use]
    pub fn matches_previous_scan(&self, previous: &Self) -> bool {
        if self.line_count() != previous.line_count()
            || self.unexpected_nul_line() != previous.unexpected_nul_line()
        {
            return false;
        }
        if let (Some(current), Some(prev)) = (self.whole_file(), previous.whole_file()) {
            if self.file_end() != previous.file_end()
                || self.unexpected_nul_line_anchor != previous.unexpected_nul_line_anchor
            {
                return false;
            }
            if self.has_plan(ScanPlan::HEADINGS)
                && previous.has_plan(ScanPlan::HEADINGS)
                && self.headings.len() != previous.headings.len()
            {
                return false;
            }
            if self.has_plan(ScanPlan::FILE_HASH)
                && previous.has_plan(ScanPlan::FILE_HASH)
                && self.file_hash != previous.file_hash
            {
                return false;
            }
            if !prev.checksums().is_empty()
                && !current.checksums().is_empty()
                && current.checksums() != prev.checksums()
            {
                return false;
            }
        }
        true
    }

    /// Whether the scan built the prefix-hash column.
    #[must_use]
    pub fn has_prefix_hashes(&self) -> bool {
        self.plan.contains(ScanPlan::PREFIX_HASHES)
    }

    /// Panics when the scan built no prefix-hash column.
    #[track_caller]
    pub fn require_prefix_hashes(&self) {
        assert!(
            self.has_prefix_hashes(),
            "the scan plan built no prefix-hash column"
        );
    }

    /// Whether the scan built the written column.
    #[must_use]
    pub fn has_written(&self) -> bool {
        self.plan.contains(ScanPlan::OUTPUT_BYTES)
    }

    /// Panics when the scan built no written column.
    #[track_caller]
    pub fn require_written(&self) {
        assert!(self.has_written(), "the scan plan built no written column");
    }

    /// The number of lines in the file.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        let lines_after = match self.coverage {
            LayoutCoverage::WholeFile => 0,
            LayoutCoverage::SelectedSections { lines_after } => lines_after,
        };
        ChunkLines::last_indexed_line_number(&self.chunks) + lines_after
    }

    /// The column of the line offsets, with each line's kind and flags, seen across the
    /// chunks: every scan builds it.
    #[must_use]
    pub fn line_index(&self) -> LineIndex<'_> {
        LineIndex::new(&self.chunks, self.line_count())
    }

    /// The line values of this layout when the scan built the prefix-hash column. A layout of
    /// selected sections can still give the value of a run whose lines it indexed.
    #[must_use]
    pub fn line_hashes(&self) -> Option<LineHashes<'_>> {
        self.has_prefix_hashes()
            .then(|| LineHashes::new(&self.chunks, self.file_hash, self.line_count()))
    }

    /// Where the text of line `line` starts in the file: where the line starts, past the byte
    /// order mark on the first line; `None` past the end of the file.
    #[must_use]
    pub fn text_start(&self, line: LineNumber) -> Option<ByteOffset> {
        let start = self.line_index().line_offset(line)?;
        if line == LineNumber::FIRST {
            return Some(start.add_usize(self.bom_len));
        }
        Some(start)
    }

    /// The headings of the file, in line order; empty unless the scan built them.
    #[must_use]
    pub fn headings(&self) -> &[Heading] {
        self.headings.as_slice()
    }

    /// The sections of all headings of the file, in line order, constructed directly from the
    /// finalized heading table without binary searching.
    pub fn heading_sections(&self) -> impl Iterator<Item = Section<'_>> + '_ {
        (0..self.headings.len()).filter_map(|index| Section::at_heading(self, index))
    }

    /// The heading table of the file, with precomputed section boundaries and step matching.
    #[must_use]
    pub fn heading_table(&self) -> &HeadingTable {
        &self.headings
    }

    /// The whole file as one section, without a heading; the sections of its headings are
    /// reached from it through `Section::subsections`.
    #[must_use]
    pub fn root(&self) -> Section<'_> {
        Section::whole_file(self)
    }

    /// The sections `steps` lands on, in line order, via [`HeadingTable::resolve_steps`].
    #[must_use]
    pub fn resolve_heading_steps(&self, steps: &HeadingSteps) -> Vec<Section<'_>> {
        self.headings
            .resolve_steps(steps)
            .into_iter()
            .filter_map(|index| Section::at_heading(self, index))
            .collect()
    }

    /// The sections `steps` lands on as a single-section scope, in line order, via
    /// [`HeadingTable::resolve_scope`].
    #[must_use]
    pub fn resolve_heading_scope(&self, steps: &HeadingSteps) -> Vec<Section<'_>> {
        self.headings
            .resolve_scope(steps)
            .into_iter()
            .filter_map(|index| Section::at_heading(self, index))
            .collect()
    }

    /// The section of the heading starting on line `line`; `None` when the scan built no
    /// heading on it.
    #[must_use]
    pub fn section_starting_at(&self, line: LineNumber) -> Option<Section<'_>> {
        let headings = self.headings.as_slice();
        let index = headings.partition_point(|heading| heading.line_number() < line);
        headings
            .get(index)
            .filter(|heading| heading.line_number() == line)?;
        Section::at_heading(self, index)
    }

    /// The smallest section containing line `line`: the section of the nearest heading at or
    /// before it, found in the heading table alone. `None` before the first heading, in a
    /// file without headings or without headings built, and past the end of the file.
    #[must_use]
    pub fn section_containing(&self, line: LineNumber) -> Option<Section<'_>> {
        if line.as_u32() > self.line_count() {
            return None;
        }
        let after = self
            .headings
            .as_slice()
            .partition_point(|heading| heading.line_number() <= line);
        Section::at_heading(self, after.checked_sub(1)?)
    }

    /// The heading of the smallest section that encloses all of `lines` with its heading
    /// strictly above `lines.start()`. Uses binary search and the precomputed parent chain in
    /// O(log H + depth). `None` when `lines` extends past EOF, when no section encloses all
    /// of `lines`, or without headings built.
    #[must_use]
    pub fn enclosing_heading(&self, lines: LineRange) -> Option<&Heading> {
        if lines.end().as_u32() > self.line_count() {
            return None;
        }
        let headings = self.headings.as_slice();
        let above = headings.partition_point(|heading| heading.line_number() < lines.start());
        let mut cursor = above.checked_sub(1)?;
        let through = above
            + headings[above..].partition_point(|heading| heading.line_number() <= lines.end());
        loop {
            let heading = headings.get(cursor)?;
            if heading.section_heading_end() >= through {
                return Some(heading);
            }
            cursor = heading.parent_index()?;
        }
    }

    /// Where to read back the indexed lines of `lines`: one location for the
    /// part in each chunk of the scan, in order, with the part's bytes, where to start
    /// decoding it, and the value of its lines, from the value column; empty when none of the
    /// lines is indexed.
    #[must_use]
    pub fn locations(&self, lines: LineRange) -> Vec<ReadLocation> {
        let indexed = IndexedRange::new(lines, self.line_count());
        if indexed.is_empty() {
            return Vec::new();
        }
        let first = indexed.first;
        let last = indexed.last;
        ChunkLines::overlapping(&self.chunks, first, last)
            .filter_map(|chunk| {
                let part_first = first.max(chunk.first_line());
                let part_last = last.min(chunk.last_line());
                self.location_in_chunk(chunk, part_first, part_last)
            })
            .collect()
    }

    /// The single [`ReadLocation`] within `lines` that lies in the chunk holding `anchor`,
    /// without building locations for intervening chunks.
    #[must_use]
    pub fn location_containing(
        &self,
        lines: LineRange,
        anchor: LineNumber,
    ) -> Option<ReadLocation> {
        let indexed = IndexedRange::new(lines, self.line_count());
        let anchor = anchor.as_u32();
        if indexed.is_empty() || anchor < indexed.first || anchor > indexed.last {
            return None;
        }
        let chunk = ChunkLines::find(&self.chunks, anchor)?;
        let part_first = indexed.first.max(chunk.first_line());
        let part_last = indexed.last.min(chunk.last_line());
        self.location_in_chunk(chunk, part_first, part_last)
    }

    /// Where to read back the lines of `runs`, which are in line order and apart, reading the
    /// runs that lie close together at once: the locations [`Layout::locations`] gives each
    /// run, those in one chunk of the scan with at most `gap` bytes between one and the next
    /// joined into one location, from the first's first line through the last's last line,
    /// the lines between them included.
    #[must_use]
    pub fn joined_locations(&self, runs: &[LineRange], gap: u64) -> Vec<ReadLocation> {
        let mut joined = Vec::new();
        let mut open: Option<(ReadLocation, &ChunkLines, bool)> = None;
        let flush = |open: (ReadLocation, &ChunkLines, bool)| -> ReadLocation {
            let (location, chunk, was_merged) = open;
            if !was_merged {
                return location;
            }
            let lines = location.line_range();
            let hash = chunk
                .range_hash(lines.start().as_u32(), lines.end().as_u32())
                .unwrap_or(RollingHash::EMPTY);
            ReadLocation::new(lines, location.byte_range(), location.read_start(), hash)
        };
        let mut pieces = Vec::new();
        if let (Some(first_run), Some(last_run)) = (runs.first(), runs.last()) {
            let span = LineRange::new(first_run.start(), last_run.end()).unwrap_or(*first_run);
            let indexed = IndexedRange::new(span, self.line_count());
            if !indexed.is_empty() {
                for chunk in ChunkLines::overlapping(&self.chunks, indexed.first, indexed.last) {
                    for &run in runs {
                        let first = run.start().as_u32().max(chunk.first_line());
                        let last = run.end().as_u32().min(chunk.last_line());
                        if first > last {
                            continue;
                        }
                        let Some(line_range) = LineNumber::new(first)
                            .zip(LineNumber::new(last))
                            .and_then(|(start, end)| LineRange::new(start, end))
                        else {
                            continue;
                        };
                        let start = chunk.line_start(first);
                        let Some(byte_range) = ByteRange::new(start, chunk.line_end(last)) else {
                            continue;
                        };
                        let read_start = self.decoding_start(first).unwrap_or(start);
                        pieces.push((
                            ReadLocation::new(
                                line_range,
                                byte_range,
                                read_start,
                                chunk.range_hash(first, last).unwrap_or(RollingHash::EMPTY),
                            ),
                            chunk,
                        ));
                    }
                }
            }
        }
        pieces.sort_by_key(|(location, _)| location.line_range().start());
        for (location, chunk) in pieces {
            let lines = location.line_range();
            if let Some((ref mut open_location, open_chunk, ref mut was_merged)) = open {
                let open_lines = open_location.line_range();
                let gap_len = location
                    .byte_range()
                    .start()
                    .distance_from(open_location.byte_range().end());
                if open_chunk.first_line() == chunk.first_line()
                    && open_lines.end() < lines.start()
                    && gap_len.is_some_and(|gap_len| gap_len <= gap)
                    && let Some(extended_lines) = LineRange::new(open_lines.start(), lines.end())
                    && let Some(extended_bytes) = ByteRange::new(
                        open_location.byte_range().start(),
                        location.byte_range().end(),
                    )
                {
                    *open_location = ReadLocation::new(
                        extended_lines,
                        extended_bytes,
                        open_location.read_start(),
                        RollingHash::EMPTY,
                    );
                    *was_merged = true;
                    continue;
                }
            }
            if let Some(previous) = open.replace((location, chunk, false)) {
                joined.push(flush(previous));
            }
        }
        if let Some(previous) = open {
            joined.push(flush(previous));
        }
        joined
    }

    /// How much text reading `location` back decodes: from the line its read starts on through
    /// its last line, as [`Self::decoded_bytes`] counts them, and where its own lines start in
    /// that text. Worked out for one read, when it is made.
    #[must_use]
    pub fn decoded_sizes(&self, location: &ReadLocation) -> DecodedSizes {
        let lines = location.line_range();
        let read_start = location.read_start().min(location.byte_range().start());
        let start_line = if read_start >= location.byte_range().start() {
            lines.start()
        } else {
            self.line_index()
                .line_number(read_start)
                .unwrap_or(lines.start())
        };
        let Some(full) = LineRange::new(start_line, lines.end()) else {
            return DecodedSizes::new(0, 0);
        };
        let prefix_decoded_bytes = lines
            .start()
            .as_u32()
            .checked_sub(1)
            .and_then(LineNumber::new)
            .filter(|_| start_line < lines.start())
            .and_then(|previous| LineRange::new(start_line, previous))
            .map_or(0, |prefix| self.decoded_bytes(prefix));
        DecodedSizes::new(self.decoded_bytes(full), prefix_decoded_bytes)
    }

    /// The bytes line `line` writes out, its decoded text and one line feed, without a line
    /// number before it, in any encoding: the difference of two entries of the `written`
    /// column of its line table. 0 for an unindexed line.
    #[must_use]
    pub fn line_output_bytes(&self, line: LineNumber) -> u64 {
        let line = line.as_u32();
        self.chunk(line)
            .and_then(|chunk| chunk.range_output_bytes(line, line))
            .unwrap_or(0)
    }

    /// The bytes the indexed lines of `lines` write out: decoded text and one line
    /// feed each. Gaps between tables and lines past the file add nothing.
    #[must_use]
    pub fn range_output_bytes(&self, lines: LineRange) -> u64 {
        let indexed = IndexedRange::new(lines, self.line_count());
        if indexed.is_empty() {
            return 0;
        }
        let first = indexed.first;
        let last = indexed.last;
        ChunkLines::overlapping(&self.chunks, first, last)
            .map(|chunk| {
                chunk
                    .range_output_bytes(first.max(chunk.first_line()), last.min(chunk.last_line()))
                    .unwrap_or(0)
            })
            .sum()
    }

    /// Which terminator to use for replacement text at `line`. An unterminated last
    /// line inherits the previous line's terminator, or LF if there is none. A line
    /// past the end of the file is taken as the last line.
    #[must_use]
    pub fn replacement_terminator(&self, line: LineNumber) -> LineTerminator {
        let line_count = self.line_count();
        let line = line.as_u32().min(line_count);
        let ended = if line == line_count && !self.ends_with_newline {
            line.checked_sub(1)
        } else {
            Some(line)
        };
        let is_crlf =
            ended.is_some_and(|ended| self.chunk(ended).is_some_and(|chunk| chunk.is_crlf(ended)));
        if is_crlf {
            LineTerminator::Crlf
        } else {
            LineTerminator::Lf
        }
    }

    /// Whether the file has a NUL after its first 8192 bytes.
    #[must_use]
    pub fn has_unexpected_nul(&self) -> bool {
        self.unexpected_nul_line_anchor.is_some()
    }

    /// The line of the first NUL after the file's first 8192 bytes, if the file has one there.
    #[must_use]
    pub fn unexpected_nul_line(&self) -> Option<LineNumber> {
        self.unexpected_nul_line_anchor
            .and_then(|offset| self.line_index().line_number(offset))
    }

    /// The lines of `lines` that did not decode in the file's encoding, in order; empty unless
    /// the scan plan asked for [`ScanPlan::MALFORMED_LINES`].
    #[must_use]
    pub fn malformed_lines(&self, lines: LineRange) -> &[LineNumber] {
        let start = self
            .malformed_lines
            .partition_point(|&line| line < lines.start());
        let end = self
            .malformed_lines
            .partition_point(|&line| line <= lines.end());
        self.malformed_lines.get(start..end).unwrap_or_default()
    }

    /// What the layout holds: the plan it was scanned with, or what a splice kept of it.
    fn plan(&self) -> ScanPlan {
        self.plan
    }

    /// The blocks of the whole file's own body, when the scan cut them in its one pass.
    fn root_blocks(&self) -> Option<&BodyBlocks> {
        self.root_blocks.as_ref()
    }

    /// Whether the file's first line opened an unclosed provisional block.
    fn has_unclosed_opener(&self) -> bool {
        self.has_unclosed_opener
    }

    /// The last line number indexed across this layout's chunks (0 when no chunks are present).
    fn last_indexed_line_number(&self) -> u32 {
        ChunkLines::last_indexed_line_number(&self.chunks)
    }

    /// Whether `line` was recorded as starting outside the encoding's initial shift state.
    fn is_non_initial_line(&self, line: LineNumber) -> bool {
        self.non_initial_lines.binary_search(&line).is_ok()
    }

    /// Builds one [`ReadLocation`] for indexed lines `first_line..=last_line` within `chunk`.
    fn location_in_chunk(
        &self,
        chunk: &ChunkLines,
        first_line: u32,
        last_line: u32,
    ) -> Option<ReadLocation> {
        let line_range = LineRange::new(LineNumber::new(first_line)?, LineNumber::new(last_line)?)?;
        let start = chunk.line_start(first_line);
        let byte_range = ByteRange::new(start, chunk.line_end(last_line))?;
        let read_start = self.decoding_start(first_line).unwrap_or(start);
        Some(ReadLocation::new(
            line_range,
            byte_range,
            read_start,
            chunk
                .range_hash(first_line, last_line)
                .unwrap_or(RollingHash::EMPTY),
        ))
    }

    /// The bytes to read to decode the lines of `lines` that are in the file: from where the
    /// first is decoded from, as its location's `read_start` gives it, through the end of
    /// the last; `None` when none of them is in the file.
    #[must_use]
    fn decoding_range(&self, lines: LineRange) -> Option<ByteRange> {
        let bytes = self.line_index().byte_range(lines)?;
        let start = self
            .decoding_start(lines.start().as_u32())
            .unwrap_or(bytes.start());
        ByteRange::new(start, bytes.end())
    }

    /// [`Layout::decoding_range`] of lines the caller took from this layout.
    ///
    /// # Panics
    ///
    /// Panics when none of `lines` is in the file.
    #[track_caller]
    fn require_decoding_range(&self, lines: LineRange) -> ByteRange {
        self.decoding_range(lines)
            .unwrap_or_else(|| panic!("the layout has no bytes for the lines to read"))
    }

    /// Whether `chunk`, read from the decoding range of `lines`, holds the lines this layout
    /// was scanned from: every stretch of them the layout locates hashes as it did. Lines the
    /// layout cannot locate are not held.
    #[must_use]
    fn holds_lines_of(&self, chunk: &Chunk<'_>, lines: LineRange) -> bool {
        let text = chunk.text();
        let locations = self.locations(lines);
        !locations.is_empty() && locations.iter().all(|location| location.is_in(&text))
    }

    /// The end of the line that holds the last of the `overlap` bytes after `offset`, the end
    /// of a line: `offset` itself for none, the end of the file when they run past it.
    #[must_use]
    fn end_of_line_reached(&self, offset: ByteOffset, overlap: usize) -> ByteOffset {
        let Some(last) = overlap.checked_sub(1) else {
            return offset;
        };
        offset
            .checked_add_usize(last)
            .and_then(|last| self.line_index().line_number(last))
            .and_then(|line| self.line_end(line.as_u32()))
            .unwrap_or_else(|| self.file_end())
    }

    /// The bytes the lines `lines` take decoded, as read back: each line's text, a carriage
    /// return before a line feed kept, a newline the file has kept, and a last line that has
    /// no newline left without one. A byte order mark at the start of the file is not counted.
    /// Used for the indexed range of a read and any decoding prefix.
    #[must_use]
    fn decoded_bytes(&self, lines: LineRange) -> u64 {
        let indexed = IndexedRange::new(lines, self.line_count());
        if indexed.is_empty() {
            return 0;
        }
        let first = indexed.first;
        let last = indexed.last;
        let Some(present) = LineNumber::new(first)
            .zip(LineNumber::new(last))
            .and_then(|(start, end)| LineRange::new(start, end))
        else {
            return 0;
        };
        let text = self.range_output_bytes(present);
        let crlf = self.crlf_count_in(first, last);
        // The written column counts a line feed the last line does not have. An
        // unindexed last line adds nothing, so the subtraction is only for an
        // indexed last line.
        let unended = u64::from(
            last == self.line_count() && !self.ends_with_newline && self.chunk(last).is_some(),
        );
        text.checked_add(crlf)
            .and_then(|sum| sum.checked_sub(unended))
            .unwrap_or(0)
    }

    /// Where the file ends: the end of its last line.
    fn file_end(&self) -> ByteOffset {
        self.chunks
            .last()
            .map_or(ByteOffset::ZERO, ChunkLines::byte_end)
    }

    /// Where line `line` starts in the file; `None` past its end.
    fn line_start(&self, line: u32) -> Option<ByteOffset> {
        self.chunk(line).map(|chunk| chunk.line_start(line))
    }

    /// Where line `line` ends in the file, its newline included; `None` past its end.
    fn line_end(&self, line: u32) -> Option<ByteOffset> {
        self.chunk(line).map(|chunk| chunk.line_end(line))
    }

    /// How many lines from `first_line` through `last_line` inclusive end with CRLF.
    /// Uses O(1) fast paths for uniform-ending whole-file layouts and binary search for mixed
    /// or partial layouts.
    fn crlf_count_in(&self, first_line: u32, last_line: u32) -> u64 {
        if first_line > last_line {
            return 0;
        }
        if self.covers_whole_file() {
            if self.crlf_count == 0 {
                return 0;
            }
            if self.lf_count == 0 {
                let unended = u64::from(last_line == self.line_count() && !self.ends_with_newline);
                return u64::from(last_line - first_line + 1) - unended;
            }
        }
        ChunkLines::overlapping(&self.chunks, first_line, last_line)
            .map(|chunk| chunk.crlf_count(first_line, last_line))
            .sum()
    }

    /// Where to start decoding to read line `line` back: its start, or, in an encoding that
    /// switches by escape sequences, the start of the nearest line at or before it that
    /// starts in the initial state; `None` past the end of the file.
    fn decoding_start(&self, line: u32) -> Option<ByteOffset> {
        if !self.encoding.is_stateful() {
            return self.line_start(line);
        }
        let non_initial = self
            .non_initial_lines
            .get(
                ..self
                    .non_initial_lines
                    .partition_point(|other| other.as_u32() <= line),
            )
            .unwrap_or_default();
        let mut start = line;
        for other in non_initial.iter().rev() {
            if other.as_u32() != start {
                break;
            }
            start -= 1;
        }
        self.line_start(start.max(1))
    }

    /// The chunk that holds line `line`; `None` past the end of the file and for 0.
    fn chunk(&self, line: u32) -> Option<&ChunkLines> {
        ChunkLines::find(&self.chunks, line)
    }
}

/// A view of all the file's lines. Only a full scan or a splice can supply one.
#[derive(Debug, Clone, Copy)]
pub struct WholeFile<'a> {
    layout: &'a Layout,
}

impl<'a> WholeFile<'a> {
    /// The layout behind this view.
    #[must_use]
    pub fn layout(self) -> &'a Layout {
        self.layout
    }

    /// The line ending over all lines of the file.
    #[must_use]
    pub fn line_ending(self) -> LineEnding {
        match (self.layout.lf_count > 0, self.layout.crlf_count > 0) {
            (true, true) => LineEnding::Mixed,
            (false, true) => LineEnding::Crlf,
            (_, false) => LineEnding::Lf,
        }
    }

    /// The value of the whole file requires [`ScanPlan::FILE_HASH`]; individual
    /// lines and other runs also require [`ScanPlan::PREFIX_HASHES`].
    #[must_use]
    pub fn hashes(self) -> LineHashes<'a> {
        let layout = self.layout;
        LineHashes::new(&layout.chunks, layout.file_hash, layout.line_count())
    }

    /// Each chunk's checksum in file order, empty without [`ScanPlan::CHECKSUMS`]
    /// or for a splice not yet written.
    #[must_use]
    pub fn checksums(self) -> &'a [RangeHash] {
        &self.layout.checksums
    }
}

/// A whole-file content version snapshot produced by [`Layout::content_version`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutVersion {
    file_hash: RollingHash,
    file_end: ByteOffset,
    line_count: u32,
    heading_count: usize,
    unexpected_nul_line_anchor: Option<ByteOffset>,
    checksums: Option<Vec<RangeHash>>,
}

impl LayoutVersion {
    /// Whether `self` and `other` came from the same file content version.
    #[must_use]
    pub fn matches(&self, other: &Self) -> bool {
        let checksums_match = match (&self.checksums, &other.checksums) {
            (Some(left), Some(right)) => left == right,
            _ => true,
        };
        checksums_match
            && self.file_hash == other.file_hash
            && self.file_end == other.file_end
            && self.line_count == other.line_count
            && self.heading_count == other.heading_count
            && self.unexpected_nul_line_anchor == other.unexpected_nul_line_anchor
    }
}

/// The settings of one scan, made up by the caller for each scan: what the layout it builds is
/// scanned as and holds. Two scans of the same bytes with the same settings build the same
/// layout; how far a search reads on past each chunk is not among them.
#[derive(Debug, Clone, Copy)]
pub struct LayoutOptions {
    /// The format the document is written in.
    pub format: FileFormat,
    /// What to build besides the line offsets and kinds.
    pub plan: ScanPlan,
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::byte::ByteOffset;
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkReader};
    use crate::document::encoding::FileEncoding;
    use crate::document::encoding::LineTerminator;
    use crate::document::fixture::ChunkFile;
    use crate::document::fixture::utf8;
    use crate::document::format::FileFormat;
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::lines::{LineNumber, LineRange};
    use crate::error::Error;

    use super::line_counter::LineCountSummary;
    use super::lines::{ChunkLines, RollingHash};
    use super::{Heading, Layout, LayoutOptions, LayoutReader, LayoutScanner, ScanPlan};

    fn scan(bytes: &[u8], encoding: FileEncoding) -> Layout {
        scan_as(
            bytes,
            encoding,
            FileFormat::Plain,
            ScanPlan::MALFORMED_LINES,
        )
    }

    fn scan_markdown(text: &str, plan: ScanPlan) -> Layout {
        scan_as(text.as_bytes(), utf8(), FileFormat::Markdown, plan)
    }

    fn scan_as(bytes: &[u8], encoding: FileEncoding, markup: FileFormat, plan: ScanPlan) -> Layout {
        let file = ChunkFile::write(bytes, encoding);
        scan_reader_as(file.reader(), markup, plan)
    }

    fn scan_reader(reader: &ChunkReader) -> Layout {
        scan_reader_as(reader, FileFormat::Plain, ScanPlan::MALFORMED_LINES)
    }

    fn scan_reader_as(reader: &ChunkReader, format: FileFormat, plan: ScanPlan) -> Layout {
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format,
            plan: plan | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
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

    fn line_no(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn section_lines(layout: &Layout, line: u32) -> Option<LineRange> {
        layout
            .section_containing(line_no(line))
            .map(|section| section.line_range_or_first())
    }

    #[test]
    fn section_containing_is_the_smallest_section_a_line_is_in() {
        let text = "  # Title  \n\nbody of the title\n## Nested\nnested body\n# Next\nafter next\n";
        let layout = scan_markdown(text, ScanPlan::HEADINGS);
        assert_eq!(section_lines(&layout, 1), Some(lines(1, 5)));
        assert_eq!(section_lines(&layout, 3), Some(lines(1, 5)));
        assert_eq!(section_lines(&layout, 5), Some(lines(4, 5)));
        assert_eq!(section_lines(&layout, 7), Some(lines(6, 7)));
        assert_eq!(section_lines(&layout, 8), None);
        let heading = layout.section_containing(line_no(4)).unwrap();
        assert_eq!(heading.heading().map(Heading::text), Some("## Nested"));
    }

    #[test]
    fn section_containing_is_none_before_the_first_heading() {
        let text = "preamble\n# Title\nbody\n";
        let layout = scan_markdown(text, ScanPlan::HEADINGS);
        assert_eq!(section_lines(&layout, 1), None);
        assert_eq!(section_lines(&layout, 3), Some(lines(2, 3)));
        assert_eq!(
            layout
                .section_starting_at(line_no(3))
                .map(|s| s.line_range_or_first()),
            None
        );
    }

    #[test]
    fn only_indexed_duplicates_count_when_choosing_failure_context() {
        let layout = scan(b"a\nb\nc\na\nb\nd\n", utf8());
        let file = lines(1, 6);
        let hashes = layout.whole_file().unwrap().hashes();
        let index = hashes.build_anchor_index(file, [line_no(1), line_no(3)]);
        assert!(hashes.has_indexed_duplicate(file, lines(1, 1), line_no(1), &index));
        assert!(hashes.has_indexed_duplicate(file, lines(1, 2), line_no(1), &index));
        assert!(!hashes.has_indexed_duplicate(file, lines(1, 3), line_no(1), &index));
        assert!(!hashes.has_indexed_duplicate(file, lines(3, 3), line_no(3), &index));
        assert!(!hashes.has_indexed_duplicate(lines(1, 3), lines(1, 2), line_no(1), &index));
        let empty = hashes.build_anchor_index(file, []);
        assert!(!hashes.has_indexed_duplicate(file, lines(1, 1), line_no(1), &empty));
        assert!(!hashes.has_indexed_duplicate(file, lines(2, 3), line_no(1), &index));
    }

    #[test]
    fn scanned_line_starts_and_hashes_round_trip() {
        let text = "one\ntwo\r\nthree\n";
        let layout = scan(text.as_bytes(), utf8());
        let mut offset = 0u64;
        let mut starts = Vec::new();
        for with_ending in text.split_inclusive('\n') {
            starts.push(offset);
            offset += u64::try_from(with_ending.len()).unwrap();
        }
        assert_eq!(offset, u64::try_from(text.len()).unwrap());
        assert!(starts.len() >= 3);
        assert_eq!(layout.line_count(), u32::try_from(starts.len()).unwrap());
        let middle = starts.len() / 2;
        let index = layout.line_index();
        for i in [0, middle, starts.len() - 1] {
            let start = starts[i];
            let number = index.line_number(ByteOffset::new(start)).unwrap();
            assert_eq!(number.as_u32(), u32::try_from(i + 1).unwrap());
            assert_eq!(
                layout.line_start(number.as_u32()),
                Some(ByteOffset::new(start))
            );
        }
        assert_eq!(index.line_number(ByteOffset::new(offset)), None);
        assert_eq!(index.line_number(ByteOffset::new(offset + 1)), None);
        let all = lines(1, layout.line_count());
        assert_eq!(
            layout.whole_file().unwrap().hashes().range_hash(all),
            RollingHash::hash_lines(text).as_u64()
        );
    }

    fn output(layout: &Layout, line: u32) -> u64 {
        layout.line_output_bytes(LineNumber::new(line).unwrap())
    }

    #[test]
    fn matching_line_hashes_do_not_require_matching_terminators() {
        for (source, swapped) in [
            ("a\r\nb\nlast", "a\nb\r\nlast"),
            ("a\nb\r\nlast", "a\r\nb\nlast"),
        ] {
            let layout = scan(source.as_bytes(), utf8());
            let range = lines(1, 3);
            let location = layout.locations(range)[0];
            assert!(location.matches_line_hash(swapped));
            assert!(!location.matches_line_hash("a\nc\r\nlast"));
            assert_eq!(layout.range_output_bytes(range), 9);
            let bounds = layout.decoded_sizes(&location);
            assert_eq!(bounds.decoded_bytes(), 9);
            assert_eq!(bounds.prefix_decoded_bytes(), 0);
            assert_eq!(
                layout.replacement_terminator(line_no(3)),
                layout.replacement_terminator(line_no(2))
            );
        }
        let layout = scan(b"a\r\nlast", utf8());
        assert_eq!(
            layout.replacement_terminator(line_no(2)),
            LineTerminator::Crlf
        );
        assert_eq!(layout.line_output_bytes(line_no(2)), 5);
        assert_eq!(layout.decoded_bytes(lines(2, 2)), 4);
        assert_eq!(
            scan(b"", utf8()).replacement_terminator(line_no(1)),
            LineTerminator::Lf
        );
    }

    #[test]
    fn line_output_bytes_of_a_utf8_lf_line_is_its_file_length() {
        let bytes = b"alpha\nbeta\n";
        let layout = scan(bytes, utf8());
        assert_eq!(output(&layout, 1), 6);
        assert_eq!(output(&layout, 2), 5);
        assert_eq!(output(&layout, 3), 0);
    }

    #[test]
    fn line_output_bytes_of_a_utf8_crlf_line_drops_the_carriage_return() {
        let bytes = b"alpha\r\nbeta\r\n";
        let layout = scan(bytes, utf8());
        assert_eq!(output(&layout, 1), 6);
        assert_eq!(output(&layout, 2), 5);
    }

    #[test]
    fn line_output_bytes_of_a_last_line_without_a_newline_adds_one() {
        let bytes = b"alpha\nbeta";
        let layout = scan(bytes, utf8());
        assert_eq!(output(&layout, 1), 6);
        assert_eq!(output(&layout, 2), 5);
    }

    #[test]
    fn line_output_bytes_of_line_1_drops_a_utf8_byte_order_mark() {
        let bom = [0xEF, 0xBB, 0xBF];
        let mut lf = bom.to_vec();
        lf.extend_from_slice(b"alpha\nbeta\n");
        let layout = scan(&lf, utf8());
        assert_eq!(output(&layout, 1), 6);
        assert_eq!(output(&layout, 2), 5);

        let mut crlf = bom.to_vec();
        crlf.extend_from_slice(b"alpha\r\n");
        let layout = scan(&crlf, utf8());
        assert_eq!(u64::try_from(crlf.len()).unwrap(), 10);
        assert_eq!(output(&layout, 1), 6);

        let mut unended = bom.to_vec();
        unended.extend_from_slice(b"alpha");
        let layout = scan(&unended, utf8());
        assert_eq!(u64::try_from(unended.len()).unwrap(), 8);
        assert_eq!(output(&layout, 1), 6);
    }

    #[test]
    fn line_output_bytes_of_a_gbk_line_is_its_decoded_text() {
        let encoding = FileEncoding::from_str("gbk").unwrap();
        let bytes = crate::document::fixture::encode_bytes(encoding, "ok\n\u{4f60}\u{597d}\n");
        let layout = scan(&bytes, encoding);
        assert!(!layout.encoding().is_utf8());
        assert_eq!(output(&layout, 1), 3);
        assert_eq!(output(&layout, 2), 7);
        assert_eq!(output(&layout, 3), 0);
    }

    #[test]
    fn line_output_bytes_of_a_lossy_utf8_line_counts_the_replacement_character() {
        let mut bytes = b"alpha\n".to_vec();
        bytes.push(0xFF);
        bytes.extend_from_slice(b"beta\n");
        let layout = scan(&bytes, utf8());
        assert!(layout.encoding().is_utf8());
        assert_eq!(output(&layout, 1), 6);
        assert_eq!(output(&layout, 2), 8);
    }

    /// The bytes each line of `file` writes out, read back as `layout` locates it: its
    /// decoded text, without a CRLF's carriage return, and one line feed.
    fn written_lens(file: &ChunkFile, layout: &Layout) -> Vec<u64> {
        let pool = ChunkPool::new();
        let layout_reader = LayoutReader::new(file.reader(), &pool);
        (1..=layout.line_count())
            .map(|number| {
                let mut written = String::new();
                for location in layout.locations(lines(number, number)) {
                    let text = layout_reader
                        .read_text_with(&location, str::to_owned)
                        .unwrap();
                    for line in text.split_inclusive('\n') {
                        let content = line.strip_suffix('\n').map_or(line, |content| {
                            content.strip_suffix('\r').unwrap_or(content)
                        });
                        written.push_str(content);
                        written.push('\n');
                    }
                }
                u64::try_from(written.len()).unwrap()
            })
            .collect()
    }

    #[test]
    fn written_column_is_the_bytes_each_line_writes_out_in_every_encoding() {
        let gbk = FileEncoding::from_str("gbk").unwrap();
        let utf16 = FileEncoding::from_str("utf-16le").unwrap();
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("alpha\r\n€—\nend\n".as_bytes());
        let mut lossy = b"alpha\n".to_vec();
        lossy.push(0xFF);
        lossy.extend_from_slice(b"beta\r\n\xE7\x94ok");
        let cases: Vec<(&str, Vec<u8>, FileEncoding)> = vec![
            ("utf-8", "alpha\n€—\n\n  \nend\n".into(), utf8()),
            ("utf-8 bom", bom, utf8()),
            ("crlf", "alpha\r\nbeta\r\n\r\ngamma\r\n".into(), utf8()),
            ("unended", "alpha\nbeta".into(), utf8()),
            (
                "gbk",
                crate::document::fixture::encode_bytes(gbk, "ok\n你好\r\n末"),
                gbk,
            ),
            (
                "utf-16le",
                crate::document::fixture::encode_bytes(utf16, "hi\r\n€—\n\nend"),
                utf16,
            ),
            ("lossy utf-8", lossy, utf8()),
        ];
        for (name, bytes, encoding) in cases {
            let file = ChunkFile::write(&bytes, encoding);
            let layout = scan_reader(file.reader());
            assert!(layout.line_count() >= 2, "{name}");
            let expected = written_lens(&file, &layout);
            for (number, &len) in (1..).zip(&expected) {
                assert_eq!(output(&layout, number), len, "{name} {number}");
                assert_eq!(
                    layout.range_output_bytes(lines(number, number)),
                    len,
                    "{name} {number}"
                );
            }
            let all = lines(1, layout.line_count());
            assert_eq!(
                layout.range_output_bytes(all),
                expected.iter().sum::<u64>(),
                "{name}"
            );
            assert_eq!(
                layout.range_output_bytes(lines(layout.line_count() + 1, layout.line_count() + 3)),
                0,
                "{name}"
            );
        }
    }

    #[test]
    fn range_output_bytes_adds_up_across_chunks() {
        const LINE_LEN: usize = 64;
        let line_count = 12 * 1024 * 1024 / LINE_LEN;
        let mut bytes = Vec::with_capacity(line_count * LINE_LEN);
        for number in 0..line_count {
            let start = bytes.len();
            bytes.extend_from_slice(format!("L{number:07} ").as_bytes());
            bytes.resize(start + LINE_LEN - 2, b'x');
            bytes.extend_from_slice(b"\r\n");
        }
        let layout = scan(&bytes, utf8());
        assert!(layout.chunks.len() > 1);
        let written = u64::try_from(LINE_LEN).unwrap() - 1;
        let total = u64::from(layout.line_count());
        assert_eq!(total, u64::try_from(line_count).unwrap());
        assert_eq!(
            layout.range_output_bytes(lines(1, layout.line_count())),
            total * written
        );
        let seam = layout.chunks[1].first_line() - 1;
        assert_eq!(
            layout.range_output_bytes(lines(seam - 1, seam + 3)),
            5 * written
        );
        assert_eq!(
            layout.range_output_bytes(lines(seam + 1, seam + 1)),
            written
        );
    }

    #[test]
    fn prefix_hash_in_a_chunk_includes_previous_chunks() {
        const LINE_LEN: usize = 64;
        let line_count = 12 * 1024 * 1024 / LINE_LEN;
        let mut bytes = Vec::with_capacity(line_count * LINE_LEN);
        for number in 0..line_count {
            let start = bytes.len();
            bytes.extend_from_slice(format!("L{:07} ", number % 1000).as_bytes());
            bytes.resize(start + LINE_LEN - 1, b'x');
            bytes.push(b'\n');
        }
        let layout = scan(&bytes, utf8());
        assert!(layout.chunks.len() > 1);
        let seam = layout.chunks[1].first_line() - 1;
        let total = layout.line_count();
        for (first, last) in [
            (1, 1),
            (1, 30),
            (2, seam),
            (seam, seam),
            (seam - 4, seam + 4),
            (seam + 1, seam + 1),
            (seam + 1, seam + 29),
            (seam + 7, total),
            (total, total),
            (1, total),
        ] {
            let count = last - first + 1;
            let before = |count: u32| {
                ChunkLines::find(&layout.chunks, count)
                    .map_or(RollingHash::EMPTY, |chunk| chunk.file_prefix_hash(count))
            };
            let from_start = before(last).without_prefix(before(first - 1), count);
            assert_eq!(
                layout
                    .whole_file()
                    .unwrap()
                    .hashes()
                    .range_hash(lines(first, last)),
                from_start.as_u64(),
                "{first}-{last}"
            );
        }
    }

    fn scan_plan(bytes: &[u8], plan: ScanPlan) -> Layout {
        let file = ChunkFile::write(bytes, utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan,
        };
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    fn scan_sections(text: &str, found: &[u32]) -> Layout {
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        let summary = LineCountSummary {
            line_count: u32::try_from(text.lines().count()).unwrap(),
            ends_with_newline: text.is_empty() || text.ends_with('\n'),
            unexpected_nul_line_anchor: None,
            unexpected_nul_line: None,
            checksums: Vec::new(),
        };
        let found: Vec<LineNumber> = found.iter().copied().map(line_no).collect();
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan_sections(options, &found, &summary)
            .unwrap()
    }

    #[test]
    fn decoded_bytes_of_an_unindexed_last_line_without_a_newline_does_not_underflow() {
        let layout = scan_sections("# One\nhit\n# Two\nlast", &[2]);
        assert!(!layout.covers_whole_file());
        assert_eq!(layout.line_count(), 4);
        assert!(layout.line_index().line_offset(line_no(4)).is_none());
        assert_eq!(layout.decoded_bytes(lines(4, 4)), 0);
        let indexed_last = (1..=4)
            .rev()
            .find(|&number| layout.line_index().line_offset(line_no(number)).is_some())
            .unwrap();
        assert_eq!(
            layout.decoded_bytes(lines(1, 4)),
            layout.decoded_bytes(lines(1, indexed_last))
        );
        let whole = scan(b"# One\nhit\n# Two\nlast", utf8());
        assert_eq!(whole.decoded_bytes(lines(4, 4)), 4);
    }

    #[test]
    fn missing_written_column_is_not_a_zero_length_line() {
        let layout = scan_plan(b"alpha\nbeta\n", ScanPlan::PREFIX_HASHES);
        assert!(!layout.has_written());
        let file = ChunkFile::write(b"alpha\nbeta\n", utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES,
        };
        let scanned =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        let location = scanned.locations(lines(1, 2))[0];
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = LayoutReader::new(file.reader(), &pool).read_owned_lines(&scanned, &location);
        }));
        assert!(panic.is_err());
        let with_column = scan_plan(
            b"alpha\nbeta\n",
            ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        );
        assert_eq!(with_column.line_output_bytes(line_no(1)), 6);
        assert_eq!(with_column.decoded_bytes(lines(1, 2)), 11);
    }

    #[test]
    fn missing_prefix_hash_column_is_not_an_empty_hash() {
        let layout = scan_plan(b"alpha\nbeta\n", ScanPlan::OUTPUT_BYTES);
        assert!(!layout.has_prefix_hashes());
        let file = ChunkFile::write(b"alpha\nbeta\n", utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::OUTPUT_BYTES,
        };
        let scanned =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        let location = scanned.locations(lines(1, 1))[0];
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = LayoutReader::new(file.reader(), &pool).read_owned_lines(&scanned, &location);
        }));
        assert!(panic.is_err());
        let _ = location;
        let with_column = scan_plan(
            b"alpha\nbeta\n",
            ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        );
        let location = with_column.locations(lines(1, 1))[0];
        assert!(location.matches_line_hash("alpha\n"));
        assert!(!location.matches_line_hash("omega\n"));
    }

    #[test]
    fn empty_files_oversized_ranges_and_unended_last_lines_stay_consistent() {
        let empty = scan(b"", utf8());
        assert_eq!(empty.line_count(), 0);
        assert_eq!(empty.locations(lines(1, 1)), []);
        assert_eq!(empty.range_output_bytes(lines(1, 9)), 0);
        assert_eq!(empty.decoded_bytes(lines(1, 1)), 0);

        let unended = scan(b"alpha\nbeta", utf8());
        assert_eq!(unended.decoded_bytes(lines(1, 2)), 10);
        assert_eq!(unended.decoded_bytes(lines(2, 2)), 4);
        assert_eq!(unended.decoded_bytes(lines(1, 1)), 6);
        assert_eq!(unended.range_output_bytes(lines(1, 99)), 11);

        let oversized = scan(b"a\nb\nc\n", utf8());
        assert_eq!(oversized.locations(lines(1, 99)).len(), 1);
        assert_eq!(
            oversized.locations(lines(1, 99))[0].line_range(),
            lines(1, 3)
        );
        assert_eq!(oversized.locations(lines(9, 12)), []);
        assert_eq!(oversized.decoded_bytes(lines(9, 12)), 0);
    }

    #[test]
    fn full_scan_and_a_section_reread_give_the_same_bytes() {
        let text = "# One\nhit\n# Two\nlast";
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &worker_pool, &scratch);
        let whole = scanner.scan(options).unwrap();
        let summary = LineCountSummary {
            line_count: 4,
            ends_with_newline: false,
            unexpected_nul_line_anchor: None,
            unexpected_nul_line: None,
            checksums: Vec::new(),
        };
        let selected = scanner
            .scan_sections(options, &[line_no(2)], &summary)
            .unwrap();
        let reader = LayoutReader::new(file.reader(), &pool);
        let range = lines(1, 2);
        let whole_text: String = whole
            .locations(range)
            .iter()
            .map(|location| reader.read_text_with(location, str::to_owned).unwrap())
            .collect();
        let selected_text: String = selected
            .locations(range)
            .iter()
            .map(|location| reader.read_text_with(location, str::to_owned).unwrap())
            .collect();
        assert_eq!(whole_text, selected_text);
        assert_eq!(whole_text, "# One\nhit\n");
        for location in selected.locations(range) {
            let owned = reader.read_owned_lines(&selected, &location).unwrap();
            assert_eq!(
                owned.as_str(),
                reader.read_text_with(&location, str::to_owned).unwrap()
            );
        }
    }

    #[test]
    fn verify_line_count_allows_up_to_twenty_four_bits() {
        let path = std::path::Path::new("sample.txt");
        let most = u64::from(super::MAX_LINE_COUNT);
        assert_eq!(most, 16_777_215);
        assert_eq!(
            super::check_line_count(path, most).unwrap(),
            super::MAX_LINE_COUNT
        );
        let error = super::check_line_count(path, most + 1).unwrap_err();
        assert!(matches!(error, Error::TooManyLines { .. }), "{error:?}");
        assert!(error.to_string().ends_with("more than 16777215 lines"));
    }
}
