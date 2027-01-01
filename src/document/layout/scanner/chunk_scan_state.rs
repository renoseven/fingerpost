// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The scan of one chunk: the state that classifies its lines in order and fills the chunk's
//! tables, merged into the layout afterwards, and the line it is handed at a time.

use std::ops::Range;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::checksum::RangeHash;
use crate::document::chunk::{Chunk, ChunkJoint, ChunkText};
use crate::document::encoding::{DecodingState, FileEncoding, LineTerminator};
use crate::document::format::{Format, HeadingLevel, LineClassification, LineKind};
use crate::document::layout::body::{BodyBlockCutter, BodyLine};
use crate::document::layout::lines::{LineNumber, LineTable};
use crate::document::layout::sections::{ChunkHeading, HeadingLine, HeadingTableBuilder};
use crate::document::layout::{Layout, LayoutOptions, ScanPlan};
use crate::error::Error;

use super::ScanScratch;
use super::boundary::{self, ChunkBoundary, ReconcilableChunk};

/// One line of a chunk, handed to [`ChunkScanState`] for one call: it borrows the chunk's
/// text.
#[derive(Debug, Clone, Copy)]
struct ScanLine<'a> {
    /// The index of the line in its chunk's line table, from 0.
    index: u32,
    /// Where the line starts in the file.
    offset: ByteOffset,
    /// The decoded text, without the newline and the carriage return of a CRLF.
    text: &'a str,
    /// How the line ends; `None` for a last line without a newline.
    terminator: Option<LineTerminator>,
}

/// Information from outside a chunk available when classifying its lines.
#[derive(Debug)]
enum ScanPass<'a, M: Format> {
    /// A first pass may have to infer the starting classifier from the preceding line.
    Initial { start: Option<&'a M> },
    /// A corrected start can still converge with the first pass at a closing fence.
    Rescan {
        start: &'a M,
        prior: Option<&'a ChunkScanState<M>>,
    },
    /// A splice can see the following line of the old file, but cannot reuse its line table.
    Splice {
        start: &'a M,
        next_line: Option<&'a str>,
    },
}

/// The scan state of one chunk, `M` being the format's line classifier. It is built over the
/// chunk's lines in order and keeps the chunk's tables, which tell a line by its index in the
/// chunk's line table, from 0, until it is merged into the layout, and the classifier it
/// started in and the one it ended in, before the lines read on past its own.
///
/// A chunk is classified from the classifier it is given, such as the one the chunk before
/// ended in. Without one, a chunk that does not start the file is classified after the line
/// read before it, as if that line followed a blank line and did not open a fenced code
/// block. The headings are taken from the line table, and their text copied, only once the
/// chunk's lines are all recorded.
#[derive(Debug)]
pub struct ChunkScanState<M: Format> {
    plan: ScanPlan,
    encoding: FileEncoding,
    own: ByteRange,
    /// What the chunk knows of the start of the file, when it starts the file.
    file_start: Option<FileStart>,
    /// The classifier: the one before the next line while the own lines are recorded, the one
    /// after the last of them once they are.
    classifier: M,
    /// The first own line that closed a fence, and the classifier after that line.
    fence_close: Option<(u32, M)>,
    /// The classifier before the first own line.
    start: M,
    /// The classification the first own line gave the line read before it, when it changed it.
    previous_revision: Option<LineClassification>,
    /// The classification of the last own line recorded, as the lines after it left it.
    last_line: Option<LineClassification>,
    has_classified_next_line: bool,
    decoding_state: ChunkDecodingState,
    line_count: u32,
    lines: LineTable,
    headings: Vec<ChunkHeading>,
    malformed_indexes: Option<Vec<u32>>,
    non_initial_indexes: Vec<u32>,
    unexpected_nul_line_anchor: Option<ByteOffset>,
    lf_count: u64,
    crlf_count: u64,
    ends_with_newline: bool,
    joint: ChunkJoint,
    checksum: Option<RangeHash>,
}

impl<M: Format> ChunkScanState<M> {
    /// Scans `chunk`, read for the scan in `encoding`. `start` is the classifier its first line
    /// is classified from, when it is known, such as the one the chunk before ended in;
    /// `decoding` is the state of ISO-2022-JP decoding at the chunk's start.
    ///
    /// # Errors
    ///
    /// Returns [`Error::LineOffsetOverflow`] if a line start does not fit the table.
    pub fn scan(
        chunk: &Chunk<'_>,
        start: Option<&M>,
        decoding: DecodingState,
        encoding: FileEncoding,
        options: LayoutOptions,
        scratch: &mut ScanScratch,
    ) -> Result<Self, Error> {
        Self::scan_with_text(
            chunk,
            chunk.text(),
            start,
            decoding,
            encoding,
            options,
            scratch,
        )
    }

    /// Scans `chunk` using its already-borrowed `chunk_text` (the full context text), so the
    /// caller and the scan share the same validated `&str`.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkScanState::scan`].
    pub fn scan_with_text(
        chunk: &Chunk<'_>,
        chunk_text: ChunkText<'_>,
        start: Option<&M>,
        decoding: DecodingState,
        encoding: FileEncoding,
        options: LayoutOptions,
        scratch: &mut ScanScratch,
    ) -> Result<Self, Error> {
        Self::scan_with_pass(
            chunk,
            chunk_text,
            &ScanPass::Initial { start },
            decoding,
            encoding,
            options,
            scratch,
        )
    }

    /// Scans `chunk` as [`ChunkScanState::scan`] does. `prior`, the first scan of the same
    /// chunk, lends its line table from the first line that closed a fence on, when this scan
    /// reaches that line in the classifier `prior` left it in: every line after is then
    /// classified alike, so the rest of the table is copied once.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkScanState::scan`].
    pub fn rescan(
        chunk: &Chunk<'_>,
        start: &M,
        decoding: DecodingState,
        encoding: FileEncoding,
        options: LayoutOptions,
        prior: Option<&Self>,
        scratch: &mut ScanScratch,
    ) -> Result<Self, Error> {
        Self::scan_with_pass(
            chunk,
            chunk.text(),
            &ScanPass::Rescan { start, prior },
            decoding,
            encoding,
            options,
            scratch,
        )
    }

    /// Scans `chunk`, a part of the lines a splice puts in, from `start`, as
    /// [`ChunkScanState::scan`] does. When the chunk reads nothing on past its own lines,
    /// `next_line`, the text of the line after them in the new file without its newline, is
    /// classified after them, so that it can correct the last of them.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ChunkScanState::scan`].
    pub fn scan_splice(
        chunk: &Chunk<'_>,
        start: &M,
        next_line: Option<&str>,
        decoding: DecodingState,
        encoding: FileEncoding,
        options: LayoutOptions,
        scratch: &mut ScanScratch,
    ) -> Result<Self, Error> {
        Self::scan_with_pass(
            chunk,
            chunk.text(),
            &ScanPass::Splice { start, next_line },
            decoding,
            encoding,
            options,
            scratch,
        )
    }

    /// The classifier after the chunk's last line, before the lines read on past it: the one
    /// the next chunk's first line is to be classified from.
    #[must_use]
    pub fn end_classifier(&self) -> &M {
        &self.classifier
    }

    /// What the scan shows at the chunk's edges, for holding it against its neighbours;
    /// `None` when the chunk has no line of its own.
    #[must_use]
    pub fn boundary(&self) -> Option<ChunkBoundary<'_, M>> {
        (!self.is_empty()).then_some(ChunkBoundary {
            start_classifier: &self.start,
            end_classifier: &self.classifier,
            previous_revision: self.previous_revision,
            last_line: self.last_line,
            has_classified_next_line: self.has_classified_next_line,
        })
    }

    /// The state of ISO-2022-JP decoding at the chunk's start.
    #[must_use]
    pub fn start_decoding_state(&self) -> DecodingState {
        self.decoding_state.at_start
    }

    /// The state of ISO-2022-JP decoding after the chunk.
    #[must_use]
    pub fn end_decoding_state(&self) -> DecodingState {
        self.decoding_state.current
    }

    /// Whether the chunk has no line of its own.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.line_count == 0
    }

    /// The number of own lines.
    #[must_use]
    pub fn line_count(&self) -> u32 {
        self.line_count
    }

    /// The headings found in the chunk.
    #[must_use]
    pub fn heading_count(&self) -> usize {
        self.headings.len()
    }

    /// The two lines the chunk joins its neighbours by.
    #[must_use]
    pub fn joint(&self) -> ChunkJoint {
        self.joint
    }

    /// The checksum of the chunk's own bytes, taken when the chunk was read and a later pass may
    /// rescan it or compare checksums.
    #[must_use]
    pub fn checksum(&self) -> Option<RangeHash> {
        self.checksum
    }

    /// Appends the chunk to `layout`, which holds the chunks before it: its line table is
    /// shared, not copied; its headings are appended to `headings` and lines with notes, told
    /// by their indexes in the line table, become the file's line numbers, on from the lines
    /// before. A chunk without lines adds no line table and no lines. Only a whole-file scan
    /// accumulates file totals and cross-chunk hashes.
    pub fn merge(self, layout: &mut Layout, headings: &mut HeadingTableBuilder) {
        let lines_before = layout.line_count();
        self.merge_at(layout, lines_before, Some(headings));
    }

    /// Appends the chunk to `layout` placed after `lines_before` lines of the file. Used
    /// directly by selected-section scans whose chunks may have unindexed gaps between them.
    pub fn merge_at(
        self,
        layout: &mut Layout,
        lines_before: u32,
        headings: Option<&mut HeadingTableBuilder>,
    ) {
        let bom_and_opener = self
            .file_start
            .map(|start| (start.bom_len, start.has_unclosed_opener));
        let renumber = |index: u32| {
            lines_before
                .checked_add(index)
                .and_then(|n| n.checked_add(1))
                .and_then(LineNumber::new)
        };
        let has_lines = self.line_count > 0;
        let chunk_headings = self.headings;
        layout.append_chunk(
            self.lines,
            self.line_count,
            lines_before,
            self.own,
            self.lf_count,
            self.crlf_count,
            self.ends_with_newline,
            bom_and_opener,
            self.unexpected_nul_line_anchor,
            self.malformed_indexes
                .into_iter()
                .flatten()
                .filter_map(renumber),
            self.non_initial_indexes.into_iter().filter_map(renumber),
        );
        if has_lines && let Some(headings) = headings {
            headings.extend_chunk(chunk_headings, lines_before);
        }
    }

    /// Hands the chunk's own lines, with their kinds as the scan left them, to `cutter` in
    /// order, `line_start` lines of the file coming before the chunk.
    pub fn push_own_lines_to(
        &self,
        chunk: &Chunk<'_>,
        chunk_text: &ChunkText<'_>,
        line_start: u32,
        cutter: &mut BodyBlockCutter,
    ) {
        let own_start = self.own.start().as_u64();
        let text = chunk_text.as_str();
        let mut push = |index: u32, with_ending: &str| {
            let Some(number) = line_start
                .checked_add(index)
                .and_then(|before| before.checked_add(1))
                .and_then(LineNumber::new)
            else {
                return;
            };
            let start = own_start + u64::from(self.lines.byte_offset(index));
            let end = if index + 1 < self.line_count {
                own_start + u64::from(self.lines.byte_offset(index + 1))
            } else {
                self.own.end().as_u64()
            };
            let Some(bytes) = ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)) else {
                return;
            };
            cutter.push(&BodyLine {
                number,
                bytes,
                kind: self.lines.kind(index),
                text: LineTerminator::strip(with_ending),
            });
        };
        if chunk.has_exact_utf8_text() {
            let own_text_len = chunk.own_text_len();
            let mut line_start_at = 0;
            let mut index = 0;
            for nl in chunk_text.line_feeds(0..own_text_len) {
                if index >= self.line_count {
                    return;
                }
                push(index, text.get(line_start_at..=nl).unwrap_or_default());
                line_start_at = nl + 1;
                index += 1;
            }
            if index < self.line_count {
                push(
                    index,
                    text.get(line_start_at..own_text_len).unwrap_or_default(),
                );
            }
        } else {
            for (index, line) in (0..self.line_count).zip(chunk.decoded_own_lines()) {
                push(index, text.get(line.text).unwrap_or_default());
            }
        }
    }

    /// Scans `chunk` in `context`. The table of indexes noted on the way, the line feeds of the
    /// own text and then the heading lines, is lent by `scratch` and given back to it once the
    /// chunk is done. The columns the line table fills for each line are picked here once,
    /// from the plan, so the loop over the lines tests no plan bit.
    fn scan_with_pass(
        chunk: &Chunk<'_>,
        chunk_text: ChunkText<'_>,
        context: &ScanPass<'_, M>,
        decoding: DecodingState,
        encoding: FileEncoding,
        options: LayoutOptions,
        scratch: &mut ScanScratch,
    ) -> Result<Self, Error> {
        let (start, next_line, reuse) = match *context {
            ScanPass::Initial { start } => (start, None, None),
            ScanPass::Rescan { start, prior } => (Some(start), None, prior),
            ScanPass::Splice { start, next_line } => (Some(start), next_line, None),
        };
        let indexes = scratch.indexes();
        let capacity = Self::own_line_count(chunk, &chunk_text, indexes);
        let plan = options.plan;
        if !chunk.has_exact_utf8_text()
            && plan.contains(ScanPlan::HEADINGS)
            && indexes.capacity() < 32
        {
            *indexes = Vec::with_capacity(32);
        }
        let malformed = (plan.contains(ScanPlan::MALFORMED_LINES) && !chunk.has_exact_utf8_text())
            .then(|| Vec::with_capacity(8));
        let own = chunk.byte_range();
        let file_start = (own.start() == ByteOffset::ZERO).then(|| FileStart {
            bom_len: encoding.bom_len(chunk.as_bytes()),
            has_unclosed_opener: false,
        });
        let start = initial_classifier(chunk, start, encoding);
        let mut state = Self {
            plan,
            encoding,
            own,
            file_start,
            classifier: start.clone(),
            fence_close: None,
            start,
            previous_revision: None,
            last_line: None,
            has_classified_next_line: false,
            decoding_state: ChunkDecodingState {
                at_start: decoding,
                current: decoding,
            },
            line_count: 0,
            lines: LineTable::with_capacity(capacity, plan),
            headings: Vec::new(),
            malformed_indexes: malformed,
            non_initial_indexes: Vec::with_capacity(if encoding.is_stateful() { 8 } else { 0 }),
            unexpected_nul_line_anchor: None,
            lf_count: 0,
            crlf_count: 0,
            ends_with_newline: true,
            joint: chunk.joint(),
            checksum: Self::chunk_checksum(chunk, options),
        };
        let record_lines = match (
            plan.contains(ScanPlan::FILE_HASH),
            plan.contains(ScanPlan::PREFIX_HASHES),
            plan.contains(ScanPlan::OUTPUT_BYTES),
        ) {
            (false, _, false) => Self::record_lines::<false, false, false>,
            (false, _, true) => Self::record_lines::<false, false, true>,
            (true, false, false) => Self::record_lines::<true, false, false>,
            (true, false, true) => Self::record_lines::<true, false, true>,
            (true, true, false) => Self::record_lines::<true, true, false>,
            (true, true, true) => Self::record_lines::<true, true, true>,
        };
        let mut headings = HeadingSlots::new(indexes, plan.contains(ScanPlan::HEADINGS));
        let own_text_len = record_lines(
            &mut state,
            chunk,
            chunk_text,
            &mut headings,
            next_line,
            reuse,
        )?;
        // Where the lines a splice puts in land is not known yet, so any NUL among them counts.
        let nul_search_start = match context {
            ScanPass::Splice { .. } => ByteOffset::ZERO,
            ScanPass::Initial { .. } | ScanPass::Rescan { .. } => {
                ByteOffset::new(FileEncoding::HEAD_LEN as u64)
            }
        };
        state.finish(chunk_text, own_text_len, &headings, nul_search_start);
        Ok(state)
    }

    /// The number of own lines of `chunk`, with the text `chunk_text`,
    /// counted before they are recorded so that each column of the line table is allocated
    /// once at its size: in exact UTF-8 the line feeds of the own text, walked once into
    /// `line_feeds` for the loop to take the lines from, and a last line without one; in a
    /// decoded chunk the line starts its decoding noted.
    fn own_line_count(
        chunk: &Chunk<'_>,
        chunk_text: &ChunkText<'_>,
        line_feeds: &mut Vec<usize>,
    ) -> usize {
        if chunk.has_exact_utf8_text() {
            let raw = chunk.as_bytes();
            let own_text_len = chunk.own_text_len();
            let own_text = chunk_text
                .as_str()
                .as_bytes()
                .get(..own_text_len)
                .unwrap_or_default();
            let unterminated = own_text
                .last()
                .map_or(!raw.is_empty(), |&byte| byte != b'\n');
            chunk_text.line_feeds_into(0..own_text_len, line_feeds);
            line_feeds.len() + usize::from(unterminated)
        } else {
            chunk.decoded_own_line_count()
        }
    }

    /// Hashes the chunk when a later pass may rescan it or compare checksums. Plain text
    /// never rescans: its classifier resets on every line.
    fn chunk_checksum(chunk: &Chunk<'_>, options: LayoutOptions) -> Option<RangeHash> {
        (options.plan.contains(ScanPlan::CHECKSUMS) || options.plan.contains(ScanPlan::ROOT_BLOCKS))
            .then(|| chunk.checksum())
    }

    /// Records the chunk's own lines in order, an exact UTF-8 chunk's from the line feeds
    /// already placed in `headings`'s buffer, a decoded chunk's from the line starts recorded
    /// during decoding, noting each heading line with its level in `headings`, then looks at
    /// the line after them, or at `next_line` when nothing was read on past them. The
    /// classifier is left as the last own line left it. Returns the length of their text.
    /// `FILE_HASH`, `PREFIX_HASHES` and `OUTPUT_BYTES` are the columns the line table fills, as
    /// [`LineTable::try_push`] takes them.
    fn record_lines<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        &mut self,
        chunk: &Chunk<'_>,
        chunk_text: ChunkText<'_>,
        headings: &mut HeadingSlots<'_>,
        next_line: Option<&str>,
        reuse: Option<&Self>,
    ) -> Result<usize, Error> {
        if chunk.has_exact_utf8_text() {
            let own_text_len = self.record_utf8_lines::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(
                chunk, chunk_text, headings, reuse,
            )?;
            self.classify_following_utf8(&chunk_text, own_text_len, next_line, headings);
            Ok(own_text_len)
        } else {
            let own_text_len = self
                .record_decoded_lines::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(
                    chunk, chunk_text, headings, reuse,
                )?;
            self.classify_following_decoded(chunk, &chunk_text, next_line, headings);
            Ok(own_text_len)
        }
    }

    /// Records the own lines of an exact UTF-8 chunk, each ending at the next line feed in
    /// `headings`'s buffer but a last one without a newline, overwriting already-read slots
    /// with heading entries as [`ChunkScanState::record_lines`] goes. Returns the length of
    /// their text.
    fn record_utf8_lines<
        const FILE_HASH: bool,
        const PREFIX_HASHES: bool,
        const OUTPUT_BYTES: bool,
    >(
        &mut self,
        chunk: &Chunk<'_>,
        chunk_text: ChunkText<'_>,
        headings: &mut HeadingSlots<'_>,
        reuse: Option<&Self>,
    ) -> Result<usize, Error> {
        let raw = chunk.as_bytes();
        let own_start = self.own.start().as_u64();
        let text = chunk_text.as_str();
        let bom_len = chunk.bom_len();
        let own_text_len = chunk.own_text_len();
        let own_bytes = text.as_bytes().get(..own_text_len).unwrap_or_default();
        let line_feed_count = headings.buf.len();
        let mut line_start = 0;
        for index in 0..line_feed_count {
            if self.line_count == u32::MAX {
                break;
            }
            let Some(&nl) = headings.buf.get(index) else {
                break;
            };
            let line_end = nl + 1;
            let terminator = LineTerminator::from_lf(own_bytes, line_start, nl);
            let content_end = terminator.content_end(line_end);
            let content = text.get(line_start..content_end).unwrap_or_default();
            let raw_start = if line_start == 0 {
                0
            } else {
                bom_len + line_start
            };
            let line = ScanLine {
                index: self.line_count,
                offset: ByteOffset::new(own_start + raw_start as u64),
                text: content,
                terminator: Some(terminator),
            };
            self.record::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(&line, headings)?;
            if self.reuse_prior_after_fence(reuse, line.index, headings) {
                return Ok(own_text_len);
            }
            line_start = line_end;
        }
        if (line_start < own_text_len || (line_start == 0 && !raw.is_empty()))
            && self.line_count < u32::MAX
        {
            let content = text.get(line_start..own_text_len).unwrap_or_default();
            let raw_start = if line_start == 0 {
                0
            } else {
                bom_len + line_start
            };
            let line = ScanLine {
                index: self.line_count,
                offset: ByteOffset::new(own_start + raw_start as u64),
                text: content,
                terminator: None,
            };
            self.record::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(&line, headings)?;
            self.reuse_prior_after_fence(reuse, line.index, headings);
        }
        Ok(own_text_len)
    }

    /// Records the own lines of a decoded chunk, from the line starts recorded during
    /// decoding, as [`ChunkScanState::record_lines`] does, noting how each decoded. Returns
    /// the length of their text.
    fn record_decoded_lines<
        const FILE_HASH: bool,
        const PREFIX_HASHES: bool,
        const OUTPUT_BYTES: bool,
    >(
        &mut self,
        chunk: &Chunk<'_>,
        chunk_text: ChunkText<'_>,
        headings: &mut HeadingSlots<'_>,
        reuse: Option<&Self>,
    ) -> Result<usize, Error> {
        let raw = chunk.as_bytes();
        let own_start = self.own.start().as_u64();
        let text = chunk_text.as_str();
        let mut text_index = 0;
        for decoded in chunk.decoded_own_lines() {
            if self.line_count == u32::MAX {
                break;
            }
            let with_ending = text.get(decoded.text.clone()).unwrap_or_default();
            let terminator = LineTerminator::trailing(with_ending);
            let content = LineTerminator::strip_known(with_ending, terminator);
            let line = ScanLine {
                index: self.line_count,
                offset: ByteOffset::new(own_start + decoded.raw.start as u64),
                text: content,
                terminator,
            };
            self.record::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(&line, headings)?;
            self.record_decoding(&line, raw.get(decoded.raw).unwrap_or_default());
            text_index = decoded.text.end;
            if self.reuse_prior_after_fence(reuse, line.index, headings) {
                return Ok(chunk.own_text_len());
            }
        }
        Ok(text_index)
    }

    /// Copies the rest of `prior` once this scan has closed the same fence in the same
    /// classifier. Returns whether it copied.
    fn reuse_prior_after_fence(
        &mut self,
        prior: Option<&Self>,
        line_index: u32,
        headings: &mut HeadingSlots<'_>,
    ) -> bool {
        let Some(prior) = prior else {
            return false;
        };
        if prior.encoding.is_stateful() {
            return false;
        }
        let Some((index, classifier)) = prior.fence_close.as_ref() else {
            return false;
        };
        if line_index != *index || self.classifier != *classifier {
            return false;
        }
        self.apply_prior(prior, *index, headings);
        true
    }

    /// Bulk-copies the remainder of the chunk from `prior` after reaching its closing fence
    /// line in the same classifier state.
    fn apply_prior(&mut self, prior: &Self, fence_index: u32, headings: &mut HeadingSlots<'_>) {
        let old_kind = prior.lines.kind(fence_index);
        if self.lines.kind(fence_index) != old_kind {
            self.lines.set_kind(fence_index, old_kind);
        }
        self.lines.append_tail_from(&prior.lines, fence_index + 1);
        self.classifier = prior.classifier.clone();
        self.last_line = prior.last_line;
        self.line_count = prior.line_count;
        self.lf_count = prior.lf_count;
        self.crlf_count = prior.crlf_count;
        self.ends_with_newline = prior.ends_with_newline;
        if let (Some(dst), Some(src)) = (&mut self.malformed_indexes, &prior.malformed_indexes) {
            dst.extend(src.iter().copied().filter(|&idx| idx > fence_index));
        }
        headings.replace_from(fence_index, &prior.headings);
    }

    /// Classifies the lines read on past the own lines of an exact UTF-8 chunk, starting at
    /// `from` in `chunk_text`, and `next_line` when nothing was read on past them.
    fn classify_following_utf8(
        &mut self,
        chunk_text: &ChunkText<'_>,
        from: usize,
        next_line: Option<&str>,
        headings: &mut HeadingSlots<'_>,
    ) {
        let mut ahead = self.classifier.clone();
        if let Some(next) = boundary::following_utf8_line(chunk_text, from) {
            self.has_classified_next_line = true;
            let classified = ahead.classify(LineTerminator::strip(next));
            if let Some(revision) = classified.previous_revision() {
                self.reclassify_previous(revision, headings);
            }
            return;
        }
        self.classify_following_next(&mut ahead, next_line, headings);
    }

    /// Classifies the lines read on past the own lines of a decoded chunk, and `next_line`
    /// when nothing was read on past them.
    fn classify_following_decoded(
        &mut self,
        chunk: &Chunk<'_>,
        chunk_text: &ChunkText<'_>,
        next_line: Option<&str>,
        headings: &mut HeadingSlots<'_>,
    ) {
        let mut ahead = self.classifier.clone();
        for range in chunk.decoded_following_ranges() {
            if !self.classify_following_range(chunk_text, &mut ahead, range, headings) {
                return;
            }
        }
        self.classify_following_next(&mut ahead, next_line, headings);
    }

    /// Classifies one line read on past the own lines at `range` of `chunk_text`, so that it
    /// can correct the last own line. Returns whether the line after it is to be looked at
    /// instead: only when the text at `range` cannot be taken.
    fn classify_following_range(
        &mut self,
        chunk_text: &ChunkText<'_>,
        ahead: &mut M,
        range: Range<usize>,
        headings: &mut HeadingSlots<'_>,
    ) -> bool {
        let Some(next) = chunk_text.as_str().get(range) else {
            return true;
        };
        self.has_classified_next_line = true;
        let classified = ahead.classify(LineTerminator::strip(next));
        if let Some(revision) = classified.previous_revision() {
            self.reclassify_previous(revision, headings);
        }
        false
    }

    /// Classifies `next_line` when nothing was read on past the own lines.
    fn classify_following_next(
        &mut self,
        ahead: &mut M,
        next_line: Option<&str>,
        headings: &mut HeadingSlots<'_>,
    ) {
        if !self.has_classified_next_line
            && let Some(next) = next_line
        {
            self.has_classified_next_line = true;
            let classified = ahead.classify(next);
            if let Some(revision) = classified.previous_revision() {
                self.reclassify_previous(revision, headings);
            }
        }
    }

    /// Records `line`: classifies it and puts it in the line table.
    fn record<const FILE_HASH: bool, const PREFIX_HASHES: bool, const OUTPUT_BYTES: bool>(
        &mut self,
        line: &ScanLine<'_>,
        headings: &mut HeadingSlots<'_>,
    ) -> Result<(), Error> {
        let in_fence = self.classifier.is_in_fence();
        let classified = self.classifier.classify(line.text);
        if in_fence && !self.classifier.is_in_fence() && self.fence_close.is_none() {
            self.fence_close = Some((line.index, self.classifier.clone()));
        }
        if let Some(revision) = classified.previous_revision() {
            self.reclassify_previous(revision, headings);
        }
        let current = classified.current();
        if let Some(level) = current.heading_level() {
            headings.push(line.index, level);
        }
        let relative = line.offset - self.own.start();
        self.lines
            .try_push::<FILE_HASH, PREFIX_HASHES, OUTPUT_BYTES>(
                relative,
                line.text,
                current.kind(),
                line.terminator,
            )?;
        self.last_line = Some(current);
        match line.terminator {
            Some(LineTerminator::Lf) => self.lf_count += 1,
            Some(LineTerminator::Crlf) => self.crlf_count += 1,
            None => self.ends_with_newline = false,
        }
        self.line_count = line.index + 1;
        Ok(())
    }

    /// Notes how `line` of a decoded chunk, `bytes` in the file, decoded: whether it did not
    /// decode, when the plan asks, and the state of ISO-2022-JP decoding before and after it.
    fn record_decoding(&mut self, line: &ScanLine<'_>, bytes: &[u8]) {
        if let Some(malformed) = &mut self.malformed_indexes
            && self.encoding.may_have_decoding_errors(bytes, line.text)
        {
            malformed.push(line.index);
        }
        if self.encoding.is_stateful() {
            if !self.decoding_state.current.is_initial() {
                self.non_initial_indexes.push(line.index);
            }
            self.decoding_state.current =
                self.encoding.end_state(bytes, self.decoding_state.current);
        }
    }

    /// Gives the line before the one being recorded, the last one recorded, the
    /// classification `revision` the format now gives it. The line before the chunk's first
    /// line is the chunk before's; its classification is kept for holding the chunk against
    /// that one.
    fn reclassify_previous(
        &mut self,
        revision: LineClassification,
        headings: &mut HeadingSlots<'_>,
    ) {
        if let Some(previous) = self.line_count.checked_sub(1) {
            self.lines.set_kind(previous, revision.kind());
            self.last_line = Some(revision);
            headings.revise(previous, revision.heading_level());
        } else {
            self.previous_revision = Some(revision);
        }
    }

    /// Ends the chunk once its lines are recorded: when the plan asks for headings, the
    /// heading lines recorded in `headings` have their text copied into the chunk's heading
    /// table; the first NUL at or past `nul_search_start` is noted, and so is whether the file's
    /// first line, when the chunk starts the file, opened a block that was never closed.
    /// `own_text_len` is the length of the own lines' text.
    fn finish(
        &mut self,
        chunk_text: ChunkText<'_>,
        own_text_len: usize,
        headings: &HeadingSlots<'_>,
        nul_search_start: ByteOffset,
    ) {
        let own_text = chunk_text.as_str().get(..own_text_len).unwrap_or_default();
        if self.plan.contains(ScanPlan::HEADINGS) {
            let entries = headings.entries().iter().filter_map(|&entry| {
                let (index, level) = HeadingSlots::unpack(entry)?;
                Some(HeadingLine {
                    index,
                    offset: self.line_offset(index),
                    level,
                    text: self.line_text(&chunk_text, own_text, index)?,
                })
            });
            self.headings = ChunkHeading::from_lines::<M>(entries, self.plan);
        }
        self.unexpected_nul_line_anchor = chunk_text.nul_line_anchor_from(nul_search_start);
        self.file_start = self.file_start.map(|start| FileStart {
            has_unclosed_opener: self.line_count > 0
                && self
                    .line_text(&chunk_text, own_text, 0)
                    .is_some_and(|first| {
                        M::is_unclosed_provisional_opener(self.lines.kind(0), first)
                    }),
            ..start
        });
    }

    /// Where own line `index` starts in the file.
    fn line_offset(&self, index: u32) -> ByteOffset {
        self.own.start() + u64::from(self.lines.byte_offset(index))
    }

    /// The text of own line `index` in `own_text`, the own lines' text in `chunk_text`,
    /// without its line ending: from where the line starts to where the next one does, or to
    /// the end of `own_text` for the last.
    fn line_text<'t>(
        &self,
        chunk_text: &ChunkText<'_>,
        own_text: &'t str,
        index: u32,
    ) -> Option<&'t str> {
        if let Some(decoded) = chunk_text
            .chunk()
            .decoded_own_line(usize::try_from(index).ok()?)
        {
            return own_text.get(decoded.text).map(LineTerminator::strip);
        }
        let start = chunk_text.lookup_text_byte_index(self.line_offset(index))?;
        let end = if index + 1 < self.line_count {
            chunk_text.lookup_text_byte_index(self.line_offset(index + 1))?
        } else {
            own_text.len()
        };
        own_text.get(start..end).map(LineTerminator::strip)
    }
}

impl<M: Format + Sync> ReconcilableChunk<M> for ChunkScanState<M> {
    fn boundary(&self) -> Option<ChunkBoundary<'_, M>> {
        Self::boundary(self)
    }

    fn joint(&self) -> ChunkJoint {
        Self::joint(self)
    }
}

/// The classifier at the chunk's start: `start` when it is given. Otherwise the chunk that
/// starts the file starts the classifier, so it alone can see front matter; any other
/// chunk starts after a blank line, to leave the start of the file behind, then feeds it
/// the line read before the chunk. A line read before that would open a fence is not fed:
/// the chunk is classified as if it were not in one.
#[must_use]
pub fn initial_classifier<M: Format>(
    chunk: &Chunk<'_>,
    start: Option<&M>,
    encoding: FileEncoding,
) -> M {
    if let Some(start) = start {
        return start.clone();
    }
    if chunk.byte_range().start() == ByteOffset::ZERO {
        return M::default();
    }
    let mut format = M::state_after_blank();
    let previous = encoding.decode(chunk.previous_line());
    if format
        .classify(LineTerminator::strip(&previous))
        .current()
        .kind()
        == LineKind::FenceMarker
    {
        return M::state_after_blank();
    }
    format
}

/// What the chunk that starts the file knows of the file's start, for the layout.
#[derive(Debug, Clone, Copy)]
struct FileStart {
    /// The bytes of the byte order mark; 0 without one.
    bom_len: usize,
    /// Whether the first line opened a provisional block that was never closed, as
    /// [`Format::is_unclosed_provisional_opener`] says.
    has_unclosed_opener: bool,
}

/// The state of ISO-2022-JP decoding, at the chunk's start and before the next line.
#[derive(Debug, Clone, Copy)]
struct ChunkDecodingState {
    at_start: DecodingState,
    current: DecodingState,
}

/// Heading `(index, level)` pairs recorded in place inside the scratch `indexes` buffer while
/// the chunk's lines are scanned. Each entry packs the 32-bit line index above the 8-bit
/// heading level: `(index << 8) | level`.
struct HeadingSlots<'a> {
    buf: &'a mut Vec<usize>,
    len: usize,
    enabled: bool,
}

impl<'a> HeadingSlots<'a> {
    /// A slot writer over `buf`; nothing is recorded when `enabled` is false.
    fn new(buf: &'a mut Vec<usize>, enabled: bool) -> Self {
        Self {
            buf,
            len: 0,
            enabled,
        }
    }

    /// Appends a heading at `index` with `level`, overwriting an already-read slot when one is
    /// available.
    fn push(&mut self, index: u32, level: HeadingLevel) {
        if !self.enabled {
            return;
        }
        let packed = Self::pack(index, level);
        if let Some(slot) = self.buf.get_mut(self.len) {
            *slot = packed;
        } else {
            self.buf.push(packed);
        }
        self.len += 1;
    }

    /// Updates the last recorded line `index` when the following line revises its kind: sets
    /// or inserts its heading `level`, or drops it when it is no longer a heading.
    fn revise(&mut self, index: u32, level: Option<HeadingLevel>) {
        if !self.enabled {
            return;
        }
        let has_last = self
            .entries()
            .last()
            .is_some_and(|&entry| u32::try_from(entry >> 8).ok() == Some(index));
        match (level, has_last) {
            (Some(level), true) => {
                if let Some(slot) = self.buf.get_mut(self.len - 1) {
                    *slot = Self::pack(index, level);
                }
            }
            (Some(level), false) => self.push(index, level),
            (None, true) => {
                self.len -= 1;
            }
            (None, false) => {}
        }
    }

    /// Replaces any recorded headings from `from_index` on with those of `prior` from that
    /// line on.
    fn replace_from(&mut self, from_index: u32, prior: &[ChunkHeading]) {
        if !self.enabled {
            return;
        }
        while self
            .len
            .checked_sub(1)
            .and_then(|pos| self.buf.get(pos))
            .is_some_and(|&entry| u32::try_from(entry >> 8).is_ok_and(|i| i >= from_index))
        {
            self.len -= 1;
        }
        for heading in prior {
            if heading.line_index() >= from_index {
                self.push(heading.line_index(), heading.level());
            }
        }
    }

    /// The packed heading entries recorded so far, in line order.
    fn entries(&self) -> &[usize] {
        self.buf.get(..self.len).unwrap_or_default()
    }

    /// Packs `index` and `level` into one `usize`.
    fn pack(index: u32, level: HeadingLevel) -> usize {
        ((index as usize) << 8) | usize::from(level.as_u8())
    }

    /// Unpacks an entry written by [`HeadingSlots::pack`].
    fn unpack(entry: usize) -> Option<(u32, HeadingLevel)> {
        let index = u32::try_from(entry >> 8).ok()?;
        let level = u8::try_from(entry & 0xff)
            .ok()
            .and_then(HeadingLevel::new)?;
        Some((index, level))
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::ByteOffset;
    use crate::document::chunk::Chunk;
    use crate::document::encoding::DecodingState;
    use crate::document::fixture::utf8;
    use crate::document::format::{FileFormat, Format, MarkdownFormat};
    use crate::document::layout::scanner::ScanScratch;
    use crate::document::layout::{LayoutOptions, RollingHash, ScanPlan};
    use crate::error::Error;

    use super::ChunkScanState;

    fn options() -> LayoutOptions {
        LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::all(),
        }
    }

    fn scan(text: &str) -> Result<ChunkScanState<MarkdownFormat>, Error> {
        let options = options();
        let chunks = Chunk::cut(
            text.as_bytes(),
            ByteOffset::new(0),
            utf8(),
            DecodingState::INITIAL,
        );
        ChunkScanState::scan(
            &chunks[0],
            None,
            DecodingState::INITIAL,
            utf8(),
            options,
            &mut ScanScratch::default(),
        )
    }

    #[test]
    fn newline_indexes_match_splitting_the_text() {
        for text in ["alpha\n€\n\nlast", "alpha\n€\n\nlast\n", "only"] {
            let state = scan(text).unwrap();
            let split = if text.is_empty() {
                0
            } else {
                text.split_inclusive('\n').count()
            };
            assert_eq!(state.line_count() as usize, split, "{text:?}");
        }
    }

    #[test]
    fn scanned_line_hashes_match_splitting() -> Result<(), Error> {
        for text in ["alpha\n€\n\nlast", "alpha\r\n€\r\n\r\nlast", "only\r\n"] {
            let state = scan(text)?;
            assert_eq!(
                state
                    .lines
                    .hash_from_index(0, state.line_count())
                    .unwrap_or(RollingHash::EMPTY)
                    .as_u64(),
                RollingHash::hash_lines(text).as_u64(),
                "{text:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn rescan_after_a_fence_closes_matches_scanning_the_chunk() -> Result<(), Error> {
        let text = "```rust\ncode\n```\n# After\n\nbody\n";
        let options = options();
        let chunks = Chunk::cut(
            text.as_bytes(),
            ByteOffset::new(0),
            utf8(),
            DecodingState::INITIAL,
        );
        let chunk = &chunks[0];
        let encoding = utf8();
        let mut scratch = ScanScratch::default();
        let first = ChunkScanState::<MarkdownFormat>::scan(
            chunk,
            None,
            DecodingState::INITIAL,
            encoding,
            options,
            &mut scratch,
        )?;
        let (fence_index, _) = first.fence_close.as_ref().expect("a fence closes");
        assert!(*fence_index + 1 < first.line_count());
        let mut inside = MarkdownFormat::default();
        let _ = inside.classify("```");
        assert!(inside.is_in_fence());
        let reused = ChunkScanState::rescan(
            chunk,
            &inside,
            DecodingState::INITIAL,
            encoding,
            options,
            Some(&first),
            &mut scratch,
        )?;
        let full = ChunkScanState::scan(
            chunk,
            Some(&inside),
            DecodingState::INITIAL,
            encoding,
            options,
            &mut scratch,
        )?;
        assert_ne!(first.lines.kind(0), full.lines.kind(0));
        assert_eq!(reused.lines, full.lines);
        assert_eq!(reused.headings.as_slice(), full.headings.as_slice());
        assert_eq!(reused.end_classifier(), full.end_classifier());
        Ok(())
    }

    #[test]
    fn r226_decoded_fence_tail_end_matches_own_text_len() {
        let mut raw = Vec::with_capacity(16_000);
        raw.extend_from_slice(b"bad\xffbyte\n");
        for i in 1..1000 {
            if i == 5 || i == 10 {
                raw.extend_from_slice(b"```\n");
            } else {
                raw.extend_from_slice(b"ordinary line\n");
            }
        }
        let chunks = Chunk::cut(&raw, ByteOffset::new(0), utf8(), DecodingState::INITIAL);
        let chunk = &chunks[0];
        assert!(!chunk.has_exact_utf8_text());
        assert_eq!(
            chunk.own_text_len(),
            chunk.decoded_own_lines().last().map_or(0, |l| l.text.end)
        );
    }

    #[test]
    fn r463_non_exact_scan_does_not_overreserve_sparse_tables() {
        let line_count = 10_000usize;
        let mut raw = Vec::with_capacity(line_count * 16);
        raw.extend_from_slice(b"bad\xff0123456789a\n");
        for _ in 1..line_count {
            raw.extend_from_slice(b"good0123456789a\n");
        }
        let chunks = Chunk::cut(&raw, ByteOffset::new(0), utf8(), DecodingState::INITIAL);
        let opts = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::MALFORMED_LINES,
        };
        let mut scratch = ScanScratch::default();
        let state = ChunkScanState::<MarkdownFormat>::scan(
            &chunks[0],
            None,
            DecodingState::INITIAL,
            utf8(),
            opts,
            &mut scratch,
        )
        .unwrap();
        let malformed = state.malformed_indexes.as_ref().unwrap();
        assert_eq!(malformed.len(), 1);
        assert!(
            malformed.capacity() < line_count / 2,
            "malformed over-reserved: cap={} for len=1 on {} lines",
            malformed.capacity(),
            line_count
        );
    }
}
