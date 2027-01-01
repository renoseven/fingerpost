// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a find gathers from the chunks before it groups the places found on a layout: raw
//! spans and resolved line spans, the places one chunk gave with optional chunk text kept
//! from the search, the lines of a chunk that hold a place for brief or search-first runs,
//! and those chunks joined in file order.

use std::mem;
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::checksum::RangeHash;
use crate::document::chunk::{ChunkReader, ChunkText, RetainedChunk, RetainedChunkTexts};
use crate::document::format::LineKind;
use crate::document::layout::{
    ChunkFinding, CountedLine, Layout, LineNumber, LineRange, RollingHash,
};
use crate::document::matcher::PatternOccurrence;
use crate::document::output::{Excerpt, ExcerptBuffers, ExcerptRun};
use crate::error::Error;

/// Adds `chunk` into `total`, growing `total` when a later chunk counted more forms.
fn add_places(total: &mut Vec<usize>, chunk: &[usize]) {
    if total.len() < chunk.len() {
        total.resize(chunk.len(), 0);
    }
    for (sum, count) in total.iter_mut().zip(chunk) {
        *sum = sum.saturating_add(*count);
    }
}

/// The most distinct line numbers to suggest for a difference in case.
pub const CASE_LINE_LIMIT: usize = 8;

/// Chunk text an unlimited sectioned find may keep from the search. Past this, the chunks are
/// dropped and the lines are read by position. This is one call's ceiling.
pub const RETAINED_CHUNK_LIMIT: usize = 128 * 1024 * 1024;

/// The start of the last character in `text[start..end]`, or `start` when the range is empty.
fn last_char_start(text: &str, start: usize, end: usize) -> usize {
    if end <= start {
        return start;
    }
    let mut index = end.saturating_sub(1).max(start);
    while index > start && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// File anchors for the first and last bytes actually consumed. A zero-width
/// expression belongs to the line on which it starts.
#[derive(Debug, Clone, Copy)]
pub struct Span {
    pattern: usize,
    first: ByteOffset,
    last: ByteOffset,
    different_case: bool,
}

impl Span {
    /// Anchors are looked up in the original encoding, including for a match
    /// ending in a multibyte character or just before a chunk boundary.
    #[must_use]
    pub fn new(
        pattern: usize,
        chunk: &ChunkText<'_>,
        place: Range<usize>,
        different_case: bool,
    ) -> Self {
        let last = last_char_start(chunk.as_str(), place.start, place.end);
        Self {
            pattern,
            first: chunk.offset_for_line_lookup(place.start),
            last: chunk.offset_for_line_lookup(last),
            different_case,
        }
    }

    /// A span whose ends are already file offsets.
    #[must_use]
    pub fn from_offsets(
        pattern: usize,
        first: ByteOffset,
        last: ByteOffset,
        different_case: bool,
    ) -> Self {
        Self {
            pattern,
            first,
            last,
            different_case,
        }
    }

    #[must_use]
    pub fn pattern(self) -> usize {
        self.pattern
    }

    #[must_use]
    pub fn first(self) -> ByteOffset {
        self.first
    }

    #[must_use]
    pub fn last(self) -> ByteOffset {
        self.last
    }

    #[must_use]
    pub fn different_case(self) -> bool {
        self.different_case
    }
}

/// One pattern's places, in file order. A case suggestion is never a hit.
#[derive(Debug, Default)]
pub struct LineSpans {
    hits: Vec<LineRange>,
    suggestions: Vec<LineNumber>,
    /// A pattern present only past the NUL is found nowhere, not only without its escapes.
    has_hit_after_nul: bool,
}

impl LineSpans {
    /// Resolve both ends after classification, when the state of fences,
    /// underlined headings and table headers is known across chunk seams.
    /// A regex, unlike a wrapped literal, has no structural restriction.
    #[must_use]
    pub fn resolve(
        spans: &[Span],
        literal_layout: Option<&Layout>,
        nul_line: Option<LineNumber>,
        mut line_of: impl FnMut(ByteOffset) -> Option<LineNumber>,
    ) -> Vec<Self> {
        let mut patterns = Vec::new();
        for &span in spans {
            let Some(first) = line_of(span.first()) else {
                continue;
            };
            let last = if span.first() == span.last() {
                first
            } else if let Some(last) = line_of(span.last()) {
                last
            } else {
                continue;
            };
            if patterns.len() <= span.pattern() {
                patterns.resize_with(span.pattern() + 1, Self::default);
            }
            let pattern = &mut patterns[span.pattern()];
            let Some(lines) =
                LineRange::new(first, last).and_then(|range| range.clip_before(nul_line))
            else {
                pattern.has_hit_after_nul |= !span.different_case();
                continue;
            };
            if first != last
                && let Some(layout) = literal_layout
                && (last != lines.end() || !Self::can_wrap(layout, lines))
            {
                continue;
            }
            if span.different_case() {
                if pattern.suggestions.len() < CASE_LINE_LIMIT
                    && pattern.suggestions.last() != Some(&first)
                {
                    pattern.suggestions.push(first);
                }
            } else if pattern.hits.last() != Some(&lines) {
                pattern.hits.push(lines);
            }
        }
        patterns
    }

    #[must_use]
    pub fn hits(&self) -> &[LineRange] {
        &self.hits
    }

    #[must_use]
    pub fn suggestions(&self) -> &[LineNumber] {
        &self.suggestions
    }

    #[must_use]
    pub fn has_hit_after_nul(&self) -> bool {
        self.has_hit_after_nul
    }

    /// An inline literal is still searchable anywhere, including inside code.
    fn can_wrap(layout: &Layout, lines: LineRange) -> bool {
        let offsets = layout.line_index();
        lines.numbers().all(|line| {
            !matches!(
                offsets.line_kind(line),
                LineKind::Blank
                    | LineKind::Heading
                    | LineKind::SetextUnderline
                    | LineKind::FenceMarker
                    | LineKind::Code
                    | LineKind::Table
            )
        })
    }
}

/// The raw places, spans and place counts one search collected, before they are resolved
/// onto lines.
#[derive(Default)]
pub struct RawMatches {
    /// The places found, in file order.
    pub occurrences: Vec<PatternOccurrence>,
    /// Full ranges and case-only candidates from the same scan.
    pub spans: Vec<Span>,
    /// How many places each form has, counting two on one line twice.
    pub place_counts: Vec<usize>,
}

impl RawMatches {
    /// Appends `other` after these matches, growing the place-count table when needed.
    pub fn append_from(&mut self, other: &mut Self) {
        self.occurrences.append(&mut other.occurrences);
        self.spans.append(&mut other.spans);
        add_places(&mut self.place_counts, &other.place_counts);
    }
}

/// The occurrences found throughout a file, with the chunks kept for rendering.
pub struct FileOccurrences {
    /// The places, spans and place counts found, in file order.
    pub matches: RawMatches,
    /// All chunks when keeping them is worthwhile, or none.
    pub retained: Option<RetainedChunkTexts>,
}

/// The chunk text one unlimited sectioned find keeps from its search, for the lines it writes:
/// the bytes the chunks searched at once have reserved under [`RETAINED_CHUNK_LIMIT`]. The text
/// is kept only when the hit lines are at least half of it and every chunk was kept; a find
/// that knows the first before it scans decides it then, one that learns it from the chunks
/// decides it after them.
#[derive(Debug, Default)]
pub struct ChunkRetention {
    reserved_bytes: AtomicUsize,
}

impl ChunkRetention {
    /// Whether hit lines of `found_line_bytes` are at least half of text of `text_bytes`, which
    /// holds some.
    #[must_use]
    pub fn is_dense(found_line_bytes: usize, text_bytes: usize) -> bool {
        text_bytes > 0 && found_line_bytes.saturating_mul(2) >= text_bytes
    }

    /// A copy of `chunk_text` when its bytes still fit under [`RETAINED_CHUNK_LIMIT`] and are
    /// reserved; `None` when they do not, and nothing is reserved.
    #[must_use]
    pub fn keep(&self, chunk_text: &ChunkText<'_>) -> Option<RetainedChunk> {
        let retained = RetainedChunk::new(chunk_text);
        self.try_reserve_bytes(retained.reserved_bytes())
            .then_some(retained)
    }

    /// Whether every chunk of `chunks` was kept.
    #[must_use]
    pub fn is_complete<'c>(chunks: impl IntoIterator<Item = &'c Option<RetainedChunk>>) -> bool {
        chunks.into_iter().all(Option::is_some)
    }

    /// Whether another `bytes` of chunk text still fits under [`RETAINED_CHUNK_LIMIT`], and
    /// reserves them when it does. Chunks that do not fit are not copied; the find then drops
    /// every chunk it did copy.
    fn try_reserve_bytes(&self, bytes: usize) -> bool {
        let mut current = self.reserved_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > RETAINED_CHUNK_LIMIT {
                return false;
            }
            match self.reserved_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
    }
}

/// What one chunk of a sectioned find gave: the places found in it, and, when the call has no
/// limit, the chunk text if keeping it would still fit under [`RETAINED_CHUNK_LIMIT`].
#[derive(Default)]
pub struct ChunkPatternOccurrences {
    /// The places, spans and place counts found in the chunk.
    pub matches: RawMatches,
    /// The chunk text, when it is kept.
    pub retained: Option<RetainedChunk>,
    /// Decoded bytes of the lines that hold a hit, each line once.
    pub found_line_bytes: usize,
    /// Decoded bytes of the text the search saw.
    pub text_bytes: usize,
}

impl ChunkPatternOccurrences {
    /// Wraps `occurrences` and `spans` from searching `chunk_text`. With `retention`, also
    /// keeps the chunk's text when `retention` has room and measures the hit-line byte density
    /// across both `occurrences` and exact `spans`.
    #[must_use]
    pub fn from_results(
        occurrences: Vec<PatternOccurrence>,
        spans: Vec<Span>,
        place_counts: Vec<usize>,
        chunk_text: &ChunkText<'_>,
        retention: Option<&ChunkRetention>,
    ) -> Self {
        let matches = RawMatches {
            occurrences,
            spans,
            place_counts,
        };
        let Some(retention) = retention else {
            return Self {
                matches,
                ..Self::default()
            };
        };
        let text_bytes = chunk_text.as_str().len();
        let found_line_bytes =
            Self::found_line_bytes(chunk_text, &matches.occurrences, &matches.spans);
        let retained = retention.keep(chunk_text);
        Self {
            matches,
            retained,
            found_line_bytes,
            text_bytes,
        }
    }

    /// Drops places that start before `first`, and the density those prefix lines added.
    pub fn clip_before(&mut self, first: ByteOffset, chunk_text: &ChunkText<'_>) {
        self.matches
            .occurrences
            .retain(|hit| hit.line_lookup_offset() >= first);
        self.matches.spans.retain(|span| span.first() >= first);
        if self.text_bytes > 0 {
            self.found_line_bytes =
                Self::found_line_bytes(chunk_text, &self.matches.occurrences, &self.matches.spans);
        }
    }

    /// The places of every chunk of `searches`, chunk after chunk, and the chunk text when
    /// the hit lines are at least half of it and every chunk was kept. Otherwise the text is
    /// dropped.
    #[must_use]
    pub fn join(mut searches: Vec<Self>) -> FileOccurrences {
        let text_bytes = searches
            .iter()
            .map(|search| search.text_bytes)
            .fold(0usize, usize::saturating_add);
        let found_line_bytes = searches
            .iter()
            .map(|search| search.found_line_bytes)
            .fold(0usize, usize::saturating_add);
        let keep = ChunkRetention::is_dense(found_line_bytes, text_bytes)
            && ChunkRetention::is_complete(searches.iter().map(|search| &search.retained));
        let mut chunks = Vec::new();
        if keep {
            chunks.reserve(searches.len());
        }
        let mut matches = RawMatches {
            occurrences: Vec::with_capacity(
                searches
                    .iter()
                    .map(|search| search.matches.occurrences.len())
                    .sum(),
            ),
            spans: Vec::with_capacity(
                searches
                    .iter()
                    .map(|search| search.matches.spans.len())
                    .sum(),
            ),
            place_counts: Vec::new(),
        };
        for search in &mut searches {
            matches.append_from(&mut search.matches);
            if keep && let Some(chunk) = search.retained.take() {
                chunks.push(chunk);
            }
        }
        let retained = keep.then_some(RetainedChunkTexts::new(chunks));
        FileOccurrences { matches, retained }
    }

    /// Decoded bytes of the lines of `chunk_text` that hold one of `occurrences` or an exact
    /// hit in `spans`, each line counted once. Walks the chunk by line instead of rescanning
    /// back to the previous newline for every hit.
    fn found_line_bytes(
        chunk_text: &ChunkText<'_>,
        occurrences: &[PatternOccurrence],
        spans: &[Span],
    ) -> usize {
        let text = chunk_text.as_str();
        if text.is_empty()
            || (occurrences.is_empty() && spans.iter().all(|span| span.different_case()))
        {
            return 0;
        }
        let mut offsets: Vec<usize> = occurrences
            .iter()
            .filter_map(|occurrence| {
                chunk_text.lookup_text_byte_index(occurrence.line_lookup_offset())
            })
            .chain(
                spans
                    .iter()
                    .filter(|span| !span.different_case())
                    .flat_map(|span| {
                        let first = chunk_text.lookup_text_byte_index(span.first());
                        let last = chunk_text.lookup_text_byte_index(span.last());
                        first.into_iter().chain(last)
                    }),
            )
            .collect();
        if offsets.is_empty() {
            return 0;
        }
        offsets.sort_unstable();
        offsets.dedup();
        let mut bytes = 0usize;
        let mut next = 0usize;
        let mut line_start = 0usize;
        for (index, byte) in text.bytes().enumerate() {
            if byte != b'\n' && index + 1 != text.len() {
                continue;
            }
            let line_end = if byte == b'\n' { index + 1 } else { text.len() };
            while offsets.get(next).is_some_and(|&offset| offset < line_start) {
                next += 1;
            }
            if offsets.get(next).is_some_and(|&offset| {
                offset < line_end || (line_end == text.len() && offset <= line_end)
            }) {
                bytes = bytes.saturating_add(line_end.saturating_sub(line_start));
                while offsets.get(next).is_some_and(|&offset| offset < line_end) {
                    next += 1;
                }
            }
            line_start = line_end;
        }
        bytes
    }
}

/// One line a brief find will read again when it writes that line. `L` tells the line: its
/// index among its chunk's own lines, from 0, while lines are counted the chunk; its number
/// in the file once the chunks are joined.
pub struct FoundLine<L = LineNumber> {
    /// The line's bytes in the file, its newline included.
    pub bytes: ByteRange,
    /// Where decoding must start to read this line back, for stateful encodings.
    pub read_start: ByteOffset,
    /// The rolling hash of this line's text when the count visited it.
    pub hash: RollingHash,
    /// Bytes this line writes out: decoded text and one line feed, without a line number.
    pub output_bytes: u64,
    line: L,
}

/// When a chunk holds more hit offsets than this, a brief find hashes the chunk instead of
/// every hit line: hashing the chunk once is cheaper, and a later read checks the file
/// against that checksum.
const DENSE_BRIEF_OFFSETS: usize = 4096;

/// What the count of one chunk gave a brief find: the places found in it, and the lines that
/// hold one, each once, by their index in the chunk. The text is not held: compose reads back
/// only the lines it writes, and checks each against the hash taken here.
pub struct ChunkLineOccurrences {
    matches: RawMatches,
    /// The offsets of the exact hits, in order, each once. Case suggestions are not hits.
    offsets: Vec<ByteOffset>,
    /// The first of `offsets` not behind the line reported last.
    next: usize,
    /// The offsets of case-only candidates, so brief output can still name their lines.
    suggestion_offsets: Vec<ByteOffset>,
    /// The first of `suggestion_offsets` not behind the line reported last.
    next_suggestion: usize,
    /// Start of the most recent line that started in the encoding's initial state.
    initial_start: ByteOffset,
    found_lines: Vec<FoundLine<u32>>,
    /// Lines that hold only a case suggestion, numbered in the chunk, for brief lookup.
    suggestion_lines: Vec<FoundLine<u32>>,
    /// Decoded bytes of the hit lines.
    found_line_bytes: usize,
    /// Decoded bytes of the text the search saw.
    text_bytes: usize,
    /// Whether the chunk is valid UTF-8, its text its bytes as they are.
    is_valid_utf8: bool,
    /// The chunk's checksum when this chunk was dense enough that hit lines were not hashed.
    checksum: Option<RangeHash>,
}

impl ChunkLineOccurrences {
    /// The places found in `chunk_text`. The count notes the lines they fall on:
    /// a valid UTF-8 chunk in the same walk that counts its lines, a decoded chunk as it
    /// reports each line. Case candidates remain separate and never contribute to the
    /// pattern's hit count.
    #[must_use]
    pub fn new(
        occurrences: Vec<PatternOccurrence>,
        spans: Vec<Span>,
        place_counts: Vec<usize>,
        chunk_text: &ChunkText<'_>,
    ) -> Self {
        let mut offsets: Vec<ByteOffset> = occurrences
            .iter()
            .map(|occurrence| occurrence.line_lookup_offset())
            .chain(
                spans
                    .iter()
                    .filter(|span| !span.different_case())
                    .map(|span| span.first()),
            )
            .collect();
        offsets.sort_unstable();
        offsets.dedup();
        let mut suggestion_offsets: Vec<ByteOffset> = spans
            .iter()
            .filter(|span| span.different_case())
            .map(|span| span.first())
            .collect();
        suggestion_offsets.sort_unstable();
        suggestion_offsets.dedup();
        Self {
            matches: RawMatches {
                occurrences,
                spans,
                place_counts,
            },
            offsets,
            next: 0,
            suggestion_offsets,
            next_suggestion: 0,
            initial_start: chunk_text.chunk().byte_range().start(),
            found_lines: Vec::new(),
            suggestion_lines: Vec::new(),
            found_line_bytes: 0,
            text_bytes: chunk_text.as_str().len(),
            is_valid_utf8: chunk_text.chunk().has_exact_utf8_text(),
            checksum: None,
        }
    }

    /// Whether this chunk has enough hits that hashing every hit line is the slower check.
    #[must_use]
    pub fn is_dense_brief(&self) -> bool {
        self.offsets.len() > DENSE_BRIEF_OFFSETS
    }

    /// Keeps `checksum` of the bytes the search saw, for a dense brief chunk.
    pub fn keep_checksum(&mut self, checksum: RangeHash) {
        self.checksum = Some(checksum);
    }

    /// The checksum kept for a dense brief chunk.
    #[must_use]
    pub fn checksum(&self) -> Option<RangeHash> {
        self.checksum
    }

    /// The offsets whose lines the count reports: exact hits and case suggestions, in order,
    /// each once. Density and the 64-line scan still count only the hits.
    #[must_use]
    pub fn reported_offsets(&self) -> Vec<ByteOffset> {
        let mut offsets = self.offsets.clone();
        offsets.extend_from_slice(&self.suggestion_offsets);
        offsets.sort_unstable();
        offsets.dedup();
        offsets
    }

    /// The offsets the count reports, for [`ChunkSelection`](crate::document::layout::ChunkSelection).
    #[must_use]
    pub fn take_reported_offsets(&self) -> Vec<ByteOffset> {
        self.reported_offsets()
    }

    /// Whether the chunk is valid UTF-8, its text its bytes as they are.
    #[must_use]
    pub fn is_valid_utf8(&self) -> bool {
        self.is_valid_utf8
    }

    /// Notes `line`, by its index in the chunk, when a place falls on it. `keep_hashes` is
    /// true for a brief find, which reads the written lines back and checks the hash.
    pub fn visit_line(&mut self, line: CountedLine<'_>, keep_hashes: bool) {
        if line.starts_initial {
            self.initial_start = line.bytes.start();
        }
        while self
            .offsets
            .get(self.next)
            .is_some_and(|&offset| offset < line.bytes.start())
        {
            self.next += 1;
        }
        while self
            .suggestion_offsets
            .get(self.next_suggestion)
            .is_some_and(|&offset| offset < line.bytes.start())
        {
            self.next_suggestion += 1;
        }
        let holds_hit = self
            .offsets
            .get(self.next)
            .is_some_and(|&offset| offset < line.bytes.end());
        let holds_suggestion = self
            .suggestion_offsets
            .get(self.next_suggestion)
            .is_some_and(|&offset| offset < line.bytes.end());
        if holds_hit {
            self.push_line(line, keep_hashes);
        } else if holds_suggestion {
            self.suggestion_lines.push(FoundLine {
                bytes: line.byte_range(),
                read_start: line.bytes.start(),
                hash: line.line_hash(),
                output_bytes: Excerpt::line_output_bytes(line.text_with_ending),
                line: line.chunk_line_index,
            });
        }
    }

    /// Notes `line`. A brief find keeps the hash and the decode start so the line can be read
    /// again; a search that will scan does not.
    fn push_line(&mut self, line: CountedLine<'_>, keep_hashes: bool) {
        self.found_line_bytes = self
            .found_line_bytes
            .saturating_add(line.text_with_ending.len());
        let read_start = if line.starts_initial {
            line.bytes.start()
        } else {
            self.initial_start
        };
        let hash = if keep_hashes {
            line.line_hash()
        } else {
            RollingHash::default()
        };
        self.found_lines.push(FoundLine {
            bytes: line.byte_range(),
            read_start,
            hash,
            output_bytes: Excerpt::line_output_bytes(line.text_with_ending),
            line: line.chunk_line_index,
        });
    }
}

/// What the count of a brief find gave, its chunks in file order: the places found, and the
/// lines that hold one, each once, numbered in the file, with the text of those it holds. The
/// lines stay with the chunk that found them rather than being copied into one table, and
/// their text stays in the buffer the chunk held it in.
pub struct BriefFileOccurrences {
    /// The places, spans and place counts found, chunk after chunk.
    pub matches: RawMatches,
    /// The chunks that have a hit line, in file order.
    chunks: Vec<Vec<FoundLine>>,
    /// Lines that hold only a case suggestion, for looking up `@similar` line numbers.
    suggestion_chunks: Vec<Vec<FoundLine>>,
    /// The text each chunk held, moved out of it: buffer `i` holds the lines of chunk `i`, and
    /// is empty when none is held.
    buffers: ExcerptBuffers,
    /// Chunk checksums when any chunk was dense enough that its hit lines were not hashed.
    checksums: Vec<RangeHash>,
}

impl BriefFileOccurrences {
    /// The hits of `chunks`, in chunk order, each chunk's lines numbered after the lines
    /// before it. Line text is not held: compose reads back the lines it writes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`], naming `reader`'s file, when a line's number in the
    /// file does not fit.
    pub fn join(
        chunks: Vec<ChunkFinding<ChunkLineOccurrences>>,
        reader: &ChunkReader,
    ) -> Result<Self, Error> {
        let mut matches = RawMatches {
            occurrences: Vec::with_capacity(
                chunks
                    .iter()
                    .map(|chunk| chunk.finding.matches.occurrences.len())
                    .sum(),
            ),
            spans: Vec::with_capacity(
                chunks
                    .iter()
                    .map(|chunk| chunk.finding.matches.spans.len())
                    .sum(),
            ),
            place_counts: Vec::new(),
        };
        let mut joined = Vec::with_capacity(chunks.len());
        let mut suggestion_chunks = Vec::with_capacity(chunks.len());
        let mut buffers = ExcerptBuffers::default();
        let mut checksums = Vec::new();
        for mut chunk in chunks {
            if let Some(checksum) = chunk.finding.checksum() {
                checksums.push(checksum);
            }
            matches.append_from(&mut chunk.finding.matches);
            if !chunk.finding.suggestion_lines.is_empty() {
                let suggestion_lines = mem::take(&mut chunk.finding.suggestion_lines)
                    .into_iter()
                    .map(|found_line| {
                        Ok(FoundLine {
                            bytes: found_line.bytes,
                            read_start: found_line.read_start,
                            hash: found_line.hash,
                            output_bytes: found_line.output_bytes,
                            line: chunk.file_line_number(found_line.line, reader)?,
                        })
                    })
                    .collect::<Result<Vec<FoundLine>, Error>>()?;
                suggestion_chunks.push(suggestion_lines);
            }
            if chunk.finding.found_lines.is_empty() {
                continue;
            }
            let found_lines = mem::take(&mut chunk.finding.found_lines)
                .into_iter()
                .map(|found_line| {
                    Ok(FoundLine {
                        bytes: found_line.bytes,
                        read_start: found_line.read_start,
                        hash: found_line.hash,
                        output_bytes: found_line.output_bytes,
                        line: chunk.file_line_number(found_line.line, reader)?,
                    })
                })
                .collect::<Result<Vec<FoundLine>, Error>>()?;
            joined.push(found_lines);
            let _ = buffers.push(String::new());
        }
        Ok(Self {
            matches,
            chunks: joined,
            suggestion_chunks,
            buffers,
            checksums,
        })
    }

    /// The held line buffers, aligned with the chunks that found them.
    #[must_use]
    pub fn buffers(&self) -> &ExcerptBuffers {
        &self.buffers
    }

    /// The held line buffers, taken so the composer can join the lines it writes.
    pub fn take_buffers(&mut self) -> ExcerptBuffers {
        mem::take(&mut self.buffers)
    }

    /// Chunk checksums kept when a dense brief skipped hashing every hit line.
    #[must_use]
    pub fn checksums(&self) -> &[RangeHash] {
        &self.checksums
    }

    /// Replaces the checksums after a pass that filled in the chunks that were not dense.
    pub fn set_checksums(&mut self, checksums: Vec<RangeHash>) {
        self.checksums = checksums;
    }

    /// The number of the hit line that holds byte `offset`, looked for from `cursor` on; when
    /// `offset` is behind `cursor`, the cursor goes back, to the line found by position, and
    /// the walk goes on from there. `cursor` is left on the first line not behind `offset`.
    pub fn seek_line_number(
        &self,
        offset: ByteOffset,
        cursor: &mut FoundLineCursor,
    ) -> Option<LineNumber> {
        if self
            .current_line(*cursor)
            .is_none_or(|found_line| offset < found_line.bytes.start())
        {
            let chunk = self.chunks.partition_point(|chunk_lines| {
                chunk_lines
                    .last()
                    .is_some_and(|found_line| found_line.bytes.end() <= offset)
            });
            let line_index = self.chunks.get(chunk).map_or(0, |chunk_lines| {
                chunk_lines.partition_point(|found_line| found_line.bytes.end() <= offset)
            });
            *cursor = FoundLineCursor { chunk, line_index };
        }
        while self
            .current_line(*cursor)
            .is_some_and(|found_line| found_line.bytes.end() <= offset)
        {
            self.advance(cursor);
        }
        if let Some(line) = self
            .current_line(*cursor)
            .filter(|found_line| found_line.bytes.start() <= offset)
            .map(|found_line| found_line.line)
        {
            return Some(line);
        }
        self.suggestion_chunks.iter().find_map(|chunk_lines| {
            chunk_lines
                .iter()
                .find_map(|found_line| found_line.bytes.contains(offset).then_some(found_line.line))
        })
    }

    /// The hit line numbered `number`, with where its text is in [`Self::buffers`] when it is
    /// held, looked for from `cursor` on and never behind it: a line before `cursor` is not
    /// found. `cursor` is left on the first line not before `number`, so the lines of one walk
    /// are asked for in order, and a new walk starts from a new cursor.
    pub fn advance_to_line(
        &self,
        number: LineNumber,
        cursor: &mut FoundLineCursor,
    ) -> Option<(&FoundLine, Option<ExcerptRun>)> {
        if self
            .chunks
            .get(cursor.chunk)
            .and_then(|chunk_lines| chunk_lines.last())
            .is_some_and(|last| last.line < number)
        {
            let rest = &self.chunks[cursor.chunk + 1..];
            let jump = rest.partition_point(|chunk_lines| {
                chunk_lines.last().is_some_and(|last| last.line < number)
            });
            cursor.chunk += 1 + jump;
            cursor.line_index = 0;
        }
        if let Some(chunk_lines) = self.chunks.get(cursor.chunk)
            && let Some(rest) = chunk_lines.get(cursor.line_index..)
            && rest.first().is_some_and(|first| first.line < number)
        {
            cursor.line_index += rest.partition_point(|found_line| found_line.line < number);
            if cursor.line_index >= chunk_lines.len() {
                cursor.chunk += 1;
                cursor.line_index = 0;
            }
        }
        let found_line = self
            .current_line(*cursor)
            .filter(|found_line| found_line.line == number)?;
        Some((found_line, None))
    }

    /// The hit line `cursor` stands on.
    fn current_line(&self, cursor: FoundLineCursor) -> Option<&FoundLine> {
        self.chunks.get(cursor.chunk)?.get(cursor.line_index)
    }

    /// Moves `cursor` to the next hit line: past the last line of its chunk, the first line of
    /// the next chunk.
    fn advance(&self, cursor: &mut FoundLineCursor) {
        cursor.line_index += 1;
        if self
            .chunks
            .get(cursor.chunk)
            .is_some_and(|chunk_lines| cursor.line_index >= chunk_lines.len())
        {
            *cursor = FoundLineCursor {
                chunk: cursor.chunk + 1,
                line_index: 0,
            };
        }
    }
}

/// Where a walk through the hit lines of a brief find stands: a chunk, and a line of it.
#[derive(Clone, Copy, Default)]
pub struct FoundLineCursor {
    chunk: usize,
    line_index: usize,
}

/// What the search of a sectioned find that searches first gave, its chunks joined in file
/// order: the places found, the lines they fall on, each once, numbered in the file, and how
/// many bytes those lines and the text the search saw take.
pub struct FileLineOccurrences {
    /// The places, spans and place counts found, chunk after chunk.
    pub matches: RawMatches,
    /// The lines the exact hits fall on, each once, in order.
    pub lines: Vec<LineNumber>,
    /// The lines that hold only a case suggestion, each once, in order.
    pub suggestion_lines: Vec<LineNumber>,
    /// Decoded bytes of `lines`.
    pub found_line_bytes: usize,
    /// Decoded bytes of the text the search saw.
    pub text_bytes: usize,
}

impl FileLineOccurrences {
    /// The hits of `chunks`, in chunk order, each chunk's lines numbered after the lines
    /// before it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::TooManyLines`], naming `reader`'s file, when a line's number in the
    /// file does not fit.
    pub fn join(
        chunks: Vec<ChunkFinding<ChunkLineOccurrences>>,
        reader: &ChunkReader,
        nul_line: Option<LineNumber>,
    ) -> Result<Self, Error> {
        let mut found = Self {
            matches: RawMatches {
                occurrences: Vec::with_capacity(
                    chunks
                        .iter()
                        .map(|chunk| chunk.finding.matches.occurrences.len())
                        .sum(),
                ),
                spans: Vec::with_capacity(
                    chunks
                        .iter()
                        .map(|chunk| chunk.finding.matches.spans.len())
                        .sum(),
                ),
                place_counts: Vec::new(),
            },
            lines: Vec::with_capacity(
                chunks
                    .iter()
                    .map(|chunk| chunk.finding.found_lines.len())
                    .sum(),
            ),
            suggestion_lines: Vec::with_capacity(
                chunks
                    .iter()
                    .map(|chunk| chunk.finding.suggestion_lines.len())
                    .sum(),
            ),
            found_line_bytes: 0,
            text_bytes: 0,
        };
        for mut chunk in chunks {
            found.matches.append_from(&mut chunk.finding.matches);
            found.found_line_bytes = found
                .found_line_bytes
                .saturating_add(chunk.finding.found_line_bytes);
            found.text_bytes = found.text_bytes.saturating_add(chunk.finding.text_bytes);
            for found_line in &chunk.finding.found_lines {
                let line = chunk.file_line_number(found_line.line, reader)?;
                if nul_line.is_some_and(|nul_line| line >= nul_line) {
                    let line_bytes = found_line.bytes.len();
                    found.found_line_bytes = found.found_line_bytes.saturating_sub(
                        usize::try_from(line_bytes).unwrap_or(found.found_line_bytes),
                    );
                    continue;
                }
                found.lines.push(line);
            }
            for found_line in &chunk.finding.suggestion_lines {
                let line = chunk.file_line_number(found_line.line, reader)?;
                if nul_line.is_some_and(|nul_line| line >= nul_line) {
                    continue;
                }
                found.suggestion_lines.push(line);
            }
        }
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::Fingerpost;
    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::FindOptions;
    use crate::document::chunk::ChunkText;
    use crate::document::encoding::LineTerminator;
    use crate::document::encoding::{DecodingState, FileEncoding};
    use crate::document::fixture::chunked_brief_text;
    use crate::document::fixture::{ChunkFile, OpenedDocument};
    use crate::document::layout::{
        ChunkFinding, ChunkSelection, CountedLine, LineCounter, LineNumber, LineRange, RollingHash,
    };
    use crate::document::output::ExcerptRun;

    use super::{
        BriefFileOccurrences, ChunkLineOccurrences, ChunkPatternOccurrences, ChunkRetention,
        FoundLineCursor, RETAINED_CHUNK_LIMIT, RawMatches,
    };

    /// Line `number` of its chunk, numbered from 1.
    fn counted_line(number: u32, start: u64, text: &'static str) -> CountedLine<'static> {
        CountedLine {
            chunk_line_index: number - 1,
            raw: text.as_bytes(),
            bytes: ByteRange::new(
                ByteOffset::new(start),
                ByteOffset::new(start + text.len() as u64),
            )
            .unwrap_or_default(),
            text_with_ending: text,
            terminator: Some(LineTerminator::Lf),
            starts_initial: true,
        }
    }

    #[test]
    fn hit_lines_are_dense_from_exactly_half_of_the_text() {
        assert!(ChunkRetention::is_dense(3, 6));
        assert!(!ChunkRetention::is_dense(2, 6));
        assert!(ChunkRetention::is_dense(4, 7));
        assert!(!ChunkRetention::is_dense(3, 7));
        assert!(!ChunkRetention::is_dense(0, 0));
        assert!(ChunkRetention::is_dense(usize::MAX, usize::MAX));
    }

    /// The search of the one chunk of a file holding `text` for `a`, with `retention` or
    /// without.
    fn searched(text: &str, retention: Option<&ChunkRetention>) -> ChunkPatternOccurrences {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("chunk.md");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let raw = ["a".to_owned()];
        let patterns = FindOptions::new(&raw).parse().unwrap();
        let file = document
            .view()
            .reader()
            .read_all(document.view().chunk_pool())
            .unwrap();
        let chunk = file.text();
        let matched = patterns.patterns.search_with_counts(&chunk);
        ChunkPatternOccurrences::from_results(
            matched.occurrences,
            Vec::new(),
            matched.occurrence_counts,
            &chunk,
            retention,
        )
    }

    #[test]
    fn find_keeps_the_chunks_only_when_dense_complete_and_unlimited() {
        let retention = ChunkRetention::default();
        let half = searched("ab\ncd\n", Some(&retention));
        assert_eq!((half.found_line_bytes, half.text_bytes), (3, 6));
        assert!(half.retained.is_some());
        assert!(ChunkPatternOccurrences::join(vec![half]).retained.is_some());

        let short = searched("a\ncde\n", Some(&retention));
        assert_eq!((short.found_line_bytes, short.text_bytes), (2, 6));
        assert!(short.retained.is_some());
        let joined = ChunkPatternOccurrences::join(vec![short]);
        assert!(joined.retained.is_none());
        assert_eq!(joined.matches.occurrences.len(), 1);

        let kept = searched("ab\ncd\n", Some(&retention));
        let mut missing = searched("ab\ncd\n", Some(&retention));
        missing.retained = None;
        assert!(!ChunkRetention::is_complete([
            &kept.retained,
            &missing.retained
        ]));
        let joined = ChunkPatternOccurrences::join(vec![kept, missing]);
        assert!(joined.retained.is_none());
        assert_eq!(joined.matches.occurrences.len(), 2);

        let limited = searched("ab\ncd\n", None);
        assert!(limited.retained.is_none());
        assert_eq!((limited.found_line_bytes, limited.text_bytes), (0, 0));
        let joined = ChunkPatternOccurrences::join(vec![limited]);
        assert!(joined.retained.is_none());
        assert_eq!(joined.matches.occurrences.len(), 1);
    }

    #[test]
    fn chunk_past_the_retained_limit_is_not_kept_nor_reserved() {
        let retention = ChunkRetention {
            reserved_bytes: AtomicUsize::new(RETAINED_CHUNK_LIMIT - 6),
        };
        assert!(searched("ab\ncde\n", Some(&retention)).retained.is_none());
        assert_eq!(
            retention.reserved_bytes.load(Ordering::Relaxed),
            RETAINED_CHUNK_LIMIT - 6
        );
        assert!(searched("ab\ncd\n", Some(&retention)).retained.is_some());
        assert_eq!(
            retention.reserved_bytes.load(Ordering::Relaxed),
            RETAINED_CHUNK_LIMIT
        );
    }

    fn chunk_occurrences(offsets: Vec<u64>) -> ChunkLineOccurrences {
        ChunkLineOccurrences {
            matches: RawMatches::default(),
            offsets: offsets.into_iter().map(ByteOffset::new).collect(),
            next: 0,
            suggestion_offsets: Vec::new(),
            next_suggestion: 0,
            initial_start: ByteOffset::ZERO,
            found_lines: Vec::new(),
            suggestion_lines: Vec::new(),
            found_line_bytes: 0,
            text_bytes: 0,
            is_valid_utf8: false,
            checksum: None,
        }
    }

    #[test]
    fn brief_chunk_notes_hit_lines_without_holding_their_text() {
        let mut occurrences = chunk_occurrences(vec![2, 25]);
        occurrences.visit_line(counted_line(1, 0, "one hit\n"), true);
        occurrences.visit_line(counted_line(2, 8, "no place\n"), true);
        occurrences.visit_line(counted_line(3, 17, "two hits\n"), true);
        let numbers: Vec<u32> = occurrences
            .found_lines
            .iter()
            .map(|found_line| found_line.line + 1)
            .collect();
        assert_eq!(numbers, [1, 3]);
        assert!(
            occurrences
                .found_lines
                .iter()
                .all(|found_line| found_line.hash != RollingHash::default())
        );
    }

    #[test]
    fn matching_lines_join_in_file_order_and_are_reread() {
        let chunk = |lines_before: u32, line: CountedLine<'static>| {
            let mut occurrences = chunk_occurrences(vec![line.bytes.start().as_u64()]);
            occurrences.visit_line(line, true);
            ChunkFinding {
                lines_before,
                finding: occurrences,
            }
        };
        let file = ChunkFile::write(b"ab\ncde\n", FileEncoding::from_str("utf-8").unwrap());
        let reader = file.reader();
        let empty_chunk = ChunkFinding {
            lines_before: 5,
            finding: chunk_occurrences(Vec::new()),
        };
        let within = BriefFileOccurrences::join(
            vec![
                chunk(0, counted_line(2, 3, "ab\n")),
                empty_chunk,
                chunk(10, counted_line(1, 40, "cde\n")),
            ],
            reader,
        )
        .unwrap();
        assert_eq!(within.chunks.len(), 2);
        let mut cursor = FoundLineCursor::default();
        let numbers: Vec<Option<u32>> = [3, 5, 6, 41, 43, 44, 4]
            .iter()
            .map(|&offset| {
                within
                    .seek_line_number(ByteOffset::new(offset), &mut cursor)
                    .map(LineNumber::as_u32)
            })
            .collect();
        assert_eq!(
            numbers,
            [Some(2), Some(2), None, Some(11), Some(11), None, Some(2)]
        );
        let mut cursor = FoundLineCursor::default();
        let texts: Vec<Option<Option<(usize, &str)>>> = [1, 2, 11, 12]
            .iter()
            .map(|&number| {
                within
                    .advance_to_line(LineNumber::new(number).unwrap(), &mut cursor)
                    .map(|(_, text)| {
                        text.map(|run| {
                            assert_eq!(
                                run.lines(),
                                LineRange::from(LineNumber::new(number).unwrap())
                            );
                            (
                                run.buffer_index(),
                                within.buffers().slice_or_empty(
                                    run.buffer_index(),
                                    run.byte_start(),
                                    run.byte_end(),
                                ),
                            )
                        })
                    })
            })
            .collect();
        assert_eq!(texts, [None, Some(None), Some(None), None]);
        let mut cursor = FoundLineCursor::default();
        let lines: Vec<Option<(u64, u64, Option<ExcerptRun>)>> = [2, 11]
            .iter()
            .map(|&number| {
                within
                    .advance_to_line(LineNumber::new(number).unwrap(), &mut cursor)
                    .map(|(found_line, text)| {
                        (
                            found_line.bytes.start().as_u64(),
                            found_line.bytes.end().as_u64(),
                            text,
                        )
                    })
            })
            .collect();
        assert_eq!(lines, [Some((3, 6, None)), Some((40, 44, None))]);
        assert_eq!(within.buffers().slice_or_empty(0, 0, 3), "");
        assert_eq!(within.buffers().slice_or_empty(1, 0, 4), "");
    }

    /// Each hit line `occurrences` notes, numbered in the file after `lines_before`.
    fn found_line_places(
        occurrences: &ChunkLineOccurrences,
        lines_before: u32,
    ) -> Vec<(u64, u64, u32)> {
        occurrences
            .found_lines
            .iter()
            .map(|found_line| {
                (
                    found_line.bytes.start().as_u64(),
                    found_line.bytes.end().as_u64(),
                    found_line.line + 1 + lines_before,
                )
            })
            .collect()
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn valid_utf8_chunk_notes_the_hit_lines_it_counts() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("bom.md");
        let text = format!("\u{feff}{}", chunked_brief_text(false));
        std::fs::write(&path, &text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&path).unwrap();
        let raw = ["€—".to_owned(), "line 1 ".to_owned()];
        let patterns = FindOptions::new(&raw).parse().unwrap().patterns;
        let search = |chunk: &ChunkText<'_>| {
            let matched = patterns.search_with_counts(chunk);
            ChunkLineOccurrences::new(
                matched.occurrences,
                Vec::new(),
                matched.occurrence_counts,
                chunk,
            )
        };
        let count_lines = |overlap: usize, keep_hashes: bool| {
            LineCounter::new(
                document.view().reader(),
                document.view().chunk_pool(),
                document.view().worker_pool(),
            )
            .count(
                Some(overlap),
                false,
                |chunk_text| {
                    let finding = search(chunk_text);
                    let offsets = finding.take_reported_offsets();
                    ChunkSelection {
                        finding,
                        file_offsets: offsets,
                    }
                },
                |finding, line| finding.visit_line(line, keep_hashes),
            )
            .unwrap()
        };
        let counted = count_lines(0, true);
        assert!(counted.chunks.len() > 1);
        for chunk in &counted.chunks {
            assert!(chunk.finding.is_valid_utf8());
            assert!(!chunk.finding.found_lines.is_empty());
        }
        let first = &counted.chunks[0].finding;
        assert_eq!(found_line_places(first, 0).first(), Some(&(0, 22, 1)));
        let last = counted.chunks.last().unwrap();
        assert_eq!(
            found_line_places(&last.finding, last.lines_before)
                .last()
                .map(|found_line| found_line.1),
            Some(text.len() as u64)
        );

        let view = document.view();
        let nominal = view.reader().nominal_ranges(4)[0];
        let lease = view
            .reader()
            .read_scan(
                nominal,
                64 * 1024,
                DecodingState::INITIAL,
                view.chunk_pool(),
            )
            .unwrap();
        let searched = search(&lease.text());
        let own_end = lease.byte_range().end();
        assert!(lease.text().as_str().len() > lease.own_text_len());
        assert!(
            searched
                .offsets
                .last()
                .is_some_and(|&offset| offset < own_end)
        );
        assert_eq!(searched.offsets, first.offsets);
        let overlapped = count_lines(64 * 1024, true);
        assert_eq!(overlapped.chunks.len(), counted.chunks.len());
        for (plain, over) in counted.chunks.iter().zip(&overlapped.chunks) {
            assert_eq!(
                found_line_places(&plain.finding, 0),
                found_line_places(&over.finding, 0)
            );
        }
    }
}
