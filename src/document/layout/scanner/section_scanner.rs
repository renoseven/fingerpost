// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The scan of only the sections that hold some lines: every chunk walked for its headings,
//! then the own lines of those sections scanned again from the classifier their heading line
//! was classified from; and how it ends, with the layout or with the whole file to scan.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::worker::WorkerPool;
use crate::document::chunk::{ChunkPool, ChunkReader};
use crate::document::encoding::DecodingState;
use crate::document::format::Format;
use crate::document::layout::line_counter::LineCountSummary;
use crate::document::layout::lines::LineNumber;
use crate::document::layout::sections::{Heading, HeadingTableBuilder};
use crate::document::layout::{
    Layout, LayoutCoverage, LayoutOptions, MAX_LINE_COUNT, ScanPlan, check_line_count,
};
use crate::error::Error;

use super::boundary::{self, RescanMode};
use super::chunk_headings::ChunkHeadings;
use super::chunk_scan_state::ChunkScanState;
use super::{ScanScratch, ScanScratchLease, ScanScratchPool};

/// The most bytes one read of the lines [`SectionScanner::scan`] scans again takes as its
/// own: 4 MiB, the most a chunk of a long file takes, so that a long section is scanned a part
/// at a time and each line starts well within the 16 MiB a line table reaches.
const SECTION_PART_LEN: u64 = 4 * 1024 * 1024;

/// How far a scan that has to see the line after its own reads on: any overlap is read through
/// the end of the line it falls in.
const NEXT_LINE_OVERLAP: usize = 1;

/// The scan of the sections that hold some lines of a file: reads the chunks of a
/// [`ChunkReader`] by position into chunks of a [`ChunkPool`], walks them for their headings
/// and scans the sections' lines again with [`ChunkScanState`], on the threads of a
/// [`WorkerPool`], each job with a scratch from a [`ScanScratchPool`]. It does not scan the
/// whole file: when it cannot scan only the sections, it says so, and the caller scans the
/// whole file.
#[derive(Debug, Clone, Copy)]
pub struct SectionScanner<'a> {
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
    worker_pool: &'a WorkerPool,
    scratch_pool: &'a ScanScratchPool,
}

impl<'a> SectionScanner<'a> {
    /// Scans sections of `reader` into chunks from `pool`, using `worker_pool` and
    /// job-local scratch borrowed from `scratch_pool`.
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

    /// The layout of the sections that hold `found_lines`, with `M`'s classifier, the file's
    /// chunks having the nominal ranges `nominals`, as `LayoutScanner::scan_sections`
    /// describes it; `None` requests a full scan when a heading classifier was
    /// not kept. No hits still gives a layout, with an empty set of line tables.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with the [`ChecksumError`](crate::error::ChecksumError) of reading a chunk, and with
    /// [`ChecksumError::Changed`](crate::error::ChecksumError::Changed) when the file no longer has the lines `summary` describes, is no
    /// longer valid UTF-8, or two adjacent chunks do not join.
    pub fn scan<M: Format + Sync>(
        &self,
        options: LayoutOptions,
        nominals: &[ByteRange],
        found_lines: &[LineNumber],
        summary: &LineCountSummary,
    ) -> Result<Option<Layout>, Error> {
        let walks = self.scan_headings::<M>(options, nominals)?;
        let file_start = walks
            .iter()
            .find(|walk| !walk.is_empty())
            .map_or_else(M::default, |walk| walk.start_classifier().clone());
        let heading_count = walks.iter().map(ChunkHeadings::heading_count).sum();
        let mut headings = HeadingTableBuilder::with_capacity(heading_count);
        let mut classifiers: Vec<Option<M>> = Vec::with_capacity(heading_count);
        let mut line_count = 0u32;
        for walk in walks {
            let lines = walk.line_count();
            let walked = walk.into_headings();
            headings.extend_chunk(walked.headings, line_count);
            classifiers.extend(walked.classifiers);
            line_count =
                check_line_count(self.reader.path(), u64::from(line_count) + u64::from(lines))?;
        }
        assert_eq!(
            headings.len(),
            classifiers.len(),
            "a heading has no slot for its classifier"
        );
        let headings = headings.finish();
        if line_count != summary.line_count {
            return Err(self.reader.changed_error().into());
        }
        let Some(rescans) = Self::section_rescans(
            headings.as_slice(),
            &classifiers,
            &file_start,
            found_lines,
            line_count,
            self.reader.stamp().len(),
        ) else {
            return Ok(None);
        };
        let part_options = LayoutOptions {
            plan: options.plan & (ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES),
            ..options
        };
        let rescans = self.split_long_rescans::<M>(rescans, part_options)?;
        let scanned = self.worker_pool.try_map_init(
            &rescans,
            || self.scratch_pool.take(),
            |scratch: &mut ScanScratchLease<'_>, rescan| -> Result<_, Error> {
                self.rescan_section(rescan, part_options, scratch)
                    .map(|parts| (rescan.first_line, rescan.last_line, parts))
            },
        )?;
        let mut layout = Layout::empty(
            self.reader.encoding(),
            options,
            LayoutCoverage::SelectedSections { lines_after: 0 },
            scanned.len(),
        );
        layout.set_headings(headings);
        for rescan in scanned {
            let (first, last, parts) = rescan;
            let mut lines_before = first - 1;
            for part in parts {
                let lines = part.line_count();
                assert!(
                    lines_before >= layout.last_indexed_line_number(),
                    "sections scanned again overlap"
                );
                part.merge_at(&mut layout, lines_before, None);
                lines_before = lines_before
                    .checked_add(lines)
                    .unwrap_or_else(|| panic!("a section has more lines than can be counted"));
            }
            if lines_before != last {
                return Err(self.reader.changed_error().into());
            }
        }
        let lines_after = line_count
            .checked_sub(layout.last_indexed_line_number())
            .unwrap_or_else(|| panic!("a section ends past the last line"));
        layout.finish_selected_sections(lines_after, summary.ends_with_newline);
        if !summary.checksums.is_empty() {
            self.reader
                .verifier()
                .verify_unchanged(&summary.checksums, self.worker_pool)?;
        }
        Ok(Some(layout))
    }

    /// Walks every chunk of the file, of the nominal ranges `nominals`, for its headings with
    /// `M`'s classifier, as `LayoutScanner` scans them: in parallel; then the chunks whose walk
    /// assumed what the chunks before showed false, in waves, read on past their own lines;
    /// then, when the file ends inside a provisional block that was never closed, the first
    /// chunk from the classifier after a blank line, and the waves again.
    /// The walks, in chunk order.
    fn scan_headings<M: Format + Sync>(
        &self,
        options: LayoutOptions,
        nominals: &[ByteRange],
    ) -> Result<Vec<ChunkHeadings<M>>, Error> {
        let line_count = AtomicU64::new(0);
        let mut walks = if self.worker_pool.threads().get() < 2 {
            let mut scratch = self.scratch_pool.take();
            let mut walks = Vec::with_capacity(nominals.len());
            for &nominal in nominals {
                let walk =
                    self.scan_chunk_headings::<M>(&mut scratch, nominal, options, 0, None, None)?;
                let total = line_count.fetch_add(u64::from(walk.line_count()), Ordering::Relaxed)
                    + u64::from(walk.line_count());
                check_line_count(self.reader.path(), total)?;
                walks.push(walk);
            }
            walks
        } else {
            let Some(walks) = self.worker_pool.try_map_init_until_stopped(
                nominals,
                || self.scratch_pool.take(),
                |scratch: &mut ScanScratchLease<'_>, &nominal, batch| -> Result<_, Error> {
                    let walk =
                        self.scan_chunk_headings::<M>(scratch, nominal, options, 0, None, None)?;
                    let total = line_count
                        .fetch_add(u64::from(walk.line_count()), Ordering::Relaxed)
                        + u64::from(walk.line_count());
                    if total > u64::from(MAX_LINE_COUNT) {
                        batch.stop();
                    }
                    Ok(walk)
                },
            )?
            else {
                check_line_count(self.reader.path(), line_count.load(Ordering::Relaxed))?;
                panic!("a chunk was skipped before the line limit");
            };
            walks
        };
        boundary::reconcile_chunks(
            &mut walks,
            nominals,
            self.reader,
            self.worker_pool,
            self.scratch_pool,
            |scratch, nominal, start, mode| {
                let prior = match mode {
                    RescanMode::Wave(prior) => Some(prior),
                    RescanMode::RestartFirst(_) => None,
                };
                self.scan_chunk_headings(
                    scratch,
                    nominal,
                    options,
                    NEXT_LINE_OVERLAP,
                    Some(start),
                    prior,
                )
            },
        )?;
        Ok(walks)
    }

    /// Walks the chunk of `nominal`, read `overlap` bytes on past its own, for the headings
    /// `options.plan` makes, as [`ChunkHeadings::new`] walks it from `start` with `prior`.
    fn scan_chunk_headings<M: Format>(
        &self,
        scratch: &mut ScanScratch,
        nominal: ByteRange,
        options: LayoutOptions,
        overlap: usize,
        start: Option<&M>,
        prior: Option<&ChunkHeadings<M>>,
    ) -> Result<ChunkHeadings<M>, Error> {
        let chunk = self
            .reader
            .read_scan_exact_utf8(nominal, overlap, self.pool)?;
        let line_feeds = scratch.indexes();
        Ok(ChunkHeadings::new(
            &chunk,
            start,
            prior,
            self.reader.encoding(),
            options.plan,
            line_feeds,
        ))
    }

    /// The lines [`SectionScanner::scan`] scans again for `found_lines`, in order: for each
    /// section that holds one, the section of the nearest of `headings` at or before it, or
    /// the whole file's before the first, its own lines and the line of the heading after
    /// them; sections one after another, the heading after one being the next one's, are
    /// scanned as one. `classifiers` are what each heading line was classified from, when it
    /// was kept, `file_start` what the first line was; the file has `line_count` lines and
    /// `file_len` bytes. `None` when the classifier of a section's heading line was not kept.
    fn section_rescans<M: Format>(
        headings: &[Heading],
        classifiers: &[Option<M>],
        file_start: &M,
        found_lines: &[LineNumber],
        line_count: u32,
        file_len: u64,
    ) -> Option<Vec<SectionRescan<M>>> {
        let mut rescans: Vec<SectionRescan<M>> = Vec::new();
        let mut taken: Option<Option<usize>> = None;
        for &line in found_lines {
            let after = headings.partition_point(|heading| heading.line_number() <= line);
            let section = after.checked_sub(1);
            if taken == Some(section) {
                continue;
            }
            taken = Some(section);
            let (first, start, classifier) = match section {
                // A part read from byte 0 starts at the file's first line, so a heading right
                // after a first line that is one LF is scanned from that line.
                Some(index)
                    if headings
                        .get(index)
                        .is_some_and(|heading| heading.offset() == ByteOffset::new(1)) =>
                {
                    (1, ByteOffset::ZERO, file_start)
                }
                Some(index) => {
                    let heading = headings.get(index)?;
                    (
                        heading.line_number().as_u32(),
                        heading.offset(),
                        classifiers.get(index)?.as_ref()?,
                    )
                }
                None => (1, ByteOffset::ZERO, file_start),
            };
            let (last, nominal_end) = headings
                .get(after)
                .map_or((line_count, ByteOffset::new(file_len)), |next| {
                    (next.line_number().as_u32(), next.offset())
                });
            if let Some(open) = rescans.last_mut()
                && first <= open.last_line
            {
                open.last_line = last;
                open.nominal = ByteRange::new(open.nominal.start(), nominal_end)?;
                continue;
            }
            rescans.push(SectionRescan {
                first_line: first,
                last_line: last,
                nominal: ByteRange::new(start, nominal_end)?,
                classifier: classifier.clone(),
            });
        }
        Some(rescans)
    }

    /// Splits a section longer than [`SECTION_PART_LEN`] into parts that can be scanned on
    /// different threads. A sequential heading walk records the classifier at each part
    /// start, without a line table; each part then keeps its own first and last line.
    fn split_long_rescans<M: Format>(
        &self,
        rescans: Vec<SectionRescan<M>>,
        options: LayoutOptions,
    ) -> Result<Vec<SectionRescan<M>>, Error> {
        let mut split = Vec::with_capacity(rescans.len());
        let mut scratch = self.scratch_pool.take();
        for rescan in rescans {
            let span = rescan.nominal.len();
            let threads = self.worker_pool.threads().get() as u64;
            // A heading walk to learn the classifier at each cut costs about as much as
            // scanning one more part. Split only when at least two parts can run together
            // and the section is long enough that that walk is repaid.
            if span <= SECTION_PART_LEN
                || threads < 2
                || span <= SECTION_PART_LEN.saturating_mul(threads)
            {
                split.push(rescan);
                continue;
            }
            let mut classifier = rescan.classifier.clone();
            let mut first = rescan.first_line;
            let mut from = rescan.nominal.start().saturating_sub(1);
            let mut lines_before = rescan.first_line.saturating_sub(1);
            loop {
                let to = from
                    .saturating_add(SECTION_PART_LEN)
                    .min(rescan.nominal.end());
                let last_part = to >= rescan.nominal.end();
                let nominal = ByteRange::new(from, to)
                    .unwrap_or_else(|| panic!("a section ends before it starts"));
                let walk = self.scan_chunk_headings(
                    &mut scratch,
                    nominal,
                    options,
                    NEXT_LINE_OVERLAP,
                    Some(&classifier),
                    None,
                )?;
                let part_lines = walk.line_count();
                let last = if last_part {
                    rescan.last_line
                } else {
                    lines_before
                        .checked_add(part_lines)
                        .unwrap_or_else(|| panic!("a section has more lines than fit"))
                };
                let part_start = from.saturating_add(1).max(rescan.nominal.start());
                split.push(SectionRescan {
                    first_line: first,
                    last_line: last,
                    nominal: ByteRange::new(part_start, to)
                        .unwrap_or_else(|| panic!("a section part ends before it starts")),
                    classifier: classifier.clone(),
                });
                if last_part {
                    break;
                }
                let Some(boundary) = walk.boundary() else {
                    panic!("a long section part has no line of its own");
                };
                classifier = boundary.end_classifier.clone();
                lines_before = last;
                first = last.saturating_add(1);
                from = to;
            }
        }
        Ok(split)
    }

    /// Scans the lines of `rescan` with `options`, a part of at most
    /// [`SECTION_PART_LEN`] bytes at a time, each part from the classifier the one before
    /// ended in, each in a chunk of the file: from the start of its first line through the end
    /// of the line its nominal end falls in, that end being at most the nominal end of
    /// `rescan`, and one more line read on past it.
    fn rescan_section<M: Format>(
        &self,
        rescan: &SectionRescan<M>,
        options: LayoutOptions,
        scratch: &mut ScanScratch,
    ) -> Result<Vec<ChunkScanState<M>>, Error> {
        let encoding = self.reader.encoding();
        let mut parts = Vec::new();
        let mut classifier = rescan.classifier.clone();
        let mut from = rescan.nominal.start().saturating_sub(1);
        loop {
            let to = from
                .saturating_add(SECTION_PART_LEN)
                .min(rescan.nominal.end());
            let nominal = ByteRange::new(from, to)
                .unwrap_or_else(|| panic!("a section ends before it starts"));
            let chunk = self.reader.read_scan(
                nominal,
                NEXT_LINE_OVERLAP,
                DecodingState::INITIAL,
                self.pool,
            )?;
            if !chunk.has_exact_utf8_text() {
                return Err(self.reader.changed_error().into());
            }
            let part = ChunkScanState::scan(
                &chunk,
                Some(&classifier),
                DecodingState::INITIAL,
                encoding,
                options,
                scratch,
            )?;
            classifier = part.end_classifier().clone();
            parts.push(part);
            if to >= rescan.nominal.end() {
                self.reader
                    .verify_joined(parts.iter().map(ChunkScanState::joint))?;
                return Ok(parts);
            }
            from = to;
        }
    }
}

/// The lines [`SectionScanner::scan`] scans again at once: from line `first_line`, which
/// starts at `nominal.start()` and is classified from `classifier`, through line `last_line`,
/// a heading's line or the file's last.
struct SectionRescan<M> {
    first_line: u32,
    last_line: u32,
    /// Where the nominal range of the scan sits: from the start of line `first_line` to the
    /// start of line `last_line` when it is a heading's, or the end of the file. The scan
    /// reads on past `nominal.end()`, through line `last_line` and the line after its own
    /// lines, so `nominal.end()` is not the last byte it reads.
    nominal: ByteRange,
    classifier: M,
}
