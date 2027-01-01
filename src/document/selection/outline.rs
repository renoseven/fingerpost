// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The outline of a document, what `read` gives with no target or after a part not found: the
//! assembly of its result, and the result, the whole file with its sections and the blocks
//! before its first heading, their lines and sizes, cut at the limit. The blocks are worked
//! out from the file's own body, their names stored in a single arena.

use std::fmt;
use std::num::NonZeroU64;

use crate::document::encoding::FileEncoding;
use crate::document::layout::{
    BlockNameMode, BodyBlock, BodyBlockCutter, BodyBlocks, Layout, LayoutReader, LineNumber,
    LineRange, ScanPlan, Section, SectionSummary,
};
use crate::document::output::{
    Budget, FileFailure, FileLabel, OmittedCounts, Record, RecordKind, RecordSink, RenderOptions,
};
use crate::document::view::DocumentView;

use crate::error::Error;

/// Independent cap in UTF-8 output bytes for a fallback outline written after a missing target.
pub const FALLBACK_OUTLINE_BYTES: u64 = 8 * 1024;

/// What every outline scans: the headings, the value column and the blocks before the
/// first heading.
#[must_use]
pub fn outline_plan() -> ScanPlan {
    ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::ROOT_BLOCKS
}

/// Shortest possible `@block` record (`"@block 1 bytes=0\n"` = 17 bytes), used to bound how
/// many block names can ever fit under an active byte cap.
const MIN_BLOCK_RECORD_BYTES: u64 = 17;

/// Composes the outline of the whole file: reads the file's own body through the reader it
/// borrows and labels the file with the specified encoding.
#[derive(Debug, Clone, Copy)]
pub struct OutlineComposer<'a> {
    layout_reader: LayoutReader<'a>,
    specified_encoding: Option<FileEncoding>,
}

impl<'a> OutlineComposer<'a> {
    /// Reads the file through `layout_reader` and labels it with `specified_encoding`
    /// unless the encoding was detected.
    #[must_use]
    pub fn new(layout_reader: LayoutReader<'a>, specified_encoding: Option<FileEncoding>) -> Self {
        Self {
            layout_reader,
            specified_encoding,
        }
    }

    /// Creates a composer borrowing the reader and encoding setting from `view`.
    #[must_use]
    pub fn from_view(view: DocumentView<'a>) -> Self {
        Self::new(view.layout_reader(), view.specified_encoding())
    }

    /// The outline of the whole file in `view`, `depth` levels of sections deep, cut at the
    /// limit of `render_options`: what a read with no target gives.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] or [`Error::TooManyLines`] when scanning or reading fails, and
    /// [`Error::OutputFormat`] when formatting a record fails.
    pub fn compose_view(
        view: DocumentView<'_>,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<DocumentOutline, Error> {
        let layout = view.scan_layout(outline_plan())?;
        let composer = OutlineComposer::from_view(view);
        if depth.is_none() {
            composer.compose_to_branching_layer(&layout, render_options)
        } else {
            composer.compose(&layout, depth, render_options)
        }
    }

    /// The outline of the whole file of `layout`, with its sections and the blocks before its
    /// first heading, `depth` levels of sections deep, cut at the limit of `render_options`.
    /// Nothing from the line of an unexpected NUL on is listed.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] when the lines read are not the lines the scan saw or
    /// the file cannot be read, and [`Error::OutputFormat`] if a record fails to format.
    pub fn compose(
        self,
        layout: &Layout,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<DocumentOutline, Error> {
        self.compose_explicit(layout, depth, OutlineMode::Explicit, render_options)
    }

    /// Like [`Self::compose`], but a read that names neither a target nor a depth lists through
    /// the first layer that has two or more headings (a layer with one heading is a title, so
    /// the next layer is tried). Deeper headings are never materialized and are counted in the
    /// trailing `@more`, even when the byte limit would have held them.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] when the lines read are not the lines the scan saw or
    /// the file cannot be read, and [`Error::OutputFormat`] if a record fails to format.
    pub fn compose_to_branching_layer(
        self,
        layout: &Layout,
        render_options: RenderOptions,
    ) -> Result<DocumentOutline, Error> {
        let nul_line = layout.unexpected_nul_line();
        let file = self.outline_file(layout);
        let file_failure = FileFailure::from_layout(layout);
        let mut budget = Budget::new(render_options);
        FileFailure::plan(&mut budget, file_failure)?;
        let profile = HeadingDepthProfile::of(layout, nul_line);
        let branching_depth = profile.branching_depth();
        if budget.is_truncated() {
            return self.all_excluded_counts(
                layout,
                nul_line,
                profile.total_sections(),
                file_failure,
            );
        }
        let effective_limit = budget.remaining();
        let file_cost = if effective_limit.is_some() {
            file.record().output_len()? as u64
        } else {
            0
        };
        if let Some(limit) = effective_limit
            && file_cost > limit
        {
            budget.mark_truncated();
            return self.all_excluded_counts(
                layout,
                nul_line,
                profile.total_sections(),
                file_failure,
            );
        }
        let max_named_blocks = Self::max_named_blocks(effective_limit, file_cost);
        let visible_sections = profile.count_up_to(branching_depth);
        let deeper_omitted = profile.count_beyond(branching_depth);
        let listing = self.build_listing(
            layout,
            file,
            SectionListingKind::UpToDepth(branching_depth),
            visible_sections,
            nul_line,
            max_named_blocks,
        )?;
        DocumentOutline::plan_branching(
            &mut budget,
            listing,
            file_cost,
            deeper_omitted,
            file_failure,
        )
    }

    /// The outline of the whole file of `layout`, `depth` levels of sections deep, settled
    /// under both the remaining limit of `budget` and [`FALLBACK_OUTLINE_BYTES`]: the
    /// outline given once after all targets when a heading or fingerprint is not found. The
    /// failures of the whole file are left to the result it follows.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`OutlineComposer::compose`].
    pub fn compose_fallback(
        self,
        layout: &Layout,
        depth: Option<usize>,
        budget: &mut Budget,
    ) -> Result<DocumentOutline, Error> {
        let nul_line = layout.unexpected_nul_line();
        let profile = HeadingDepthProfile::of(layout, nul_line);
        let listed_sections = profile.count_for_depth(depth);
        if budget.remaining() == Some(0) {
            return self.all_excluded_counts(layout, nul_line, listed_sections, None);
        }
        let cap = budget
            .remaining()
            .map_or(FALLBACK_OUTLINE_BYTES, |remaining| {
                remaining.min(FALLBACK_OUTLINE_BYTES)
            });
        let file = self.outline_file(layout);
        let file_cost = file.record().output_len()? as u64;
        if file_cost > cap {
            return self.all_excluded_counts(layout, nul_line, listed_sections, None);
        }
        let max_named_blocks = Self::max_named_blocks(Some(cap), file_cost);
        let listing = self.build_listing(
            layout,
            file,
            SectionListingKind::WithDepth(depth),
            listed_sections,
            nul_line,
            max_named_blocks,
        )?;
        let mut local = Budget::with_limit(NonZeroU64::new(cap));
        let outline = DocumentOutline::plan_layered(
            &mut local,
            listing,
            file_cost,
            None,
            OutlineMode::Fallback(cap),
        )?;
        budget.commit_charge(local.size_charged());
        Ok(outline)
    }

    fn compose_explicit(
        self,
        layout: &Layout,
        depth: Option<usize>,
        mode: OutlineMode,
        render_options: RenderOptions,
    ) -> Result<DocumentOutline, Error> {
        let nul_line = layout.unexpected_nul_line();
        let file = self.outline_file(layout);
        let file_failure = FileFailure::from_layout(layout);
        let mut budget = Budget::new(render_options);
        FileFailure::plan(&mut budget, file_failure)?;
        let profile = HeadingDepthProfile::of(layout, nul_line);
        let listed_sections = profile.count_for_depth(depth);
        if budget.is_truncated() {
            return self.all_excluded_counts(layout, nul_line, listed_sections, file_failure);
        }
        let effective_limit = mode.effective_limit(budget.remaining());
        let file_cost = if effective_limit.is_some() {
            file.record().output_len()? as u64
        } else {
            0
        };
        if let Some(limit) = effective_limit
            && file_cost > limit
        {
            budget.mark_truncated();
            return self.all_excluded_counts(layout, nul_line, listed_sections, file_failure);
        }
        let max_named_blocks = Self::max_named_blocks(effective_limit, file_cost);
        let listing = self.build_listing(
            layout,
            file,
            SectionListingKind::WithDepth(depth),
            listed_sections,
            nul_line,
            max_named_blocks,
        )?;
        DocumentOutline::plan_layered(&mut budget, listing, file_cost, file_failure, mode)
    }

    /// Count-only excluded outline used when the budget is already truncated or cannot even
    /// hold the `@file` header: skips extracting block names and skips constructing any
    /// `SectionSummary`.
    fn all_excluded_counts(
        self,
        layout: &Layout,
        nul_line: Option<LineNumber>,
        section_count: usize,
        file_failure: Option<FileFailure>,
    ) -> Result<DocumentOutline, Error> {
        let root = layout.root();
        let mut cutter = BodyBlockCutter::new(layout.format(), BlockNameMode::Skip);
        let blocks = self.layout_reader.read_body_blocks(&root, &mut cutter)?;
        let block_count = blocks
            .as_slice()
            .iter()
            .filter(|block| nul_line.is_none_or(|line| block.line_range().start() < line))
            .count();
        Ok(DocumentOutline {
            file: None,
            children: Vec::new(),
            block_names: String::new(),
            omitted_counts: OmittedCounts {
                sections: section_count,
                blocks: block_count,
            },
            file_failure,
        })
    }

    /// Builds the `@file` header entry without reading file text.
    fn outline_file(self, layout: &Layout) -> OutlineFile {
        let root = layout.root();
        OutlineFile {
            file: FileLabel::new(
                layout,
                self.layout_reader.path(),
                self.specified_encoding.is_some(),
            ),
            lines: root.line_range(),
            size: root.byte_size().unwrap_or(0),
        }
    }

    /// Upper bound on how many blocks could ever fit in `limit` after `file_cost`.
    fn max_named_blocks(limit: Option<u64>, file_cost: u64) -> Option<usize> {
        let remaining = limit?.saturating_sub(file_cost);
        let max_blocks = remaining / MIN_BLOCK_RECORD_BYTES;
        usize::try_from(max_blocks)
            .ok()
            .map(|n| n.saturating_add(1))
    }

    /// Collects the blocks and visible sections of `layout`, storing all block names in a
    /// single contiguous arena.
    fn build_listing(
        self,
        layout: &Layout,
        file: OutlineFile,
        kind: SectionListingKind,
        expected_sections: usize,
        nul_line: Option<LineNumber>,
        max_named_blocks: Option<usize>,
    ) -> Result<OutlineListing, Error> {
        let root = layout.root();
        let mut cutter = BodyBlockCutter::new(layout.format(), BlockNameMode::Extract);
        let blocks =
            self.layout_reader
                .read_body_blocks_limited(&root, &mut cutter, max_named_blocks)?;
        let mut block_names = String::new();
        let mut children = Vec::with_capacity(blocks.as_slice().len() + expected_sections);
        for block in blocks.as_slice() {
            if nul_line.is_some_and(|line| block.line_range().start() >= line) {
                continue;
            }
            let name = Self::push_block_name(&mut block_names, blocks, block);
            children.push(OutlineChild::Block(OutlineBlock {
                name,
                lines: block.line_range(),
                size: block.byte_len(),
            }));
        }
        let mut push_child = |item: OutlineChild| {
            if nul_line
                .is_none_or(|line| item.line_range().is_none_or(|range| range.start() < line))
            {
                children.push(item);
            }
        };
        match kind {
            SectionListingKind::WithDepth(depth) => {
                Self::push_sections_by_depth(&root, depth, 1, &mut push_child);
            }
            SectionListingKind::UpToDepth(max_depth) => {
                Self::push_sections_up_to(&root, max_depth, 1, &mut push_child);
            }
        }
        Ok(OutlineListing {
            file,
            children,
            block_names,
        })
    }

    /// Lists sections below `section` in line order, `depth` levels down; those one level
    /// past `depth` become [`OutlineChild::Omitted`] and nothing below them is added.
    fn push_sections_by_depth(
        section: &Section<'_>,
        depth: Option<usize>,
        current_depth: u8,
        include: &mut impl FnMut(OutlineChild),
    ) {
        for subsection in section.subsections() {
            let entry = OutlineSection {
                heading: SectionSummary::for_outline(&subsection),
                size: subsection.byte_size().unwrap_or(0),
                depth: current_depth,
            };
            let below = match depth {
                None => None,
                Some(0) => {
                    include(OutlineChild::Omitted(entry));
                    continue;
                }
                Some(d) => Some(d - 1),
            };
            include(OutlineChild::Section(entry));
            Self::push_sections_by_depth(
                &subsection,
                below,
                current_depth.saturating_add(1),
                include,
            );
        }
    }

    /// Lists only sections at depth `1..=max_depth` in line order; deeper headings are never
    /// materialized because their exact count is already tracked in `omitted_counts`.
    fn push_sections_up_to(
        section: &Section<'_>,
        max_depth: usize,
        current_depth: u8,
        include: &mut impl FnMut(OutlineChild),
    ) {
        for subsection in section.subsections() {
            include(OutlineChild::Section(OutlineSection {
                heading: SectionSummary::for_outline(&subsection),
                size: subsection.byte_size().unwrap_or(0),
                depth: current_depth,
            }));
            if usize::from(current_depth) < max_depth {
                Self::push_sections_up_to(
                    &subsection,
                    max_depth,
                    current_depth.saturating_add(1),
                    include,
                );
            }
        }
    }

    /// Appends `block`'s formatted name (with trailing `'…'` if shortened) into `arena` and
    /// returns its `(start, end)` byte span.
    fn push_block_name(
        arena: &mut String,
        blocks: &BodyBlocks,
        block: &BodyBlock,
    ) -> Option<(u32, u32)> {
        let text = blocks.name_text(block)?;
        let start = u32::try_from(arena.len()).ok()?;
        let ellipsis = if block.has_shortened_name() {
            '…'.len_utf8()
        } else {
            0
        };
        let end =
            u32::try_from(arena.len().checked_add(text.len())?.checked_add(ellipsis)?).ok()?;
        arena.push_str(text);
        if block.has_shortened_name() {
            arena.push('…');
        }
        Some((start, end))
    }
}

/// How [`OutlineComposer::build_listing`] filters sections while walking the tree.
#[derive(Debug, Clone, Copy)]
enum SectionListingKind {
    WithDepth(Option<usize>),
    UpToDepth(usize),
}

/// Only fallback outlines count `@more section` records toward the byte limit.
#[derive(Debug, Clone, Copy)]
enum OutlineMode {
    Explicit,
    Fallback(u64),
}

impl OutlineMode {
    fn effective_limit(self, budget_remaining: Option<u64>) -> Option<u64> {
        match self {
            Self::Explicit => budget_remaining,
            Self::Fallback(cap) => Some(budget_remaining.map_or(cap, |rem| rem.min(cap))),
        }
    }

    fn charges_omitted(self) -> bool {
        matches!(self, Self::Fallback(_))
    }
}

/// Per-depth section counts computed in a single O(H) stack pass over `layout.headings()`
/// without allocating any `SectionSummary`.
struct HeadingDepthProfile {
    counts: Vec<usize>,
}

impl HeadingDepthProfile {
    fn of(layout: &Layout, nul_line: Option<LineNumber>) -> Self {
        let table = layout.heading_table();
        let headings = table.as_slice();
        let mut open_ends: Vec<usize> = Vec::with_capacity(8);
        let mut counts = vec![0usize; 8];
        for (index, heading) in headings.iter().enumerate() {
            if nul_line.is_some_and(|nul| heading.line_number() >= nul) {
                break;
            }
            while open_ends.last().is_some_and(|&end| end <= index) {
                open_ends.pop();
            }
            let depth = open_ends.len() + 1;
            if depth >= counts.len() {
                counts.resize(depth + 1, 0);
            }
            counts[depth] += 1;
            open_ends.push(table.section_heading_end(index));
        }
        while counts.len() > 1 && counts.last() == Some(&0) {
            counts.pop();
        }
        Self { counts }
    }

    /// First tree layer with at least two headings, or the deepest layer (at least 1).
    fn branching_depth(&self) -> usize {
        let max_depth = self.counts.len().saturating_sub(1).max(1);
        for (depth, &count) in self.counts.iter().enumerate().skip(1) {
            if count >= 2 {
                return depth;
            }
        }
        max_depth
    }

    fn total_sections(&self) -> usize {
        self.counts.iter().skip(1).sum()
    }

    fn count_up_to(&self, max_depth: usize) -> usize {
        self.counts
            .iter()
            .enumerate()
            .skip(1)
            .take_while(|&(depth, _)| depth <= max_depth)
            .map(|(_, &count)| count)
            .sum()
    }

    fn count_beyond(&self, max_depth: usize) -> usize {
        self.counts
            .iter()
            .enumerate()
            .skip(max_depth.saturating_add(1))
            .map(|(_, &count)| count)
            .sum()
    }

    fn count_for_depth(&self, depth: Option<usize>) -> usize {
        match depth {
            None => self.total_sections(),
            Some(limit) => self.count_up_to(limit.saturating_add(1)),
        }
    }
}

/// The outline of the whole file: the file record (when it fits), the included children in
/// line order, their shared block-name arena, counts of omitted sections and blocks, and the
/// failures that concern the whole file.
#[derive(Debug, Clone)]
pub struct DocumentOutline {
    file: Option<OutlineFile>,
    children: Vec<OutlineChild>,
    block_names: String,
    omitted_counts: OmittedCounts,
    file_failure: Option<FileFailure>,
}

impl DocumentOutline {
    /// Whether a failure concerns the whole file.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.file_failure.is_some()
    }

    /// The bytes `Display` writes for this outline, without formatting it.
    #[must_use]
    pub fn output_len(&self) -> usize {
        RecordSink::count_bytes_or_zero(|out| self.write_records(out))
    }

    /// Writes the outline into `out`, piece by piece, as `Display` writes it, without going
    /// through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.write_records(&mut RecordSink::writing(out))
    }

    /// Writes or counts the outline into `out`: the file's record (when included), the failure
    /// of the whole file, the included children, and the trailing `@more` counts.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_records<W: fmt::Write + ?Sized>(
        &self,
        out: &mut RecordSink<'_, W>,
    ) -> fmt::Result {
        if let Some(file) = &self.file {
            out.write(&file.record())?;
            FileFailure::write(self.file_failure, out)?;
            for child in &self.children {
                out.write(&child.record(&self.block_names))?;
            }
        } else {
            FileFailure::write(self.file_failure, out)?;
        }
        Self::write_counts(out, &self.omitted_counts)
    }

    /// Writes the counting `@more` of `counts`, right after the part those counts belong to;
    /// nothing when both counts are zero.
    fn write_counts<W: fmt::Write + ?Sized>(
        out: &mut RecordSink<'_, W>,
        counts: &OmittedCounts,
    ) -> fmt::Result {
        if counts.sections + counts.blocks == 0 {
            return Ok(());
        }
        let record = Record {
            omitted_counts: Some(*counts),
            ..Record::new(RecordKind::More)
        };
        out.write(&record)
    }

    /// Settles a branching-layer outline whose `listing` already contains only blocks and
    /// sections through `branching_depth`. Under a byte limit, items are taken greedily in
    /// file order until the remaining budget runs out; deeper sections were never materialized
    /// and are added directly to `omitted_counts`.
    fn plan_branching(
        budget: &mut Budget,
        listing: OutlineListing,
        file_cost: u64,
        deeper_omitted: usize,
        file_failure: Option<FileFailure>,
    ) -> Result<Self, Error> {
        let mut omitted_counts = OmittedCounts {
            sections: deeper_omitted,
            blocks: 0,
        };
        let Some(effective_limit) = budget.remaining() else {
            return Ok(Self {
                file: Some(listing.file),
                children: listing.children,
                block_names: listing.block_names,
                omitted_counts,
                file_failure,
            });
        };
        let _ = budget.try_add_measured(file_cost);
        let mut remaining = effective_limit - file_cost;
        let mut included = Vec::with_capacity(listing.children.len());
        let mut truncated = false;
        for child in listing.children {
            if truncated {
                child.count(&mut omitted_counts);
                continue;
            }
            let cost = child.record(&listing.block_names).output_len()? as u64;
            let Some(rest) = remaining.checked_sub(cost) else {
                budget.mark_truncated();
                truncated = true;
                child.count(&mut omitted_counts);
                continue;
            };
            remaining = rest;
            if budget.try_add_measured(cost) {
                included.push(child);
            } else {
                truncated = true;
                child.count(&mut omitted_counts);
            }
        }
        Ok(Self {
            file: Some(listing.file),
            children: included,
            block_names: listing.block_names,
            omitted_counts,
            file_failure,
        })
    }

    /// Settles an explicit or fallback outline under `budget` and `mode`. When the full
    /// outline does not fit, keeps the deepest tree layer whose sections (and all shallower
    /// layers) fit completely, counting deeper sections in the trailing `@more`. When even
    /// layer 1 overflows, takes a greedy prefix of depth 0/1 items in file order.
    fn plan_layered(
        budget: &mut Budget,
        listing: OutlineListing,
        file_cost: u64,
        file_failure: Option<FileFailure>,
        mode: OutlineMode,
    ) -> Result<Self, Error> {
        let Some(effective_limit) = mode.effective_limit(budget.remaining()) else {
            return Ok(Self {
                file: Some(listing.file),
                children: listing.children,
                block_names: listing.block_names,
                omitted_counts: OmittedCounts::default(),
                file_failure,
            });
        };
        let mut costs = Vec::with_capacity(listing.children.len());
        let max_depth = listing
            .children
            .iter()
            .map(|child| usize::from(child.depth()))
            .max()
            .unwrap_or(0);
        let mut by_depth = vec![0u64; max_depth + 1];
        by_depth[0] = file_cost;
        for child in &listing.children {
            let depth = usize::from(child.depth());
            let cost = match child {
                OutlineChild::Omitted(_) if !mode.charges_omitted() => 0,
                OutlineChild::Section(_) | OutlineChild::Block(_) | OutlineChild::Omitted(_) => {
                    child.record(&listing.block_names).output_len()? as u64
                }
            };
            by_depth[depth] = by_depth[depth].saturating_add(cost);
            costs.push(cost);
        }
        let _ = budget.try_add_measured(file_cost);
        for depth in 1..by_depth.len() {
            by_depth[depth] = by_depth[depth].saturating_add(by_depth[depth - 1]);
        }
        let layers = by_depth.partition_point(|&bytes| bytes <= effective_limit);
        let last_depth = layers.saturating_sub(1).max(1);
        let mut remaining = effective_limit - file_cost;
        let mut included = Vec::with_capacity(listing.children.len());
        let mut omitted_counts = OmittedCounts::default();
        for (child, cost) in listing.children.into_iter().zip(costs) {
            if usize::from(child.depth()) > last_depth || budget.is_truncated() {
                child.count(&mut omitted_counts);
                continue;
            }
            let Some(rest) = remaining.checked_sub(cost) else {
                budget.mark_truncated();
                child.count(&mut omitted_counts);
                continue;
            };
            remaining = rest;
            if budget.try_add_measured(cost) {
                included.push(child);
            } else {
                child.count(&mut omitted_counts);
            }
        }
        if layers < by_depth.len() {
            budget.mark_truncated();
        }
        Ok(Self {
            file: Some(listing.file),
            children: included,
            block_names: listing.block_names,
            omitted_counts,
            file_failure,
        })
    }
}

impl fmt::Display for DocumentOutline {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// The whole file listed, with the children materialized for this outline and their shared
/// block-name arena.
#[derive(Debug, Clone)]
struct OutlineListing {
    file: OutlineFile,
    children: Vec<OutlineChild>,
    block_names: String,
}

/// The whole file listed: its label, lines and size.
#[derive(Debug, Clone)]
struct OutlineFile {
    file: FileLabel,
    lines: Option<LineRange>,
    size: u64,
}

impl OutlineFile {
    /// The `@file` record, at the top.
    fn record(&self) -> Record<'_> {
        Record {
            lines: self.lines.as_slice(),
            byte_size: Some(self.size),
            ..self.file.record()
        }
    }
}

/// A section listed: its heading and lines, its size, and its tree depth (1 for top-level).
#[derive(Debug, Clone)]
struct OutlineSection {
    heading: SectionSummary,
    size: u64,
    depth: u8,
}

impl OutlineSection {
    /// The `@section` record.
    fn record(&self) -> Record<'_> {
        Record {
            byte_size: Some(self.size),
            ..Record::section(&self.heading)
        }
    }
}

/// One item under the file listed, in line order.
#[derive(Debug, Clone)]
enum OutlineChild {
    /// A section.
    Section(OutlineSection),
    /// A block before the first heading.
    Block(OutlineBlock),
    /// A section one level past the requested depth, written as `@more section`.
    Omitted(OutlineSection),
}

impl OutlineChild {
    /// The tree depth of the item: 0 for blocks before the first heading, 1+ for sections.
    fn depth(&self) -> u8 {
        match self {
            Self::Block(_) => 0,
            Self::Section(section) | Self::Omitted(section) => section.depth,
        }
    }

    /// The lines of the item.
    fn line_range(&self) -> Option<LineRange> {
        match self {
            Self::Section(section) | Self::Omitted(section) => section.heading.line_range(),
            Self::Block(block) => Some(block.lines),
        }
    }

    /// The record of the item, borrowing any block name from `block_names`.
    fn record<'a>(&'a self, block_names: &'a str) -> Record<'a> {
        match self {
            Self::Section(section) => section.record(),
            Self::Block(block) => block.record(block_names),
            Self::Omitted(section) => {
                Record::more_section_with_size(&section.heading, section.size)
            }
        }
    }

    /// Counts the item in `counts`, as a section or a block not listed.
    fn count(&self, counts: &mut OmittedCounts) {
        match self {
            Self::Section(_) | Self::Omitted(_) => counts.sections += 1,
            Self::Block(_) => counts.blocks += 1,
        }
    }
}

/// A block listed: its name span in `DocumentOutline.block_names`, lines, and byte size.
#[derive(Debug, Clone)]
struct OutlineBlock {
    name: Option<(u32, u32)>,
    lines: LineRange,
    size: u64,
}

impl OutlineBlock {
    /// The `@block` record; without a name when it has none.
    fn record<'a>(&'a self, block_names: &'a str) -> Record<'a> {
        let label = self
            .name
            .and_then(|(start, end)| block_names.get(start as usize..end as usize));
        Record {
            label,
            lines: std::slice::from_ref(&self.lines),
            byte_size: Some(self.size),
            ..Record::new(RecordKind::Block)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use crate::Fingerpost;
    use crate::document::fixture::{OpenedDocument, WRITTEN_GUIDE, each_render_options};
    use crate::document::layout::{LineNumber, LineRange};
    use crate::document::output::{Budget, FileFailure, Record, RenderOptions};

    use crate::error::Error;

    use super::{DocumentOutline, OutlineComposer, outline_plan};

    fn outline_file(
        document: &crate::document::Document<'_>,
        depth: Option<usize>,
        render_options: RenderOptions,
    ) -> Result<DocumentOutline, Error> {
        OutlineComposer::compose_view(document.view(), depth, render_options)
    }

    /// Checks that `write_into` writes what `Display` writes, and `output_len` counts it.
    #[track_caller]
    fn assert_written(outline: &DocumentOutline) {
        let display = outline.to_string();
        let mut direct = String::new();
        outline.write_into(&mut direct).unwrap();
        assert_eq!(direct, display);
        assert_eq!(outline.output_len(), display.len());
    }

    #[test]
    fn document_outline_writes_directly_what_display_writes() {
        let late_nul = format!("{WRITTEN_GUIDE}\n{}\nnul\0 here\n", "x".repeat(8200));
        let dir = tempfile::TempDir::new().unwrap();
        for (name, text) in [("guide.md", WRITTEN_GUIDE), ("late.md", late_nul.as_str())] {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            let document_held = OpenedDocument::new(Fingerpost::new());
            let document = document_held.open(&path).unwrap();
            for depth in [None, Some(0)] {
                for render_options in each_render_options() {
                    assert_written(&outline_file(&document, depth, render_options).unwrap());
                }
            }
        }
    }

    #[test]
    fn late_nul_is_a_file_failure() {
        let mut bytes = vec![b'a'; 8192];
        bytes.push(b'\n');
        bytes.extend_from_slice(b"tail\0\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("late.md");
        std::fs::write(&path, bytes).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let outline = outline_file(&document, None, RenderOptions::new()).unwrap();
        assert!(outline.has_failures());
        assert!(matches!(
            outline.file_failure,
            Some(FileFailure::UnexpectedNul { .. })
        ));
    }

    #[test]
    fn empty_file_outline_omits_line_number_and_non_empty_keeps_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let empty = dir.path().join("empty.md");
        std::fs::write(&empty, "").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&empty).unwrap();
        let outline = outline_file(&document, None, RenderOptions::new()).unwrap();
        assert!(!outline.has_failures());
        assert_eq!(outline.to_string(), "@file bytes=0 empty.md\n");
        assert_written(&outline);

        let non_empty = dir.path().join("one.md");
        std::fs::write(&non_empty, "hello\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&non_empty).unwrap();
        let outline = outline_file(&document, None, RenderOptions::new()).unwrap();
        assert!(
            outline.to_string().starts_with("@file 1 bytes=6 one.md\n"),
            "{outline}"
        );
        assert_written(&outline);
    }

    #[test]
    fn branching_layer_only_materializes_visible_depth_and_counts_deeper_sections() {
        let mut text = String::from("# Book\n");
        for chapter in 1..=3 {
            writeln!(text, "## Chapter {chapter}\nbody").unwrap();
            for sub in 1..=20 {
                writeln!(text, "### Sub {chapter}.{sub}\nleaf").unwrap();
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("book.md");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let outline = outline_file(&document, None, RenderOptions::new()).unwrap();
        // Book (1) + 3 chapters = 4 materialized children; 60 deeper subsections counted in @more.
        assert_eq!(outline.children.len(), 4);
        assert_eq!(outline.omitted_counts.sections, 60);
        let rendered = outline.to_string();
        assert!(rendered.contains("## Chapter 3\n"), "{rendered}");
        assert!(!rendered.contains("### Sub"), "{rendered}");
        assert!(
            rendered.ends_with("@more sections=60 blocks=0\n"),
            "{rendered}"
        );
        assert_written(&outline);
    }

    #[test]
    fn explicit_depth_omitted_sections_are_unbilled_while_fallback_charges_them() {
        let mut text = String::new();
        for i in 1..=40 {
            writeln!(
                text,
                "# Heading {i:02} with extra descriptive text\nbody {i}"
            )
            .unwrap();
        }
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("many.md");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();

        let handle = &document;

        // Explicit `--depth 0` emits `@more section` for every top-level heading
        // even when only the `@file` header fits.
        let explicit = outline_file(handle, Some(0), RenderOptions::new().limit(Some(40))).unwrap();
        let explicit_text = explicit.to_string();
        assert!(explicit_text.starts_with("@file "), "{explicit_text}");
        assert_eq!(
            explicit_text.matches("@more section ").count(),
            40,
            "{explicit_text}"
        );
        assert_written(&explicit);

        // The fallback outline counts the same records toward its cap.
        let layout = handle.view().scan_layout(outline_plan()).unwrap();
        let mut budget = Budget::new(RenderOptions::new().limit(Some(200)));
        let fallback = OutlineComposer::new(handle.view().layout_reader(), None)
            .compose_fallback(&layout, Some(0), &mut budget)
            .unwrap();
        let fallback_text = fallback.to_string();
        assert!(fallback_text.starts_with("@file "), "{fallback_text}");
        assert!(
            fallback_text.matches("@more section ").count() < 40,
            "{fallback_text}"
        );
        assert!(fallback_text.contains("@more sections="), "{fallback_text}");
        assert_written(&fallback);
    }

    #[test]
    fn layered_truncation_drops_whole_deep_layer_and_greedily_prefixes_depth_one() {
        let mut text = String::new();
        for part in 1..=3 {
            writeln!(text, "# Part {part}\nbody").unwrap();
            for sub in 1..=5 {
                writeln!(text, "## Sub {part}.{sub} long detail title\nleaf").unwrap();
            }
        }
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("layers.md");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();

        let handle = &document;

        // Limit big enough for @file + all 3 # Part headings, too small for all 15 ## Sub headings.
        let layer1_only =
            outline_file(handle, Some(2), RenderOptions::new().limit(Some(160))).unwrap();
        let text1 = layer1_only.to_string();
        assert!(
            text1.contains("# Part 1\n") && text1.contains("# Part 3\n"),
            "{text1}"
        );
        assert!(!text1.contains("## Sub"), "{text1}");
        assert!(text1.ends_with("@more sections=15 blocks=0\n"), "{text1}");
        assert_written(&layer1_only);

        // Tighter limit where even layer 1 overflows: greedy prefix of depth 1 in file order.
        let prefix = outline_file(handle, Some(2), RenderOptions::new().limit(Some(75))).unwrap();
        let text2 = prefix.to_string();
        assert!(text2.contains("# Part 1\n"), "{text2}");
        assert!(!text2.contains("# Part 3\n"), "{text2}");
        assert!(text2.contains("@more sections="), "{text2}");
        assert_written(&prefix);
    }

    #[test]
    fn truncated_fallback_skips_reading_block_names_from_plain_text() {
        let mut text = String::new();
        for i in 0..80 {
            writeln!(
                text,
                "Paragraph block {i:03} with enough text to form a separate body block.\n"
            )
            .unwrap();
        }
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("plain.txt");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let handle = &document;
        let layout = handle.view().scan_layout(outline_plan()).unwrap();
        let mut budget = Budget::new(RenderOptions::new().limit(Some(10)));
        budget
            .charge_required(&[Record::more_text(&[LineRange::from(LineNumber::FIRST)])])
            .unwrap();
        assert_eq!(budget.remaining(), Some(0));
        let outline = OutlineComposer::new(handle.view().layout_reader(), None)
            .compose_fallback(&layout, None, &mut budget)
            .unwrap();
        let rendered = outline.to_string();
        assert!(
            rendered.starts_with("@more sections=0 blocks="),
            "{rendered}"
        );
        assert_written(&outline);
    }

    #[test]
    fn shortened_block_name_ends_with_ellipsis_in_arena() {
        let long_line = format!("{} end.\n", "word ".repeat(40));
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("block.md");
        std::fs::write(&path, format!("{long_line}\n# Heading\nbody\n")).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let outline = outline_file(&document, None, RenderOptions::new()).unwrap();
        let rendered = outline.to_string();
        assert!(rendered.contains("@block 1 "), "{rendered}");
        assert!(rendered.contains('…'), "{rendered}");
        assert_written(&outline);
    }
}
