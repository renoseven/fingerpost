// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A search of one document: choose how much of the file to classify, collect
//! occurrences in file order, and read back only the text not kept by the search.

use std::mem;

use crate::base::byte::ByteOffset;
use crate::document::{
    FileFormat, RenderOptions,
    chunk::{ChunkText, RetainedChunk},
    encoding::LineTerminator,
    fingerprint::FingerprintError,
    layout::{
        ChunkSelection, Layout, LineCountReport, LineCountSummary, LineCounter, LineNumber,
        LineRange, RollingHash, ScanPlan, SectionSummary,
    },
    matcher::{
        CaseMatch, CaseProbeStatus, HeadingMatch, PatternMatch, PatternOccurrence, SectionMatch,
        SectionTarget,
    },
    output::{
        FingerprintCheck, HeadingNotUnique, InvalidFingerprint, ScopeHeadingNotFound, SizedSection,
    },
    view::DocumentView,
};
use crate::error::Error;

use super::{
    FindOccurrences, FindTarget, ScopeFailure,
    composer::{BriefMatches, FindComposer},
    occurrences::{
        BriefFileOccurrences, CASE_LINE_LIMIT, ChunkLineOccurrences, ChunkPatternOccurrences,
        ChunkRetention, FileLineOccurrences, FileOccurrences, FoundLineCursor, LineSpans, Span,
    },
    visible::{self, VisiblePatterns},
};

/// Maps a chunk-local byte offset to the file byte offset used for line lookup.
type OffsetLookup<'a> = &'a dyn Fn(usize) -> ByteOffset;

/// What a sectioned find scans the file for.
const SECTION_PLAN: ScanPlan = ScanPlan::HEADINGS
    .union(ScanPlan::PREFIX_HASHES)
    .union(ScanPlan::OUTPUT_BYTES);

/// One search, with its patterns already compiled.
#[derive(Debug, Clone, Copy)]
pub struct Searcher<'a> {
    view: DocumentView<'a>,
    compiled: &'a FindTarget<'a>,
    /// Only phrases and expressions that may cross a line need end offsets.
    needs_spans: bool,
    /// `None` needs one haystack, independently of how the layout is split.
    overlap_bytes: Option<usize>,
    /// Extra columns the layout kept for a later read of the hit sections must hold.
    extra_plan: ScanPlan,
    /// Whether the search hands the layout of this file version back with the result.
    keep_layout: bool,
}

impl<'a> Searcher<'a> {
    /// The most lines a sectioned find that searched first may find its patterns on and still
    /// classify only the sections that hold them; on more, it scans the whole file. 64 comes
    /// from the two poles of the 100 MiB retest in research section 10, the rare `part 3000`
    /// found on 1 line and a dense CJK pattern on about 400 000; it is not a fitted optimum.
    const SECTION_SCAN_LINE_LIMIT: usize = 64;

    /// Borrows the document view and its compiled patterns for one call.
    #[must_use]
    pub fn new(view: DocumentView<'a>, compiled: &'a FindTarget<'a>) -> Self {
        let reader = view.reader();
        let bound = compiled.patterns.overlap_bytes(reader.encoding());
        let needs_spans = compiled.wraps != 0 || bound != Some(0);
        let overlap_bytes =
            if reader.nominal_count(reader.split_thread_count(view.worker_pool())) == 1 {
                Some(0)
            } else if compiled.wraps != 0 {
                // The reader rounds any positive overlap to a complete next line.
                bound.map(|bytes| bytes.max(1))
            } else {
                bound
            };
        Self {
            view,
            compiled,
            needs_spans,
            overlap_bytes,
            extra_plan: ScanPlan::empty(),
            keep_layout: false,
        }
    }

    /// Also scans for `plan` and keeps the layout of this file version, so a later read of
    /// the hit sections can use the same one.
    #[must_use]
    pub fn keep_layout(mut self, plan: ScanPlan) -> Self {
        self.extra_plan = plan;
        self.keep_layout = true;
        self
    }

    /// Searches with the least classification needed for this output.
    ///
    /// # Errors
    ///
    /// Returns a file or counting error if the search or rendering fails.
    pub fn run(self, render_options: RenderOptions) -> Result<SearchResult, Error> {
        if self.needs_spans || self.compiled.section.is_some() {
            return self.run_with_layout(render_options);
        }
        if render_options.is_brief() {
            return self.run_brief(render_options);
        }
        if self.should_search_first()
            && let Some(scan) = self.search_then_scan(render_options)?
        {
            let found = self.compose(&scan.layout, scan.found, render_options)?;
            return Ok(self.finish(found, Some(scan.layout)));
        }
        self.run_with_layout(render_options)
    }

    /// Whether searching before classification can avoid scanning the whole file.
    fn should_search_first(self) -> bool {
        let document = self.view;
        let reader = document.reader();
        document.format() == FileFormat::Markdown
            && reader.encoding().is_utf8()
            && !self.compiled.patterns.uses_regex_syntax()
            && !self.needs_spans
            && reader.nominal_count(reader.split_thread_count(document.worker_pool())) > 1
    }

    /// Searches the file, then classifies only the sections with matches for sparse results,
    /// or the whole file for dense ones. A lossy chunk still keeps the first search.
    fn search_then_scan(self, _render_options: RenderOptions) -> Result<Option<SearchScan>, Error> {
        let document = self.view;
        let layout_options = document.layout_options(self.scan_plan());
        let counted = self.search_and_count_lines(self.overlap_bytes, false)?;
        let summary = counted.summary;
        // A lossy chunk still keeps the first search: the second pass only builds the layout.
        let lossy = counted
            .chunks
            .iter()
            .any(|chunk| !chunk.finding.is_valid_utf8());
        let found = FileLineOccurrences::join(
            counted.chunks,
            document.reader(),
            summary.unexpected_nul_line,
        )?;
        if !lossy
            && summary.unexpected_nul_line_anchor.is_none()
            && found.lines.len() <= Self::SECTION_SCAN_LINE_LIMIT
        {
            let mut scan_lines = found.lines.clone();
            scan_lines.extend_from_slice(&found.suggestion_lines);
            scan_lines.sort_unstable();
            scan_lines.dedup();
            let layout = document
                .scanner()
                .scan_sections(layout_options, &scan_lines, &summary)?;
            Self::verify_summary(document, &layout, &summary)?;
            return Ok(Some(SearchScan {
                layout,
                found: FileOccurrences {
                    matches: found.matches,
                    retained: None,
                },
            }));
        }
        // Unlimited dense finds used to copy every searched chunk, so peak memory grew
        // with the file. Lines are read back by position instead.
        let scan = document
            .scanner()
            .scan_chunks(layout_options, 0, |_chunk_text| None::<RetainedChunk>)?;
        Self::verify_summary(document, &scan.layout, &summary)?;
        document.reader().verifier().confirm_stamp_unchanged()?;
        Ok(Some(SearchScan {
            layout: scan.layout,
            found: FileOccurrences {
                matches: found.matches,
                retained: None,
            },
        }))
    }

    /// Searches each chunk and counts its lines, noting the lines the places fall on.
    /// A brief find hashes hits for readback. A later layout scan needs checksums
    /// for every chunk to verify that it sees the same bytes as the search.
    fn search_and_count_lines(
        self,
        overlap_bytes: Option<usize>,
        brief: bool,
    ) -> Result<LineCountReport<ChunkLineOccurrences>, Error> {
        let document = self.view;
        let probe = self.case_probe();
        LineCounter::new(
            document.reader(),
            document.chunk_pool(),
            document.worker_pool(),
        )
        .count(
            overlap_bytes,
            !brief,
            |text| {
                let mut occurrences = Vec::new();
                let mut spans = Vec::new();
                let mut place_counts = Vec::new();
                let bytes = text
                    .as_str()
                    .as_bytes()
                    .get(..text.chunk().own_text_len())
                    .unwrap_or_default();
                let needs_full = probe(
                    bytes,
                    &|at| text.offset_for_line_lookup(at),
                    &mut occurrences,
                    &mut spans,
                    &mut place_counts,
                );
                let occurrences = if needs_full {
                    if self.needs_start_search() {
                        let matched = self.compiled.patterns.search_with_counts(text);
                        place_counts = matched.occurrence_counts;
                        matched.occurrences
                    } else {
                        Vec::new()
                    }
                } else {
                    occurrences
                };
                let mut finding = ChunkLineOccurrences::new(occurrences, spans, place_counts, text);
                if brief && finding.is_dense_brief() {
                    finding.keep_checksum(text.chunk().checksum());
                }
                let offsets = finding.take_reported_offsets();
                ChunkSelection {
                    finding,
                    file_offsets: offsets,
                }
            },
            |finding, line| {
                finding.visit_line(line, brief && !finding.is_dense_brief());
            },
        )
    }

    /// The second pass of a search-then-scan is the same file version as the count, or the
    /// call fails rather than putting the first pass's offsets on a new layout.
    fn verify_summary(
        view: DocumentView<'_>,
        layout: &Layout,
        summary: &LineCountSummary,
    ) -> Result<(), Error> {
        if layout.line_count() != summary.line_count
            || layout.unexpected_nul_line() != summary.unexpected_nul_line
        {
            return Err(view.reader().changed_error().into());
        }
        if let Some(whole) = layout.whole_file()
            && whole.checksums() != summary.checksums.as_slice()
        {
            return Err(view.reader().changed_error().into());
        }
        Ok(())
    }

    /// Searches while scanning, or just searches if the layout is cached.
    fn run_with_layout(self, render_options: RenderOptions) -> Result<SearchResult, Error> {
        let document = self.view;
        let retain = false;
        let retention = ChunkRetention::default();
        let retention = retain.then_some(&retention);
        let patterns = &self.compiled.patterns;
        let span_search = self.needs_spans.then(|| self.span_search()).transpose()?;
        let need_starts = self.needs_start_search();
        let probe = self.case_probe();
        let search = |chunk: &ChunkText<'_>| {
            let mut occurrences = Vec::new();
            let mut spans = Vec::new();
            let mut place_counts = Vec::new();
            let bytes = chunk
                .as_str()
                .as_bytes()
                .get(..chunk.chunk().own_text_len())
                .unwrap_or_default();
            let needs_full = probe(
                bytes,
                &|at| chunk.offset_for_line_lookup(at),
                &mut occurrences,
                &mut spans,
                &mut place_counts,
            );
            let occurrences = if needs_full {
                if need_starts {
                    let matched = patterns.search_with_counts(chunk);
                    place_counts = matched.occurrence_counts;
                    matched.occurrences
                } else {
                    Vec::new()
                }
            } else {
                occurrences
            };
            if let Some(search) = &span_search {
                search(chunk, &mut spans);
            }
            ChunkPatternOccurrences::from_results(
                occurrences,
                spans,
                place_counts,
                chunk,
                retention,
            )
        };
        let plan = self.scan_plan();
        if let Some(section) = self.compiled.section {
            let parsed = SectionTarget::parse(section, document.format());
            let section_plan = parsed
                .as_ref()
                .map_or(ScanPlan::empty(), SectionTarget::scan_plan);
            let layout = document.scan_layout(plan | section_plan)?;
            let found = self.search_section(&layout, section, parsed, render_options, search)?;
            return Ok(self.finish(found, Some(layout)));
        }
        let Some(overlap_bytes) = self.overlap_bytes else {
            // Searching suffixes would treat every chunk start as the start of the file
            // for \A and repeatedly search the same bytes for unbounded expressions.
            let layout = document.scan_layout(plan)?;
            let file = document.reader().read_all(document.chunk_pool())?;
            let found = search(&file.text());
            drop(file);
            let found = self.compose(
                &layout,
                ChunkPatternOccurrences::join(vec![found]),
                render_options,
            )?;
            return Ok(self.finish(found, Some(layout)));
        };
        let scanner = document.scanner();
        if self.compiled.wraps > 1 && overlap_bytes > 0 {
            // Neither indentation nor trailing blanks have a byte limit.
            // Size the overlap by the actual lines at each seam instead.
            let layout = document.scan_layout(plan)?;
            let chunks = if let Some(overlaps) = self.phrase_overlaps(&layout) {
                scanner.read_chunks_with_overlaps(&overlaps, search)?
            } else {
                let file = document.reader().read_all(document.chunk_pool())?;
                vec![search(&file.text())]
            };
            let found = self.compose(
                &layout,
                ChunkPatternOccurrences::join(chunks),
                render_options,
            )?;
            return Ok(self.finish(found, Some(layout)));
        }
        let options = document.layout_options(plan);
        let scan = scanner.scan_chunks(options, overlap_bytes, search)?;
        let found = ChunkPatternOccurrences::join(scan.findings);
        let composed = self.compose(&scan.layout, found, render_options)?;
        Ok(self.finish(composed, Some(scan.layout)))
    }

    /// Resolve the scope, a heading or a fingerprint as [`SectionTarget::parse`] reads it,
    /// before running any pattern; a fingerprint's section is searched in whatever state
    /// checking finds it. The section is one haystack, so a multiline expression cannot take
    /// even part of a line from the following section.
    fn search_section(
        self,
        layout: &Layout,
        section: &str,
        parsed: Result<SectionTarget<'_>, FingerprintError>,
        render_options: RenderOptions,
        search: impl FnOnce(&ChunkText<'_>) -> ChunkPatternOccurrences,
    ) -> Result<FindOccurrences, Error> {
        let target = match parsed {
            Ok(target) => target,
            Err(reason) => {
                let failure =
                    ScopeFailure::InvalidFingerprint(InvalidFingerprint::new(section, reason));
                return Ok(FindOccurrences::failed_scope(layout, failure));
            }
        };
        let failure = match target.resolve_scope(layout) {
            SectionMatch::Fingerprint {
                fingerprint,
                fingerprint_match,
            } => match FingerprintCheck::found_section(fingerprint, &fingerprint_match) {
                Ok((section, _)) => {
                    let lines = section.line_range_or_first();
                    return self.search_lines(layout, lines, render_options, search);
                }
                Err(failure) => ScopeFailure::Fingerprint(failure),
            },
            SectionMatch::Heading {
                heading_match: HeadingMatch::NotFound,
                ..
            } => {
                let similar = target.closest_section(layout);
                ScopeFailure::HeadingNotFound(ScopeHeadingNotFound::new(
                    section.to_owned(),
                    similar.as_ref().map(SectionSummary::with_minimal_path),
                    layout.format(),
                ))
            }
            SectionMatch::Heading {
                heading_match: HeadingMatch::Found(sections),
                ..
            } => match sections.as_slice() {
                [] => ScopeFailure::HeadingNotFound(ScopeHeadingNotFound::new(
                    section.to_owned(),
                    None,
                    layout.format(),
                )),
                [section] => {
                    let lines = section.line_range_or_first();
                    return self.search_lines(layout, lines, render_options, search);
                }
                candidates => ScopeFailure::HeadingNotUnique(HeadingNotUnique::new(
                    section.to_owned(),
                    candidates.iter().map(SizedSection::from).collect(),
                )),
            },
        };
        Ok(FindOccurrences::failed_scope(layout, failure))
    }

    /// Runs the patterns over the lines `lines` of a section as one haystack.
    fn search_lines(
        self,
        layout: &Layout,
        lines: LineRange,
        render_options: RenderOptions,
        search: impl FnOnce(&ChunkText<'_>) -> ChunkPatternOccurrences,
    ) -> Result<FindOccurrences, Error> {
        let chunk = self
            .view
            .layout_reader()
            .read_decoding_chunk(layout, lines)?;
        let mut found = search(&chunk.text());
        // A stateful encoding may need a prefix to decode the section.
        if let Some(first) = layout.line_index().line_offset(lines.start())
            && chunk.byte_range().start() < first
        {
            found.clip_before(first, &chunk.text());
            found.matches.place_counts = self
                .compiled
                .patterns
                .count_starts_at_or_after(&chunk.text(), first);
        }
        drop(chunk);
        self.compose(
            layout,
            ChunkPatternOccurrences::join(vec![found]),
            render_options,
        )
    }

    /// Brief output needs no layout.
    fn run_brief(self, render_options: RenderOptions) -> Result<SearchResult, Error> {
        let brief = self.brief_matches()?;
        let found =
            FindComposer::new(self.view.layout_reader()).compose_brief(brief, render_options)?;
        Ok(SearchResult {
            found,
            layout: None,
        })
    }

    /// What the count gives the brief form. Of each pattern found, only the lines whose text
    /// is written, its first 40 before the NUL line, are looked up and read back.
    fn brief_matches(self) -> Result<BriefMatches, Error> {
        let document = self.view;
        let reader = document.reader();
        let worker_pool = document.worker_pool();
        let patterns = &self.compiled.patterns;
        let counted = self.search_and_count_lines(self.overlap_bytes, true)?;
        let summary = counted.summary;
        let nul_line = summary.unexpected_nul_line;
        let mut brief_occurrences = BriefFileOccurrences::join(counted.chunks, reader)?;
        if !brief_occurrences.checksums().is_empty() {
            let checksums = if brief_occurrences.checksums().len()
                == reader.nominal_count(worker_pool.threads().get())
            {
                brief_occurrences.checksums().to_vec()
            } else {
                document
                    .scanner()
                    .read_chunks(0, |chunk| chunk.chunk().checksum())?
            };
            reader
                .verifier()
                .verify_unchanged(&checksums, worker_pool)?;
            brief_occurrences.set_checksums(checksums);
        }
        // Each pattern's places come in file order: the line of the last one is where the next
        // is looked for, and only a place behind it is searched for again.
        let mut cursor = FoundLineCursor::default();
        let mut pattern_matches = patterns.resolve_with_counts(
            mem::take(&mut brief_occurrences.matches.occurrences),
            &brief_occurrences.matches.place_counts,
            |offset| brief_occurrences.seek_line_number(offset, &mut cursor),
        );
        let spans =
            LineSpans::resolve(&brief_occurrences.matches.spans, None, nul_line, |offset| {
                brief_occurrences.seek_line_number(offset, &mut cursor)
            });
        visible::apply_spans(
            self.compiled,
            &mut pattern_matches,
            &spans,
            &brief_occurrences.matches.place_counts,
        );
        if let Some(nul_line) = nul_line {
            self.recount_brief_visible(&brief_occurrences, &mut pattern_matches, nul_line)?;
        }
        let hits = VisiblePatterns::from_matches(self.compiled, &pattern_matches, &spans, nul_line);
        Ok(BriefMatches {
            hits,
            occurrences: brief_occurrences,
            nul_line,
        })
    }

    /// Recounts brief places on lines before the NUL from the lines the count already held,
    /// reading a line again only when its text was not kept.
    fn recount_brief_visible(
        self,
        brief: &BriefFileOccurrences,
        matches: &mut [PatternMatch],
        nul_line: LineNumber,
    ) -> Result<(), Error> {
        let reader = self.view.layout_reader();
        for (index, matched) in matches.iter_mut().enumerate() {
            let PatternMatch::Found {
                lines,
                occurrence_count,
            } = matched
            else {
                continue;
            };
            let mut counted = 0;
            let mut cursor = FoundLineCursor::default();
            for &line in lines.iter() {
                if line >= nul_line {
                    continue;
                }
                let text = if let Some((found_line, held)) =
                    brief.advance_to_line(line, &mut cursor)
                {
                    if let Some(run) = held {
                        brief
                            .buffers()
                            .slice_or_empty(run.buffer_index(), run.byte_start(), run.byte_end())
                            .to_owned()
                    } else if found_line.hash == RollingHash::default() {
                        reader
                            .read_line_after_file_check(found_line.bytes, found_line.read_start)?
                    } else {
                        reader.read_line(
                            found_line.bytes,
                            found_line.read_start,
                            found_line.hash,
                        )?
                    }
                } else {
                    continue;
                };
                counted += self
                    .compiled
                    .patterns
                    .count_in_line(index, LineTerminator::strip(&text));
            }
            *occurrence_count = counted;
        }
        Ok(())
    }

    /// What a scan of the whole file is asked for: what a sectioned find needs, and what a
    /// kept layout is to serve besides.
    fn scan_plan(self) -> ScanPlan {
        SECTION_PLAN | self.extra_plan
    }

    /// Inspect each chunk while it is in hand, on both the text and raw byte
    /// paths. Returns whether the full pattern search still needs to run; when
    /// it returns `false`, `exact_counts` holds the chunk's exact occurrence
    /// counts (left empty when all probed patterns missed, so zero extra
    /// allocations occur on single-literal misses or hand-offs).
    fn case_probe(
        self,
    ) -> impl Fn(
        &[u8],
        OffsetLookup<'_>,
        &mut Vec<PatternOccurrence>,
        &mut Vec<Span>,
        &mut Vec<usize>,
    ) -> bool
    + Sync {
        let patterns = &self.compiled.patterns;
        let probe = patterns.case_probe();
        let pattern_count = patterns.len();
        let has_other_forms = patterns.has_unprobed_forms();
        let probe_counts_exact = !has_other_forms && pattern_count > 1;
        move |bytes, offset_at, occurrences, spans, exact_counts| {
            let status = match &probe {
                Some(probe) => {
                    let count_target = if probe_counts_exact {
                        exact_counts.resize(pattern_count, 0);
                        Some(exact_counts.as_mut_slice())
                    } else {
                        None
                    };
                    probe.search(
                        bytes,
                        CASE_LINE_LIMIT,
                        count_target,
                        |pattern, start, case_match| {
                            let different_case = case_match == CaseMatch::DifferentCase;
                            if !different_case && has_other_forms {
                                // The original automaton will report this start along
                                // with the other spellings that must also be checked.
                                return;
                            }
                            let first = offset_at(start);
                            if different_case {
                                spans.push(Span::from_offsets(pattern, first, first, true));
                            } else {
                                occurrences.push(PatternOccurrence::new(pattern, first));
                            }
                        },
                    )
                }
                None => CaseProbeStatus::NeedsFullSearch,
            };
            status == CaseProbeStatus::NeedsFullSearch || has_other_forms
        }
    }

    /// Compile once per call, only for searches that can cross lines. Keep
    /// the original pattern number when ordinary literals occur alongside.
    fn span_search(self) -> Result<impl Fn(&ChunkText<'_>, &mut Vec<Span>) + Sync + 'a, Error> {
        let patterns = &self.compiled.patterns;
        let mut matchers = Vec::new();
        for index in 0..patterns.len() {
            if let Some(matcher) = patterns.compile_span_matcher(index)? {
                matchers.push((index, matcher));
            }
        }
        Ok(move |chunk: &ChunkText<'_>, spans: &mut Vec<Span>| {
            let text = chunk.as_str();
            for &(index, ref matcher) in &matchers {
                matcher.search(text, chunk.chunk().own_text_len(), |place, case_match| {
                    spans.push(Span::new(
                        index,
                        chunk,
                        place,
                        case_match == CaseMatch::DifferentCase,
                    ));
                });
            }
        })
    }

    /// Plain literals in a mixed call keep the original engine, which also handles the
    /// spelling without punctuation escapes.
    fn needs_start_search(self) -> bool {
        self.compiled.patterns.needs_start_search(self.needs_spans)
    }

    /// The longest stretch needed beyond a nominal seam, rounded out by the
    /// chunk reader to the end of the last line a phrase can reach.
    fn phrase_overlaps(self, layout: &Layout) -> Option<Vec<usize>> {
        let reader = self.view.reader();
        let threads = reader.split_thread_count(self.view.worker_pool());
        let offsets = layout.line_index();
        let nominals = reader.nominal_ranges(threads);
        let mut overlaps = vec![1; nominals.len()];
        for (index, nominal) in nominals.iter().enumerate() {
            let Some(line) = offsets.line_number(nominal.end()) else {
                continue;
            };
            let last = u32::try_from(self.compiled.wraps)
                .ok()
                .and_then(|count| line.as_u32().checked_add(count))
                .filter(|&last| last < layout.line_count())
                .and_then(|last| last.checked_add(1))
                .and_then(LineNumber::new)
                .and_then(|line| offsets.line_offset(line))
                .map_or_else(|| reader.stamp().len(), ByteOffset::as_u64);
            let Some(seam) = line
                .as_u32()
                .checked_add(1)
                .and_then(LineNumber::new)
                .and_then(|next| offsets.line_offset(next))
            else {
                continue;
            };
            let distance = last.saturating_sub(seam.as_u64());
            let bytes = usize::try_from(distance).ok()?;
            overlaps[index] = overlaps[index].max(bytes);
        }
        Some(overlaps)
    }

    /// Resolves occurrences on a layout, chooses what is shown of each pattern, and groups
    /// those lines by section.
    fn compose(
        self,
        layout: &Layout,
        found: FileOccurrences,
        render_options: RenderOptions,
    ) -> Result<FindOccurrences, Error> {
        let nul_line = layout.unexpected_nul_line();
        let patterns = &self.compiled.patterns;
        let line_of = |offset| layout.line_index().line_number(offset);
        let spans = LineSpans::resolve(
            &found.matches.spans,
            (!patterns.uses_regex_syntax()).then_some(layout),
            nul_line,
            line_of,
        );
        let mut matches = patterns.resolve_with_counts(
            found.matches.occurrences,
            &found.matches.place_counts,
            line_of,
        );
        visible::apply_spans(
            self.compiled,
            &mut matches,
            &spans,
            &found.matches.place_counts,
        );
        if nul_line.is_some() {
            self.recount_visible(layout, &mut matches, nul_line)?;
        }
        let hits = VisiblePatterns::from_matches(self.compiled, &matches, &spans, nul_line);
        FindComposer::new(self.view.layout_reader()).compose(
            layout,
            hits,
            render_options,
            found.retained.as_ref(),
        )
    }

    /// Places on lines before the NUL line. Search counts the whole file.
    fn recount_visible(
        self,
        layout: &Layout,
        matches: &mut [PatternMatch],
        nul_line: Option<LineNumber>,
    ) -> Result<(), Error> {
        let reader = self.view.layout_reader();
        for (index, matched) in matches.iter_mut().enumerate() {
            let PatternMatch::Found {
                lines,
                occurrence_count,
            } = matched
            else {
                continue;
            };
            if self.compiled.patterns.pattern_can_cross_lines(index) {
                let last_visible = nul_line
                    .and_then(|nul| nul.as_u32().checked_sub(1))
                    .and_then(LineNumber::new)
                    .or_else(|| LineNumber::new(layout.line_count()));
                if let Some(last_visible) = last_visible
                    && let Some(&first_visible) = lines.iter().find(|&&line| line <= last_visible)
                    && let Some(visible_range) = LineRange::new(first_visible, last_visible)
                {
                    let chunk = reader.read_decoding_chunk(layout, visible_range)?;
                    let text = chunk.text();
                    let raw = text.as_str();
                    let start_offset = layout
                        .line_index()
                        .line_offset(first_visible)
                        .and_then(|offset| text.lookup_text_byte_index(offset))
                        .unwrap_or(0);
                    let visible_text = raw.get(start_offset..).unwrap_or(raw);
                    *occurrence_count = self.compiled.patterns.count_starting_before(
                        index,
                        visible_text,
                        visible_text.len(),
                    );
                } else {
                    *occurrence_count = 0;
                }
                continue;
            }
            let visible: Vec<LineNumber> = lines
                .iter()
                .copied()
                .filter(|&line| nul_line.is_none_or(|nul_line| line < nul_line))
                .collect();
            let mut counted = 0;
            for range in LineRange::runs(&visible) {
                for location in layout.locations(range) {
                    counted += reader.read_text_with(&location, |text| {
                        text.split_inclusive('\n')
                            .map(|part| {
                                self.compiled
                                    .patterns
                                    .count_in_line(index, LineTerminator::strip(part))
                            })
                            .sum::<usize>()
                    })?;
                }
            }
            *occurrence_count = counted;
        }
        Ok(())
    }

    /// The find output, with the layout when the caller asked to keep it.
    fn finish(self, found: FindOccurrences, layout: Option<Layout>) -> SearchResult {
        SearchResult {
            found,
            layout: self.keep_layout.then_some(layout).flatten(),
        }
    }
}

/// What a sectioned find that searched first found and scanned: the places found, chunk after
/// chunk, and the layout its result is assembled on.
struct SearchScan {
    /// Coverage belongs to the layout: a section scan can fall back to the whole file.
    layout: Layout,
    /// Retention depends on density and budget, not just on layout coverage.
    found: FileOccurrences,
}

/// What one search gives: the find output, and the layout of the same file version when a
/// later read of the hit sections can use it.
pub struct SearchResult {
    found: FindOccurrences,
    layout: Option<Layout>,
}

impl SearchResult {
    /// The find output.
    #[must_use]
    pub fn found(&self) -> &FindOccurrences {
        &self.found
    }

    /// The find output, dropping the layout.
    #[must_use]
    pub fn into_found(self) -> FindOccurrences {
        self.found
    }

    /// The layout of the file version the search used, when the caller asked to keep it.
    #[must_use]
    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use crate::document::checksum::RangeHash;
    use crate::document::fixture::{
        OpenedDocument, chunked_brief_text, find_sections_and_read, opened,
    };
    use crate::document::layout::{LineNumber, ScanPlan};
    use crate::document::matcher::SectionTarget;
    use crate::document::output::RenderOptions;
    use crate::document::search::FOUND_TEXT_LINE_LIMIT;
    use crate::document::search::occurrences::FoundLineCursor;
    use crate::document::search::visible::PatternResolution;
    use crate::document::{Document, EditOptions, FindOptions};
    use crate::{DocumentOptions, Fingerpost};

    use super::{BriefMatches, FileLineOccurrences, FileOccurrences, FindComposer, Searcher};

    /// What `find -b` of `pattern` writes for `text`, worked out from the text alone: the line
    /// of the first NUL past the first 8192 bytes, from which on no hit is written; how many
    /// lines before it hold the pattern; the first 40 of them, each after its number without
    /// its newline; and the numbers of the rest.
    fn expected_brief(text: &str, pattern: &str) -> String {
        let nul = text
            .bytes()
            .skip(8192)
            .position(|byte| byte == 0)
            .map(|index| text[..8192 + index].matches('\n').count() + 1);
        let found: Vec<(usize, &str)> = (1..)
            .zip(text.split_inclusive('\n'))
            .filter(|(number, line)| line.contains(pattern) && nul.is_none_or(|nul| *number < nul))
            .collect();
        let (shown, rest) = found.split_at(found.len().min(40));
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for &(number, _) in rest {
            match runs.last_mut() {
                Some((_, last)) if *last + 1 == number => *last = number,
                _ => runs.push((number, number)),
            }
        }
        let mut expected = String::new();
        if let Some(nul) = nul {
            writeln!(
                expected,
                "@error text {nul} not valid: binary from this line on"
            )
            .unwrap();
        }
        let places: usize = found
            .iter()
            .map(|(_, line)| line.matches(pattern).count())
            .sum();
        if places == found.len() {
            writeln!(
                expected,
                "@pattern hits={} {pattern} match=inline",
                found.len()
            )
            .unwrap();
        } else {
            writeln!(
                expected,
                "@pattern hits={} count={places} {pattern} match=inline",
                found.len()
            )
            .unwrap();
        }
        for &(number, line) in shown {
            let content = line
                .strip_suffix('\n')
                .map_or(line, |line| line.strip_suffix('\r').unwrap_or(line));
            writeln!(expected, "{number}: {content}").unwrap();
        }
        if !runs.is_empty() {
            expected.push_str("@more text ");
            for (index, (first, last)) in runs.iter().enumerate() {
                let comma = if index == 0 { "" } else { "," };
                if first == last {
                    write!(expected, "{comma}{first}").unwrap();
                } else {
                    write!(expected, "{comma}{first}-{last}").unwrap();
                }
            }
            expected.push('\n');
        }
        expected
    }

    #[test]
    fn brief_find_over_chunks_writes_the_same_on_any_number_of_threads() {
        let dir = tempfile::TempDir::new().unwrap();
        let patterns = ["€—".to_owned()];
        for nul in [false, true] {
            let text = chunked_brief_text(nul);
            let path = dir.path().join(if nul { "nul.md" } else { "clean.md" });
            std::fs::write(&path, &text).unwrap();
            let expected = expected_brief(&text, "€—");
            assert_eq!(expected.starts_with("@error"), nul);
            let last_line = text.matches('\n').count() + 1;
            assert_eq!(expected.ends_with(&format!(",{last_line}\n")), !nul);
            for threads in [Some(1), Some(2), Some(4), None] {
                let document_held = OpenedDocument::new(Fingerpost::new().threads(threads));
                let document = document_held.open(&path).unwrap();
                let thread_count = document.view().worker_pool().threads().get();
                assert!(document.view().reader().nominal_count(thread_count) > 1);
                let found = document
                    .find(
                        &FindOptions::new(&patterns),
                        RenderOptions::new().brief(true).line_number(true),
                    )
                    .unwrap()
                    .to_string();
                let first_different = found
                    .lines()
                    .zip(expected.lines())
                    .position(|(left, right)| left != right);
                assert!(
                    found == expected,
                    "{threads:?} threads, nul {nul}: line {first_different:?} differs"
                );
            }
        }
    }

    #[test]
    fn brief_find_past_the_copy_limit_reads_again_only_the_lines_it_writes() {
        let dir = tempfile::TempDir::new().unwrap();
        let patterns = [
            "€—".to_owned(),
            "line 1".to_owned(),
            "line 15000".to_owned(),
            "in the middle".to_owned(),
        ];
        let parsed = FindOptions::new(&patterns).parse().unwrap();
        let render_options = RenderOptions::new().brief(true);
        for nul in [false, true] {
            let path = dir.path().join(if nul { "nul.md" } else { "clean.md" });
            std::fs::write(&path, chunked_brief_text(nul)).unwrap();
            let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(4)));
            let document = document_held.open(&path).unwrap();
            let searcher = Searcher::new(document.view(), &parsed);
            let compose = || {
                let brief = searcher.brief_matches().unwrap();
                FindComposer::new(document.view().layout_reader())
                    .compose_brief(brief, render_options)
                    .unwrap()
                    .to_string()
            };
            let BriefMatches {
                hits,
                occurrences,
                nul_line,
            } = searcher.brief_matches().unwrap();
            let (visible, resolutions) = hits.into_parts();
            let mut cursor = FoundLineCursor::default();
            let mut shown = Vec::new();
            for resolution in &resolutions {
                if let PatternResolution::Found(found) = resolution {
                    shown.extend_from_slice(visible.shown_lines(found));
                }
            }
            shown.sort_unstable();
            shown.dedup();
            let mut found_shown = 0;
            for &number in &shown {
                if occurrences.advance_to_line(number, &mut cursor).is_some() {
                    found_shown += 1;
                }
            }
            assert_eq!(nul_line.is_some(), nul);
            let mut expected = std::collections::BTreeSet::new();
            let mut requested = 0;
            let mut found_line_count = 0;
            for resolution in &resolutions {
                let PatternResolution::Found(found) = resolution else {
                    continue;
                };
                let before_nul = visible.lines(found);
                assert!(
                    before_nul
                        .iter()
                        .all(|&number| nul_line.is_none_or(|nul_line| number < nul_line))
                );
                found_line_count += before_nul.len();
                requested += before_nul.len().min(FOUND_TEXT_LINE_LIMIT);
                expected.extend(before_nul.iter().copied().take(FOUND_TEXT_LINE_LIMIT));
            }
            assert!(found_shown < requested, "some lines are shared");
            assert_eq!(found_shown, expected.len());
            assert!(found_line_count > 1000 * FOUND_TEXT_LINE_LIMIT);
            assert!(found_shown <= FOUND_TEXT_LINE_LIMIT * patterns.len());
            let held = compose();
            assert_eq!(compose(), held, "{nul}");
            assert_eq!(
                document
                    .find(&FindOptions::new(&patterns), render_options)
                    .unwrap()
                    .to_string(),
                held
            );
        }
    }

    /// The limit of the MCP server.
    const LIMIT: Option<u64> = Some(32 * 1024);

    fn find_with(document: &Document<'_>, options: &FindOptions<'_>, limit: Option<u64>) -> String {
        document
            .find(options, RenderOptions::new().limit(limit).line_number(true))
            .unwrap()
            .to_string()
    }

    #[test]
    fn regex_line_numbers_across_sixteen_mib() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("large.md");
        let padding = format!("{}\n", "x".repeat(1023));
        let mut text = padding.repeat(16_383);
        text.push_str(&"x".repeat(1018));
        text.push_str("\n€AA");
        // The LF at the nominal boundary ends the last own line on one thread.
        assert_eq!(text.len(), 16 << 20);
        text.push_str("\n—BB\n");
        text.push_str(&padding.repeat(4096));
        std::fs::write(&path, text)?;

        for (pattern, expected_prefix, expected_contains) in [
            (
                r"\s+",
                "@pattern hits=20482 \\s+ match=inline\n1: ",
                "@more text 32-20482\n",
            ),
            (
                r"€AA\n—BB",
                "@pattern hits=1 €AA\\n—BB match=wrapped\n16384- ",
                "\n16385: €AA\n16386: —BB\n16387- ",
            ),
        ] {
            let patterns = [pattern.to_owned()];
            let options = FindOptions::new(&patterns).regex(true);
            let render = RenderOptions::new().limit(LIMIT).line_number(true);
            let mut expected = None;
            for threads in [1, 4] {
                let fingerpost = Fingerpost::new().threads(Some(threads));
                let document = fingerpost.open(&path)?;
                let result = document.find(&options, render)?;
                assert!(!result.has_failures());
                let output = result.to_string();
                assert!(output.starts_with(expected_prefix), "{output}");
                assert!(output.contains(expected_contains), "{output}");
                assert_eq!(expected.get_or_insert_with(|| output.clone()), &output);
            }
        }
        Ok(())
    }

    #[test]
    fn multiline_hits_survive_chunk_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("seams.md");
        let mib = 1024 * 1024;
        let padding = format!("{}\n", "x".repeat(1023));
        let mut text = String::from("# T\n");
        for boundary in [4 * mib, 8 * mib] {
            while text.len() + padding.len() < boundary - 6 {
                text.push_str(&padding);
            }
            text.push_str(&"x".repeat(boundary - 7 - text.len()));
            text.push_str("\nSEAM_A\nSEAM_B\n");
            text.push_str(&" ".repeat(2048));
            text.push_str("SEAM_C\n");
        }
        text.push_str(&padding.repeat(2048));
        std::fs::write(&path, &text).unwrap();
        let cases = [
            ("SEAM_A SEAM_B", false, 2),
            ("SEAM_A SEAM_B SEAM_C", false, 2),
            ("SEAM_A\nSEAM_B", false, 2),
            (r"SEAM_A\nSEAM_B", true, 2),
            (r"SEAM_A\s+SEAM_B", true, 2),
            (r"\ASEAM_B", true, 0),
        ];
        for (pattern, regex, hits) in cases {
            let patterns = [pattern.to_owned()];
            let options = FindOptions::new(&patterns).regex(regex);
            let mut expected = None;
            for threads in [1, 4] {
                let fingerpost = Fingerpost::new().threads(Some(threads));
                let document = fingerpost.open(&path).unwrap();
                for brief in [false, true, false] {
                    let render = RenderOptions::new()
                        .brief(brief)
                        .limit(LIMIT)
                        .line_number(true);
                    let result = document.find(&options, render).unwrap();
                    let output = result.to_string();
                    assert_eq!(result.has_failures(), hits == 0, "{pattern:?}: {output}");
                    assert!(output.contains(&format!("hits={hits} ")), "{output}");
                    assert_eq!(output.matches(": SEAM_A\n").count(), hits, "{output}");
                    assert_eq!(output.matches(": SEAM_B\n").count(), hits, "{output}");
                    let c_hits = output
                        .lines()
                        .filter(|line| {
                            line.split_once(": ")
                                .is_some_and(|(_, text)| text.trim_start() == "SEAM_C")
                        })
                        .count();
                    assert_eq!(
                        c_hits,
                        if pattern.ends_with("SEAM_C") { hits } else { 0 },
                        "{output}"
                    );
                    assert_eq!(
                        output.matches("SEAM_C\n").count(),
                        if brief { c_hits } else { hits },
                        "{output}"
                    );
                    assert_eq!(output.contains("match=wrapped"), hits != 0, "{output}");
                    if !brief {
                        assert_eq!(expected.get_or_insert_with(|| output.clone()), &output);
                    }
                }
            }
        }
    }

    /// A Markdown file of more than 8 MiB, read in several chunks: front matter, closed or
    /// not, then sections, each an ATX or a setext heading, a paragraph, a subsection, every
    /// fifth one a fenced code block of 40 lines, and a list whose first items are the same
    /// in every section, every fourth one with CRLF endings. `needle` is on exactly `found_line_count`
    /// lines, one in each of `found_line_count` sections spread over the file: a list's first item,
    /// followed by items found in every section, or a heading line, a line of code or of the
    /// paragraph. With
    /// `bom`, the file starts with a byte order mark.
    fn sectioned_text(found_line_count: usize, front_matter_closed: bool, bom: bool) -> String {
        const SECTIONS: usize = 11_000;
        let needles: Vec<usize> = (0..found_line_count)
            .map(|hit| hit * SECTIONS / found_line_count)
            .collect();
        let mut text = String::new();
        if bom {
            text.push('\u{feff}');
        }
        text.push_str("---\ntitle: notes\n");
        if front_matter_closed {
            text.push_str("---\n");
        }
        text.push('\n');
        for section in 0..SECTIONS {
            let has_fence = section % 5 == 0;
            let place = needles.binary_search(&section).ok().map(|hit| {
                if hit % 5 == 3 && !has_fence {
                    2
                } else {
                    hit % 5
                }
            });
            let at = |wanted: usize| place == Some(wanted);
            let mark = |place: usize| if at(place) { " needle" } else { "" };
            let ending = if section % 4 == 0 { "\r\n" } else { "\n" };
            if section % 7 == 3 {
                write!(text, "Part {section}{}\n=========\n\n", mark(1)).unwrap();
            } else {
                write!(text, "# Part {section}{}\n\n", mark(1)).unwrap();
            }
            for line in 0..8 {
                let words = if line == 4 { mark(2) } else { "" };
                writeln!(text, "Paragraph {line} of part {section}{words} with some filler words to fill the line.").unwrap();
            }
            write!(text, "\n## Sub {section}\n\n").unwrap();
            if has_fence {
                text.push_str("```sh\n");
                for line in 0..40 {
                    let words = if line == 20 { mark(3) } else { "" };
                    writeln!(text, "fingerpost find part {section} step {line}{words}").unwrap();
                }
                text.push_str("```\n\n");
            }
            let first = if at(0) || at(4) {
                "- needle item"
            } else {
                "- first item"
            };
            writeln!(
                text,
                "{first}{ending}- common two{ending}- common three{ending}- varying {}{ending}- tail {section}{ending}",
                section % 3
            )
            .unwrap();
        }
        assert!(text.len() > 9 * 1024 * 1024, "{}", text.len());
        assert_eq!(text.matches("needle").count(), found_line_count);
        text
    }

    #[test]
    fn case_suggestions_do_not_read_the_file_a_second_time() {
        let text = format!("{}Needle\n", "plain text\n".repeat(20_000));
        let (_dir, document_held, document_path) =
            opened("case.txt", &text, Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&document_path).unwrap();
        let patterns = ["needle".to_owned()];
        let output = find_with(&document, &FindOptions::new(&patterns), None);
        assert_eq!(
            output,
            "@error pattern hits=0 needle not found\n@similar pattern different case: lines=20001\n"
        );
    }

    #[test]
    fn scope_failure_never_invokes_the_pattern_search() {
        let (_dir, document_held, document_path) = opened(
            "scope.md",
            "# Part\nword\n# Part\nother\n",
            Fingerpost::new(),
        );
        let document = document_held.open(&document_path).unwrap();
        let patterns = ["word".to_owned()];
        for heading in ["Part", "Missing"] {
            let compiled = FindOptions::new(&patterns)
                .section(heading)
                .parse()
                .unwrap();
            let view = document.view();
            let searcher = Searcher::new(view, &compiled);
            let layout = view
                .scan_layout(super::SECTION_PLAN | ScanPlan::NORMALIZED_HEADINGS)
                .unwrap();
            let parsed = SectionTarget::parse(heading, view.format());
            let result = searcher
                .search_section(&layout, heading, parsed, RenderOptions::new(), |_| {
                    panic!("an unresolved scope was searched")
                })
                .unwrap();
            assert!(result.has_failures());
            assert!(
                result
                    .to_string()
                    .starts_with(&format!("@error section {heading} "))
            );
        }
    }

    #[test]
    fn spaceless_literal_never_takes_the_range_or_whole_file_regex_path() {
        let text = sectioned_text(3, true, false);
        let (_dir, document_held, document_path) =
            opened("fast.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&document_path).unwrap();
        let raw = ["needle".to_owned()];
        let parsed = FindOptions::new(&raw).parse().unwrap();
        let searcher = Searcher::new(document.view(), &parsed);
        assert!(searcher.should_search_first());
        assert!(!searcher.needs_spans);
        assert!(!parsed.patterns.uses_regex_syntax());
        assert_eq!(searcher.overlap_bytes, Some(0));
        let counted = searcher
            .search_and_count_lines(searcher.overlap_bytes, false)
            .unwrap();
        assert!(counted.chunks.len() > 1);
        let found =
            FileLineOccurrences::join(counted.chunks, document.view().reader(), None).unwrap();
        assert_eq!(found.matches.occurrences.len(), 3);
        assert!(found.matches.spans.is_empty());
        let raw_phrase = ["needle item".to_owned()];
        let phrase = FindOptions::new(&raw_phrase).parse().unwrap();
        assert!(Searcher::new(document.view(), &phrase).needs_spans);
    }

    #[test]
    fn section_search_switches_to_a_full_scan_after_64_matching_lines() {
        let patterns = ["needle".to_owned()];
        let options = FindOptions::new(&patterns);
        let parsed = options.parse().unwrap();
        for (found_line_count, front_matter_closed, bom) in
            [(64, true, true), (65, true, false), (30, false, false)]
        {
            let text = sectioned_text(found_line_count, front_matter_closed, bom);
            let line_count = u32::try_from(text.lines().count()).unwrap();
            let (_dir, document_held, document_path) =
                opened("sections.md", &text, Fingerpost::new().threads(Some(4)));
            let document = document_held.open(&document_path).unwrap();
            assert!(Searcher::new(document.view(), &parsed).should_search_first());
            let counted = Searcher::new(document.view(), &parsed)
                .search_then_scan(RenderOptions::new())
                .unwrap()
                .unwrap();
            let middle = LineNumber::new(line_count / 2 + 3).unwrap();
            let layout = counted.layout;
            let full = found_line_count > Searcher::SECTION_SCAN_LINE_LIMIT;
            assert_eq!(layout.covers_whole_file(), full, "{found_line_count}");
            assert_eq!(layout.line_count(), line_count);
            assert_eq!(layout.line_index().line_offset(middle).is_some(), full);
            for limit in [None, Some(1500), Some(20_000)] {
                let render_options = RenderOptions::new().limit(limit).line_number(true);
                let scanned = Searcher::new(document.view(), &parsed)
                    .run_with_layout(render_options)
                    .unwrap()
                    .into_found()
                    .to_string();
                if limit.is_none() {
                    assert!(scanned.contains(": - needle item\n"), "{found_line_count}");
                }
                assert!(
                    !scanned.contains("- varying"),
                    "{found_line_count} {limit:?}"
                );
                assert_eq!(
                    find_with(&document, &options, limit),
                    scanned,
                    "{found_line_count} {limit:?}"
                );
            }
        }
    }

    /// A find of a rare literal in a Markdown file of several chunks searches first and
    /// classifies only the section that holds it; the sections of its hits that follow are
    /// what `read` gives of them on the whole file.
    #[test]
    fn sections_of_a_find_that_searched_first_read_as_on_the_whole_file() {
        let mut text = String::from("# Start\nfirst\n");
        let filler = format!("{}\n", "filler words for the scan ".repeat(3));
        while text.len() < 9 * 1024 * 1024 {
            text.push_str(&filler);
        }
        text.push_str("# Target\nrare needle here\n## Inner\ninner body\n# After\nlast\n");
        let (_dir, document_held, document_path) =
            opened("big.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&document_path).unwrap();
        let patterns = ["needle".to_owned()];
        let parsed = FindOptions::new(&patterns).whole(true).parse().unwrap();
        let searcher = Searcher::new(document.view(), &parsed);
        assert!(searcher.should_search_first());
        let scan = searcher
            .search_then_scan(RenderOptions::new())
            .unwrap()
            .unwrap();
        assert!(!scan.layout.covers_whole_file());
        for limit in [None, LIMIT] {
            let (with, plain, read) = find_sections_and_read(&document, "needle", "Target", limit);
            assert!(plain.contains("@section "), "{plain}");
            assert!(read.ends_with("@text\n# Target\nrare needle here\n## Inner\ninner body\n"));
            assert_eq!(with, format!("{plain}{read}"), "{limit:?}");
        }
    }

    #[test]
    fn sparse_find_keeps_chunk_checksums_for_the_layout_scan_only() {
        let mut text = String::from("# Start\nfirst\n");
        let filler = format!("{}\n", "filler words for the scan ".repeat(3));
        while text.len() < 9 * 1024 * 1024 {
            text.push_str(&filler);
        }
        text.push_str("# Target\nrare needle here\n# After\nlast\n");
        let (_dir, document_held, document_path) =
            opened("sparse-find.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held
            .open_with(
                &document_path,
                DocumentOptions::new().encoding(Some("utf-8")),
            )
            .unwrap();
        let patterns = ["needle".to_owned()];
        let parsed = FindOptions::new(&patterns).parse().unwrap();
        let searcher = Searcher::new(document.view(), &parsed);
        assert!(searcher.should_search_first());
        let counted = searcher
            .search_and_count_lines(searcher.overlap_bytes, false)
            .unwrap();
        RangeHash::assert_coverage(&counted.summary.checksums, text.len() as u64);
        let brief = searcher
            .search_and_count_lines(searcher.overlap_bytes, true)
            .unwrap();
        assert!(brief.summary.checksums.is_empty());
        let output = document
            .find(&FindOptions::new(&patterns), RenderOptions::new())
            .unwrap()
            .to_string();
        assert!(output.contains("rare needle here"), "{output}");
    }

    #[test]
    fn regex_file_of_one_chunk_or_another_format_searches_while_it_scans() {
        let text = sectioned_text(3, true, false);
        let patterns = ["needle".to_owned()];
        let options = FindOptions::new(&patterns);
        let (_dir, document_held, document_path) =
            opened("sections.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&document_path).unwrap();
        assert!(Searcher::new(document.view(), &options.parse().unwrap()).should_search_first());
        assert!(
            Searcher::new(
                document.view(),
                &options.ignore_case(true).whole_word(true).parse().unwrap()
            )
            .should_search_first()
        );
        assert!(
            !Searcher::new(document.view(), &options.regex(true).parse().unwrap())
                .should_search_first()
        );
        let (_dir, plain_held, plain_path) =
            opened("sections.txt", &text, Fingerpost::new().threads(Some(4)));
        let plain = plain_held.open(&plain_path).unwrap();
        assert!(!Searcher::new(plain.view(), &options.parse().unwrap()).should_search_first());
        let other_encoding = document_held
            .open_with(&document_path, DocumentOptions::new().encoding(Some("gbk")))
            .unwrap();
        assert!(
            !Searcher::new(other_encoding.view(), &options.parse().unwrap()).should_search_first()
        );
        let (_dir, small_held, small_path) = opened(
            "notes.md",
            "# Notes\nneedle\n",
            Fingerpost::new().threads(Some(4)),
        );
        let small = small_held.open(&small_path).unwrap();
        assert!(!Searcher::new(small.view(), &options.parse().unwrap()).should_search_first());
    }

    #[test]
    fn matching_lines_in_overlapping_chunks_count_once() {
        let mut text = String::new();
        let mut expected = Vec::new();
        let mut line = 0u32;
        let mut number = 0u32;
        while text.len() < 9 * 1024 * 1024 {
            number += 1;
            line += 1;
            let needle = if number.is_multiple_of(7000) {
                expected.push(LineNumber::new(line).unwrap());
                " needle"
            } else {
                ""
            };
            let ending = if number.is_multiple_of(5) {
                "\r\n"
            } else {
                "\n"
            };
            write!(text, "row {number}{needle} of the file{ending}").unwrap();
            if number.is_multiple_of(4) {
                text.push('\n');
                line += 1;
            }
        }
        assert!(expected.len() <= Searcher::SECTION_SCAN_LINE_LIMIT);
        let (_dir, document_held, document_path) =
            opened("runs.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&document_path).unwrap();
        let raw = ["needle".to_owned()];
        let patterns = FindOptions::new(&raw).parse().unwrap();
        let scanned = Searcher::new(document.view(), &patterns)
            .run_with_layout(RenderOptions::new())
            .unwrap()
            .into_found()
            .to_string();
        for overlap in [0, 256 * 1024] {
            let options = document.view().layout_options(
                ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
            );
            let counted = Searcher::new(document.view(), &patterns)
                .search_and_count_lines(Some(overlap), false)
                .unwrap();
            assert!(counted.chunks.len() > 4);
            let summary = counted.summary;
            let found = FileLineOccurrences::join(
                counted.chunks,
                document.view().reader(),
                summary.unexpected_nul_line,
            )
            .unwrap();
            assert_eq!(found.lines, expected, "{overlap}");
            assert_eq!(found.matches.occurrences.len(), expected.len(), "{overlap}");
            let layout = document
                .view()
                .scanner()
                .scan_sections(options, &found.lines, &summary)
                .unwrap();
            let composed = Searcher::new(document.view(), &patterns)
                .compose(
                    &layout,
                    FileOccurrences {
                        matches: found.matches,
                        retained: None,
                    },
                    RenderOptions::new(),
                )
                .unwrap()
                .to_string();
            assert_eq!(composed, scanned, "{overlap}");
        }
    }

    #[test]
    fn find_aa_on_aaa_counts_two_overlapping_places_on_one_line() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("aaa.txt");
        std::fs::write(&path, b"aaa\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let patterns = ["aa".to_owned()];
        let output = document
            .find(
                &FindOptions::new(&patterns),
                RenderOptions::new().line_number(true),
            )
            .unwrap()
            .to_string();
        assert!(
            output.contains("@pattern hits=1 count=2 aa match=inline"),
            "{output}"
        );
    }

    #[test]
    fn edit_all_aa_on_aaa_replaces_one_nonoverlapping_place() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("aaa.txt");
        std::fs::write(&path, b"aaa\n").unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let output = document
            .edit(
                &EditOptions::new().edit_all(None, "aa", "X"),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(output.contains("count=1"), "{output}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "Xa\n");
    }

    #[test]
    fn late_nul_keeps_overlapping_find_count_of_aa_on_aaa() {
        let mut bytes = b"aaa\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 8200));
        bytes.push(b'\n');
        bytes.push(0);
        bytes.extend_from_slice(b"tail\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("nul.txt");
        std::fs::write(&path, &bytes).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let patterns = ["aa".to_owned()];
        let output = document
            .find(
                &FindOptions::new(&patterns),
                RenderOptions::new().line_number(true),
            )
            .unwrap()
            .to_string();
        assert!(
            output.contains("count=2"),
            "late NUL recount dropped overlapping places: {output}"
        );
    }

    #[test]
    fn case_suggestions_do_not_count_as_hits_or_change_density() {
        let mut text = String::from("# Start\n");
        let filler = format!("{}\n", "filler words for the scan ".repeat(3));
        while text.len() < 9 * 1024 * 1024 {
            text.push_str(&filler);
        }
        for _ in 0..80 {
            text.push_str("Needle only here\n");
        }
        text.push_str("# Target\nneedle here\n");
        let (_dir, document_held, document_path) =
            opened("case-density.md", &text, Fingerpost::new().threads(Some(4)));
        let document = document_held.open(&document_path).unwrap();
        let patterns = ["needle".to_owned()];
        let parsed = FindOptions::new(&patterns).parse().unwrap();
        let searcher = Searcher::new(document.view(), &parsed);
        assert!(searcher.should_search_first());
        let scan = searcher
            .search_then_scan(RenderOptions::new())
            .unwrap()
            .unwrap();
        assert!(
            !scan.layout.covers_whole_file(),
            "case-only lines pushed the find over the 64-line scan"
        );
        let output = document
            .find(
                &FindOptions::new(&patterns),
                RenderOptions::new().line_number(true),
            )
            .unwrap()
            .to_string();
        assert!(
            output.contains("@pattern hits=1 needle match=inline"),
            "{output}"
        );
        assert!(!output.contains("hits=81"), "{output}");
        let miss = document
            .find(&FindOptions::new(&["zzz".to_owned()]), RenderOptions::new())
            .unwrap()
            .to_string();
        assert!(
            miss.contains("@error pattern hits=0 zzz not found"),
            "{miss}"
        );
        let case_miss = document
            .find(
                &FindOptions::new(&["NEEDLE".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(case_miss.contains("different case:"), "{case_miss}");
        assert!(case_miss.contains("hits=0"), "{case_miss}");
    }

    #[test]
    fn decoding_prefix_does_not_inflate_section_place_counts() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x1b$B");
        bytes.extend_from_slice("needle needle\n".as_bytes());
        bytes.extend_from_slice(b"\x1b(B");
        bytes.extend_from_slice(b"# Target\nneedle\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("prefix.md");
        std::fs::write(&path, &bytes).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held
            .open_with(&path, DocumentOptions::new().encoding(Some("iso-2022-jp")))
            .unwrap();
        let output = document
            .find(
                &FindOptions::new(&["needle".to_owned()]).section("Target"),
                RenderOptions::new().line_number(true),
            )
            .unwrap()
            .to_string();
        assert!(
            output.contains("@pattern hits=1 needle match=inline"),
            "{output}"
        );
        assert!(
            !output.contains("count="),
            "prefix places were counted in the section: {output}"
        );
    }

    #[test]
    fn prefix_and_late_nul_together_keep_visible_counts() {
        let mut bytes = b"aaa\n".to_vec();
        bytes.extend(std::iter::repeat_n(b'x', 8200));
        bytes.push(b'\n');
        bytes.push(0);
        bytes.extend_from_slice(b"aa\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("prefix-nul.txt");
        std::fs::write(&path, &bytes).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let output = document
            .find(
                &FindOptions::new(&["aa".to_owned()]),
                RenderOptions::new().line_number(true),
            )
            .unwrap()
            .to_string();
        assert!(output.contains("count=2"), "{output}");
        assert!(output.contains("hits=1"), "{output}");
        assert!(!output.contains("hits=2"), "{output}");
    }

    #[test]
    fn find_whole_without_a_cache_reads_the_file_once_when_the_layout_serves() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(
            &path,
            "# Notes\nfirst line\n## Part\nsecond line\nthird line\n",
        )
        .unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let patterns = ["second".to_owned()];
        let with = document
            .find(
                &FindOptions::new(&patterns).whole(true),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let plain = document
            .find(&FindOptions::new(&patterns), RenderOptions::new())
            .unwrap()
            .to_string();
        assert!(with.starts_with(&plain), "{with}");
    }
}
