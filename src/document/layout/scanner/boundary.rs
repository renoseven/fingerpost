// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a file's chunks meet once each is classified on its own: what one chunk's walk shows
//! at its edges, borrowed from the walk, and which chunks to classify again, from which
//! classifier, because a walk assumed what the chunks before it showed false; the same
//! decision for the scan that builds line tables and for the walk that keeps only headings.

use crate::base::byte::ByteRange;
use crate::base::worker::WorkerPool;
use crate::document::chunk::{ChunkJoint, ChunkReader, ChunkText};
use crate::document::format::{Format, LineClassification};
use crate::error::Error;

use super::{ScanScratch, ScanScratchLease, ScanScratchPool};

/// What the walk of a chunk with lines of its own shows at its edges, borrowed from the walk:
/// the classifiers it started and ended in, how its first line changed the line before it,
/// how its last line is classified, and whether it read on to see the line after it.
#[derive(Debug)]
pub struct ChunkBoundary<'a, M> {
    /// The classifier the chunk's first line was classified from.
    pub start_classifier: &'a M,
    /// The classifier after the chunk's last line, before the lines read on past it.
    pub end_classifier: &'a M,
    /// The classification the chunk's first line gave the line before it, the last line of
    /// the chunk with lines before, when it changed it.
    pub previous_revision: Option<LineClassification>,
    /// The classification of the chunk's last line, as the lines after it left it.
    pub last_line: Option<LineClassification>,
    /// Whether the walk classified the line after its own lines, in the bytes read on past
    /// them, so that its last line already took any change from it.
    pub has_classified_next_line: bool,
}

impl<'a, M: Format> ChunkBoundary<'a, M> {
    /// The chunks the next wave classifies again, in order, from the boundaries of a file's
    /// chunks in chunk order, `None` for a chunk without lines of its own, which no line
    /// crosses into and which is passed over. Each chunk with lines is held against the
    /// nearest chunk with lines before it. When it did not start in the classifier that
    /// chunk ended in, it is classified again from that classifier. Otherwise, when its first
    /// line changed the line before it into what that chunk's last line is not, and that
    /// chunk did not read on to see it, that chunk is classified again from where it
    /// started, once in a wave. Classifying a chunk from another classifier may change where
    /// it ends, so a wave moves the change on to later chunks only, and the waves end.
    #[must_use]
    pub fn rescans<I>(boundaries: I) -> Vec<BoundaryRescan<'a, M>>
    where
        I: IntoIterator<Item = Option<Self>>,
    {
        let mut wave: Vec<BoundaryRescan<'a, M>> = Vec::new();
        let mut earlier: Option<(usize, Self)> = None;
        for (index, boundary) in boundaries.into_iter().enumerate() {
            let Some(boundary) = boundary else {
                continue;
            };
            if let Some((before_index, before)) = earlier {
                if boundary.start_classifier != before.end_classifier {
                    wave.push(BoundaryRescan {
                        index,
                        start_classifier: before.end_classifier,
                    });
                } else if boundary.revises_last_line_of(&before)
                    && wave.last().is_none_or(|last| last.index != before_index)
                {
                    wave.push(BoundaryRescan {
                        index: before_index,
                        start_classifier: before.start_classifier,
                    });
                }
            }
            earlier = Some((index, boundary));
        }
        wave
    }

    /// Whether the first chunk is to be classified again from
    /// [`Format::state_after_blank`], from the boundaries of a file's chunks in chunk order,
    /// `None` for a chunk without lines of its own: the first chunk has lines, and the last
    /// chunk with lines ends inside a provisional block, as
    /// [`Format::is_in_provisional_block`] says, which therefore never was one.
    #[must_use]
    pub fn should_restart_first_chunk<I>(boundaries: I) -> bool
    where
        I: IntoIterator<Item = Option<Self>>,
        I::IntoIter: DoubleEndedIterator,
    {
        let mut boundaries = boundaries.into_iter();
        let Some(Some(first)) = boundaries.next() else {
            return false;
        };
        let last = boundaries.rev().flatten().next().unwrap_or(first);
        last.end_classifier.is_in_provisional_block()
    }

    /// Whether this chunk's first line changed the line before it into what the last line
    /// of `before`, the chunk with lines before it, is not, while `before` did not read on to
    /// see it.
    fn revises_last_line_of(&self, before: &Self) -> bool {
        self.previous_revision
            .is_some_and(|revision| before.last_line != Some(revision))
            && !before.has_classified_next_line
    }
}

impl<M> Clone for ChunkBoundary<'_, M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for ChunkBoundary<'_, M> {}

/// A chunk the next wave classifies again: its index among the chunks, and the classifier
/// its first line is to be classified from, borrowed from the walk of the chunk before it or
/// from its own.
#[derive(Debug)]
pub struct BoundaryRescan<'a, M> {
    /// The index of the chunk.
    pub index: usize,
    /// The classifier its first line is classified from.
    pub start_classifier: &'a M,
}

/// Per-chunk state that participates in cross-chunk boundary reconciliation.
pub trait ReconcilableChunk<M: Format>: Send + Sync + Sized {
    /// The chunk's boundary summary, or `None` when it has no own lines.
    fn boundary(&self) -> Option<ChunkBoundary<'_, M>>;
    /// The seam joint used to verify adjacent chunks still match on disk.
    fn joint(&self) -> ChunkJoint;
}

/// Why [`reconcile_chunks`] is re-scanning a chunk.
pub enum RescanMode<'a, C> {
    /// A regular reconciliation wave after a preceding chunk changed its ending classifier or
    /// revised this chunk's last line; carries the chunk's prior state for fence-tail reuse.
    Wave(&'a C),
    /// A restart of the first chunk from [`Format::state_after_blank`] because the file ended
    /// inside an unclosed provisional block; carries the first chunk's prior state for
    /// decoding metadata without reusing its fence tail.
    RestartFirst(&'a C),
}

/// Runs the shared cross-chunk reconciliation protocol used by both full-file scans and
/// heading-only section walks:
/// 1. Verifies chunk joints on the initial pass.
/// 2. Re-scans mismatched chunks in parallel waves until all adjacent boundaries agree.
/// 3. If the file ended inside an unclosed provisional block, restarts chunk 0 from
///    [`Format::state_after_blank`] and re-runs reconciliation waves.
/// 4. Re-verifies chunk joints if any chunk was re-scanned.
pub fn reconcile_chunks<M, C, F>(
    chunks: &mut [C],
    nominals: &[ByteRange],
    reader: &ChunkReader,
    worker_pool: &WorkerPool,
    scratch_pool: &ScanScratchPool,
    rescan: F,
) -> Result<(), Error>
where
    M: Format + Sync,
    C: ReconcilableChunk<M>,
    F: Fn(&mut ScanScratch, ByteRange, &M, RescanMode<'_, C>) -> Result<C, Error> + Sync,
{
    reader.verify_joints(chunks.iter().map(C::joint))?;
    let mut rescanned =
        reconcile_waves(chunks, nominals, reader, worker_pool, scratch_pool, &rescan)?;
    if ChunkBoundary::should_restart_first_chunk(chunks.iter().map(C::boundary))
        && let (Some(first), Some(&nominal)) = (chunks.first(), nominals.first())
    {
        let restarted = {
            let mut scratch = scratch_pool.take();
            rescan(
                &mut scratch,
                nominal,
                &M::state_after_blank(),
                RescanMode::RestartFirst(first),
            )?
        };
        if let Some(slot) = chunks.first_mut() {
            *slot = restarted;
        }
        reconcile_waves(chunks, nominals, reader, worker_pool, scratch_pool, &rescan)?;
        rescanned = true;
    }
    if rescanned {
        reader.verify_joints(chunks.iter().map(C::joint))?;
    }
    Ok(())
}

/// Returns the first line slice (including its terminator) starting at `from` in an exact UTF-8
/// chunk's text, for classifying lookahead revisions across a chunk boundary.
#[must_use]
pub fn following_utf8_line<'a>(chunk_text: &ChunkText<'a>, from: usize) -> Option<&'a str> {
    let body = chunk_text.as_str();
    let total = body.len();
    if from >= total {
        return None;
    }
    if let Some(relative) = chunk_text.line_feeds(from..total).next() {
        return body.get(from..=from + relative);
    }
    body.get(from..total)
}

/// How many leading chunks already agree with the chunks before them: the stable prefix
/// of a reconciliation. Empty chunks count as agreed. A wave that classifies a chunk again
/// from the classifier the chunk before ended in can only lengthen this prefix, because a
/// change of ending classifier moves on to later chunks only.
fn stable_prefix_len<M, C>(chunks: &[C]) -> usize
where
    M: Format,
    C: ReconcilableChunk<M>,
{
    let mut earlier: Option<ChunkBoundary<'_, M>> = None;
    for (index, chunk) in chunks.iter().enumerate() {
        let Some(boundary) = chunk.boundary() else {
            continue;
        };
        if let Some(before) = earlier
            && (boundary.start_classifier != before.end_classifier
                || boundary.revises_last_line_of(&before))
        {
            return index;
        }
        earlier = Some(boundary);
    }
    chunks.len()
}

/// Re-scans mismatched chunks in parallel waves until all adjacent boundaries agree.
/// Each wave must lengthen the stable prefix. When it does not, the joints are checked
/// again: a file that changed is [`ChecksumError::Changed`](crate::error::ChecksumError::Changed). A file that still joins is
/// classified again once on this thread. A second stall is an internal error, not a
/// wave-count cap standing in for a changed file.
fn reconcile_waves<M, C, F>(
    chunks: &mut [C],
    nominals: &[ByteRange],
    reader: &ChunkReader,
    worker_pool: &WorkerPool,
    scratch_pool: &ScanScratchPool,
    rescan: &F,
) -> Result<bool, Error>
where
    M: Format + Sync,
    C: ReconcilableChunk<M>,
    F: Fn(&mut ScanScratch, ByteRange, &M, RescanMode<'_, C>) -> Result<C, Error> + Sync,
{
    let mut rescanned = false;
    let mut serial_retry = false;
    loop {
        let wave: Vec<(usize, M)> = ChunkBoundary::rescans(chunks.iter().map(C::boundary))
            .into_iter()
            .map(|item| (item.index, item.start_classifier.clone()))
            .collect();
        if wave.is_empty() {
            return Ok(rescanned);
        }
        let before_prefix = stable_prefix_len::<M, _>(chunks);
        apply_wave(
            chunks,
            nominals,
            worker_pool,
            scratch_pool,
            rescan,
            &wave,
            serial_retry,
        )?;
        rescanned = true;
        let after_prefix = stable_prefix_len::<M, _>(chunks);
        if after_prefix > before_prefix {
            serial_retry = false;
            continue;
        }
        reader.verify_joints(chunks.iter().map(C::joint))?;
        assert!(
            !serial_retry,
            "rescanning the chunks did not lengthen the stable prefix"
        );
        serial_retry = true;
    }
}

/// Classifies the chunks of `wave` again, in parallel unless `serial` asks for this thread.
fn apply_wave<M, C, F>(
    chunks: &mut [C],
    nominals: &[ByteRange],
    worker_pool: &WorkerPool,
    scratch_pool: &ScanScratchPool,
    rescan: &F,
    wave: &[(usize, M)],
    serial: bool,
) -> Result<(), Error>
where
    M: Format + Sync,
    C: ReconcilableChunk<M>,
    F: Fn(&mut ScanScratch, ByteRange, &M, RescanMode<'_, C>) -> Result<C, Error> + Sync,
{
    if serial {
        let mut scratch = scratch_pool.take();
        for &(index, ref start) in wave {
            let (Some(&nominal), Some(prior)) = (nominals.get(index), chunks.get(index)) else {
                panic!("a chunk to scan again is missing");
            };
            let updated = rescan(&mut scratch, nominal, start, RescanMode::Wave(prior))?;
            if let Some(slot) = chunks.get_mut(index) {
                *slot = updated;
            }
        }
        return Ok(());
    }
    let results = {
        let before: &[C] = chunks;
        worker_pool.try_map_init(
            wave,
            || scratch_pool.take(),
            |scratch: &mut ScanScratchLease<'_>, (index, start)| -> Result<_, Error> {
                let index = *index;
                let (Some(&nominal), Some(prior)) = (nominals.get(index), before.get(index)) else {
                    panic!("a chunk to scan again is missing");
                };
                rescan(scratch, nominal, start, RescanMode::Wave(prior))
                    .map(|updated| (index, updated))
            },
        )?
    };
    for (index, updated) in results {
        if let Some(slot) = chunks.get_mut(index) {
            *slot = updated;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkJoint;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::{
        Format, HeadingLevel, LineClassification, LineKind, MarkdownFormat,
    };
    use crate::document::layout::scanner::{ScanScratch, ScanScratchPool};

    use super::{BoundaryRescan, ChunkBoundary, ReconcilableChunk, RescanMode, reconcile_waves};

    /// The classifier at the start of a file, fed `lines`, and how the last of them is
    /// classified.
    fn walk(lines: &[&str]) -> (MarkdownFormat, Option<LineClassification>) {
        let mut format = MarkdownFormat::default();
        let mut last = None;
        for line in lines {
            last = Some(format.classify(line).current());
        }
        (format, last)
    }

    /// The classifier at the start of a file, fed `lines`.
    fn state(lines: &[&str]) -> MarkdownFormat {
        walk(lines).0
    }

    /// What `next`, classified after `lines`, gives the last of them.
    fn revision(lines: &[&str], next: &str) -> Option<LineClassification> {
        state(lines).classify(next).previous_revision()
    }

    const TEXT: Option<LineClassification> = Some(LineClassification::TEXT);

    fn boundary<'a>(
        start_classifier: &'a MarkdownFormat,
        end_classifier: &'a MarkdownFormat,
        previous_revision: Option<LineClassification>,
        last_line: Option<LineClassification>,
        has_classified_next_line: bool,
    ) -> ChunkBoundary<'a, MarkdownFormat> {
        ChunkBoundary {
            start_classifier,
            end_classifier,
            previous_revision,
            last_line,
            has_classified_next_line,
        }
    }

    fn indexes(wave: &[BoundaryRescan<'_, MarkdownFormat>]) -> Vec<usize> {
        wave.iter().map(|rescan| rescan.index).collect()
    }

    #[test]
    fn chunks_that_agree_are_not_classified_again() {
        let start = MarkdownFormat::default();
        let paragraph = state(&["paragraph"]);
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &paragraph, None, TEXT, false)),
            Some(boundary(&paragraph, &paragraph, None, TEXT, false)),
        ]);
        assert!(wave.is_empty());
    }

    /// Each construct leaves the classifier where a chunk that starts after a blank line does
    /// not start: the chunk after it is classified again from where it ends.
    #[test]
    fn chunk_that_started_in_another_classifier_starts_in_the_one_before_it_ended_in() {
        let blank = MarkdownFormat::state_after_blank();
        for lines in [
            &["```rust", "let a = 1;"][..],
            &["<div>", "inside"],
            &["<!--", "comment"],
            &["[name]: https://example.com"],
            &["paragraph"],
            &["- item"],
            &["| a | b |"],
            &["---", "title: x"],
        ] {
            let (end, last) = walk(lines);
            assert_ne!(end, blank, "{lines:?}");
            let wave = ChunkBoundary::rescans([
                Some(boundary(&blank, &end, None, last, false)),
                Some(boundary(&blank, &blank, None, TEXT, false)),
            ]);
            assert_eq!(indexes(&wave), [1], "{lines:?}");
            assert!(
                std::ptr::eq(wave[0].start_classifier, &raw const end),
                "{lines:?}"
            );
        }
    }

    /// An indented line is code after a blank line but goes on from a link definition, so
    /// a chunk that starts with it after one starts in another classifier.
    #[test]
    fn indented_line_after_a_link_definition_is_not_code() {
        let mut after_definition = state(&["[name]: https://example.com"]);
        let mut after_blank = MarkdownFormat::state_after_blank();
        assert_eq!(
            after_definition.classify("    more").current().kind(),
            LineKind::Text
        );
        assert_eq!(
            after_blank.classify("    more").current().kind(),
            LineKind::Code
        );
    }

    /// A setext underline makes the line before a heading, and a delimiter row makes it a
    /// table header: the chunk that ended with that line and did not read on is classified
    /// again from where it started.
    #[test]
    fn chunk_whose_last_line_the_next_one_changes_is_classified_again() {
        let start = MarkdownFormat::default();
        let level_one = HeadingLevel::new(1).map(LineClassification::heading);
        for (lines, next, revised) in [
            (&["Title"][..], "===", level_one),
            (&["a | b"], "| --- |", Some(LineClassification::TABLE)),
        ] {
            let (end, last) = walk(lines);
            assert_eq!(revision(lines, next), revised, "{next}");
            assert_ne!(last, revised, "{next}");
            let wave = ChunkBoundary::rescans([
                Some(boundary(&start, &end, None, last, false)),
                Some(boundary(&end, &end, revised, TEXT, false)),
            ]);
            assert_eq!(indexes(&wave), [0], "{next}");
            assert!(
                std::ptr::eq(wave[0].start_classifier, &raw const start),
                "{next}"
            );
            let has_classified_next_line = ChunkBoundary::rescans([
                Some(boundary(&start, &end, None, revised, true)),
                Some(boundary(&end, &end, revised, TEXT, false)),
            ]);
            assert!(has_classified_next_line.is_empty(), "{next}");
            let saw_it = ChunkBoundary::rescans([
                Some(boundary(&start, &end, None, last, true)),
                Some(boundary(&end, &end, revised, TEXT, false)),
            ]);
            assert!(saw_it.is_empty(), "{next}");
        }
    }

    #[test]
    fn chunk_without_lines_is_passed_over() {
        let start = MarkdownFormat::default();
        let (end, last) = walk(&["Title"]);
        let revised = revision(&["Title"], "===");
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &end, None, last, false)),
            None,
            None,
            Some(boundary(&end, &end, revised, TEXT, false)),
            None,
        ]);
        assert_eq!(indexes(&wave), [0]);
        let fence = state(&["```"]);
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &fence, None, TEXT, false)),
            None,
            Some(boundary(&start, &start, None, TEXT, false)),
        ]);
        assert_eq!(indexes(&wave), [2]);
    }

    /// A chunk that started in another classifier is classified again before its first line
    /// changes anything, so the chunk before is not; one already in the wave is not put in
    /// twice; the next chunk is held against the chunk before it as it was.
    #[test]
    fn wave_holds_each_chunk_once_and_a_wrong_start_first() {
        let start = MarkdownFormat::default();
        let (end, last) = walk(&["Title"]);
        let fence = state(&["```"]);
        let revised = revision(&["Title"], "===");
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &end, None, last, false)),
            Some(boundary(&fence, &end, revised, last, false)),
        ]);
        assert_eq!(indexes(&wave), [1]);
        assert!(std::ptr::eq(wave[0].start_classifier, &raw const end));
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &fence, None, last, false)),
            Some(boundary(&start, &end, None, last, false)),
            Some(boundary(&end, &end, revised, TEXT, false)),
        ]);
        assert_eq!(indexes(&wave), [1]);
        let wave = ChunkBoundary::rescans([
            Some(boundary(&start, &end, None, last, false)),
            Some(boundary(&end, &end, revised, last, false)),
            Some(boundary(&end, &end, revised, TEXT, false)),
        ]);
        assert_eq!(indexes(&wave), [0, 1]);
    }

    #[test]
    fn first_chunk_restarts_when_the_file_ends_in_unclosed_front_matter() {
        let start = MarkdownFormat::default();
        let open = state(&["---", "title: x"]);
        let closed = state(&["---", "title: x", "---"]);
        let fence = state(&["```"]);
        assert!(open.is_in_provisional_block());
        assert!(!fence.is_in_provisional_block());
        assert!(ChunkBoundary::should_restart_first_chunk([Some(boundary(
            &start, &open, None, None, false
        ))]));
        assert!(ChunkBoundary::should_restart_first_chunk([
            Some(boundary(&start, &open, None, None, false)),
            Some(boundary(&open, &open, None, None, false)),
            None,
        ]));
        assert!(!ChunkBoundary::should_restart_first_chunk([
            Some(boundary(&start, &open, None, None, false)),
            Some(boundary(&open, &closed, None, None, false)),
        ]));
        assert!(!ChunkBoundary::should_restart_first_chunk([
            Some(boundary(&start, &fence, None, None, false)),
            Some(boundary(&fence, &fence, None, None, false)),
        ]));
        assert!(!ChunkBoundary::should_restart_first_chunk([
            None,
            Some(boundary(&open, &open, None, None, false)),
        ]));
        assert!(!ChunkBoundary::should_restart_first_chunk(
            std::iter::empty::<Option<ChunkBoundary<'_, MarkdownFormat>>>()
        ));
    }

    /// A chunk that starts in the classifier it was given and ends where it starts.
    struct StubChunk(MarkdownFormat);

    impl ReconcilableChunk<MarkdownFormat> for StubChunk {
        fn boundary(&self) -> Option<ChunkBoundary<'_, MarkdownFormat>> {
            Some(boundary(&self.0, &self.0, None, TEXT, false))
        }

        fn joint(&self) -> ChunkJoint {
            panic!("a wave does not look at the joints")
        }
    }

    /// The file is not read here, so a table that is too short cannot say that it changed.
    #[test]
    fn chunk_without_a_nominal_range_is_an_internal_error() {
        let whole = ByteRange::new(ByteOffset::new(0), ByteOffset::new(10)).unwrap();
        let worker_pool = WorkerPool::new(NonZeroUsize::new(1));
        let file = ChunkFile::write(b"```\ntext\n", utf8());
        let reader = file.reader();
        let reconcile = |nominals: &[ByteRange]| {
            let mut chunks = [StubChunk(state(&["```"])), StubChunk(state(&["text"]))];
            reconcile_waves(
                &mut chunks,
                nominals,
                reader,
                &worker_pool,
                &ScanScratchPool::new(),
                &|_: &mut ScanScratch, _, start: &MarkdownFormat, _: RescanMode<'_, StubChunk>| {
                    Ok(StubChunk(start.clone()))
                },
            )
        };
        assert!(reconcile(&[whole, whole]).unwrap());
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = reconcile(&[whole]);
        }));
        assert!(panic.is_err());
    }
}
