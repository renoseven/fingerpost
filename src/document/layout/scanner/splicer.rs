// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Splicing new lines into a layout: the layout of the file after runs of its lines are
//! replaced, worked out before the file is written from the new lines and the old lines
//! read back around them.

use std::borrow::Cow;
use std::ops::{ControlFlow, Range};

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::{Chunk, ChunkPool, ChunkReader};
use crate::document::encoding::{DecodingState, FileEncoding, LineTerminator};
use crate::document::format::{FileFormat, Format, LineKind, MarkdownFormat, PlainFormat};
use crate::document::layout::body::{
    BlockNameMode, BodyBlockCutter, BodyBlocks, BodyLine, TopicScoringMode,
};
use crate::document::layout::lines::{ChunkLines, LineNumber, LineRange, RollingHash};
use crate::document::layout::sections::{Heading, HeadingTable, HeadingTableBuilder};
use crate::document::layout::{
    Layout, LayoutCoverage, LayoutOptions, ReadLocation, ScanPlan, WholeFile, check_line_count,
};
use crate::error::Error;

use super::chunk_scan_state::ChunkScanState;
use super::old_lines::OldLines;
use super::{ScanScratch, ScanScratchPool};

/// The old lines a splice reads back at first while it looks for where the classification of
/// the lines after the new ones agrees with the old file again; each read after that takes
/// twice as many.
const AGREE_FIRST_BATCH_LINES: u32 = 64;

/// One run of old lines a splice replaces, in the old layout, and the new lines put in their
/// place, in the file's encoding.
#[derive(Debug, Clone, Copy)]
pub struct LineReplacement<'a> {
    /// The old lines replaced.
    pub lines: LineRange,
    /// The new lines, in the file's encoding.
    pub encoded_lines: &'a [u8],
}

/// The splice: scans the new lines of a replacement and the old lines read back around them
/// with [`ChunkScanState`], reading from a [`ChunkReader`] into chunks of a [`ChunkPool`] and
/// noting in a scratch of a [`ScanScratchPool`], and puts them into the old [`Layout`] in
/// place of the lines they replace.
#[derive(Debug, Clone, Copy)]
pub struct LayoutSplicer<'a> {
    reader: &'a ChunkReader,
    pool: &'a ChunkPool,
    scratch_pool: &'a ScanScratchPool,
}

impl<'a> LayoutSplicer<'a> {
    /// The splice of the file of `reader`, reading old lines back into chunks of `pool` and
    /// noting in a scratch of `scratch_pool`.
    #[must_use]
    pub fn new(
        reader: &'a ChunkReader,
        pool: &'a ChunkPool,
        scratch_pool: &'a ScanScratchPool,
    ) -> Self {
        Self {
            reader,
            pool,
            scratch_pool,
        }
    }

    /// The layout after each of `replacements` puts its new lines in place of its old lines
    /// of `whole`, all at once, before the file is written; `None` without replacements. The
    /// replacements name lines of `whole` and are in line order, none sharing a line with
    /// another; those with no old line between them are spliced as one.
    ///
    /// The new lines are scanned where they are, borrowed, starting from the classifier the
    /// old file is in just before them; then the old lines from the first one after them are
    /// classified again, from the classifier the new lines end in, until the classification
    /// matches the old layout: those that classify otherwise are scanned again and put in with
    /// the new lines, and the line where the two agree again is read on to, so that it can
    /// correct the line before it. When they do not agree before the next replacement, the
    /// old lines up to it are scanned again and its new lines go on from where they end, so
    /// that the stretch is scanned as the new file has it; a replacement after the two agree
    /// starts on its own again, from the old file. When the first new line gives the old line
    /// before them another kind, as a setext underline does, that line is scanned again too.
    /// Every old line these need is read back from the file, which has not changed yet, where
    /// `whole` has it, and checked against the line hashes of the scan; the rest of the
    /// layout is kept, its lines and offsets moved.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] with [`ChecksumError::Changed`](crate::error::ChecksumError::Changed) when the old lines
    /// read back are not those the scan saw, [`ChecksumError::Read`](crate::error::ChecksumError::Read) when they cannot be
    /// read, and [`Error::TooManyLines`] when the new file has more lines than a file may
    /// have. A failed splice yields no layout.
    ///
    /// # Panics
    ///
    /// Panics when the replacements are out of line order, share a line, or name a line past the
    /// file.
    #[track_caller]
    pub fn splice_lines(
        &self,
        whole: WholeFile<'_>,
        replacements: &[LineReplacement<'_>],
    ) -> Result<Option<Layout>, Error> {
        let layout = whole.layout();
        Self::check_replacements(layout, replacements);
        // The lines put in get every column the old ones have.
        let options = LayoutOptions {
            format: layout.format(),
            plan: layout.plan(),
        };
        let spliced = match options.format {
            FileFormat::Markdown => self.splice::<MarkdownFormat>(layout, replacements, options)?,
            FileFormat::Plain => self.splice::<PlainFormat>(layout, replacements, options)?,
        };
        if let Some(spliced) = &spliced {
            check_line_count(self.reader.path(), u64::from(spliced.line_count()))?;
        }
        Ok(spliced)
    }

    /// Panics when `replacements` are out of line order, share a line, or name a line past
    /// `layout`.
    #[track_caller]
    fn check_replacements(layout: &Layout, replacements: &[LineReplacement<'_>]) {
        let line_count = layout.line_count();
        let mut previous_end = 0u32;
        for replacement in replacements {
            let first = replacement.lines.start().as_u32();
            let last = replacement.lines.end().as_u32();
            assert!(
                !(first <= previous_end || last > line_count),
                "replacements are out of line order, share a line, or pass the file"
            );
            previous_end = last;
        }
    }

    /// [`LayoutSplicer::splice_lines`] with `M`'s classifier, before the line count is checked.
    ///
    /// Whether a provisional block, a block only when it is closed, such as Markdown front
    /// matter, is one decides the kinds of the lines before its close, so a splice that may
    /// change it scans the whole file again, reading the old lines back. That is when the new
    /// file ends in such a block with no close, or when the old file's first line opened one
    /// that was never closed and new lines touch the first line or hold a delimiter.
    ///
    /// The stretches scanned are put into the layout in one conversion: each names old lines
    /// and offsets, which the stretches before it leave where they are.
    fn splice<M: Format>(
        &self,
        layout: &Layout,
        replacements: &[LineReplacement<'_>],
        options: LayoutOptions,
    ) -> Result<Option<Layout>, Error> {
        let runs = ReplacedRun::join(layout, replacements);
        if runs.is_empty() {
            return Ok(None);
        }
        let encoding = *layout.encoding();
        let line_count = layout.line_count();
        let pass = self.pass(layout, &runs, options);
        let has_unclosed_opener = layout.has_unclosed_opener();
        let may_close = has_unclosed_opener
            && runs.iter().any(|run| {
                run.region.first_line() == 1
                    || encoding
                        .decode(&run.encoded_lines)
                        .split('\n')
                        .any(|line| M::is_provisional_block_delimiter(LineTerminator::strip(line)))
            });
        let mut scratch = self.scratch_pool.take();
        let mut stretches = if may_close {
            vec![pass.scan_whole(&runs, M::default(), &mut scratch)?]
        } else {
            pass.splice_stretches(&runs, has_unclosed_opener, &mut scratch)?
        };
        let ends_open = stretches.last().is_some_and(|stretch| {
            stretch.after_line > line_count && stretch.classifier.is_in_provisional_block()
        });
        if ends_open {
            stretches = vec![pass.scan_whole(&runs, M::state_after_blank(), &mut scratch)?];
        }
        let layout_splices: Vec<LayoutSplice> = stretches
            .into_iter()
            .map(|stretch| stretch.into_splice(layout, options))
            .collect();
        let mut new_layout = layout.splice_many(&layout_splices);
        if layout.format() == FileFormat::Plain && layout.root_blocks().is_some() {
            let blocks = pass.recut_root_blocks(&new_layout, &runs)?;
            new_layout.set_root_blocks(blocks);
        }
        Ok(Some(new_layout))
    }

    /// The splice of `runs`, in line order, into `layout`, before it reads anything.
    fn pass<'s>(
        &self,
        layout: &'s Layout,
        runs: &[ReplacedRun<'_>],
        options: LayoutOptions,
    ) -> SplicePass<'s>
    where
        'a: 's,
    {
        let regions = runs.iter().map(|run| &run.region);
        SplicePass {
            old: OldLines::new(layout, self.reader, self.pool, regions),
            options,
        }
    }
}

/// One splice under way: the old lines it reads back, and the settings of the old layout, which
/// the lines it scans are scanned with.
#[derive(Debug)]
struct SplicePass<'s> {
    old: OldLines<'s>,
    options: LayoutOptions,
}

impl SplicePass<'_> {
    /// The stretches of the new file that `runs`, in line order and apart, are scanned in,
    /// in order: each from the first run not in a stretch before it, through the runs the
    /// classification does not agree before. The first starts from the start of the file,
    /// as after a blank line when `has_unclosed_opener`: the old file's first line opened a
    /// provisional block that was never closed; each after it from where the one before
    /// agreed with the old file again.
    fn splice_stretches<M: Format>(
        &self,
        runs: &[ReplacedRun<'_>],
        has_unclosed_opener: bool,
        scratch: &mut ScanScratch,
    ) -> Result<Vec<SplicedStretch<M>>, Error> {
        let mut stretches = Vec::new();
        let mut from = ClassifierBefore {
            line: 1,
            classifier: if has_unclosed_opener {
                M::state_after_blank()
            } else {
                M::default()
            },
        };
        let mut rest = runs;
        while let Some((first, later)) = rest.split_first() {
            let (stretch, joined) = self.splice_stretch(first, later, from, scratch)?;
            from = ClassifierBefore {
                line: stretch.after_line,
                classifier: stretch.classifier.clone(),
            };
            rest = later.get(joined..).unwrap_or_default();
            stretches.push(stretch);
        }
        Ok(stretches)
    }

    /// The stretch of the new file from the new lines of `first` on, with how many of `later`,
    /// the runs after it, it takes in: the new lines are scanned from the classifier the old
    /// file is in before them, worked out from `from`; then the old lines after them until the
    /// classification agrees again, and, when it does not before the next run, the old lines
    /// up to it and its new lines, and so on; and the line before `first` when the first new
    /// line gives it another kind.
    fn splice_stretch<'b, M: Format>(
        &self,
        first: &'b ReplacedRun<'b>,
        later: &'b [ReplacedRun<'b>],
        from: ClassifierBefore<M>,
        scratch: &mut ScanScratch,
    ) -> Result<(SplicedStretch<M>, usize), Error> {
        let layout = self.old.layout();
        let encoding = layout.encoding;
        let surround = self.read_splice_context(&first.region, from)?;
        let decoding = self.old.read_decoding_state(first.region.first_line())?;
        let mut new_file_offset = first.region.byte_start();
        let chunks = Chunk::cut(&first.encoded_lines, new_file_offset, encoding, decoding);
        let mut stretch_scanner = StretchScanner {
            states: Vec::with_capacity(chunks.len() + 2),
            classifier: surround.start.clone(),
            decoding,
            scratch,
        };
        let mut first_line = first.region.first_line();
        if let Some(previous) = &surround.previous {
            let first_text = chunks
                .first()
                .map_or(surround.next.as_deref(), Self::first_line_text);
            let line = first.region.first_line() - 1;
            if let Some(state) =
                self.rescan_previous(line, previous, first_text, stretch_scanner.scratch)?
            {
                stretch_scanner.states.push(state);
                first_line = line;
            }
        }
        let (after_line, joined, replaced_len, encoded_len) = self.scan_stretch_runs(
            first,
            later,
            surround.next,
            surround.old_end,
            &mut new_file_offset,
            chunks,
            &mut stretch_scanner,
        )?;
        let stretch = SplicedStretch {
            first_line,
            after_line,
            replaced_len,
            encoded_len,
            states: stretch_scanner.states,
            classifier: stretch_scanner.classifier,
        };
        Ok((stretch, joined))
    }

    /// Scans `first` and the later runs the classification does not agree before, returning
    /// the first old line after the stretch, how many later runs it took in, and the bytes
    /// replaced and put in.
    #[expect(
        clippy::too_many_arguments,
        reason = "the stretch scan carries the runs, what surrounds them, and the scanner state together"
    )]
    fn scan_stretch_runs<'b, M: Format>(
        &self,
        first: &'b ReplacedRun<'b>,
        later: &'b [ReplacedRun<'b>],
        mut after_text: Option<String>,
        mut old: M,
        new_file_offset: &mut ByteOffset,
        mut chunks: Vec<Chunk<'b>>,
        stretch_scanner: &mut StretchScanner<'_, M>,
    ) -> Result<(u32, usize, u64, u64), Error> {
        let layout = self.old.layout();
        let encoding = layout.encoding;
        let line_count = layout.line_count();
        let mut run = first;
        let mut replaced_len = first.region.replaced_byte_len();
        let mut encoded_len = first.encoded_len();
        let mut joined = 0;
        loop {
            stretch_scanner.scan_chunks(&chunks, after_text.as_deref(), encoding, self.options)?;
            *new_file_offset += run.encoded_len();
            let resumed = run.region.after_line();
            let next = later.get(joined);
            if stretch_scanner.classifier == old {
                return Ok((resumed, joined, replaced_len, encoded_len));
            }
            let last = next.map_or(line_count, |next| next.region.first_line() - 1);
            let (old_after, joined_next) = self.scan_until_agreed(
                resumed,
                last,
                *new_file_offset,
                old.clone(),
                next,
                run,
                stretch_scanner,
            )?;
            let Some((next, next_surround, next_chunks)) = joined_next else {
                return Ok((old_after, joined, replaced_len, encoded_len));
            };
            chunks = next_chunks;
            let gap = next
                .region
                .byte_start()
                .saturating_distance_from(run.region.byte_end());
            *new_file_offset += gap;
            after_text = next_surround.next;
            old = next_surround.old_end;
            replaced_len += next.region.replaced_byte_len();
            encoded_len += next.encoded_len();
            run = next;
            joined += 1;
        }
    }

    /// Classifies the old lines from `from` through `last` until they agree with the old
    /// file, scanning those that do not as they are read. When they never agree and a later
    /// run follows, prepares that run to join this stretch.
    #[expect(
        clippy::too_many_arguments,
        reason = "agreeing with the old file needs the range, the classifiers, and the next run"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "delimiting and scanning share one read of each disagreeing stretch"
    )]
    fn scan_until_agreed<'b, M: Format>(
        &self,
        from: u32,
        last: u32,
        new_file_offset: ByteOffset,
        old: M,
        next: Option<&'b ReplacedRun<'b>>,
        run: &ReplacedRun<'_>,
        stretch_scanner: &mut StretchScanner<'_, M>,
    ) -> Result<(u32, Option<JoinedNext<'b, M>>), Error> {
        let layout = self.old.layout();
        let last = last.min(layout.line_count());
        let Some(old_start) = layout.line_start(from) else {
            return Ok((from, None));
        };
        let mut probe_new = stretch_scanner.classifier.clone();
        let mut probe_old = old;
        let mut first = from;
        let mut batch = AGREE_FIRST_BATCH_LINES;
        while first <= last {
            let batch_last = first.saturating_add(batch - 1).min(last);
            let Some(range) = LineNumber::new(first)
                .zip(LineNumber::new(batch_last))
                .and_then(|(start, end)| LineRange::new(start, end))
            else {
                break;
            };
            for location in layout.locations(range) {
                let mut agreed = None;
                let mut scan_last = None;
                let mut placed = None;
                self.old
                    .with_decoding_chunk(location.line_range(), |chunk| {
                        let Some(text) = location.text_in(&chunk.text()) else {
                            panic!("lines are not in the chunk read to decode them");
                        };
                        for (line, with_ending) in (location.line_range().start().as_u32()..)
                            .zip(text.split_inclusive('\n'))
                        {
                            if probe_new == probe_old {
                                agreed =
                                    Some((line, LineTerminator::strip(with_ending).to_owned()));
                                break;
                            }
                            let stripped = LineTerminator::strip(with_ending);
                            let _ = probe_new.classify(stripped);
                            let _ = probe_old.classify(stripped);
                            scan_last = Some(line);
                        }
                        if let Some(scan_last) = scan_last {
                            let last_end = layout.line_end(scan_last).unwrap_or_else(|| {
                                panic!("a rescanned line has no end in the old layout")
                            });
                            let delta = location
                                .byte_range()
                                .start()
                                .saturating_distance_from(old_start);
                            let offset = new_file_offset + delta;
                            placed = chunk.relocated_through(last_end, offset);
                        }
                        Ok(())
                    })?;
                if let Some(scan_last) = scan_last {
                    let owned_next = if let Some((_, text)) = &agreed {
                        Some(text.clone())
                    } else {
                        scan_last
                            .checked_add(1)
                            .and_then(LineNumber::new)
                            .map(|line| self.old.find_text(line))
                            .transpose()?
                            .flatten()
                    };
                    if let Some(placed) = placed {
                        stretch_scanner.scan_chunks(
                            std::slice::from_ref(&placed),
                            owned_next.as_deref(),
                            layout.encoding,
                            self.options,
                        )?;
                    } else {
                        let scan_range = LineNumber::new(location.line_range().start().as_u32())
                            .zip(LineNumber::new(scan_last))
                            .and_then(|(start, end)| LineRange::new(start, end))
                            .unwrap_or_else(|| panic!("a disagreeing stretch has no line range"));
                        for scan_location in layout.locations(scan_range) {
                            self.scan_old_location(
                                &scan_location,
                                old_start,
                                new_file_offset,
                                owned_next.as_deref(),
                                stretch_scanner,
                            )?;
                        }
                    }
                }
                if let Some((agreed_line, _)) = agreed {
                    return Ok((agreed_line, None));
                }
            }
            first = batch_last + 1;
            batch = batch.saturating_mul(2);
        }
        match next {
            None => {
                let old_after = layout.line_count() + 1;
                Ok((old_after, None))
            }
            Some(next) => {
                let JoinedRun {
                    chunks: next_chunks,
                    surround: next_surround,
                    first_text: next_first,
                } = self.prepare_joined_run(run, next, new_file_offset, probe_old)?;
                let _ = next_first;
                Ok((
                    next.region.first_line(),
                    Some((next, next_surround, next_chunks)),
                ))
            }
        }
    }

    /// Prepares the chunks, surrounding context, and first-line lookahead for the next run
    /// joined into the current stretch when rescanning did not converge before it.
    fn prepare_joined_run<'b, M: Format>(
        &self,
        previous: &ReplacedRun<'_>,
        next: &'b ReplacedRun<'b>,
        new_file_offset: ByteOffset,
        old_before_next: M,
    ) -> Result<JoinedRun<'b, M>, Error> {
        let layout = self.old.layout();
        let next_from = ClassifierBefore {
            line: next.region.first_line(),
            classifier: old_before_next,
        };
        let next_surround = self.read_splice_context(&next.region, next_from)?;
        let gap = next
            .region
            .byte_start()
            .saturating_distance_from(previous.region.byte_end());
        let chunks = Chunk::cut(
            &next.encoded_lines,
            new_file_offset + gap,
            layout.encoding,
            self.old.read_decoding_state(next.region.first_line())?,
        );
        let next_first = chunks
            .first()
            .map_or(next_surround.next.as_deref(), Self::first_line_text)
            .map(str::to_owned);
        Ok(JoinedRun {
            chunks,
            surround: next_surround,
            first_text: next_first,
        })
    }

    /// The scans of the whole new file in order, from `start` at its first line: the old lines
    /// before the first of `runs`, read back, then its new lines, then the old lines up to the
    /// next run, and so on, through the old lines after the last run.
    fn scan_whole<M: Format>(
        &self,
        runs: &[ReplacedRun<'_>],
        start: M,
        scratch: &mut ScanScratch,
    ) -> Result<SplicedStretch<M>, Error> {
        let layout = self.old.layout();
        let encoding = layout.encoding;
        let line_count = layout.line_count();
        let mut stretch_scanner = StretchScanner {
            states: Vec::new(),
            classifier: start,
            decoding: DecodingState::INITIAL,
            scratch,
        };
        let mut old_line = 1;
        let mut old_start = layout.line_start(1).unwrap_or(ByteOffset::ZERO);
        let mut new_file_offset = old_start;
        let mut replaced_len = 0;
        let mut encoded_len = 0;
        for run in runs {
            let after_text = match LineNumber::new(run.region.after_line()) {
                Some(after) if run.region.after_line() <= line_count => {
                    self.old.find_text(after)?
                }
                _ => None,
            };
            let kept = run.region.byte_start().saturating_distance_from(old_start);
            let run_new_file_offset = new_file_offset + kept;
            let new_chunks = Chunk::cut(
                &run.encoded_lines,
                run_new_file_offset,
                encoding,
                self.old.read_decoding_state(run.region.first_line())?,
            );
            let first_new = new_chunks
                .first()
                .map_or(after_text.as_deref(), Self::first_line_text);
            self.scan_old_lines(
                old_line..run.region.first_line(),
                new_file_offset,
                first_new,
                &mut stretch_scanner,
            )?;
            stretch_scanner.scan_chunks(
                &new_chunks,
                after_text.as_deref(),
                encoding,
                self.options,
            )?;
            new_file_offset = run_new_file_offset + run.encoded_len();
            old_start = run.region.byte_end();
            old_line = run.region.after_line();
            replaced_len += run.region.replaced_byte_len();
            encoded_len += run.encoded_len();
        }
        let after_line = line_count + 1;
        self.scan_old_lines(
            old_line..after_line,
            new_file_offset,
            None,
            &mut stretch_scanner,
        )?;
        Ok(SplicedStretch {
            first_line: 1,
            after_line,
            replaced_len,
            encoded_len,
            states: stretch_scanner.states,
            classifier: stretch_scanner.classifier,
        })
    }

    /// The text of the first line of `chunk`, without its newline.
    fn first_line_text<'c>(chunk: &'c Chunk<'_>) -> Option<&'c str> {
        chunk
            .text()
            .as_str()
            .split_inclusive('\n')
            .next()
            .map(LineTerminator::strip)
    }

    /// The classifiers around `replaced`, the lines of `layout` a splice replaces, and the
    /// texts it needs there, from the old lines read back and classified in order: from just
    /// after the nearest line before the line before them that leaves the classifier as a
    /// blank line does, or, when no line from `from` on does, from the line of `from` with
    /// its classifier, through the line after them.
    fn read_splice_context<M: Format>(
        &self,
        replaced: &SpliceRegion,
        from: ClassifierBefore<M>,
    ) -> Result<SpliceSurround<M>, Error> {
        let layout = self.old.layout();
        let first_line = replaced.first_line();
        let after_line = replaced.after_line();
        let index = layout.line_index();
        let reset = index.last_reset_line(from.line, first_line.saturating_sub(1), M::is_reset_by);
        let mut classifier = if reset.is_some() {
            M::state_after_blank()
        } else {
            from.classifier
        };
        let mut previous = None;
        let context_start = reset.map_or(from.line, |line| line + 1);
        if first_line > context_start {
            self.old.visit(
                context_start,
                first_line.saturating_sub(1).min(layout.line_count()),
                |line, text| {
                    if line + 1 == first_line {
                        previous = Some((classifier.clone(), text.to_owned()));
                    }
                    let _ = classifier.classify(text);
                    ControlFlow::Continue(())
                },
            )?;
        }
        let start = classifier.clone();
        let mut old_end = start.clone();
        let reset_inside = index.last_reset_line(first_line, after_line, M::is_reset_by);
        let classify_from = reset_inside.map_or(first_line, |line| line + 1);
        if reset_inside.is_some() {
            old_end = M::state_after_blank();
        }
        if classify_from < after_line {
            self.old.visit(
                classify_from,
                after_line.saturating_sub(1).min(layout.line_count()),
                |_, text| {
                    let _ = old_end.classify(text);
                    ControlFlow::Continue(())
                },
            )?;
        }
        let next = match LineNumber::new(after_line) {
            Some(line) if after_line <= layout.line_count() => self.old.find_text(line)?,
            _ => None,
        };
        Ok(SpliceSurround {
            previous,
            start,
            old_end,
            next,
        })
    }

    /// Scans the old lines `lines` of `layout` as the next parts of `stretch_scanner`, read
    /// back as the chunks of the scan hold them, checked against the line hashes of the scan,
    /// and placed so that the first starts at `new_file_offset` in the new file; `next_line`
    /// is the text of the line after them in the new file.
    fn scan_old_lines<M: Format>(
        &self,
        lines: Range<u32>,
        new_file_offset: ByteOffset,
        next_line: Option<&str>,
        stretch_scanner: &mut StretchScanner<'_, M>,
    ) -> Result<(), Error> {
        let layout = self.old.layout();
        let (Some(first), Some(last)) = (
            LineNumber::new(lines.start),
            lines.end.checked_sub(1).and_then(LineNumber::new),
        ) else {
            return Ok(());
        };
        let Some(range) = LineRange::new(first, last) else {
            return Ok(());
        };
        let Some(old_start) = layout.line_start(lines.start) else {
            return Ok(());
        };
        let locations = layout.locations(range);
        for (index, location) in locations.iter().enumerate() {
            let after = match locations.get(index + 1) {
                Some(next) => self.old.find_text(next.line_range().start())?,
                None => next_line.map(str::to_owned),
            };
            self.scan_old_location(
                location,
                old_start,
                new_file_offset,
                after.as_deref(),
                stretch_scanner,
            )?;
        }
        Ok(())
    }

    /// Scans one location of old lines, reusing the decoding chunk already read for them.
    fn scan_old_location<M: Format>(
        &self,
        location: &ReadLocation,
        old_start: ByteOffset,
        new_file_offset: ByteOffset,
        next_line: Option<&str>,
        stretch_scanner: &mut StretchScanner<'_, M>,
    ) -> Result<(), Error> {
        let layout = self.old.layout();
        let encoding = layout.encoding;
        let delta = location
            .byte_range()
            .start()
            .saturating_distance_from(old_start);
        let offset = new_file_offset + delta;
        self.old
            .with_decoding_chunk(location.line_range(), |chunk| {
                if chunk.byte_range().start() == location.byte_range().start()
                    && chunk.byte_range().end() >= location.byte_range().end()
                    && let Some(placed) =
                        chunk.relocated_through(location.byte_range().end(), offset)
                {
                    return stretch_scanner.scan_chunks(
                        std::slice::from_ref(&placed),
                        next_line,
                        encoding,
                        self.options,
                    );
                }
                let own = location.byte_range();
                let chunk_start = chunk.byte_range().start();
                let bytes = own
                    .start()
                    .offset_from(chunk_start)
                    .zip(own.end().offset_from(chunk_start))
                    .and_then(|(from, to)| chunk.as_bytes().get(from..to))
                    .unwrap_or_else(|| {
                        panic!("a line's bytes are not in the chunk that holds them")
                    });
                let chunks = Chunk::cut(bytes, offset, encoding, stretch_scanner.decoding);
                stretch_scanner.scan_chunks(&chunks, next_line, encoding, self.options)
            })
    }

    /// The scan of old line `line` of `layout`, the line before the lines a splice puts in,
    /// from `previous`, the classifier before it and its text, when the first line put in,
    /// `first_text`, now gives it another kind than it had: either corrects it, as a setext
    /// underline does, or no longer corrects it as the line it replaced did. `None` when its
    /// kind stays. The scan notes in `scratch`.
    fn rescan_previous<M: Format>(
        &self,
        line: u32,
        previous: &(M, String),
        first_text: Option<&str>,
        scratch: &mut ScanScratch,
    ) -> Result<Option<ChunkScanState<M>>, Error> {
        let layout = self.old.layout();
        let (classifier, text) = previous;
        let mut probe = classifier.clone();
        let own = probe.classify(text).current();
        let now = first_text
            .and_then(|first| probe.classify(first).previous_revision())
            .unwrap_or(own);
        let Some(number) = LineNumber::new(line) else {
            return Ok(None);
        };
        let same_level = now.kind() != LineKind::Heading
            || !self.options.plan.contains(ScanPlan::HEADINGS)
            || layout.headings.heading_at(number).map(Heading::level) == now.heading_level();
        if now.kind() == layout.line_index().line_kind(number) && same_level {
            return Ok(None);
        }
        let Some(range) = LineRange::new(number, number) else {
            return Ok(None);
        };
        let Some(location) = layout.locations(range).into_iter().next() else {
            return Ok(None);
        };
        let decoding = self.old.read_decoding_state(line)?;
        self.old
            .with_decoding_chunk(location.line_range(), |chunk| {
                if chunk.byte_range().start() == location.byte_range().start()
                    && chunk.byte_range().end() >= location.byte_range().end()
                    && let Some(placed) = chunk.relocated_through(
                        location.byte_range().end(),
                        location.byte_range().start(),
                    )
                {
                    return ChunkScanState::scan_splice(
                        &placed,
                        classifier,
                        first_text,
                        decoding,
                        layout.encoding,
                        self.options,
                        scratch,
                    )
                    .map(Some);
                }
                let own = location.byte_range();
                let chunk_start = chunk.byte_range().start();
                let bytes = own
                    .start()
                    .offset_from(chunk_start)
                    .zip(own.end().offset_from(chunk_start))
                    .and_then(|(from, to)| chunk.as_bytes().get(from..to))
                    .unwrap_or_else(|| {
                        panic!("a line's bytes are not in the chunk that holds them")
                    });
                let chunks = Chunk::cut(bytes, own.start(), layout.encoding, decoding);
                let [cut] = chunks.as_slice() else {
                    panic!("the line before a splice did not cut as one chunk");
                };
                ChunkScanState::scan_splice(
                    cut,
                    classifier,
                    first_text,
                    decoding,
                    layout.encoding,
                    self.options,
                    scratch,
                )
                .map(Some)
            })
    }

    /// Cuts the blocks of a plain-text file's one body again from the spliced layout, reading
    /// kept old lines back and taking inserted lines from `runs`.
    fn recut_root_blocks(
        &self,
        spliced: &Layout,
        runs: &[ReplacedRun<'_>],
    ) -> Result<BodyBlocks, Error> {
        let mut cutter = BodyBlockCutter::new(FileFormat::Plain, BlockNameMode::Extract);
        let line_count = spliced.line_count();
        cutter.start(
            TopicScoringMode::Measure,
            line_count as usize,
            spliced.file_end().as_u64(),
        );
        let old = self.old.layout();
        let mut old_line = 1u32;
        let mut new_line = 1u32;
        for run in runs {
            let kept = old_line..run.region.first_line();
            new_line = self.push_kept_body_lines(spliced, kept, new_line, &mut cutter)?;
            let decoded = old.encoding().decode(&run.encoded_lines);
            for with_ending in decoded.split_inclusive('\n') {
                Self::push_new_body_line(spliced, new_line, with_ending, &mut cutter);
                new_line += 1;
            }
            old_line = run.region.after_line();
        }
        let after_line = old.line_count() + 1;
        let kept = old_line..after_line;
        self.push_kept_body_lines(spliced, kept, new_line, &mut cutter)?;
        let _ = cutter.finish();
        Ok(cutter.take_blocks())
    }

    /// Hands the old lines `kept`, now from line `new_line` of `spliced` on, to `cutter`, read
    /// back a chunk of the old layout at a time. The line of `spliced` after them.
    fn push_kept_body_lines(
        &self,
        spliced: &Layout,
        kept: Range<u32>,
        new_line: u32,
        cutter: &mut BodyBlockCutter,
    ) -> Result<u32, Error> {
        if kept.is_empty() {
            return Ok(new_line);
        }
        let mut next_line = new_line;
        self.old.visit(kept.start, kept.end - 1, |_, text| {
            Self::push_new_body_line(spliced, next_line, text, cutter);
            next_line += 1;
            ControlFlow::Continue(())
        })?;
        assert_eq!(
            next_line - new_line,
            kept.end - kept.start,
            "kept lines read back are not as many as the layout has"
        );
        Ok(next_line)
    }

    /// Hands line `new_line` of `spliced`, with `text`, to `cutter`.
    fn push_new_body_line(
        spliced: &Layout,
        new_line: u32,
        text: &str,
        cutter: &mut BodyBlockCutter,
    ) {
        let number = LineNumber::new(new_line)
            .unwrap_or_else(|| panic!("a spliced body line number does not fit the file"));
        let start = spliced.line_start(new_line).unwrap_or(ByteOffset::ZERO);
        let end = spliced.line_end(new_line).unwrap_or(start);
        let bytes = ByteRange::new(start, end)
            .unwrap_or_else(|| panic!("a spliced body line has no bytes in the file"));
        cutter.push(&BodyLine {
            number,
            bytes,
            kind: spliced.line_index().line_kind(number),
            text: LineTerminator::strip(text),
        });
    }
}

/// Old lines a splice replaces with the new lines put in their place, in the old layout: one
/// replacement, or several with no old line between one and the next, joined.
#[derive(Debug, Clone)]
struct ReplacedRun<'b> {
    /// The old lines replaced and their bytes in the old file.
    region: SpliceRegion,
    /// The new lines in the file's encoding, borrowed unless several replacements are joined.
    encoded_lines: Cow<'b, [u8]>,
}

impl<'b> ReplacedRun<'b> {
    /// The runs of `replacements`, already checked to be in line order and none sharing a
    /// line, in `layout`.
    #[track_caller]
    fn join(layout: &Layout, replacements: &[LineReplacement<'b>]) -> Vec<Self> {
        let mut runs: Vec<Self> = Vec::with_capacity(replacements.len());
        for replacement in replacements {
            let region = layout
                .splice_region(replacement.lines)
                .unwrap_or_else(|| panic!("a replacement names lines the layout does not hold"));
            match runs.last_mut() {
                Some(run) if run.region.after_line() == region.first_line() => {
                    run.region = SpliceRegion::new(
                        run.region.first_line(),
                        region.after_line(),
                        run.region.byte_start(),
                        region.byte_end(),
                    )
                    .unwrap_or_else(|| panic!("joined replacements do not make a forward region"));
                    run.encoded_lines
                        .to_mut()
                        .extend_from_slice(replacement.encoded_lines);
                }
                Some(run) if run.region.after_line() >= region.first_line() => {
                    panic!("replacements are out of line order or share a line");
                }
                _ => {
                    runs.push(Self {
                        region,
                        encoded_lines: Cow::Borrowed(replacement.encoded_lines),
                    });
                }
            }
        }
        runs
    }

    /// How many bytes the new lines take.
    fn encoded_len(&self) -> u64 {
        self.encoded_lines.len() as u64
    }
}

/// The classifier before an old line, as the new file has it too.
#[derive(Debug, Clone)]
struct ClassifierBefore<M> {
    /// The old line.
    line: u32,
    /// The classifier before it.
    classifier: M,
}

/// The next run joined into a stretch, with its surrounding context and scanned chunks.
type JoinedNext<'b, M> = (&'b ReplacedRun<'b>, SpliceSurround<M>, Vec<Chunk<'b>>);

/// The chunks, surrounding context, and first-line lookahead of the next run joined into an
/// active splice stretch.
struct JoinedRun<'b, M: Format> {
    chunks: Vec<Chunk<'b>>,
    surround: SpliceSurround<M>,
    first_text: Option<String>,
}

/// What a splice reads of the old file around the lines it replaces: the classifiers before
/// and after them, the line before them, and the line after them.
#[derive(Debug, Clone)]
struct SpliceSurround<M> {
    /// The classifier before the line before the replaced lines, and that line's text;
    /// `None` when they start the file or the read started at them.
    previous: Option<(M, String)>,
    /// The classifier before the replaced lines.
    start: M,
    /// The classifier after the replaced lines in the old file.
    old_end: M,
    /// The text of the line after the replaced lines; `None` when they end the file.
    next: Option<String>,
}

/// The scan of one stretch: the scans so far, the classifier and decoding state the next
/// part starts in, and the scratch the scans note in.
struct StretchScanner<'s, M: Format> {
    /// The scans, in order.
    states: Vec<ChunkScanState<M>>,
    /// The classifier the next part starts in.
    classifier: M,
    /// The state of ISO-2022-JP decoding at the next part's start.
    decoding: DecodingState,
    /// The scratch the scans note in.
    scratch: &'s mut ScanScratch,
}

impl<M: Format> StretchScanner<'_, M> {
    /// Scans `chunks`, the next parts, in order, the last with `next_line` after it when it
    /// reads nothing on past its own lines, and goes on from where each ends.
    fn scan_chunks(
        &mut self,
        chunks: &[Chunk<'_>],
        next_line: Option<&str>,
        encoding: FileEncoding,
        options: LayoutOptions,
    ) -> Result<(), Error> {
        for (index, chunk) in chunks.iter().enumerate() {
            let next = if index + 1 == chunks.len() {
                next_line
            } else {
                None
            };
            let state = ChunkScanState::scan_splice(
                chunk,
                &self.classifier,
                next,
                self.decoding,
                encoding,
                options,
                self.scratch,
            )?;
            self.classifier = state.end_classifier().clone();
            self.decoding = state.end_decoding_state();
            self.states.push(state);
        }
        Ok(())
    }
}

/// What a splice scanned for one stretch of the new file, to put in place of the old lines
/// from `first_line` up to `after_line`, not included: the scans of the new lines of the runs
/// in it and of the old lines around and between them that classify again.
struct SplicedStretch<M: Format> {
    /// The first old line it stands for.
    first_line: u32,
    /// The first old line after it.
    after_line: u32,
    /// The bytes of the old file the runs in it replace, added up.
    replaced_len: u64,
    /// The bytes of their new lines, added up.
    encoded_len: u64,
    /// The scans, in order.
    states: Vec<ChunkScanState<M>>,
    /// The classifier after the last scan.
    classifier: M,
}

impl<M: Format> SplicedStretch<M> {
    /// Converts this scanned stretch into a [`LayoutSplice`] against `layout`, skipping
    /// temporary heading-table finalization since [`Layout::splice_many`] builds the final
    /// heading table once.
    fn into_splice(self, layout: &Layout, options: LayoutOptions) -> LayoutSplice {
        let mut inserted = Layout::empty(
            *layout.encoding(),
            options,
            LayoutCoverage::WholeFile,
            self.states.len(),
        );
        let mut headings = HeadingTableBuilder::with_capacity(
            self.states.iter().map(ChunkScanState::heading_count).sum(),
        );
        for state in self.states {
            state.merge(&mut inserted, &mut headings);
        }
        let replaced = layout
            .region_between(self.first_line, self.after_line)
            .unwrap_or_else(|| panic!("a scanned stretch does not name a forward region"));
        let inserted_byte_len = replaced.replaced_byte_len() - self.replaced_len + self.encoded_len;
        LayoutSplice {
            replaced,
            inserted,
            inserted_byte_len,
            headings: headings.into_headings(),
        }
    }
}

/// The lines a splice replaces in the old file. Old lines and offsets before the region stay;
/// those after it move by the change in size. `first_line` is never after `after_line`.
#[derive(Debug, Clone, Copy)]
pub struct SpliceRegion {
    first_line: u32,
    after_line: u32,
    bytes: ByteRange,
}

impl SpliceRegion {
    /// The region of the old lines from `first_line` up to `after_line`, not included, which
    /// take the bytes from `byte_start` up to `byte_end` in the old file. `None` when the
    /// lines or the bytes run backwards, or when `first_line` is 0.
    #[must_use]
    pub fn new(
        first_line: u32,
        after_line: u32,
        byte_start: ByteOffset,
        byte_end: ByteOffset,
    ) -> Option<Self> {
        if first_line == 0 || first_line > after_line {
            return None;
        }
        let bytes = ByteRange::new(byte_start, byte_end)?;
        Some(Self {
            first_line,
            after_line,
            bytes,
        })
    }

    #[must_use]
    pub fn first_line(&self) -> u32 {
        self.first_line
    }

    #[must_use]
    pub fn after_line(&self) -> u32 {
        self.after_line
    }

    #[must_use]
    pub fn byte_start(&self) -> ByteOffset {
        self.bytes.start()
    }

    #[must_use]
    pub fn byte_end(&self) -> ByteOffset {
        self.bytes.end()
    }

    #[must_use]
    pub fn replaced_byte_len(&self) -> u64 {
        self.bytes.len()
    }
}

/// One stretch a splice puts into the old layout: the old lines it stands for, the layout
/// scanned for the new lines and the old lines around them that classify again, the headings
/// of that scan, and how many bytes those new lines take.
#[derive(Debug)]
struct LayoutSplice {
    replaced: SpliceRegion,
    inserted: Layout,
    inserted_byte_len: u64,
    headings: Vec<Heading>,
}

/// How many lines of a range end with LF alone and how many with CRLF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineEndingCounts {
    /// The lines that end with LF alone.
    lf: u64,
    /// The lines that end with CRLF.
    crlf: u64,
}

/// Where a splice stands in the old file and in the new one, as it walks the stretches.
#[derive(Debug, Clone, Copy)]
struct SpliceWalk {
    /// The first old line not yet placed.
    old_line: u32,
    /// Where that line starts in the old file.
    old_offset: ByteOffset,
    /// How many lines of the new file have been placed.
    new_lines_before: u32,
    /// Where the next placed line starts in the new file.
    new_offset: ByteOffset,
}

impl SpliceWalk {
    /// The walk at the start of both files.
    fn start() -> Self {
        Self {
            old_line: 1,
            old_offset: ByteOffset::ZERO,
            new_lines_before: 0,
            new_offset: ByteOffset::ZERO,
        }
    }

    /// Maps an old-file offset at or after `self.old_offset` into the new file.
    fn map_offset(self, old: ByteOffset) -> ByteOffset {
        self.new_offset + old.saturating_distance_from(self.old_offset)
    }

    /// Goes on past `region`, whose scanned lines take `inserted_line_count` lines and
    /// `inserted_byte_len` bytes.
    fn advance(&mut self, region: SpliceRegion, inserted_line_count: u32, inserted_byte_len: u64) {
        let kept_lines = region.first_line().saturating_sub(self.old_line);
        self.new_lines_before += kept_lines + inserted_line_count;
        self.new_offset = self.map_offset(region.byte_start()) + inserted_byte_len;
        self.old_line = region.after_line();
        self.old_offset = region.byte_end();
    }
}

impl Layout {
    /// The parts of a plan a splice carries over, each just as a scan of the new file would
    /// build it. The blocks of a plain-text file are cut again and put in on their own, and
    /// the checksums come only once the new file is written.
    const SPLICED_PLAN: ScanPlan = ScanPlan::NORMALIZED_HEADINGS
        .union(ScanPlan::MALFORMED_LINES)
        .union(ScanPlan::PREFIX_HASHES)
        .union(ScanPlan::OUTPUT_BYTES);

    /// How many of the lines from `first` up to `after`, not included, end with LF alone and
    /// how many with CRLF.
    fn line_ending_counts(&self, first: u32, after: u32) -> LineEndingCounts {
        let line_count = self.line_count();
        let first = first.max(1);
        let after = after.min(line_count + 1);
        if first >= after {
            return LineEndingCounts { lf: 0, crlf: 0 };
        }
        let crlf = self.crlf_count_in(first, after - 1);
        let unended = u64::from(after > line_count && !self.ends_with_newline);
        LineEndingCounts {
            lf: u64::from(after - first) - crlf - unended,
            crlf,
        }
    }

    /// The region of `lines` that a splice replaces. `None` when any of those lines is past
    /// the file.
    fn splice_region(&self, lines: LineRange) -> Option<SpliceRegion> {
        let count = self.line_count();
        if lines.start().as_u32() > count || lines.end().as_u32() > count {
            return None;
        }
        self.region_between(lines.start().as_u32(), lines.end().as_u32() + 1)
    }

    /// The region of the lines from `first_line` up to `after_line`, not included, which are
    /// in the file or just past it. `None` when the lines run backwards or past the file.
    fn region_between(&self, first_line: u32, after_line: u32) -> Option<SpliceRegion> {
        if first_line == 0 || after_line < first_line || after_line > self.line_count() + 1 {
            return None;
        }
        let start = self
            .line_start(first_line)
            .unwrap_or_else(|| self.file_end());
        let end = (after_line > first_line)
            .then(|| self.line_end(after_line - 1))
            .flatten()
            .unwrap_or(start);
        SpliceRegion::new(first_line, after_line, start, end)
    }

    /// The layout of the new file: this one with all disjoint, ascending stretches replaced
    /// in one conversion. Line tables are shared, not copied; headings, line-note lists,
    /// chunks, file hash, and section boundaries are each assembled once from the same walk
    /// of the stretches.
    ///
    /// # Panics
    ///
    /// Panics when the layout does not cover the file, lacks prefix hashes, has an unexpected
    /// NUL, or `splices` are invalid.
    #[track_caller]
    fn splice_many(&self, splices: &[LayoutSplice]) -> Layout {
        assert!(
            self.covers_whole_file(),
            "a splice needs a layout that covers the file"
        );
        self.require_prefix_hashes();
        assert!(
            !self.has_unexpected_nul(),
            "a file with a NUL past its first bytes is not spliced"
        );
        Self::check_splices(self.line_count(), splices);
        let mut lf_count = self.lf_count;
        let mut crlf_count = self.crlf_count;
        for splice in splices {
            let removed =
                self.line_ending_counts(splice.replaced.first_line(), splice.replaced.after_line());
            lf_count = lf_count
                .checked_sub(removed.lf)
                .and_then(|count| count.checked_add(splice.inserted.lf_count))
                .unwrap_or_else(|| panic!("line endings do not fit the spliced file"));
            crlf_count = crlf_count
                .checked_sub(removed.crlf)
                .and_then(|count| count.checked_add(splice.inserted.crlf_count))
                .unwrap_or_else(|| panic!("line endings do not fit the spliced file"));
        }
        let (bom_len, has_unclosed_opener) = match splices.first() {
            Some(first) if first.replaced.first_line() == 1 => {
                (first.inserted.bom_len, first.inserted.has_unclosed_opener)
            }
            _ => (self.bom_len, self.has_unclosed_opener),
        };
        let ends_with_newline = match splices.last() {
            Some(last) if last.replaced.after_line() > self.line_count() => {
                last.inserted.line_count() == 0 || last.inserted.ends_with_newline
            }
            _ => self.ends_with_newline,
        };
        let chunks = self.spliced_chunks_many(splices);
        let file_hash = chunks.last().map_or(RollingHash::EMPTY, |chunk| {
            chunk.file_prefix_hash(chunk.last_line())
        });
        let headings = self.spliced_headings_many(splices);
        let non_initial_lines =
            Self::splice_line_list_many(&self.non_initial_lines, splices, |layout| {
                &layout.non_initial_lines
            });
        let malformed_lines =
            Self::splice_line_list_many(&self.malformed_lines, splices, |layout| {
                &layout.malformed_lines
            });
        let unexpected_nul_line_anchor = Self::spliced_nul_anchor_many(splices);
        Layout {
            encoding: self.encoding,
            format: self.format,
            plan: self.plan & Self::SPLICED_PLAN,
            coverage: LayoutCoverage::WholeFile,
            bom_len,
            has_unclosed_opener,
            lf_count,
            crlf_count,
            ends_with_newline,
            file_hash,
            checksums: Vec::new(),
            headings,
            root_blocks: None,
            non_initial_lines,
            malformed_lines,
            unexpected_nul_line_anchor,
            chunks,
        }
    }

    /// Panics when `splices` are not disjoint, not in line order, or name lines past the file.
    #[track_caller]
    fn check_splices(line_count: u32, splices: &[LayoutSplice]) {
        let mut previous_after = 1u32;
        for splice in splices {
            let region = splice.replaced;
            assert!(
                !(region.first_line() < previous_after
                    || region.after_line() > line_count + 1
                    || region.first_line() == 0),
                "spliced stretches are out of order, share a line, or pass the file"
            );
            previous_after = region.after_line();
        }
    }

    /// Chunk tables of the new file, walking `splices` once and joining prefix hashes as
    /// each part is placed.
    fn spliced_chunks_many(&self, splices: &[LayoutSplice]) -> Vec<ChunkLines> {
        let extra_chunks: usize = splices
            .iter()
            .map(|splice| splice.inserted.chunks.len())
            .sum();
        // Each splice may cut one old chunk in two.
        let mut chunks = Vec::with_capacity(self.chunks.len() + extra_chunks + splices.len());
        let mut walk = SpliceWalk::start();
        let mut file_hash = RollingHash::EMPTY;
        for splice in splices {
            let region = splice.replaced;
            if region.first_line() > walk.old_line {
                self.push_kept_chunks(&mut chunks, walk, region.first_line() - 1, &mut file_hash);
            }
            let kept_lines = region.first_line().saturating_sub(walk.old_line);
            let stretch_new_lines_before = walk.new_lines_before + kept_lines;
            let stretch_new_byte_start = walk.map_offset(region.byte_start());
            for chunk in &splice.inserted.chunks {
                let line_start = stretch_new_lines_before + (chunk.first_line() - 1);
                let delta = chunk
                    .byte_start()
                    .saturating_distance_from(region.byte_start());
                let byte_start = stretch_new_byte_start + delta;
                let placed = chunk.clone().shifted(line_start, byte_start, file_hash);
                file_hash = placed.file_prefix_hash(placed.last_line());
                chunks.push(placed);
            }
            walk.advance(
                region,
                splice.inserted.line_count(),
                splice.inserted_byte_len,
            );
        }
        if walk.old_line <= self.line_count() {
            self.push_kept_chunks(&mut chunks, walk, self.line_count(), &mut file_hash);
        }
        chunks
    }

    /// Places the kept old lines from `walk.old_line` through `last` into `chunks`.
    fn push_kept_chunks(
        &self,
        chunks: &mut Vec<ChunkLines>,
        walk: SpliceWalk,
        last: u32,
        file_hash: &mut RollingHash,
    ) {
        if walk.old_line > last {
            return;
        }
        for chunk in ChunkLines::overlapping(&self.chunks, walk.old_line, last) {
            let first = walk.old_line.max(chunk.first_line());
            let line_start = walk.new_lines_before + (first - walk.old_line);
            let byte_start = walk.map_offset(chunk.line_start(first));
            if let Some(placed) = chunk.part_moved(first, last, line_start, byte_start, *file_hash)
            {
                *file_hash = placed.file_prefix_hash(placed.last_line());
                chunks.push(placed);
            }
        }
    }

    /// Headings of the new file, walking `splices` once.
    fn spliced_headings_many(&self, splices: &[LayoutSplice]) -> HeadingTable {
        let old = self.headings.as_slice();
        let extra: usize = splices.iter().map(|splice| splice.headings.len()).sum();
        let mut headings = HeadingTableBuilder::with_capacity(old.len() + extra);
        let mut cursor = 0usize;
        let mut walk = SpliceWalk::start();
        for splice in splices {
            let region = splice.replaced;
            while let Some(heading) = old.get(cursor) {
                let line = heading.line_number().as_u32();
                if line >= region.first_line() {
                    break;
                }
                let new_line = walk.new_lines_before + (line - walk.old_line) + 1;
                let new_offset = walk.map_offset(heading.offset());
                if let Some(shifted) = heading.to_position(new_line, new_offset) {
                    headings.push(shifted);
                }
                cursor += 1;
            }
            while old
                .get(cursor)
                .is_some_and(|heading| heading.line_number().as_u32() < region.after_line())
            {
                cursor += 1;
            }
            let kept_lines = region.first_line().saturating_sub(walk.old_line);
            let stretch_new_lines_before = walk.new_lines_before + kept_lines;
            let stretch_new_byte_start = walk.map_offset(region.byte_start());
            for heading in &splice.headings {
                let new_line = stretch_new_lines_before + heading.line_number().as_u32();
                let delta = heading
                    .offset()
                    .saturating_distance_from(region.byte_start());
                let new_offset = stretch_new_byte_start + delta;
                if let Some(shifted) = heading.to_position(new_line, new_offset) {
                    headings.push(shifted);
                }
            }
            walk.advance(
                region,
                splice.inserted.line_count(),
                splice.inserted_byte_len,
            );
        }
        for heading in old.get(cursor..).unwrap_or_default() {
            let line = heading.line_number().as_u32();
            let new_line = walk.new_lines_before + (line - walk.old_line) + 1;
            let new_offset = walk.map_offset(heading.offset());
            if let Some(shifted) = heading.to_position(new_line, new_offset) {
                headings.push(shifted);
            }
        }
        headings.finish()
    }

    /// Sorted line-number lists of the new file, walking `splices` once.
    #[track_caller]
    fn splice_line_list_many(
        old: &[LineNumber],
        splices: &[LayoutSplice],
        select: impl Fn(&Layout) -> &[LineNumber],
    ) -> Vec<LineNumber> {
        let extra: usize = splices
            .iter()
            .map(|splice| select(&splice.inserted).len())
            .sum();
        let mut out = Vec::with_capacity(old.len() + extra);
        let mut cursor = 0usize;
        let mut walk = SpliceWalk::start();
        for splice in splices {
            let region = splice.replaced;
            while let Some(&line) = old.get(cursor) {
                if line.as_u32() >= region.first_line() {
                    break;
                }
                let new_line = walk.new_lines_before + (line.as_u32() - walk.old_line) + 1;
                let mapped = LineNumber::new(new_line)
                    .unwrap_or_else(|| panic!("a kept line number does not fit the spliced file"));
                out.push(mapped);
                cursor += 1;
            }
            while old
                .get(cursor)
                .is_some_and(|line| line.as_u32() < region.after_line())
            {
                cursor += 1;
            }
            let kept_lines = region.first_line().saturating_sub(walk.old_line);
            let stretch_new_lines_before = walk.new_lines_before + kept_lines;
            for &line in select(&splice.inserted) {
                let mapped = LineNumber::new(stretch_new_lines_before + line.as_u32())
                    .unwrap_or_else(|| {
                        panic!("an inserted line number does not fit the spliced file")
                    });
                out.push(mapped);
            }
            walk.advance(
                region,
                splice.inserted.line_count(),
                splice.inserted_byte_len,
            );
        }
        for &line in old.get(cursor..).unwrap_or_default() {
            let new_line = walk.new_lines_before + (line.as_u32() - walk.old_line) + 1;
            let mapped = LineNumber::new(new_line)
                .unwrap_or_else(|| panic!("a kept line number does not fit the spliced file"));
            out.push(mapped);
        }
        out
    }

    /// The anchor of the first NUL past the first 8192 bytes of the new file. The old file has
    /// no NUL anywhere: one in its first bytes makes it binary, and one after them keeps it from
    /// being spliced. So only the lines put in can hold one, and it counts by where they land.
    fn spliced_nul_anchor_many(splices: &[LayoutSplice]) -> Option<ByteOffset> {
        let mut walk = SpliceWalk::start();
        for splice in splices {
            let region = splice.replaced;
            if let Some(anchor) = splice.inserted.unexpected_nul_line_anchor {
                let stretch_new_byte_start = walk.map_offset(region.byte_start());
                let delta = anchor.saturating_distance_from(region.byte_start());
                let landed = stretch_new_byte_start + delta;
                if landed >= ByteOffset::ZERO.add_usize(FileEncoding::HEAD_LEN) {
                    return Some(landed);
                }
            }
            walk.advance(
                region,
                splice.inserted.line_count(),
                splice.inserted_byte_len,
            );
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, Write};
    use std::num::NonZeroUsize;

    use crate::base::worker::WorkerPool;
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::ChunkPool;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::{FileFormat, MarkdownFormat};
    use crate::document::layout::lines::{LineNumber, LineRange};
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, ScanPlan, ScanScratchPool,
    };
    use crate::error::Error;

    use super::{LayoutSplicer, LineReplacement, ReplacedRun};

    /// The old lines from the first through the after line of each stretch the batch
    /// `edits`, `(line, new text)` each, of `text` is scanned in.
    fn stretches(text: &str, edits: &[(u32, &str)]) -> Vec<(u32, u32)> {
        let (file, layout) = scan_text(text);
        let pool = ChunkPool::new();
        let scratch_pool = ScanScratchPool::new();
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let replacements: Vec<LineReplacement<'_>> = edits
            .iter()
            .map(|&(line, new)| LineReplacement {
                lines: LineRange::new(
                    LineNumber::new(line).unwrap(),
                    LineNumber::new(line).unwrap(),
                )
                .unwrap(),
                encoded_lines: new.as_bytes(),
            })
            .collect();
        let runs = ReplacedRun::join(&layout, &replacements);
        let mut scratch = scratch_pool.take();
        LayoutSplicer::new(file.reader(), &pool, &scratch_pool)
            .pass(&layout, &runs, options)
            .splice_stretches::<MarkdownFormat>(&runs, false, &mut scratch)
            .unwrap()
            .iter()
            .map(|stretch| (stretch.first_line, stretch.after_line))
            .collect()
    }

    fn scan_text(text: &str) -> (ChunkFile, Layout) {
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch_pool = ScanScratchPool::new();
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let layout = LayoutScanner::new(file.reader(), &pool, &worker_pool, &scratch_pool)
            .scan(options)
            .unwrap();
        (file, layout)
    }

    /// Replacements the classification agrees again between are scanned apart, each with
    /// the old lines up to where it agrees, however many old lines lie between them; a fence
    /// one opens and the next closes takes both, and the lines between, into one stretch;
    /// replacements that meet are one.
    #[test]
    fn replacements_are_scanned_apart_unless_the_classification_runs_on_to_the_next() {
        let text = "# A\n\none\n\n# In\n\ntwo\n\n# B\n";
        assert_eq!(
            stretches(text, &[(3, "ONE\n"), (7, "TWO\n")]),
            [(3, 4), (7, 8)]
        );
        assert_eq!(stretches(text, &[(3, "```\n"), (7, "```\n")]), [(3, 9)]);
        assert_eq!(
            stretches(text, &[(3, "```\n"), (5, "# Out\n"), (7, "```\n")]),
            [(3, 9)]
        );
        let far = format!("# A\n\none\n{}\ntwo\n", "\nfiller\n".repeat(5000));
        let last = u32::try_from(far.lines().count()).unwrap();
        assert_eq!(
            stretches(&far, &[(3, "## One\n"), (last, "TWO\n")]),
            [(3, 5), (last, last + 1)]
        );
        assert_eq!(
            stretches(&far, &[(3, "```\n"), (last, "TWO\n")]),
            [(3, last + 1)]
        );
        assert_eq!(
            stretches("alpha\nbeta\n", &[(1, "A\n"), (2, "B\n")]),
            [(1, 3)]
        );
    }

    /// Old lines whose classification stays apart are read once: delimiting scans them as
    /// they are read, instead of reading the same stretch again to build the table.
    #[test]
    fn long_disagreeing_rescan_reads_each_old_line_once() {
        let text = format!("para\n{}```\nend\n", "line\n".repeat(300));
        let (file, layout) = scan_text(&text);
        let pool = ChunkPool::new();
        let scratch_pool = ScanScratchPool::new();
        let encoded = b"```\n";
        let replacement = LineReplacement {
            lines: LineRange::new(LineNumber::new(1).unwrap(), LineNumber::new(1).unwrap())
                .unwrap(),
            encoded_lines: encoded,
        };
        let spliced = LayoutSplicer::new(file.reader(), &pool, &scratch_pool)
            .splice_lines(layout.whole_file().unwrap(), &[replacement])
            .unwrap()
            .unwrap();
        let edited = format!("```\n{}```\nend\n", "line\n".repeat(300));
        let (_, rescanned) = scan_text(&edited);
        assert_eq!(spliced.line_count(), rescanned.line_count());
    }

    #[test]
    fn splice_lines_rejects_replacements_out_of_order_or_sharing_a_line() {
        let (file, layout) = scan_text("# A\n\none\n\ntwo\n");
        let pool = ChunkPool::new();
        let scratch = ScanScratchPool::new();
        let splicer = LayoutSplicer::new(file.reader(), &pool, &scratch);
        let line =
            |n| LineRange::new(LineNumber::new(n).unwrap(), LineNumber::new(n).unwrap()).unwrap();
        let reversed = [
            LineReplacement {
                lines: line(4),
                encoded_lines: b"TWO\n",
            },
            LineReplacement {
                lines: line(2),
                encoded_lines: b"ONE\n",
            },
        ];
        let assert_panics = |replacements: &[LineReplacement<'_>]| {
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = splicer.splice_lines(layout.whole_file().unwrap(), replacements);
            }));
            assert!(panic.is_err());
        };
        assert_panics(&reversed);
        let shared = [
            LineReplacement {
                lines: LineRange::new(LineNumber::new(2).unwrap(), LineNumber::new(3).unwrap())
                    .unwrap(),
                encoded_lines: b"ONE\n",
            },
            LineReplacement {
                lines: line(3),
                encoded_lines: b"TWO\n",
            },
        ];
        assert_panics(&shared);
        let past = [LineReplacement {
            lines: line(9),
            encoded_lines: b"x\n",
        }];
        assert_panics(&past);
    }

    /// A kept old line that only the scan of old lines reads, rewritten in place to as many
    /// bytes after the scan, makes the file changed.
    #[test]
    fn splice_that_scans_a_rewritten_kept_line_is_changed() {
        let text = "---\n# Title\n\nbody\nlast\n";
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("kept.md");
        std::fs::write(&path, text).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch = ScanScratchPool::new();
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &scratch)
            .scan(options)
            .unwrap();
        let replacement = LineReplacement {
            lines: LineRange::new(LineNumber::new(4).unwrap(), LineNumber::new(4).unwrap())
                .unwrap(),
            encoded_lines: b"BODY\n",
        };
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(std::io::SeekFrom::Start(
            layout.line_start(2).unwrap().as_u64(),
        ))
        .unwrap();
        file.write_all(b"# TITLe").unwrap();
        file.flush().unwrap();
        let error = LayoutSplicer::new(&reader, &pool, &scratch)
            .splice_lines(layout.whole_file().unwrap(), &[replacement])
            .expect_err("rewritten kept line");
        assert!(
            matches!(error, Error::Checksum(ChecksumError::Changed { .. })),
            "{error:?}"
        );
    }
}
