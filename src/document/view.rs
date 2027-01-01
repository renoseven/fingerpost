// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Instance-wide reusable execution pools ([`Pools`]) owned by [`Fingerpost`](crate::Fingerpost)
//! and the borrowed per-operation view ([`DocumentView`]) binding one opened [`ChunkReader`] and
//! resolved [`FileFormat`] to those pools, so the functional submodules (`search`, `selection`,
//! `edit`) operate without depending upward on [`Document`](super::Document).

use std::num::NonZeroUsize;
use std::path::Path;

use crate::base::worker::WorkerPool;
use crate::error::Error;

use super::chunk::{ChunkPool, ChunkReader};
use super::encoding::FileEncoding;
use super::format::FileFormat;
use super::layout::{
    Layout, LayoutOptions, LayoutReader, LayoutScanner, LayoutSplicer, ScanPlan, ScanScratchPool,
};

/// Cross-call reusable execution pools owned by one [`Fingerpost`](crate::Fingerpost) instance.
///
/// None of these pools retain file content across calls; returned chunk buffers and scan scratch
/// tables keep only their allocations, capped at the planned thread count.
#[derive(Debug)]
pub struct Pools {
    worker: WorkerPool,
    chunk: ChunkPool,
    scratch: ScanScratchPool,
}

impl Pools {
    /// Creates the shared worker pool, chunk pool, and scan scratch pool for `threads`.
    #[must_use]
    pub fn new(threads: Option<NonZeroUsize>) -> Self {
        let worker = WorkerPool::new(threads);
        let retained = worker.threads();
        Self {
            worker,
            chunk: ChunkPool::with_limit(retained),
            scratch: ScanScratchPool::with_limit(retained),
        }
    }

    /// The shared lazy thread pool.
    #[must_use]
    pub fn worker(&self) -> &WorkerPool {
        &self.worker
    }

    /// The shared pool of reusable chunk buffers.
    #[must_use]
    pub fn chunk(&self) -> &ChunkPool {
        &self.chunk
    }

    /// The shared pool of reusable scan scratch tables.
    #[must_use]
    pub fn scratch(&self) -> &ScanScratchPool {
        &self.scratch
    }
}

/// Borrowed view of an opened document for one operation: its [`ChunkReader`] (including its
/// open-lifetime line probe cache), resolved [`FileFormat`], and borrowed instance [`Pools`].
#[derive(Debug, Clone, Copy)]
pub struct DocumentView<'a> {
    reader: &'a ChunkReader,
    format: FileFormat,
    pools: &'a Pools,
}

impl<'a> DocumentView<'a> {
    /// Creates a borrowed view of `reader` and `format` backed by `pools`.
    #[must_use]
    pub const fn new(reader: &'a ChunkReader, format: FileFormat, pools: &'a Pools) -> Self {
        Self {
            reader,
            format,
            pools,
        }
    }

    /// The path the document was opened by, as it was given.
    #[must_use]
    pub fn path(self) -> &'a Path {
        self.reader.path()
    }

    /// The opened chunk reader.
    #[must_use]
    pub fn reader(self) -> &'a ChunkReader {
        self.reader
    }

    /// The encoding specified by options, if any; `None` when detected.
    #[must_use]
    pub fn specified_encoding(self) -> Option<FileEncoding> {
        self.reader.specified_encoding()
    }

    /// The resolved document format.
    #[must_use]
    pub fn format(self) -> FileFormat {
        self.format
    }

    /// The borrowed worker pool.
    #[must_use]
    pub fn worker_pool(self) -> &'a WorkerPool {
        self.pools.worker()
    }

    /// The borrowed chunk pool.
    #[must_use]
    pub fn chunk_pool(self) -> &'a ChunkPool {
        self.pools.chunk()
    }

    /// Builds what `plan` asks for in the document's format.
    #[must_use]
    pub fn layout_options(self, plan: ScanPlan) -> LayoutOptions {
        LayoutOptions {
            format: self.format,
            plan,
        }
    }

    /// The scan of the file, borrowing the reader, pools, and scratch tables.
    #[must_use]
    pub fn scanner(self) -> LayoutScanner<'a> {
        LayoutScanner::new(
            self.reader,
            self.pools.chunk(),
            self.pools.worker(),
            self.pools.scratch(),
        )
    }

    /// Reads lines through the same open file and chunk pool as the scanner.
    #[must_use]
    pub fn layout_reader(self) -> LayoutReader<'a> {
        LayoutReader::new(self.reader, self.pools.chunk())
    }

    /// Splices edits into a layout through the same open file, chunk pool, and scratch tables.
    #[must_use]
    pub fn layout_splicer(self) -> LayoutSplicer<'a> {
        LayoutSplicer::new(self.reader, self.pools.chunk(), self.pools.scratch())
    }

    /// Scans the file into a layout with the columns asked for by `plan`.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when scanning the file fails.
    pub fn scan_layout(self, plan: ScanPlan) -> Result<Layout, Error> {
        self.scanner().scan(self.layout_options(plan))
    }
}
