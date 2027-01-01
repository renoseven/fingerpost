// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The scan that builds a layout: the file's chunks read by position and scanned, in parallel
//! where the encoding allows, then merged in order; what a scan gives; the tables a chunk
//! fills; the scan of only the sections that hold some lines; and new lines spliced into a
//! layout.

mod boundary;
mod chunk_headings;
mod chunk_scan_state;
mod old_lines;
mod section_scanner;
mod splicer;

pub use splicer::{LayoutSplicer, LineReplacement};

use std::sync::atomic::{AtomicU64, Ordering};

use crate::base::byte::ByteRange;
use crate::base::pool::{Lease, Pool, Reusable};
use crate::base::worker::WorkerPool;
use crate::document::checksum::{ChecksumError, RangeHash};
use crate::document::chunk::{ChunkLease, ChunkPool, ChunkReader, ChunkText};
use crate::document::encoding::DecodingState;
use crate::document::format::{FileFormat, Format, MarkdownFormat, PlainFormat};
use crate::error::Error;

use super::body::{BlockNameMode, BodyBlockCutter, BodyBlocks, TopicScoringMode};
use super::layout_reader::LayoutReader;
use super::line_counter::LineCountSummary;
use super::lines::{LineNumber, LineRange};
use super::sections::HeadingTableBuilder;
use super::{Layout, LayoutCoverage, LayoutOptions, MAX_LINE_COUNT, ScanPlan, check_line_count};

use boundary::RescanMode;
use chunk_scan_state::ChunkScanState;
use section_scanner::SectionScanner;

/// The bytes past which a scratch's table is dropped instead of kept: 8 MiB, as for a chunk's
/// buffers.
const SCRATCH_MAX_BYTES: usize = 8 * 1024 * 1024;

/// What the scan of one chunk notes on its way: a table of indexes, first those of the line
/// feeds of its own text, found in one walk before its lines are recorded, then the chunk's
/// heading lines packed with their levels as the lines are classified. A scan lends the table
/// out emptied and gives it back when the chunk is done; the table is never grown in place,
/// but made anew when a chunk has more lines than it has room for.
#[derive(Debug, Default)]
pub struct ScanScratch {
    indexes: Vec<usize>,
}

impl ScanScratch {
    /// The table of indexes, emptied, still owned by this scratch so an early return keeps it.
    #[must_use]
    pub fn indexes(&mut self) -> &mut Vec<usize> {
        self.indexes.clear();
        &mut self.indexes
    }

    /// Whether the table has grown past [`SCRATCH_MAX_BYTES`].
    fn is_oversized(&self) -> bool {
        self.indexes.capacity() * size_of::<usize>() > SCRATCH_MAX_BYTES
    }
}

impl Reusable for ScanScratch {
    fn is_reusable(&self) -> bool {
        !self.is_oversized()
    }

    fn reset(&mut self) {
        self.indexes.clear();
    }
}

/// Reusable pool of [`ScanScratch`] tables owned by a `Fingerpost` instance.
pub type ScanScratchPool = Pool<ScanScratch>;

/// An RAII lease of a [`ScanScratch`] from a [`ScanScratchPool`].
pub type ScanScratchLease<'p> = Lease<'p, ScanScratch>;

/// What [`LayoutScanner::scan_chunks`] gives: the layout, and what the per-chunk closure gave
/// for each chunk, in chunk order.
#[derive(Debug)]
pub struct LayoutScan<T> {
    /// The layout of the file.
    pub layout: Layout,
    /// One finding per chunk, in chunk order.
    pub findings: Vec<T>,
}

/// The scan: reads the chunks of a [`ChunkReader`] by position into chunks of a
/// [`ChunkPool`], has [`ChunkScanState`] build each chunk's tables, on the threads of a
/// [`WorkerPool`] when the file has more than one chunk and its encoding has no escape
/// state, each job with a scratch from a [`ScanScratchPool`], and merges them in order into
/// a [`Layout`].
#[derive(Debug, Clone, Copy)]
pub struct LayoutScanner<'a> {
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
    worker_pool: &'a WorkerPool,
    scratch_pool: &'a ScanScratchPool,
}

impl<'a> LayoutScanner<'a> {
    /// Scans `reader` into chunks from `pool`, using `worker_pool` and job-local scratch
    /// borrowed from `scratch_pool`.
    #[must_use]
    pub fn new(
        reader: &'a ChunkReader,
        pool: &'a ChunkPool,
        worker_pool: &'a WorkerPool,
        scratch_pool: &'a ScanScratchPool,
    ) -> Self {
        Self {
            reader,
            pool,
            worker_pool,
            scratch_pool,
        }
    }

    /// Scans the file into a layout: [`LayoutScanner::scan_chunks`] with a closure that finds
    /// nothing.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`] of reading a chunk,
    /// [`ChecksumError::Changed`] when two adjacent chunks do not join, and
    /// [`Error::TooManyLines`] when the chunks scanned so far hold more lines than a file
    /// may have.
    pub fn scan(&self, options: LayoutOptions) -> Result<Layout, Error> {
        self.scan_chunks(options, 0, |_chunk_text: &ChunkText<'_>| ())
            .map(|scan| scan.layout)
    }

    /// Scans the file into a layout, handing each chunk's text to `f` once the chunk is
    /// scanned, with `overlap` bytes read on past the chunk's own, 0 for none, which change
    /// nothing in the layout. The chunks may be scanned on several threads at once, so `f` is
    /// `Sync`, and what it gives goes back to the calling thread, so `T` is `Send`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`] of reading a chunk,
    /// [`ChecksumError::Changed`] when two adjacent chunks do not join, and
    /// [`Error::TooManyLines`] as soon as the chunks scanned so far hold more lines than a
    /// file may have, nothing being merged then.
    pub fn scan_chunks<T, F>(
        &self,
        mut options: LayoutOptions,
        overlap: usize,
        f: F,
    ) -> Result<LayoutScan<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        // Even a read-only scan must detect a rewrite of an already scanned chunk.
        options.plan.insert(ScanPlan::CHECKSUMS);
        match options.format {
            FileFormat::Markdown => {
                self.scan_chunks_as::<MarkdownFormat, T, F>(options, overlap, f)
            }
            FileFormat::Plain => self.scan_chunks_as::<PlainFormat, T, F>(options, overlap, f),
        }
    }

    /// The layout of the sections that hold `found_lines`, lines of a file read as UTF-8 that
    /// `summary` describes, in order and each once, and found valid UTF-8 throughout. Every line
    /// of the file is classified first, as [`LayoutScanner::scan`] with `options` classifies
    /// it, chunk by chunk on the threads of the pool and walked again where a chunk's walk
    /// assumed what the chunks before showed false, but only the headings are kept, each with
    /// the classifier its line was classified from: no row, value or written length is kept
    /// for a line. Then the own lines of each section that holds one of `found_lines`, the whole
    /// file's before its first heading among them, are scanned again with `options` from that
    /// classifier, through the line of the next heading, reading on one line past it. The
    /// layout has every heading and line tables for those lines alone; the other lines of the
    /// file are counted and have none. Were the classifier of such a heading line not kept,
    /// the whole file would be scanned as [`LayoutScanner::scan`] scans it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`] of reading a chunk, and with
    /// [`ChecksumError::Changed`] when the file no longer has the lines `summary` describes, is no
    /// longer valid UTF-8, or two adjacent chunks do not join; the errors of
    /// [`LayoutScanner::scan`] when the whole file is scanned.
    pub fn scan_sections(
        &self,
        options: LayoutOptions,
        found_lines: &[LineNumber],
        summary: &LineCountSummary,
    ) -> Result<Layout, Error> {
        match options.format {
            FileFormat::Markdown => {
                self.scan_sections_as::<MarkdownFormat>(options, found_lines, summary)
            }
            FileFormat::Plain => {
                self.scan_sections_as::<PlainFormat>(options, found_lines, summary)
            }
        }
    }

    /// Reads the file's chunks as [`LayoutScanner::scan_chunks`] with `overlap` reads them and
    /// hands each one's text to `f`, without scanning them: what a call that already has the
    /// file's layout still has to search. On the threads of the pool when there is more than one
    /// chunk and the encoding has no escape state, otherwise one after another on this thread,
    /// each decoded from the state the one before leaves. What `f` gives for each chunk, in
    /// chunk order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`] of reading a chunk, and with
    /// [`ChecksumError::Changed`] when two adjacent chunks do not join.
    pub fn read_chunks<T, F>(&self, overlap: usize, f: F) -> Result<Vec<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        self.read_chunks_of(&self.nominal_ranges(), overlap, |chunk| {
            Ok(f(&chunk.text()))
        })
    }

    /// Reads the file's chunks as [`Self::read_chunks`] does, with `overlaps[i]` bytes past
    /// chunk `i`. The last chunk ignores its overlap past the end of the file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`Self::read_chunks`].
    ///
    /// # Panics
    ///
    /// Panics when `overlaps` is not as long as the chunk count.
    #[track_caller]
    pub fn read_chunks_with_overlaps<T, F>(&self, overlaps: &[usize], f: F) -> Result<Vec<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let nominals = self.nominal_ranges();
        assert_eq!(
            overlaps.len(),
            nominals.len(),
            "each chunk needs its own overlap past the seam"
        );
        self.read_chunks_of_each(&nominals, overlaps, |chunk| Ok(f(&chunk.text())))
    }

    /// Reads only the lines of `runs`, runs of lines of `layout` in line order and apart, cut
    /// where the chunks `layout` was scanned from meet, and hands the text of each stretch to
    /// `f` as [`LayoutScanner::read_chunks`] with `overlap` hands that of a chunk: what starts
    /// on the lines of `runs` is found there just as in the whole file. In an encoding with
    /// escape state a stretch may start some lines earlier, where its decoding does. On the
    /// same threads; what `f` gives for each stretch, in file order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`] of reading a stretch, and with
    /// [`ChecksumError::Changed`] when its lines are not those `layout` was scanned from.
    pub fn read_runs<T, F>(
        &self,
        layout: &Layout,
        runs: &[LineRange],
        overlap: usize,
        f: F,
    ) -> Result<Vec<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let layout_reader = LayoutReader::new(self.reader, self.pool);
        let locations: Vec<_> = runs
            .iter()
            .flat_map(|&lines| layout.locations(lines))
            .collect();
        self.map_pieces(&locations, |location| {
            let chunk = layout_reader.read_search_chunk(layout, location, overlap)?;
            Ok(f(&chunk.text()))
        })
    }

    /// Reads and scans every chunk with `M`'s classifier, merges them in order, and gives the
    /// layout with what `f` found in each chunk.
    fn scan_chunks_as<M, T, F>(
        &self,
        options: LayoutOptions,
        overlap: usize,
        f: F,
    ) -> Result<LayoutScan<T>, Error>
    where
        M: Format + Sync,
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let nominals = self.nominal_ranges();
        let ChunkScans {
            mut states,
            findings,
            checksums,
            root_blocks,
        } = self.scan_all::<M, T, F>(&nominals, options, overlap, &f)?;
        let encoding = self.reader.encoding();
        let overlap = overlap.max(1);
        boundary::reconcile_chunks(
            &mut states,
            &nominals,
            self.reader,
            self.worker_pool,
            self.scratch_pool,
            |scratch, nominal, start, mode| match mode {
                RescanMode::Wave(prior) => {
                    let decoding = prior.start_decoding_state();
                    let chunk = self.read_chunk(nominal, overlap, decoding)?;
                    if let Some(expected) = prior.checksum()
                        && chunk.checksum() != expected
                    {
                        return Err(self.reader.changed_error().into());
                    }
                    ChunkScanState::rescan(
                        &chunk,
                        start,
                        decoding,
                        encoding,
                        options,
                        Some(prior),
                        scratch,
                    )
                }
                RescanMode::RestartFirst(first) => {
                    let decoding = first.start_decoding_state();
                    let chunk = self.read_chunk(nominal, overlap, decoding)?;
                    if let Some(expected) = first.checksum()
                        && chunk.checksum() != expected
                    {
                        return Err(self.reader.changed_error().into());
                    }
                    ChunkScanState::scan(&chunk, Some(start), decoding, encoding, options, scratch)
                }
            },
        )?;
        let root_blocks = if options.format == FileFormat::Plain
            && options.plan.contains(ScanPlan::ROOT_BLOCKS)
            && root_blocks.is_none()
        {
            Some(self.cut_root_blocks(&states, &nominals, overlap)?)
        } else {
            root_blocks
        };
        let mut layout = Layout::empty(
            self.reader.encoding(),
            options,
            LayoutCoverage::WholeFile,
            states.len(),
        );
        let mut headings = HeadingTableBuilder::with_capacity(
            states.iter().map(ChunkScanState::heading_count).sum(),
        );
        for state in states {
            state.merge(&mut layout, &mut headings);
        }
        layout.set_headings(headings.finish());
        self.reader
            .verifier()
            .verify_unchanged(&checksums, self.worker_pool)?;
        layout.set_whole_file_extras(checksums, root_blocks);
        Ok(LayoutScan { layout, findings })
    }

    /// Only the heading walk can tell whether the selected runs can be scanned alone.
    fn scan_sections_as<M: Format + Sync>(
        &self,
        options: LayoutOptions,
        found_lines: &[LineNumber],
        summary: &LineCountSummary,
    ) -> Result<Layout, Error> {
        let nominals = self.nominal_ranges();
        let sections =
            SectionScanner::new(self.reader, self.pool, self.worker_pool, self.scratch_pool);
        match sections.scan::<M>(options, &nominals, found_lines, summary)? {
            Some(layout) => {
                self.reader.verifier().confirm_stamp_unchanged()?;
                Ok(layout)
            }
            None => self.scan(options),
        }
    }

    /// Reads and scans the chunks of `nominals`, taking each one's checksum when the plan asks
    /// for it and handing its text to `f`: on the worker pool when there is more than one chunk,
    /// more than one planned thread, and the encoding has no escape state, otherwise one after
    /// another on this thread, each starting in the escape state the one before left. Each
    /// thread notes in a scratch of its own. Plain text with [`ScanPlan::ROOT_BLOCKS`] cuts the
    /// blocks of its one body in this pass when the file is one chunk or the plan is one thread;
    /// otherwise they are cut after the chunks agree.
    fn scan_all<M, T, F>(
        &self,
        nominals: &[ByteRange],
        options: LayoutOptions,
        overlap: usize,
        f: &F,
    ) -> Result<ChunkScans<M, T>, Error>
    where
        M: Format,
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let encoding = self.reader.encoding();
        let line_count = AtomicU64::new(0);
        let cut_roots_in_pass = options.format == FileFormat::Plain
            && options.plan.contains(ScanPlan::ROOT_BLOCKS)
            && (nominals.len() <= 1 || self.worker_pool.threads().get() == 1);
        if nominals.len() > 1
            && !encoding.is_stateful()
            && !cut_roots_in_pass
            && self.worker_pool.threads().get() > 1
        {
            return self.scan_all_on_pool::<M, T, F>(nominals, options, overlap, f, &line_count);
        }
        self.scan_all_in_order::<M, T, F>(
            nominals,
            options,
            overlap,
            f,
            cut_roots_in_pass,
            &line_count,
        )
    }

    /// Scans `nominals` on the worker pool, each chunk from the initial decoding state.
    fn scan_all_on_pool<M, T, F>(
        &self,
        nominals: &[ByteRange],
        options: LayoutOptions,
        overlap: usize,
        f: &F,
        line_count: &AtomicU64,
    ) -> Result<ChunkScans<M, T>, Error>
    where
        M: Format,
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let encoding = self.reader.encoding();
        let Some(chunks) = self.worker_pool.try_map_init_until_stopped(
            nominals,
            || self.scratch_pool.take(),
            |scratch: &mut ScanScratchLease<'_>, &nominal, batch| -> Result<_, Error> {
                let chunk = self.read_chunk(nominal, overlap, DecodingState::INITIAL)?;
                let chunk_text = chunk.text();
                let state = ChunkScanState::scan_with_text(
                    &chunk,
                    chunk_text,
                    None,
                    DecodingState::INITIAL,
                    encoding,
                    options,
                    scratch,
                )?;
                let checksum = state
                    .checksum()
                    .filter(|_| options.plan.contains(ScanPlan::CHECKSUMS));
                let scanned = ChunkScan {
                    state,
                    checksum,
                    finding: f(&chunk_text),
                };
                let total = line_count
                    .fetch_add(u64::from(scanned.state.line_count()), Ordering::Relaxed)
                    + u64::from(scanned.state.line_count());
                if total > u64::from(MAX_LINE_COUNT) {
                    batch.stop();
                }
                Ok(scanned)
            },
        )?
        else {
            check_line_count(self.reader.path(), line_count.load(Ordering::Relaxed))?;
            panic!("a chunk was skipped before the line limit");
        };
        let mut scanned = ChunkScans::with_capacity(nominals.len(), options.plan);
        let mut lines = 0u64;
        for chunk in chunks {
            lines += u64::from(chunk.state.line_count());
            check_line_count(self.reader.path(), lines)?;
            scanned.push(chunk);
        }
        Ok(scanned)
    }

    /// Scans `nominals` one after another on this thread, each starting in the escape state
    /// the one before left. When `cut_roots` is true, the blocks of the one plain-text body
    /// are cut from the same chunk reads.
    fn scan_all_in_order<M, T, F>(
        &self,
        nominals: &[ByteRange],
        options: LayoutOptions,
        overlap: usize,
        f: &F,
        cut_roots: bool,
        line_count: &AtomicU64,
    ) -> Result<ChunkScans<M, T>, Error>
    where
        M: Format,
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let encoding = self.reader.encoding();
        let mut scanned = ChunkScans::with_capacity(nominals.len(), options.plan);
        let mut scratch = self.scratch_pool.take();
        let mut decoding = DecodingState::INITIAL;
        let mut cutter = cut_roots.then(|| {
            let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
            cutter.start(TopicScoringMode::Measure, 0, 0);
            cutter
        });
        let mut lines_before = 0u32;
        for &nominal in nominals {
            let chunk_lease = self.read_chunk(nominal, overlap, decoding)?;
            let chunk_text = chunk_lease.text();
            let state = ChunkScanState::scan_with_text(
                &chunk_lease,
                chunk_text,
                None,
                decoding,
                encoding,
                options,
                &mut scratch,
            )?;
            if let Some(cutter) = cutter.as_mut() {
                state.push_own_lines_to(&chunk_lease, &chunk_text, lines_before, cutter);
                lines_before = lines_before
                    .checked_add(state.line_count())
                    .unwrap_or_else(|| panic!("the file has more lines than can be counted"));
            }
            let checksum = state
                .checksum()
                .filter(|_| options.plan.contains(ScanPlan::CHECKSUMS));
            let chunk = ChunkScan {
                finding: f(&chunk_text),
                state,
                checksum,
            };
            line_count.fetch_add(u64::from(chunk.state.line_count()), Ordering::Relaxed);
            check_line_count(self.reader.path(), line_count.load(Ordering::Relaxed))?;
            decoding = chunk.state.end_decoding_state();
            scanned.push(chunk);
        }
        if let Some(mut cutter) = cutter {
            let _ = cutter.finish();
            scanned.root_blocks = Some(cutter.take_blocks());
        }
        Ok(scanned)
    }

    /// Cuts the blocks of a plain-text file's one body from the reconciled chunk states, reading
    /// each chunk again so the cutter sees the same lines the scan classified.
    fn cut_root_blocks<M: Format>(
        &self,
        states: &[ChunkScanState<M>],
        nominals: &[ByteRange],
        overlap: usize,
    ) -> Result<BodyBlocks, Error> {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        cutter.start(TopicScoringMode::Measure, 0, 0);
        let mut lines_before = 0u32;
        let encoding = self.reader.encoding();
        let mut decoding = DecodingState::INITIAL;
        for (state, &nominal) in states.iter().zip(nominals) {
            let chunk = self.read_chunk(nominal, overlap, decoding)?;
            if state.checksum() != Some(chunk.checksum()) {
                return Err(self.reader.changed_error().into());
            }
            let chunk_text = chunk.text();
            state.push_own_lines_to(&chunk, &chunk_text, lines_before, &mut cutter);
            lines_before = lines_before
                .checked_add(state.line_count())
                .unwrap_or_else(|| panic!("the file has more lines than can be counted"));
            decoding = if encoding.is_stateful() {
                state.end_decoding_state()
            } else {
                DecodingState::INITIAL
            };
        }
        let _ = cutter.finish();
        Ok(cutter.take_blocks())
    }

    /// The nominal ranges of the chunks the file is read in on the threads of the pool.
    fn nominal_ranges(&self) -> Vec<ByteRange> {
        self.reader
            .nominal_ranges(self.reader.split_thread_count(self.worker_pool))
    }

    /// Reads the chunks of `nominals`, which cover the file, as [`LayoutScanner::read_chunks`]
    /// does, until `f` fails on one.
    fn read_chunks_of<T, F>(
        &self,
        nominals: &[ByteRange],
        overlap: usize,
        f: F,
    ) -> Result<Vec<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkLease<'_>) -> Result<T, Error> + Sync,
    {
        let encoding = self.reader.encoding();
        if encoding.is_stateful() {
            let mut decoding = DecodingState::INITIAL;
            let mut joints = Vec::with_capacity(nominals.len());
            let mut findings = Vec::with_capacity(nominals.len());
            for &nominal in nominals {
                let chunk = self.read_chunk(nominal, overlap, decoding)?;
                decoding = encoding.end_state(chunk.as_bytes(), decoding);
                joints.push(chunk.joint());
                findings.push(f(&chunk)?);
            }
            self.reader.verify_joints(joints)?;
            return Ok(findings);
        }
        let pairs = self.map_pieces(nominals, |&nominal| {
            let chunk = self.read_chunk(nominal, overlap, DecodingState::INITIAL)?;
            Ok((f(&chunk)?, chunk.joint()))
        })?;
        let (findings, joints): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        self.reader.verify_joints(joints)?;
        Ok(findings)
    }

    /// Reads `nominals` with a per-chunk overlap.
    fn read_chunks_of_each<T, F>(
        &self,
        nominals: &[ByteRange],
        overlaps: &[usize],
        f: F,
    ) -> Result<Vec<T>, Error>
    where
        T: Send,
        F: Fn(&ChunkLease<'_>) -> Result<T, Error> + Sync,
    {
        let encoding = self.reader.encoding();
        if encoding.is_stateful() {
            let mut decoding = DecodingState::INITIAL;
            let mut joints = Vec::with_capacity(nominals.len());
            let mut findings = Vec::with_capacity(nominals.len());
            for (&nominal, &overlap) in nominals.iter().zip(overlaps) {
                let chunk = self.read_chunk(nominal, overlap, decoding)?;
                decoding = encoding.end_state(chunk.as_bytes(), decoding);
                joints.push(chunk.joint());
                findings.push(f(&chunk)?);
            }
            self.reader.verify_joints(joints)?;
            return Ok(findings);
        }
        let items: Vec<_> = nominals
            .iter()
            .copied()
            .zip(overlaps.iter().copied())
            .collect();
        let pairs = self.map_pieces(&items, |&(nominal, overlap)| {
            let chunk = self.read_chunk(nominal, overlap, DecodingState::INITIAL)?;
            Ok((f(&chunk)?, chunk.joint()))
        })?;
        let (findings, joints): (Vec<_>, Vec<_>) = pairs.into_iter().unzip();
        self.reader.verify_joints(joints)?;
        Ok(findings)
    }

    /// What `read` gives for each of `pieces` of the file, in order: on the threads of the pool
    /// when there is more than one and the encoding has no escape state, otherwise one after
    /// another on this thread.
    fn map_pieces<P, T, F>(&self, pieces: &[P], read: F) -> Result<Vec<T>, Error>
    where
        P: Sync,
        T: Send,
        F: Fn(&P) -> Result<T, Error> + Sync + Send,
    {
        if pieces.len() > 1 && !self.reader.encoding().is_stateful() {
            return self.worker_pool.try_map(pieces, read);
        }
        pieces.iter().map(read).collect()
    }

    /// Reads the chunk of `nominal`, reading `overlap` bytes on past it, its text decoded from
    /// `decoding`.
    fn read_chunk(
        &self,
        nominal: ByteRange,
        overlap: usize,
        decoding: DecodingState,
    ) -> Result<ChunkLease<'a>, ChecksumError> {
        self.reader.read_scan(nominal, overlap, decoding, self.pool)
    }
}

/// What the first scan of one chunk gives: its scan state, its checksum when the plan asks
/// for it, and what the per-chunk closure found in it.
struct ChunkScan<M: Format, T> {
    state: ChunkScanState<M>,
    checksum: Option<RangeHash>,
    finding: T,
}

/// What the first scan of the chunks gives, in chunk order: their scan states, their
/// checksums when the plan asks for them, and what the per-chunk closure found in each; and
/// the blocks of the whole file's one body when the scan cut them in its one pass.
struct ChunkScans<M: Format, T> {
    states: Vec<ChunkScanState<M>>,
    findings: Vec<T>,
    checksums: Vec<RangeHash>,
    root_blocks: Option<BodyBlocks>,
}

impl<M: Format, T> ChunkScans<M, T> {
    /// Room for `count` chunks, with a checksum each.
    fn with_capacity(count: usize, plan: ScanPlan) -> Self {
        Self {
            states: Vec::with_capacity(count),
            findings: Vec::with_capacity(count),
            checksums: Vec::with_capacity(if plan.contains(ScanPlan::CHECKSUMS) {
                count
            } else {
                0
            }),
            root_blocks: None,
        }
    }

    /// Takes in the next chunk.
    fn push(&mut self, chunk: ChunkScan<M, T>) {
        self.states.push(chunk.state);
        self.checksums.extend(chunk.checksum);
        self.findings.push(chunk.finding);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, OpenOptions};
    use std::io::{Seek, SeekFrom, Write};
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::{ChunkPool, ChunkReader, ChunkText};
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fingerprint::Fingerprint;
    use crate::document::fixture::{ChunkFile, encode_bytes};
    use crate::document::fixture::{line_range, utf8};
    use crate::document::format::{
        ClassifiedLine, FileFormat, Format, HeadingLevel, LineKind, MarkdownFormat,
    };
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::line_counter::LineCountSummary;
    use crate::document::layout::lines::{ChunkLines, LineEnding};
    use crate::document::layout::lines::{LineNumber, LineRange};
    use crate::document::layout::{Layout, LayoutCoverage, LayoutOptions, ScanPlan};
    use crate::error::Error;

    use super::BodyBlocks;
    use super::chunk_scan_state::ChunkScanState;
    use super::{LayoutScanner, LayoutSplicer, LineReplacement, SCRATCH_MAX_BYTES, ScanScratch};

    const LINE_LEN: usize = 64;
    const CONTENT_LEN: usize = LINE_LEN - 1;
    /// `file::chunk::CHUNK_SPLIT_MIN_LEN`: a shorter file is one chunk.
    const CHUNK_SPLIT_MIN_LEN: u64 = 8 * 1024 * 1024;
    /// `file::chunk::CHUNK_NOMINAL_LEN`: the nominal size of a chunk of a longer file.
    const CHUNK_NOMINAL_LEN: u64 = 4 * 1024 * 1024;

    fn line_no(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn markdown_options() -> LayoutOptions {
        LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        }
    }

    fn scan_reader(reader: &ChunkReader, threads: usize) -> Layout {
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(threads).unwrap()));
        let options = markdown_options();
        LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    fn scan_threaded(bytes: &[u8], threads: usize) -> Layout {
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        scan_reader(reader, threads)
    }

    fn summary(text: &str) -> LineCountSummary {
        LineCountSummary {
            line_count: u32::try_from(text.lines().count()).unwrap(),
            ends_with_newline: text.is_empty() || text.ends_with('\n'),
            unexpected_nul_line_anchor: None,
            unexpected_nul_line: None,
            checksums: Vec::new(),
        }
    }

    #[test]
    fn selected_sections_count_unindexed_lines_but_do_not_supply_file_totals() {
        let text = format!(
            "{}# Here\nhit\n# Next\n{}",
            "before\r\n".repeat(100),
            "after\n".repeat(17)
        );
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(reader, &pool, &workers, &scratch);
        let mut options = markdown_options();
        options.plan |= ScanPlan::OUTPUT_BYTES | ScanPlan::CHECKSUMS | ScanPlan::MALFORMED_LINES;
        let summary = summary(&text);
        let empty = scanner.scan_sections(options, &[], &summary).unwrap();
        assert_eq!(empty.line_count(), 120);
        assert_eq!(empty.headings().len(), 2);
        assert_eq!(ChunkLines::last_indexed_line_number(&empty.chunks), 0);
        assert!(empty.chunks.is_empty());
        assert!(!empty.covers_whole_file());

        let selected = scanner
            .scan_sections(options, &[line_no(102)], &summary)
            .unwrap();
        assert_eq!(
            selected.coverage,
            LayoutCoverage::SelectedSections { lines_after: 17 }
        );
        assert_eq!(ChunkLines::last_indexed_line_number(&selected.chunks), 103);
        assert_eq!(selected.line_count(), 120);
        let locations = selected.locations(line_range(1, 120));
        assert_eq!(locations.len(), 1);
        assert_eq!(locations[0].line_range(), line_range(101, 103));
        assert!(locations[0].matches_line_hash("# Here\nhit\n# Next\n"));
        assert!(selected.whole_file().is_none());
        let full = scanner.scan(options).unwrap();
        assert_eq!(full.plan, selected.plan);
        assert_eq!(full.whole_file().unwrap().line_ending(), LineEnding::Mixed);
        assert_eq!(full.locations(line_range(101, 103)), locations);
    }

    #[test]
    fn selected_runs_reaching_eof_can_still_have_gaps() {
        let text = "# One\nfirst\n# Two\nskip\n# Three\nlast";
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &workers, &scratch);
        let options = markdown_options();
        let layout = scanner
            .scan_sections(options, &[line_no(2), line_no(6)], &summary(text))
            .unwrap();
        assert_eq!(
            layout.coverage,
            LayoutCoverage::SelectedSections { lines_after: 0 }
        );
        assert_eq!(layout.line_count(), 6);
        assert_eq!(layout.line_index().line_offset(line_no(4)), None);
        assert!(layout.line_index().line_offset(line_no(6)).is_some());
        assert!(!layout.covers_whole_file());
    }

    #[test]
    fn selected_sections_cannot_supply_hashes_for_a_whole_file_fingerprint() {
        let text = "# One\nhit\n# Two\nskip\n";
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &workers, &scratch);
        let layout = scanner
            .scan_sections(markdown_options(), &[line_no(2)], &summary(text))
            .unwrap();
        assert!(layout.whole_file().is_none());
    }

    /// Classifies Markdown normally but deliberately saves no heading classifiers,
    /// so the test exercises the defensive full-scan fallback.
    #[derive(Clone, Default, PartialEq)]
    struct MissingClassifier(MarkdownFormat);

    impl Format for MissingClassifier {
        fn classify(&mut self, line: &str) -> ClassifiedLine {
            self.0.classify(line)
        }
        fn can_produce_heading(_: &str) -> bool {
            false
        }
        fn is_in_fence(&self) -> bool {
            self.0.is_in_fence()
        }
        fn is_in_provisional_block(&self) -> bool {
            self.0.is_in_provisional_block()
        }
        fn is_provisional_block_delimiter(line: &str) -> bool {
            MarkdownFormat::is_provisional_block_delimiter(line)
        }
        fn is_unclosed_provisional_opener(kind: LineKind, line: &str) -> bool {
            MarkdownFormat::is_unclosed_provisional_opener(kind, line)
        }
        fn is_reset_by(kind: LineKind) -> bool {
            MarkdownFormat::is_reset_by(kind)
        }
        fn strip_heading_marks(line: &str) -> &str {
            MarkdownFormat::strip_heading_marks(line)
        }
        fn heading_mark_level(line: &str) -> Option<HeadingLevel> {
            MarkdownFormat::heading_mark_level(line)
        }
        fn block_name_source(kind: LineKind, line: &str) -> Option<&str> {
            MarkdownFormat::block_name_source(kind, line)
        }
    }

    #[test]
    fn missing_heading_classifier_falls_back_to_whole_file() {
        let text = "before\r\n# Heading\nhit\n# Next\nafter";
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &workers, &scratch);
        let options = markdown_options();
        let layout = scanner
            .scan_sections_as::<MissingClassifier>(options, &[line_no(3)], &summary(text))
            .unwrap();
        assert_eq!(layout.coverage, LayoutCoverage::WholeFile);
        let full = scanner.scan(options).unwrap();
        assert_same_scan(&layout, &full, line_range(2, 4));
    }

    fn scan_one_chunk(bytes: &[u8]) -> Result<Layout, Error> {
        let file = ChunkFile::write(bytes, utf8());
        let reader = file.reader();
        let pool = ChunkPool::new();
        let options = markdown_options();
        let len = u64::try_from(bytes.len()).unwrap();
        let nominal = ByteRange::new(ByteOffset::new(0), ByteOffset::new(len)).unwrap();
        let chunk = reader
            .read_scan(nominal, 0, DecodingState::INITIAL, &pool)
            .unwrap();
        let state = ChunkScanState::<MarkdownFormat>::scan(
            &chunk,
            None,
            DecodingState::INITIAL,
            reader.encoding(),
            options,
            &mut ScanScratch::default(),
        )?;
        let mut layout = Layout::empty(reader.encoding(), options, LayoutCoverage::WholeFile, 1);
        let mut headings = super::HeadingTableBuilder::with_capacity(state.heading_count());
        state.merge(&mut layout, &mut headings);
        layout.set_headings(headings.finish());
        Ok(layout)
    }

    fn chunk_of(layout: &Layout, line: u32) -> usize {
        layout
            .chunks
            .iter()
            .position(|chunk| chunk.has_line(line))
            .unwrap()
    }

    fn filler_line() -> String {
        let mut line = String::new();
        let part = "paragraph text ";
        while line.len() + part.len() <= CONTENT_LEN {
            line.push_str(part);
        }
        while line.len() < CONTENT_LEN {
            line.push('x');
        }
        line
    }

    fn special_lines(nominal_lines: usize) -> BTreeMap<usize, String> {
        let mut lines = BTreeMap::new();
        lines.insert(0, "# Title of the scan".to_owned());
        lines.insert(1, String::new());
        lines.insert(2, "- list item".to_owned());
        lines.insert(3, "**bold**".to_owned());
        lines.insert(nominal_lines - 1, String::new());
        lines.insert(nominal_lines, "Setext heading".to_owned());
        lines.insert(nominal_lines + 1, "=".repeat(CONTENT_LEN));
        let text_seam = nominal_lines * 2;
        lines.insert(text_seam, "plain paragraph crosses".to_owned());
        lines.insert(text_seam + 1, "the next chunk".to_owned());
        let fence = nominal_lines * 3;
        lines.insert(fence - 2, String::new());
        lines.insert(fence - 1, "```".to_owned());
        lines.insert(fence, "crossed code".to_owned());
        lines.insert(fence + 1, "still code".to_owned());
        lines.insert(fence + 2, "```".to_owned());
        lines
    }

    fn push_line(buf: &mut Vec<u8>, content: &str) {
        let start = buf.len();
        assert!(content.len() <= CONTENT_LEN, "{}", content.len());
        buf.extend_from_slice(content.as_bytes());
        buf.resize(start + CONTENT_LEN, b' ');
        buf.push(b'\n');
    }

    fn large_markdown() -> Vec<u8> {
        let line_len = u64::try_from(LINE_LEN).unwrap();
        assert_eq!(CHUNK_NOMINAL_LEN % line_len, 0);
        let nominal_lines = usize::try_from(CHUNK_NOMINAL_LEN / line_len).unwrap();
        assert!(nominal_lines > 3);
        let total_lines = nominal_lines * 4;
        let file_len = u64::try_from(total_lines).unwrap() * line_len;
        assert!(file_len >= CHUNK_SPLIT_MIN_LEN + CHUNK_NOMINAL_LEN);
        let filler = filler_line();
        let marks = special_lines(nominal_lines);
        let mut buf = Vec::with_capacity(total_lines * LINE_LEN);
        for index in 0..total_lines {
            let content = match marks.get(&index) {
                Some(content) => content.as_str(),
                None => filler.as_str(),
            };
            push_line(&mut buf, content);
        }
        assert_eq!(u64::try_from(buf.len()).unwrap(), file_len);
        buf
    }

    #[track_caller]
    fn assert_same_headings(left: &Layout, right: &Layout) {
        assert_eq!(left.headings().len(), right.headings().len());
        for (index, (left_heading, right_heading)) in
            left.headings().iter().zip(right.headings()).enumerate()
        {
            assert_eq!(
                left_heading.line_number(),
                right_heading.line_number(),
                "heading {index}"
            );
            assert_eq!(
                left_heading.level(),
                right_heading.level(),
                "heading {index}"
            );
            assert_eq!(
                left_heading.normalized(),
                right_heading.normalized(),
                "heading {index}"
            );
        }
    }

    #[track_caller]
    fn assert_same_scan(left: &Layout, right: &Layout, cross: LineRange) {
        assert_eq!(left.line_count(), right.line_count());
        assert_eq!(
            left.whole_file().unwrap().line_ending(),
            right.whole_file().unwrap().line_ending()
        );
        let count = left.line_count();
        assert!(count > 0);
        for number in 1..=count {
            let line = line_no(number);
            assert_eq!(
                left.line_index().line_kind(line),
                right.line_index().line_kind(line),
                "kind of line {number}"
            );
            assert_eq!(
                left.whole_file().unwrap().hashes().line_hash(line),
                right.whole_file().unwrap().hashes().line_hash(line),
                "value of line {number}"
            );
            assert_eq!(
                left.line_index().has_text(line),
                right.line_index().has_text(line),
                "text of line {number}"
            );
        }
        let all = line_range(1, count);
        assert_eq!(
            left.whole_file().unwrap().hashes().range_hash(all),
            right.whole_file().unwrap().hashes().range_hash(all)
        );
        assert_eq!(
            left.whole_file().unwrap().hashes().range_hash(cross),
            right.whole_file().unwrap().hashes().range_hash(cross)
        );
        assert_same_headings(left, right);
    }

    fn crossing_range(layout: &Layout) -> LineRange {
        let seam = layout.chunks.get(1).unwrap().byte_start();
        assert!(seam > ByteOffset::ZERO);
        let before = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap();
        let after = layout.line_index().line_number(seam).unwrap();
        assert_ne!(
            chunk_of(layout, before.as_u32()),
            chunk_of(layout, after.as_u32())
        );
        LineRange::new(before, after).unwrap()
    }

    fn assert_fixture(layout: &Layout) {
        assert!(layout.chunks.len() >= 3);
        assert_eq!(layout.whole_file().unwrap().line_ending(), LineEnding::Lf);
        let mut saw_blank = false;
        let mut saw_list = false;
        let mut saw_bold = false;
        let mut saw_setext = false;
        let mut saw_fence_cross = false;
        let mut fence_open: Option<usize> = None;
        let mut code_since_open = false;
        for number in 1..=layout.line_count() {
            match layout.line_index().line_kind(line_no(number)) {
                LineKind::Blank => saw_blank = true,
                LineKind::ListItem => saw_list = true,
                LineKind::Bold => saw_bold = true,
                LineKind::Code if fence_open.is_some() => code_since_open = true,
                LineKind::SetextUnderline => {
                    let previous = number - 1;
                    let heading = layout.line_index().line_kind(line_no(previous));
                    assert_eq!(heading, LineKind::Heading, "line {previous} is {heading:?}");
                    assert_ne!(
                        chunk_of(layout, previous),
                        chunk_of(layout, number),
                        "setext line {number}"
                    );
                    saw_setext = true;
                }
                LineKind::FenceMarker => {
                    let chunk = chunk_of(layout, number);
                    if let Some(opened) = fence_open {
                        if opened != chunk && code_since_open {
                            saw_fence_cross = true;
                        }
                        fence_open = None;
                        code_since_open = false;
                    } else {
                        fence_open = Some(chunk);
                    }
                }
                LineKind::Text
                | LineKind::Heading
                | LineKind::Code
                | LineKind::FrontMatter
                | LineKind::Table
                | LineKind::LinkDefinition
                | LineKind::ThematicBreak => {}
            }
        }
        assert!(saw_blank, "no blank line");
        assert!(saw_list, "no list item");
        assert!(saw_bold, "no bold line");
        assert!(saw_setext, "setext underline is not in a later chunk");
        assert!(saw_fence_cross, "fence does not cross a chunk");
        assert!(layout.headings().iter().any(|heading| {
            heading.level().as_u8() == 1 && heading.normalized() == "title of the scan"
        }));
        assert!(layout.headings().iter().any(|heading| {
            heading.level().as_u8() == 1 && heading.normalized() == "setext heading"
        }));
    }

    fn encoded_lines(layout: &Layout, first: LineNumber, lines: &[&str]) -> Vec<u8> {
        let terminator = layout.replacement_terminator(first).as_str();
        let mut encoded = Vec::new();
        for line in lines {
            encoded.extend_from_slice(line.as_bytes());
            encoded.extend_from_slice(terminator.as_bytes());
        }
        encoded
    }

    /// One replacement of a test batch: old lines `.0` through `.1` and the new lines, encoded.
    type TestEdit = (u32, u32, Vec<u8>);

    /// `bytes` with each of `edits`, in line order, putting its new lines in place of its old
    /// lines of `layout`, and where the new lines of each start and end there.
    fn edited_bytes(
        bytes: &[u8],
        layout: &Layout,
        edits: &[TestEdit],
    ) -> (Vec<u8>, Vec<(u64, u64)>) {
        let mut edited = Vec::with_capacity(bytes.len());
        let mut placed = Vec::with_capacity(edits.len());
        let mut kept_from = 0;
        for (first, last, encoded) in edits {
            let start = usize::try_from(layout.line_start(*first).unwrap().as_u64()).unwrap();
            let end = usize::try_from(layout.line_end(*last).unwrap().as_u64()).unwrap();
            edited.extend_from_slice(&bytes[kept_from..start]);
            let new_start = u64::try_from(edited.len()).unwrap();
            edited.extend_from_slice(encoded);
            placed.push((new_start, u64::try_from(edited.len()).unwrap()));
            kept_from = end;
        }
        edited.extend_from_slice(&bytes[kept_from..]);
        (edited, placed)
    }

    /// The edits of `batch`, `(first, last, new lines)` each, in UTF-8, each new line ended as
    /// `layout` ends the lines it replaces.
    fn utf8_edits(layout: &Layout, batch: &[(u32, u32, &[&str])]) -> Vec<TestEdit> {
        batch
            .iter()
            .map(|&(first, last, lines)| {
                (first, last, encoded_lines(layout, line_no(first), lines))
            })
            .collect()
    }

    #[track_caller]
    fn assert_splice_matches(
        bytes: &[u8],
        layout: &Layout,
        first: u32,
        last: u32,
        replacement: &[&str],
    ) {
        let edits = utf8_edits(layout, &[(first, last, replacement)]);
        assert_batch_matches(bytes, layout, utf8(), &edits);
    }

    #[track_caller]
    fn assert_utf8_batch_matches(text: &str, batch: &[(u32, u32, &[&str])]) {
        let layout = scan_threaded(text.as_bytes(), 1);
        let edits = utf8_edits(&layout, batch);
        assert_batch_matches(text.as_bytes(), &layout, utf8(), &edits);
    }

    /// Splices `edits` into `layout`, the scan of `bytes` in `encoding`, all at once, and
    /// checks the layout against a scan of the edited bytes: each line's kind, offset and
    /// value, the headings, the endings, the lines that start in another decoding state, and
    /// where each edit's new lines start and end.
    #[track_caller]
    fn assert_batch_matches(
        bytes: &[u8],
        layout: &Layout,
        encoding: FileEncoding,
        edits: &[TestEdit],
    ) {
        let file = ChunkFile::write(bytes, encoding);
        let reader = file.reader();
        let pool = ChunkPool::new();
        let replacements: Vec<LineReplacement<'_>> = edits
            .iter()
            .map(|(first, last, encoded)| LineReplacement {
                lines: line_range(*first, *last),
                encoded_lines: encoded,
            })
            .collect();
        let spliced = LayoutSplicer::new(reader, &pool, &ScanScratchPool::new())
            .splice_lines(layout.whole_file().unwrap(), &replacements)
            .unwrap()
            .unwrap();
        let (edited, placed) = edited_bytes(bytes, layout, edits);
        let fresh_file = ChunkFile::write(&edited, encoding);
        let fresh = scan_reader(fresh_file.reader(), 1);
        assert_eq!(spliced.line_count(), fresh.line_count());
        assert_eq!(
            spliced.whole_file().unwrap().line_ending(),
            fresh.whole_file().unwrap().line_ending()
        );
        assert_eq!(spliced.ends_with_newline, fresh.ends_with_newline);
        let count = fresh.line_count();
        for number in 1..=count {
            let line = line_no(number);
            assert_eq!(
                spliced.line_index().line_kind(line),
                fresh.line_index().line_kind(line),
                "kind of line {number}"
            );
            assert_eq!(
                spliced.line_index().line_offset(line),
                fresh.line_index().line_offset(line),
                "offset of line {number}"
            );
            assert_eq!(
                spliced.whole_file().unwrap().hashes().line_hash(line),
                fresh.whole_file().unwrap().hashes().line_hash(line),
                "value of line {number}"
            );
        }
        if count > 0 {
            assert_eq!(
                spliced
                    .whole_file()
                    .unwrap()
                    .hashes()
                    .range_hash(line_range(1, count)),
                fresh
                    .whole_file()
                    .unwrap()
                    .hashes()
                    .range_hash(line_range(1, count))
            );
        }
        assert_same_headings(&spliced, &fresh);
        assert_eq!(spliced.has_unclosed_opener, fresh.has_unclosed_opener);
        assert_eq!(spliced.non_initial_lines, fresh.non_initial_lines);
        assert_eq!(
            spliced.unexpected_nul_line_anchor,
            fresh.unexpected_nul_line_anchor
        );
        assert_same_columns_and_fingerprints(&spliced, &fresh);
        let edited_len = u64::try_from(edited.len()).unwrap();
        for (start, after) in placed {
            for offset in [start, after] {
                assert_eq!(
                    spliced.line_index().line_number(ByteOffset::new(offset)),
                    fresh.line_index().line_number(ByteOffset::new(offset)),
                    "line at {offset}"
                );
                if offset < edited_len {
                    assert!(
                        fresh
                            .line_index()
                            .line_number(ByteOffset::new(offset))
                            .is_some()
                    );
                }
            }
        }
    }

    /// Columns, malformed lines and section fingerprints of a splice match a fresh scan.
    #[track_caller]
    fn assert_same_columns_and_fingerprints(spliced: &Layout, fresh: &Layout) {
        let count = fresh.line_count();
        if count > 0 {
            assert_eq!(
                spliced.malformed_lines(line_range(1, count)),
                fresh.malformed_lines(line_range(1, count))
            );
        }
        for plan in [
            ScanPlan::HEADINGS,
            ScanPlan::PREFIX_HASHES,
            ScanPlan::FILE_HASH,
            ScanPlan::OUTPUT_BYTES,
            ScanPlan::MALFORMED_LINES,
        ] {
            assert_eq!(
                spliced.has_plan(plan),
                fresh.has_plan(plan),
                "column {plan:?}"
            );
        }
        for heading in fresh.headings() {
            let Some(section) = fresh.section_starting_at(heading.line_number()) else {
                continue;
            };
            let spliced_section = spliced
                .section_starting_at(heading.line_number())
                .expect("spliced layout lost a section");
            assert_eq!(
                Fingerprint::from_section(&spliced_section),
                Fingerprint::from_section(&section),
                "fingerprint at {}",
                heading.line_number().as_u32()
            );
        }
    }

    fn overwrite_inside_last_line(path: &Path, text: &ChunkText<'_>) {
        let body = text.as_str();
        let newline = body.rfind('\n').expect("chunk ends with a line");
        let start = body[..newline].rfind('\n').map_or(0, |index| index + 1);
        assert!(start < newline, "last line has a byte before its newline");
        let offset = text.offset_for_line_lookup(start).as_u64();
        let original = body.as_bytes()[start];
        let flipped = if original == b'X' { b'Y' } else { b'X' };
        let mut file = OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start(offset)).unwrap();
        file.write_all(&[flipped]).unwrap();
        file.flush().unwrap();
    }

    #[test]
    fn large_finite_overlap_extends_only_the_read_window() -> Result<(), Error> {
        let text = format!("{}\n", "x".repeat(1023)).repeat(20 * 1024);
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &workers, &scratch);
        let scan = scanner.scan_chunks(markdown_options(), text.len(), |window| {
            window.as_str().len()
        })?;
        assert_eq!(scan.findings.first(), Some(&text.len()));
        assert_eq!(scan.layout.chunks.len(), 5);
        assert_eq!(
            scan.layout.line_start(16_385),
            Some(ByteOffset::new(1 << 24))
        );
        assert_eq!(
            scan.layout.line_start(20_480),
            Some(ByteOffset::new((20 << 20) - 1024))
        );
        // Deliberately bypass the nominal split: the scanner must propagate the error.
        assert!(matches!(
            scan_one_chunk(text.as_bytes()),
            Err(Error::LineOffsetOverflow { offset, .. }) if offset == 1 << 24
        ));
        Ok(())
    }

    #[test]
    fn plain_chunks_are_scanned_in_parallel_even_when_root_blocks_are_asked_for()
    -> Result<(), Error> {
        let text = format!("{}\n", "x".repeat(1023)).repeat(20 * 1024);
        let file = ChunkFile::write(text.as_bytes(), utf8());
        assert!(file.reader().nominal_count(4) > 1);
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(Some(NonZeroUsize::new(4).unwrap()));
        let scratch = ScanScratchPool::new();
        let scanner = LayoutScanner::new(file.reader(), &pool, &workers, &scratch);
        let find_plan = ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES;
        let options = |plan| LayoutOptions {
            format: FileFormat::Plain,
            plan,
        };
        let parallel = scanner.scan(options(find_plan))?;
        let sequential = scanner.scan(options(find_plan | ScanPlan::ROOT_BLOCKS))?;
        assert!(parallel.root_blocks().is_none());
        assert!(sequential.root_blocks().is_some());
        assert_eq!(parallel.chunks.len(), sequential.chunks.len());
        assert_eq!(parallel.line_count(), sequential.line_count());
        assert!(
            sequential
                .root_blocks()
                .is_some_and(BodyBlocks::has_extracted_names)
        );
        Ok(())
    }

    /// A plain-text file that fits in one chunk, scanned with [`ScanPlan::ROOT_BLOCKS`] on two
    /// planned threads, must not read the file more times than the same scan on one thread.
    /// The blocks of that one body must match.
    #[test]
    fn one_chunk_plain_outline_on_two_threads_does_not_reread_the_file() {
        let bytes = b"plain outline fixture of 34 bytes\n";
        assert_eq!(bytes.len(), 34);
        let file = ChunkFile::write(bytes, utf8());
        assert_eq!(file.reader().nominal_count(2), 1);
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::ROOT_BLOCKS,
        };
        let scan = |threads: usize| {
            let pool = ChunkPool::new();
            let workers = WorkerPool::new(Some(NonZeroUsize::new(threads).unwrap()));
            LayoutScanner::new(file.reader(), &pool, &workers, &ScanScratchPool::new())
                .scan(options)
                .unwrap()
        };
        let one = scan(1);
        let two = scan(2);
        assert_eq!(one.line_count(), two.line_count());
        assert_eq!(one.root_blocks(), two.root_blocks());
        assert!(
            two.root_blocks()
                .is_some_and(BodyBlocks::has_extracted_names)
        );
    }

    #[test]
    fn chunked_scan_matches_one_pass() -> Result<(), Error> {
        let bytes = large_markdown();
        let single = scan_threaded(&bytes, 1);
        assert_fixture(&single);
        let parallel = scan_threaded(&bytes, 4);
        let one_chunk = scan_one_chunk(&bytes)?;
        assert_eq!(one_chunk.chunks.len(), 1);
        let cross = crossing_range(&single);
        assert_same_scan(&parallel, &single, cross);
        assert_same_scan(&one_chunk, &single, cross);
        Ok(())
    }

    /// Restoring the write time must not hide a rewrite of an already scanned chunk.
    #[test]
    fn same_length_rewrite_during_a_scan_is_changed() {
        const FILE_LEN: usize = 12 * 1024 * 1024;
        let mut bytes = vec![b'x'; FILE_LEN];
        for index in (LINE_LEN - 1..FILE_LEN).step_by(LINE_LEN) {
            bytes[index] = b'\n';
        }
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("same-length.md");
        fs::write(&path, &bytes).unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = markdown_options();
        let calls = AtomicUsize::new(0);
        let result = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(options, 0, |_| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
                    file.seek(SeekFrom::Start(0)).unwrap();
                    file.write_all(b"# rewritten line that keeps the length")
                        .unwrap();
                    file.set_modified(before).unwrap();
                }
            });
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        let error = result.expect_err("scan of a same-length rewrite returned Ok");
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
    }

    #[test]
    fn joint_that_does_not_meet_is_changed() {
        let bytes = large_markdown();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("scan.md");
        fs::write(&path, &bytes).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let intact = scan_reader(&reader, 1);
        assert!(intact.chunks.len() >= 2);
        assert!(intact.line_count() > 0);

        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = markdown_options();
        let calls = AtomicUsize::new(0);
        let result = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(options, 0, |text| {
                let index = calls.fetch_add(1, Ordering::Relaxed);
                if index == 0 {
                    overwrite_inside_last_line(&path, text);
                }
            });
        let error = result.expect_err("scan of a broken joint returned Ok");
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
        assert!(calls.load(Ordering::Relaxed) >= 2);
        assert_eq!(
            fs::metadata(&path).unwrap().len(),
            u64::try_from(bytes.len()).unwrap()
        );
    }

    #[test]
    fn splice_lines_matches_a_rescan() {
        let text =
            "# Title\n\nalpha paragraph\nbeta paragraph\ngamma paragraph\n- item\n**bold**\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.chunks.len(), 1);
        assert_eq!(layout.line_count(), 7);
        let first = 3;
        let last = 4;
        assert!(first > 1 && last < layout.line_count());
        assert_splice_matches(bytes, &layout, first, last, &["## Replacement", "new body"]);
    }

    #[test]
    fn splice_lines_classifies_the_lines_after_again_until_they_agree() {
        let text = "# Title\n\n- item\n\n    code one\n    code two\n\nafter\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.line_index().line_kind(line_no(5)), LineKind::Code);
        assert_splice_matches(bytes, &layout, 4, 4, &["continued"]);
    }

    #[test]
    fn splice_lines_that_open_a_fence_classify_the_rest_as_code() {
        let text = "# Title\n\nold paragraph\n\n## Later\n\nstill here\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.headings().len(), 2);
        assert_splice_matches(bytes, &layout, 3, 3, &["```", "inside the fence"]);
    }

    #[test]
    fn splice_lines_start_inside_the_fence_they_are_in() {
        let text = "# Outer\n\n```\n# comment inside\nnpm i\n```\n\n# Later\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 4, 4, &["# comment changed"]);
    }

    #[test]
    fn splice_lines_correct_the_line_before_them() {
        let text = "# Title\n\nSeam Title\nold\n\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.line_index().line_kind(line_no(3)), LineKind::Text);
        assert_splice_matches(bytes, &layout, 4, 4, &["==="]);
    }

    #[test]
    fn splice_lines_no_longer_correct_the_line_before_as_the_old_ones_did() {
        let text = "# Title\n\nSeam Title\n===\n\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.line_index().line_kind(line_no(3)), LineKind::Heading);
        assert_splice_matches(bytes, &layout, 4, 4, &["plain"]);
    }

    #[test]
    fn splice_lines_updates_the_previous_heading_level_when_the_underline_changes() {
        let text = "# Title\n\nSeam Title\n===\n\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(layout.line_index().line_kind(line_no(3)), LineKind::Heading);
        assert_splice_matches(bytes, &layout, 4, 4, &["---"]);
    }

    #[test]
    fn splice_lines_are_corrected_by_the_line_after_them() {
        let text = "# Doc\n\nOld Title\n===\n\nBody stays.\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 3, 3, &["New Title"]);
    }

    #[test]
    fn splice_lines_matches_a_rescan_across_chunks() {
        let bytes = large_markdown();
        let layout = scan_threaded(&bytes, 1);
        assert!(layout.chunks.len() >= 3);
        let seam = layout.chunks.get(2).unwrap().byte_start();
        assert!(seam > ByteOffset::ZERO);
        let first = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap()
            .as_u32();
        let last = layout.line_index().line_number(seam).unwrap().as_u32();
        assert_ne!(chunk_of(&layout, first), chunk_of(&layout, last));
        assert_eq!(
            layout.line_index().line_kind(line_no(first)),
            LineKind::Text
        );
        assert_eq!(layout.line_index().line_kind(line_no(last)), LineKind::Text);
        let start = layout.line_start(first).unwrap();
        let end = layout.line_end(last).unwrap();
        assert!(layout.chunks.iter().any(|chunk| {
            let boundary = chunk.byte_start();
            boundary > start && boundary < end
        }));
        assert_splice_matches(
            &bytes,
            &layout,
            first,
            last,
            &["## Crossed", "replacement body"],
        );
    }

    fn kinds_of(layout: &Layout) -> Vec<LineKind> {
        (1..=layout.line_count())
            .map(|number| layout.line_index().line_kind(line_no(number)))
            .collect()
    }

    #[test]
    fn dashes_that_nothing_closes_are_scanned_as_an_ordinary_line() {
        let bytes = b"---\n# Title\n\nbody\n## Later\n";
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            kinds_of(&layout),
            [
                LineKind::ThematicBreak,
                LineKind::Heading,
                LineKind::Blank,
                LineKind::Text,
                LineKind::Heading
            ]
        );
        assert_eq!(layout.headings().len(), 2);
    }

    #[test]
    fn first_line_rule_of_stars_opens_no_block() {
        let text = "***\n# Title\n\nbody\n## Later\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            layout.line_index().line_kind(line_no(1)),
            LineKind::ThematicBreak
        );
        assert!(!layout.has_unclosed_opener);
        assert!(scan_threaded(b"---\n# Title\n\nbody\n", 1).has_unclosed_opener);
        assert_splice_matches(bytes, &layout, 4, 4, &["---", "more"]);
        assert_splice_matches(bytes, &layout, 1, 1, &["---"]);
        assert_splice_matches(bytes, &layout, 2, 2, &["# Other"]);
    }

    #[test]
    fn splice_lines_after_a_first_line_rule_of_stars_scan_only_the_lines_around_them() {
        let text = "***\n# Title\n\nbody\n## Later\nlast line\n";
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("rule.md");
        fs::write(&path, text).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let layout = scan_reader(&reader, 1);
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(layout.line_start(6).unwrap().as_u64()))
            .unwrap();
        file.write_all(b"L").unwrap();
        file.flush().unwrap();
        let pool = ChunkPool::new();
        let encoded = encoded_lines(&layout, line_no(4), &["---", "more"]);
        let replacement = LineReplacement {
            lines: line_range(4, 4),
            encoded_lines: &encoded,
        };
        let spliced = LayoutSplicer::new(&reader, &pool, &ScanScratchPool::new())
            .splice_lines(layout.whole_file().unwrap(), &[replacement])
            .unwrap()
            .unwrap();
        assert_eq!(spliced.line_count(), 7);
        assert_eq!(
            spliced.line_index().line_kind(line_no(4)),
            LineKind::ThematicBreak
        );
        assert_eq!(
            spliced.whole_file().unwrap().hashes().line_hash(line_no(7)),
            layout.whole_file().unwrap().hashes().line_hash(line_no(6))
        );
    }

    #[test]
    fn dashes_that_a_later_dashes_close_are_scanned_as_front_matter() {
        let bytes = b"---\ntitle: x\n# not a heading\n---\n# Title\n";
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            kinds_of(&layout),
            [
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::Heading
            ]
        );
        assert_eq!(layout.headings().len(), 1);
    }

    #[test]
    fn unclosed_dashes_over_chunks_are_scanned_as_an_ordinary_line() {
        let marked = large_markdown();
        let line_len = LINE_LEN;
        let with_first_line = |first: &str| {
            let mut bytes = Vec::with_capacity(marked.len());
            push_line(&mut bytes, first);
            bytes.extend_from_slice(&marked[line_len..]);
            bytes
        };
        let dashes = with_first_line("---");
        let stars = with_first_line("***");
        let single = scan_threaded(&dashes, 1);
        assert!(single.chunks.len() >= 3);
        let parallel = scan_threaded(&dashes, 4);
        let expected = scan_threaded(&stars, 4);
        assert_eq!(
            single.line_index().line_kind(line_no(1)),
            LineKind::ThematicBreak
        );
        assert!(!expected.has_unclosed_opener);
        for layout in [&single, &parallel] {
            assert!(layout.has_unclosed_opener);
            assert_eq!(kinds_of(layout), kinds_of(&expected));
            assert_same_headings(layout, &expected);
        }
        assert!(
            single
                .headings()
                .iter()
                .any(|heading| heading.normalized() == "setext heading")
        );
    }

    #[test]
    fn closed_dashes_over_chunks_are_front_matter() {
        let marked = large_markdown();
        let mut bytes = Vec::with_capacity(marked.len());
        push_line(&mut bytes, "---");
        push_line(&mut bytes, "# inside");
        push_line(&mut bytes, "---");
        bytes.extend_from_slice(&marked[LINE_LEN * 3..]);
        let single = scan_threaded(&bytes, 1);
        let parallel = scan_threaded(&bytes, 4);
        for layout in [&single, &parallel] {
            assert!(!layout.has_unclosed_opener);
            assert_eq!(
                layout.line_index().line_kind(line_no(1)),
                LineKind::FrontMatter
            );
            assert_eq!(
                layout.line_index().line_kind(line_no(2)),
                LineKind::FrontMatter
            );
            assert_eq!(
                layout.line_index().line_kind(line_no(3)),
                LineKind::FrontMatter
            );
            assert!(
                layout
                    .headings()
                    .iter()
                    .all(|heading| heading.normalized() != "inside")
            );
        }
        assert_eq!(kinds_of(&single), kinds_of(&parallel));
    }

    #[test]
    fn splice_lines_that_close_dashes_make_them_front_matter() {
        let text = "---\n# Title\n\nbody\n## Later\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            layout.line_index().line_kind(line_no(1)),
            LineKind::ThematicBreak
        );
        assert_splice_matches(bytes, &layout, 4, 4, &["---"]);
    }

    #[test]
    fn splice_lines_that_unclose_front_matter_make_it_an_ordinary_line() {
        let text = "---\ntitle: x\n---\n# Title\n\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            layout.line_index().line_kind(line_no(1)),
            LineKind::FrontMatter
        );
        assert_splice_matches(bytes, &layout, 3, 3, &["x"]);
    }

    #[test]
    fn splice_lines_inside_front_matter_keep_it() {
        let text = "---\ntitle: x\n---\n# Title\n\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 2, 2, &["# title: y", "more"]);
    }

    #[test]
    fn splice_lines_after_unclosed_dashes_keep_them_ordinary() {
        let text = "---\n# Title\n\nbody\n## Later\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 4, 4, &["other body", "# Another"]);
    }

    #[test]
    fn splice_lines_that_change_the_first_line_decide_the_front_matter_again() {
        let text = "---\ntitle: x\n---\n# Title\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 1, 1, &["plain"]);
        let text = "plain\ntitle: x\n---\n# Title\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 1, 1, &["---"]);
    }

    #[test]
    fn splice_lines_that_unclose_front_matter_another_dashes_close_again() {
        let text = "---\ntitle: x\n---\n# Title\n***\n---\nlast\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_eq!(
            layout.line_index().line_kind(line_no(3)),
            LineKind::FrontMatter
        );
        assert_splice_matches(bytes, &layout, 3, 3, &["x"]);
    }

    #[test]
    fn splice_lines_at_the_end_of_unclosed_dashes_and_of_front_matter_matches_a_rescan() {
        let text = "---\n# Title\nbody\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 3, 3, &["more", "## Later"]);
        assert_splice_matches(bytes, &layout, 3, 3, &["---"]);
        let text = "---\ntitle: x\n---\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 3, 3, &["text", "## Later"]);
        assert_splice_matches(bytes, &layout, 3, 3, &["---", "# Title"]);
    }

    /// The lines a nominal chunk of a 16 MiB file holds on one thread. A line that starts
    /// right at a nominal chunk start is the last of the chunk before, so the line at index
    /// `k × SEAM_LINES + 1` is the first of chunk `k`.
    const SEAM_LINES: usize = 65_536;
    /// The lines a nominal chunk of a 16 MiB file holds on four threads.
    const PARALLEL_SEAM_LINES: usize = 16_384;

    /// A Markdown file of `total_lines` lines of [`LINE_LEN`] bytes, filler but for `marks`,
    /// by index from 0. With `shift`, the first line is that many bytes shorter, so that the
    /// line at index `k × SEAM_LINES` (or `k × PARALLEL_SEAM_LINES`) starts in one chunk and
    /// ends in the next.
    fn markdown_lines(total_lines: usize, marks: &[(usize, &str)], shift: usize) -> Vec<u8> {
        let marks: BTreeMap<usize, &str> = marks.iter().copied().collect();
        let filler = filler_line();
        let mut buf = Vec::with_capacity(total_lines * LINE_LEN);
        for index in 0..total_lines {
            let content = marks.get(&index).copied().unwrap_or(&filler);
            push_line(&mut buf, content);
            if index == 0 && shift > 0 {
                let end = buf.len() - 1;
                buf.drain(end - shift..end);
            }
        }
        buf
    }

    /// The layout `scan_sections` gives on `threads` threads for the lines `found`.
    fn scan_sections_of(bytes: &[u8], threads: usize, found: &[u32]) -> Layout {
        let file = ChunkFile::write(bytes, utf8());
        let pool = ChunkPool::new();
        let workers = WorkerPool::new(NonZeroUsize::new(threads));
        let scratch = ScanScratchPool::new();
        let found: Vec<LineNumber> = found.iter().map(|&number| line_no(number)).collect();
        let text = std::str::from_utf8(bytes).unwrap();
        LayoutScanner::new(file.reader(), &pool, &workers, &scratch)
            .scan_sections(markdown_options(), &found, &summary(text))
            .unwrap()
    }

    /// Checks that `sections` has the headings of `whole` and the kinds of `whole` on every
    /// line it has a table for.
    #[track_caller]
    fn assert_sections_match(sections: &Layout, whole: &Layout) {
        assert_eq!(sections.line_count(), whole.line_count());
        assert_same_headings(sections, whole);
        let all = line_range(1, whole.line_count());
        for location in sections.locations(all) {
            let range = location.line_range();
            for number in range.start().as_u32()..=range.end().as_u32() {
                let line = line_no(number);
                assert_eq!(
                    sections.line_index().line_kind(line),
                    whole.line_index().line_kind(line),
                    "kind of line {number} in the sections"
                );
            }
        }
    }

    /// Scans `bytes` on one and on four threads, and by the sections that hold `found`,
    /// 1-based, on one and four threads, and checks each against the scan on one thread,
    /// which has more than one chunk.
    #[track_caller]
    fn assert_chunks_agree(bytes: &[u8], found: &[u32]) -> Layout {
        let single = scan_threaded(bytes, 1);
        assert!(single.chunks.len() >= 2, "{} chunks", single.chunks.len());
        assert_same_scan(&scan_threaded(bytes, 4), &single, crossing_range(&single));
        for threads in [1, 4] {
            assert_sections_match(&scan_sections_of(bytes, threads, found), &single);
        }
        single
    }

    /// [`assert_chunks_agree`], and the scan of `bytes` as one chunk against the scan on one
    /// thread. The one chunk is not scanned again for a provisional block that the file
    /// leaves open.
    #[track_caller]
    fn assert_chunked_like_one_pass(bytes: &[u8], found: &[u32]) -> Layout {
        let single = assert_chunks_agree(bytes, found);
        let one_chunk = scan_one_chunk(bytes).unwrap();
        assert_same_scan(&one_chunk, &single, crossing_range(&single));
        single
    }

    #[track_caller]
    fn assert_kind(layout: &Layout, index: usize, kind: LineKind) {
        let number = u32::try_from(index + 1).unwrap();
        assert_eq!(
            layout.line_index().line_kind(line_no(number)),
            kind,
            "line {number}"
        );
    }

    fn has_heading(layout: &Layout, normalized: &str) -> bool {
        layout
            .headings()
            .iter()
            .any(|heading| heading.normalized() == normalized)
    }

    fn number(index: usize) -> u32 {
        u32::try_from(index + 1).unwrap()
    }

    /// Checks that the line at `index`, from 0, is the first line of a chunk of `layout` past
    /// the first.
    #[track_caller]
    fn assert_starts_chunk(layout: &Layout, index: usize) {
        let start = layout.line_start(number(index)).unwrap();
        assert!(
            start > ByteOffset::ZERO
                && layout
                    .chunks
                    .iter()
                    .any(|chunk| chunk.byte_start() == start),
            "line {} starts no chunk",
            number(index)
        );
    }

    /// A table header, an HTML block, a link definition and indented lines that go on from a
    /// paragraph, and setext underlines, each on a seam of one thread's or of four threads'
    /// chunks.
    #[test]
    fn constructs_on_chunk_seams_classify_as_in_one_pass() {
        let table = SEAM_LINES + 1;
        let html = 2 * SEAM_LINES + 1;
        let definition = 3 * SEAM_LINES + 1;
        let setext = PARALLEL_SEAM_LINES + 1;
        let indented = 5 * PARALLEL_SEAM_LINES + 1;
        let marks = [
            (table - 2, ""),
            (table - 1, "a | b"),
            (table, "| --- | --- |"),
            (table + 1, "| 1 | 2 |"),
            (html - 3, ""),
            (html - 2, "<div>"),
            (html - 1, "## in the block"),
            (html, "## still in the block"),
            (html + 1, ""),
            (html + 2, "## after the block"),
            (definition - 3, ""),
            (definition - 2, "[name]: https://example.com"),
            (definition - 1, "    goes on"),
            (definition, "    still goes on"),
            (definition + 1, ""),
            (definition + 2, "    code now"),
            (setext - 1, "Setext on four threads"),
            (setext, "---"),
            (indented - 2, "paragraph"),
            (indented - 1, "    continued"),
            (indented, "    continued more"),
        ];
        let bytes = markdown_lines(4 * SEAM_LINES, &marks, 0);
        let found = [table, html, definition, setext, indented].map(number);
        let layout = assert_chunked_like_one_pass(&bytes, &found);
        for index in [table, html, definition] {
            assert_starts_chunk(&layout, index);
        }
        let parallel = scan_threaded(&bytes, 4);
        for index in [setext, indented] {
            assert_starts_chunk(&parallel, index);
        }
        assert_kind(&layout, table - 1, LineKind::Table);
        assert_kind(&layout, html, LineKind::Text);
        assert!(!has_heading(&layout, "still in the block"));
        assert!(has_heading(&layout, "after the block"));
        assert_kind(&layout, definition, LineKind::Text);
        assert_kind(&layout, definition + 2, LineKind::Code);
        assert_kind(&layout, setext - 1, LineKind::Heading);
        assert_kind(&layout, indented, LineKind::Text);
    }

    /// The same as [`constructs_on_chunk_seams_classify_as_in_one_pass`] with the line before
    /// each seam starting in one chunk and ending in the next: a setext title, a fence that
    /// opens on it, and a comment.
    #[test]
    fn constructs_on_lines_that_cross_a_seam_classify_as_in_one_pass() {
        let setext = SEAM_LINES;
        let fence = 2 * SEAM_LINES;
        let comment = 3 * SEAM_LINES;
        let marks = [
            (setext - 1, ""),
            (setext, "Crossing title"),
            (setext + 1, "======"),
            (fence - 1, ""),
            (fence, "```"),
            (fence + 1, "# comment in code"),
            (fence + 2, "```"),
            (fence + 3, "# after the code"),
            (comment - 1, ""),
            (comment, "<!--"),
            (comment + 1, "# draft"),
            (comment + 2, "-->"),
            (comment + 3, "# after the comment"),
        ];
        let bytes = markdown_lines(4 * SEAM_LINES, &marks, LINE_LEN / 2);
        let found = [setext, fence + 1, comment + 1].map(number);
        let layout = assert_chunked_like_one_pass(&bytes, &found);
        for (seam, index) in [(1, setext), (2, fence), (3, comment)] {
            let seam = ByteOffset::new(seam * CHUNK_NOMINAL_LEN);
            let crossing = layout.line_start(number(index)).unwrap();
            let next = layout.line_start(number(index + 1)).unwrap();
            assert!(crossing < seam && seam < next, "line {}", number(index));
            assert!(
                layout.chunks.iter().any(|chunk| chunk.byte_start() == next),
                "line {}",
                number(index + 1)
            );
        }
        assert_kind(&layout, setext, LineKind::Heading);
        assert_kind(&layout, fence + 1, LineKind::Code);
        assert!(!has_heading(&layout, "comment in code"));
        assert!(!has_heading(&layout, "draft"));
        assert!(has_heading(&layout, "after the code"));
        assert!(has_heading(&layout, "after the comment"));
    }

    /// A fence that opens just before one seam and closes two seams later: each wave scans
    /// one more chunk again from the classifier inside the fence.
    #[test]
    fn fence_over_several_chunks_is_followed_by_waves_of_rescans() {
        let open = SEAM_LINES;
        let inside = 2 * SEAM_LINES + 10;
        let close = 2 * SEAM_LINES + 500;
        let marks = [
            (open - 1, ""),
            (open, "```"),
            (SEAM_LINES + 3, "# not a heading in the middle"),
            (inside, "# not a heading either"),
            (close, "```"),
            (close + 1, "# after the waves"),
        ];
        let bytes = markdown_lines(4 * SEAM_LINES, &marks, 0);
        let found = [number(inside), number(close + 1)];
        let layout = assert_chunked_like_one_pass(&bytes, &found);
        assert_starts_chunk(&layout, open + 1);
        assert_kind(&layout, inside, LineKind::Code);
        assert_kind(&layout, close, LineKind::FenceMarker);
        assert!(!has_heading(&layout, "not a heading in the middle"));
        assert!(!has_heading(&layout, "not a heading either"));
        assert!(has_heading(&layout, "after the waves"));
    }

    /// NBSP lines, tab-delimited constructs, list lazy continuations, raw HTML blocks and
    /// unclosed fences/HTML crossing chunk seams must produce the exact same line kinds and
    /// headings whether classified line-by-line, in one pass, or across chunk rescans.
    #[test]
    fn nbsp_tabs_lists_html_and_unclosed_blocks_match_line_whole_and_chunked_scans() {
        let html_nbsp = SEAM_LINES + 1;
        let script_tab = PARALLEL_SEAM_LINES + 1;
        let list_lazy = 2 * SEAM_LINES + 1;
        let unclosed_fence = 3 * SEAM_LINES;
        let marks = [
            (html_nbsp - 3, ""),
            (html_nbsp - 2, "<div>"),
            (html_nbsp - 1, "\u{00a0}"),
            (html_nbsp, "# still in html"),
            (html_nbsp + 1, ""),
            (html_nbsp + 2, "# after html"),
            (html_nbsp + 3, "*\u{00a0}*\u{00a0}*"),
            (html_nbsp + 4, "*\t*\t*"),
            (script_tab - 3, ""),
            (script_tab - 2, "<script>"),
            (script_tab - 1, "# in script"),
            (script_tab, "</script\t>"),
            (script_tab + 1, "# after script"),
            (list_lazy - 3, ""),
            (list_lazy - 2, "- item"),
            (list_lazy - 1, "lazy continuation"),
            (list_lazy, "---"),
            (list_lazy + 1, "# after list"),
            (unclosed_fence - 1, ""),
            (unclosed_fence, "~~~"),
            (unclosed_fence + 1, "# inside unclosed fence"),
            (unclosed_fence + 2, "\tindented inside fence"),
        ];
        let bytes = markdown_lines(4 * SEAM_LINES, &marks, 0);
        let found = [
            html_nbsp + 2,
            script_tab + 1,
            list_lazy + 1,
            unclosed_fence + 1,
        ]
        .map(number);
        let layout = assert_chunked_like_one_pass(&bytes, &found);
        for index in [html_nbsp, list_lazy, unclosed_fence + 1] {
            assert_starts_chunk(&layout, index);
        }
        let parallel = scan_threaded(&bytes, 4);
        assert_starts_chunk(&parallel, script_tab);

        // Line-by-line classification over the whole document matches the scanned layout.
        let text = std::str::from_utf8(&bytes).unwrap();
        let mut format = MarkdownFormat::default();
        let mut line_kinds = Vec::with_capacity(layout.line_count() as usize);
        let mut line_headings = Vec::new();
        for (idx, line) in text.trim_end_matches('\n').split('\n').enumerate() {
            let classified = format.classify(line);
            if let Some(prev) = classified.previous_revision() {
                *line_kinds.last_mut().unwrap() = prev.kind();
                if let Some(level) = prev.heading_level() {
                    line_headings.push((u32::try_from(idx).unwrap(), level));
                }
            }
            let current = classified.current();
            line_kinds.push(current.kind());
            if let Some(level) = current.heading_level() {
                line_headings.push((u32::try_from(idx + 1).unwrap(), level));
            }
        }
        assert_eq!(kinds_of(&layout), line_kinds);
        let scanned_headings: Vec<_> = layout
            .headings()
            .iter()
            .map(|h| (h.line_number().as_u32(), h.level()))
            .collect();
        assert_eq!(scanned_headings, line_headings);

        assert_kind(&layout, html_nbsp - 1, LineKind::Text);
        assert_kind(&layout, html_nbsp, LineKind::Text);
        assert!(!has_heading(&layout, "still in html"));
        assert!(has_heading(&layout, "after html"));
        assert_kind(&layout, html_nbsp + 3, LineKind::Text);
        assert_kind(&layout, html_nbsp + 4, LineKind::ThematicBreak);
        assert_kind(&layout, script_tab, LineKind::Text);
        assert!(!has_heading(&layout, "in script"));
        assert!(has_heading(&layout, "after script"));
        assert_kind(&layout, list_lazy, LineKind::ThematicBreak);
        assert!(!has_heading(&layout, "lazy continuation"));
        assert!(has_heading(&layout, "after list"));
        assert_kind(&layout, unclosed_fence, LineKind::FenceMarker);
        assert_kind(&layout, unclosed_fence + 1, LineKind::Code);
        assert!(!has_heading(&layout, "inside unclosed fence"));

        // Unclosed HTML comment crossing a chunk seam to EOF.
        let unclosed_html = SEAM_LINES;
        let html_bytes = markdown_lines(
            2 * SEAM_LINES,
            &[
                (0, "# before html"),
                (unclosed_html - 1, ""),
                (unclosed_html, "<!--"),
                (unclosed_html + 1, "# inside unclosed comment"),
            ],
            0,
        );
        let html_layout = assert_chunked_like_one_pass(&html_bytes, &[number(0)]);
        assert_starts_chunk(&html_layout, unclosed_html + 1);
        assert_kind(&html_layout, unclosed_html + 1, LineKind::Text);
        assert!(has_heading(&html_layout, "before html"));
        assert!(!has_heading(&html_layout, "inside unclosed comment"));
    }

    /// A last line longer than a nominal chunk leaves the chunks after the one it starts in
    /// without lines: they are passed over, and a front matter that no `---` closes before
    /// the end of the file is still found unclosed.
    #[test]
    fn trailing_chunks_without_lines_are_passed_over() {
        let normal = 3 * SEAM_LINES - 100;
        let with_first_line = |first: &str| {
            let mut bytes = markdown_lines(normal, &[(0, first), (normal - 1, "# Last")], 0);
            bytes.extend(std::iter::repeat_n(b'x', 5 * 1024 * 1024));
            bytes
        };
        let dashes = with_first_line("---");
        let stars = with_first_line("***");
        let file = ChunkFile::write(&dashes, utf8());
        let nominal_count = file.reader().nominal_count(1);
        let found = [number(normal)];
        let layout = assert_chunks_agree(&dashes, &found);
        assert!(layout.chunks.len() + 2 <= nominal_count, "{nominal_count}");
        assert!(layout.has_unclosed_opener);
        let expected = assert_chunked_like_one_pass(&stars, &found);
        assert!(!expected.has_unclosed_opener);
        assert_eq!(kinds_of(&layout), kinds_of(&expected));
        assert_same_headings(&layout, &expected);
        assert!(has_heading(&layout, "last"));
        assert!(!layout.ends_with_newline);
    }

    /// A file whose first line is a lone LF: the section of a heading right after it is
    /// scanned from the start of the file.
    #[test]
    fn section_after_a_first_line_feed_matches_the_whole_scan() {
        for text in ["\n# Heading\nhit\n# Next\nafter\n", "\nTitle\n===\nhit\n"] {
            let whole = scan_threaded(text.as_bytes(), 1);
            let layout = scan_sections_of(text.as_bytes(), 1, &[3]);
            assert!(!layout.covers_whole_file(), "{text:?}");
            assert_sections_match(&layout, &whole);
            assert_eq!(layout.line_index().line_kind(line_no(1)), LineKind::Blank);
            assert_eq!(layout.line_index().line_kind(line_no(2)), LineKind::Heading);
        }
    }

    #[test]
    fn splice_lines_with_a_comment_or_html_block_match_a_rescan() {
        let text = "# Title\n\n<!--\n## draft\n-->\n\n<div>\n## in\n\n## out\n";
        let bytes = text.as_bytes();
        let layout = scan_threaded(bytes, 1);
        assert_splice_matches(bytes, &layout, 4, 4, &["-->", "## now a heading", "<!--"]);
        assert_splice_matches(bytes, &layout, 8, 9, &["## in the block"]);
        assert_splice_matches(bytes, &layout, 3, 3, &["text"]);
    }

    /// The batches of two replacements the MCP server writes through its cache: lines that
    /// meet, replaced by lines as long, shorter and longer; lines with a blank line between;
    /// two that open and close a fence; and the same with a heading between them, which the
    /// fence takes in.
    #[test]
    fn batches_of_two_replacements_match_a_rescan() {
        let two = "alpha\nbeta\n";
        assert_utf8_batch_matches(two, &[(1, 1, &["ALPHA"]), (2, 2, &["BETA"])]);
        assert_utf8_batch_matches(two, &[(1, 1, &["A"]), (2, 2, &["BETA-PLUS"])]);
        assert_utf8_batch_matches(two, &[(1, 1, &["ALPHA-PLUS"]), (2, 2, &["B"])]);
        assert_utf8_batch_matches("alpha\n\nbeta\n", &[(1, 1, &["ALPHA"]), (3, 3, &["BETA"])]);
        let fence = "# A\nalpha\nbeta\n# B\n";
        assert_utf8_batch_matches(fence, &[(2, 2, &["```"]), (3, 3, &["```"])]);
        let gap = "# A\nalpha\n# In\nbeta\n# B\n";
        assert_utf8_batch_matches(gap, &[(2, 2, &["```"]), (4, 4, &["```"])]);
    }

    /// Replacements the classification agrees again between, each spliced from the old file
    /// on its own; one whose line before is the line the stretch before it agreed on, which
    /// it turns into a heading; and a fence opened and closed by replacements with blank lines
    /// and a heading between them.
    #[test]
    fn replacements_apart_match_a_rescan() {
        let text = "# A\n\npara\n\n# B\n\nx\n";
        assert_utf8_batch_matches(text, &[(3, 3, &["## Now"]), (7, 7, &["y", "z"])]);
        let text = "# T\n\nx\ny\nz\n\nend\n";
        assert_utf8_batch_matches(text, &[(3, 3, &["x2"]), (5, 5, &["==="])]);
        assert_utf8_batch_matches(text, &[(3, 3, &["```"]), (5, 5, &["==="])]);
        assert_utf8_batch_matches(text, &[(3, 3, &["x2"]), (4, 4, &["y2"]), (7, 7, &["==="])]);
        let text = "# A\n\none\n\n# In\n\ntwo\n\n# B\n";
        assert_utf8_batch_matches(text, &[(3, 3, &["```"]), (7, 7, &["```"])]);
        assert_utf8_batch_matches(
            text,
            &[(1, 1, &["```"]), (5, 5, &["# Changed"]), (9, 9, &["```"])],
        );
        assert_utf8_batch_matches(text, &[(3, 3, &["<!--"]), (7, 7, &["-->", "# Out"])]);
    }

    /// Replacements that put lines in, take lines out, meet the replacement before, or end
    /// the file, whose last line has no newline.
    #[test]
    fn replacements_that_change_the_line_count_match_a_rescan() {
        let text = "# A\nalpha\n\nbeta\ngamma\n\n# B\ndelta";
        assert_utf8_batch_matches(
            text,
            &[
                (2, 2, &["one", "two", "three"]),
                (4, 5, &[]),
                (8, 8, &["last", "more"]),
            ],
        );
        assert_utf8_batch_matches(
            text,
            &[
                (1, 2, &["Title"]),
                (3, 3, &["==="]),
                (4, 4, &["```", "code"]),
            ],
        );
        assert_utf8_batch_matches(text, &[(2, 2, &[]), (4, 4, &[]), (7, 8, &["# C"])]);
    }

    /// A batch over a file of several chunks: one replacement in the first chunk, and two
    /// in a later one that open and close a fence around a seam, so that the old lines
    /// between them are scanned again in one stretch across it.
    #[test]
    fn batches_across_chunks_match_a_rescan() {
        let bytes = large_markdown();
        let layout = scan_threaded(&bytes, 1);
        assert!(layout.chunks.len() >= 3);
        let seam = layout.chunks.get(2).unwrap().byte_start();
        let before = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap()
            .as_u32();
        let open = before - 2;
        let close = before + 3;
        assert_ne!(chunk_of(&layout, open), chunk_of(&layout, close));
        for number in open..=close {
            assert_eq!(
                layout.line_index().line_kind(line_no(number)),
                LineKind::Text,
                "line {number}"
            );
        }
        let edits = utf8_edits(
            &layout,
            &[
                (10, 10, &["## Early"]),
                (open, open, &["```"]),
                (close, close, &["```", "# After the fence"]),
            ],
        );
        assert_batch_matches(&bytes, &layout, utf8(), &edits);
    }

    /// A batch in ISO-2022-JP: new lines in JIS X 0208 that meet an edit after them, and a
    /// fence opened and closed around an old line in JIS X 0208.
    #[test]
    fn batches_in_iso_2022_jp_match_a_rescan() {
        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        let bytes = encode_bytes(iso, "# 見出し\n日本\nalpha\n語の行\nbeta\n# 終わり\n");
        let file = ChunkFile::write(&bytes, iso);
        let layout = scan_reader(file.reader(), 1);
        let edit = |first, last, text: &str| (first, last, encode_bytes(iso, text));
        assert_batch_matches(
            &bytes,
            &layout,
            iso,
            &[
                edit(2, 2, "テスト\n"),
                edit(3, 3, "```\n"),
                edit(5, 5, "```\n"),
            ],
        );
        assert_batch_matches(
            &bytes,
            &layout,
            iso,
            &[edit(1, 1, "新しい\n===\n"), edit(4, 4, "語\n二行\n")],
        );
    }

    /// Batches in a file that starts with `---`: front matter no line closes, which a later
    /// `---` or a new first line may decide, and front matter a replacement unmakes.
    #[test]
    fn batches_that_may_decide_front_matter_match_a_rescan() {
        let unclosed = "---\n# Title\n\nbody\n## Later\nlast\n";
        assert_utf8_batch_matches(unclosed, &[(2, 2, &["# Other"]), (4, 4, &["---"])]);
        assert_utf8_batch_matches(unclosed, &[(1, 1, &["plain"]), (5, 5, &["---"])]);
        assert_utf8_batch_matches(unclosed, &[(2, 2, &["x"]), (6, 6, &["y"])]);
        let closed = "---\ntitle: x\n---\n# Title\n\nbody\n";
        assert_utf8_batch_matches(closed, &[(2, 2, &["title: y"]), (3, 3, &["x"])]);
        assert_utf8_batch_matches(closed, &[(3, 3, &["x"]), (6, 6, &["---", "more"])]);
        assert_utf8_batch_matches(closed, &[(2, 2, &["# not"]), (5, 5, &["text"])]);
    }

    /// An old line that a batch reads back, rewritten in place to as many bytes after the
    /// scan, makes the file changed: the batch gives no layout, and the rewrite stays.
    #[test]
    fn batch_that_reads_back_a_rewritten_line_is_changed() {
        let text = "# A\nalpha\n# In\nbeta\n# B\n";
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("batch.md");
        fs::write(&path, text).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let layout = scan_reader(&reader, 1);
        let edits = utf8_edits(&layout, &[(2, 2, &["```"]), (4, 4, &["```"])]);
        let replacements: Vec<LineReplacement<'_>> = edits
            .iter()
            .map(|(first, last, encoded)| LineReplacement {
                lines: line_range(*first, *last),
                encoded_lines: encoded,
            })
            .collect();
        let pool = ChunkPool::new();
        let scratch = ScanScratchPool::new();
        let splicer = LayoutSplicer::new(&reader, &pool, &scratch);
        let rewritten = "# A\nalpha\n# IN\nbeta\n# B\n";
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(layout.line_start(3).unwrap().as_u64()))
            .unwrap();
        file.write_all(b"# IN").unwrap();
        file.flush().unwrap();
        let error = splicer
            .splice_lines(layout.whole_file().unwrap(), &replacements)
            .expect_err("a batch over a rewritten line spliced");
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
        assert_eq!(fs::read(&path).unwrap(), rewritten.as_bytes());
        file.seek(SeekFrom::Start(layout.line_start(3).unwrap().as_u64()))
            .unwrap();
        file.write_all(b"# In").unwrap();
        file.flush().unwrap();
        assert!(
            splicer
                .splice_lines(layout.whole_file().unwrap(), &replacements)
                .unwrap()
                .is_some()
        );
    }

    /// One line for each byte: 16 chunks on four threads, of which seven pass the line limit.
    const FEEDS_LEN: usize = 40 * 1024 * 1024;
    const FEEDS_CHUNK_LEN: usize = FEEDS_LEN / 16;
    const FEEDS_CHUNKS_TO_LIMIT: usize = super::MAX_LINE_COUNT as usize / FEEDS_CHUNK_LEN + 1;

    fn plain_options() -> LayoutOptions {
        LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::empty(),
        }
    }

    #[test]
    fn scan_past_the_line_limit_starts_no_other_chunk() {
        const THREADS: usize = 4;
        let file = ChunkFile::write(&vec![b'\n'; FEEDS_LEN], utf8());
        let chunk_reads = AtomicUsize::new(0);
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(NonZeroUsize::new(THREADS));
        let error = LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(plain_options(), 0, |_| {
                chunk_reads.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap_err();
        assert!(matches!(error, Error::TooManyLines { .. }), "{error:?}");
        // Past the limit each other thread may still finish the chunk it holds.
        let most = FEEDS_CHUNKS_TO_LIMIT + THREADS - 1;
        let read = chunk_reads.load(Ordering::SeqCst);
        assert!(
            read <= most,
            "read {read} chunks of 16, at most {most} expected"
        );
    }

    /// Adjacent replacements, a fence opened and closed, a delete that crosses a chunk, and
    /// random replacement sequences all splice to the same layout as a scan of the edited
    /// bytes: headings, line numbers, bytes, fingerprints and columns.
    #[test]
    fn splice_differentials_match_a_whole_file_rescan() {
        assert_utf8_batch_matches(
            "alpha\nbeta\ngamma\n",
            &[(1, 1, &["ALPHA"]), (2, 2, &["BETA"])],
        );
        assert_utf8_batch_matches(
            "# Title\n\nold paragraph\n\n## Later\n\nstill here\n",
            &[(3, 3, &["```", "inside"]), (7, 7, &["```"])],
        );
        let bytes = large_markdown();
        let layout = scan_threaded(&bytes, 1);
        assert!(layout.chunks.len() >= 3);
        let seam = layout.chunks.get(2).unwrap().byte_start();
        let first = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap()
            .as_u32();
        let last = layout.line_index().line_number(seam).unwrap().as_u32() + 2;
        let edits = utf8_edits(&layout, &[(first, last, &[])]);
        assert_batch_matches(&bytes, &layout, utf8(), &edits);
    }

    /// Random documents and random replacement sequences splice to the layout of a scan of
    /// the edited file.
    #[test]
    fn random_splices_match_a_whole_file_rescan() {
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng = rng.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            rng
        };
        let pieces = [
            "# Head\n",
            "para\n",
            "\n",
            "```\n",
            "code\n",
            "- item\n",
            "Title\n",
            "===\n",
            "## Later\n",
        ];
        for _ in 0..24 {
            let line_count = 6 + usize::try_from(next() % 10).unwrap();
            let mut text = String::new();
            for _ in 0..line_count {
                let piece = usize::try_from(next() % u64::try_from(pieces.len()).unwrap()).unwrap();
                text.push_str(pieces[piece]);
            }
            if !text.ends_with('\n') {
                text.push('\n');
            }
            let layout = scan_threaded(text.as_bytes(), 1);
            let count = layout.line_count();
            if count < 3 {
                continue;
            }
            let mut edits = Vec::new();
            let mut line = 1 + u32::try_from(next() % u64::from(count)).unwrap();
            while line <= count && edits.len() < 3 {
                let last = (line + u32::try_from(next() % 2).unwrap()).min(count);
                let new = match next() % 4 {
                    0 => vec!["REPLACED"],
                    1 => vec!["```", "x", "```"],
                    2 => vec![],
                    _ => vec!["## New", "body"],
                };
                let encoded = utf8_edits(&layout, &[(line, last, &new)])
                    .into_iter()
                    .next()
                    .unwrap()
                    .2;
                edits.push((line, last, encoded));
                line = last + 2 + u32::try_from(next() % 3).unwrap();
            }
            if edits.is_empty() {
                continue;
            }
            let batch: Vec<TestEdit> = edits;
            assert_batch_matches(text.as_bytes(), &layout, utf8(), &batch);
        }
    }

    /// A splice that would pass the line limit yields `TooManyLines` and no layout.
    #[test]
    fn splice_past_the_line_limit_is_too_many_lines() {
        let file = ChunkFile::write(b"one\n", utf8());
        let layout = scan_reader(file.reader(), 1);
        let extra = super::MAX_LINE_COUNT as usize + 1;
        let encoded = vec![b'\n'; extra];
        let replacement = LineReplacement {
            lines: line_range(1, 1),
            encoded_lines: &encoded,
        };
        let pool = ChunkPool::new();
        let error = LayoutSplicer::new(file.reader(), &pool, &ScanScratchPool::new())
            .splice_lines(layout.whole_file().unwrap(), &[replacement])
            .expect_err("past the line limit");
        assert!(matches!(error, Error::TooManyLines { .. }), "{error:?}");
    }

    /// A NUL put in counts by where it lands in the new file: a longer stretch before it can
    /// move it past the first 8192 bytes, which the binary check looks at.
    #[test]
    fn nul_put_in_is_noted_by_where_it_lands() {
        let lines = "plain text of the line\n".repeat(600);
        let longer = "more text of the line ".repeat(100);
        // Line 300 starts at 6877 in the old file, and past 8192 once line 2 is longer.
        assert_utf8_batch_matches(&lines, &[(2, 2, &[longer.as_str()]), (300, 300, &["a\0b"])]);
        assert_utf8_batch_matches(&lines, &[(2, 2, &["x"]), (500, 500, &["a\0b"])]);
        let gbk: FileEncoding = "gbk".parse().unwrap();
        let bytes = encode_bytes(gbk, &"文字 of the line\n".repeat(600));
        let file = ChunkFile::write(&bytes, gbk);
        let layout = scan_reader(file.reader(), 1);
        let edits = [
            (2, 2, encode_bytes(gbk, &format!("{}\n", "长".repeat(1000)))),
            (450, 450, encode_bytes(gbk, "a\0b\nc\n")),
        ];
        assert_batch_matches(&bytes, &layout, gbk, &edits);
    }

    /// Edits refuse a file with a NUL past its first bytes, of which only the first is noted: a
    /// splice that took it out would not know of the next.
    #[test]
    #[should_panic(expected = "a file with a NUL past its first bytes is not spliced")]
    fn file_with_a_nul_past_its_first_bytes_is_not_spliced() {
        let text = format!("{}a\0b\nc\0d\n", "plain text\n".repeat(900));
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let layout = scan_reader(file.reader(), 1);
        assert!(layout.has_unexpected_nul());
        let _ = LayoutSplicer::new(file.reader(), &ChunkPool::new(), &ScanScratchPool::new())
            .splice_lines(
                layout.whole_file().unwrap(),
                &[LineReplacement {
                    lines: line_range(901, 901),
                    encoded_lines: b"ab\n",
                }],
            );
    }

    #[test]
    fn scratch_handed_back_keeps_its_table_emptied() {
        let pool = ScanScratchPool::new();
        {
            let mut lease = pool.take();
            let indexes = lease.indexes();
            indexes.reserve_exact(16);
            indexes.push(3);
        }
        let mut lease = pool.take();
        let indexes = lease.indexes();
        assert_eq!(*indexes, Vec::<usize>::new());
        assert!(indexes.capacity() >= 16, "the table was not kept");
    }

    #[test]
    fn oversized_scratch_is_dropped() {
        let pool = ScanScratchPool::new();
        {
            let mut lease = pool.take();
            let indexes = lease.indexes();
            indexes.reserve_exact(SCRATCH_MAX_BYTES / size_of::<usize>() + 1);
        }
        let mut lease = pool.take();
        assert_eq!(lease.indexes().capacity(), 0);
    }
}
