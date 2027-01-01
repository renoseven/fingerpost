// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Planning edits, checking their cuts against the file and preparing splices.

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::ChunkText;
use crate::document::fingerprint::Fingerprint;
use crate::document::layout::{Heading, Layout, LineNumber, LineRange, SectionSummary};
use crate::document::matcher::{LineLabels, MatchedText, TextMatch};
use crate::document::output::{
    Budgeted, FingerprintCheck, HeadingNotUnique, RenderOptions, ScopeHeadingNotFound,
};
use crate::document::splice::{EncodableText, SpliceCut};

use super::result::{EditFailure, FailedEdit, FailureSite, SectionFingerprint, TextFailure};
use super::{EditMatch, EditTarget, UnresolvedScope};

/// The initial decision from the scan, before reading the lines back to check the cuts.
#[derive(Debug)]
pub enum EditPlan<'a> {
    /// Non-overlapping spans in file order, still subject to [`check_cuts`].
    Candidates(Vec<EditSpan<'a>>),
    /// Some edit cannot be made, and why, edit by edit.
    Failed(Vec<FailedEdit>),
}

impl<'a> EditPlan<'a> {
    /// Whether the edits of `targets`, landing on `layout` as `edit_matches` say, can all be made,
    /// `closest` being the lines most like each old text found nowhere, if any. What checking a
    /// fingerprint found is made out as `render_options` writes it. For each edit, the first
    /// that fails gives its failure:
    ///
    /// 1. The landing: the heading on one section, if the edit has one, and the old text
    ///    found once and complete within it, as given or without its line labels, or, for an
    ///    edit of every place, found as given there at least once, each place a span. A miss
    ///    shows candidates outside the section or `closest`; unconfirmed uniqueness shows the
    ///    candidate ranges; a place found only with whitespace taken loosely shows its lines.
    /// 2. For an old text found without its line labels, the new text has labels on every
    ///    line, which are taken off, or on none.
    /// 3. The lines to edit decode in the file's encoding.
    /// 4. The file's encoding writes every character of the new text.
    ///
    /// Then no two spans may take out the same bytes or start at the same place; each edit
    /// gives its first overlap only. Text that
    /// ends with a newline replaced by a new text that does not joins the next line to it,
    /// which is edited too; a newline both start with stays.
    #[must_use]
    pub fn new(
        layout: &Layout,
        targets: &'a [EditTarget<'a>],
        edit_matches: Vec<EditMatch<'_>>,
        closest: &[Option<LineRange>],
        render_options: RenderOptions,
    ) -> Self {
        let is_numbered = targets.len() > 1;
        let mut failures = Vec::new();
        let mut spans = Vec::with_capacity(targets.len());
        for (index, ((target, edit_match), closest)) in targets
            .iter()
            .zip(edit_matches)
            .zip(closest.iter().copied())
            .enumerate()
        {
            let number = is_numbered.then_some(index + 1);
            let failure = match edit_match {
                EditMatch::Unresolved(unresolved) => {
                    Self::scope_failure(layout, target, unresolved, render_options)
                }
                EditMatch::Text { text_match, .. } => match text_match {
                    TextMatch::Found(matched) => {
                        match Self::span(layout, target, matched, None, index) {
                            Ok(span) => {
                                spans.push(span);
                                continue;
                            }
                            Err(failure) => failure,
                        }
                    }
                    TextMatch::FoundEvery(places) => {
                        match Self::every_span(layout, target, &places, index) {
                            Ok(mut every) => {
                                spans.append(&mut every);
                                continue;
                            }
                            Err(failure) => failure,
                        }
                    }
                    missed => EditFailure::Old(Self::text_failure(
                        layout,
                        target.heading_text(),
                        missed,
                        closest,
                    )),
                },
                EditMatch::Passage {
                    search_range,
                    start,
                    end,
                } => match (start, end) {
                    (TextMatch::Found(start), TextMatch::Found(end))
                        if !target.is_limited_by_fingerprint() =>
                    {
                        Self::passage_without_fingerprint(layout, search_range, &start, &end)
                    }
                    (TextMatch::Found(start), TextMatch::Found(end)) => {
                        match Self::span(layout, target, start, Some(end), index) {
                            Ok(span) => {
                                spans.push(span);
                                continue;
                            }
                            Err(failure) => failure,
                        }
                    }
                    (TextMatch::Found(_), missed) => EditFailure::End(Self::text_failure(
                        layout,
                        target.heading_text(),
                        missed,
                        closest,
                    )),
                    (missed, _) => EditFailure::Old(Self::text_failure(
                        layout,
                        target.heading_text(),
                        missed,
                        closest,
                    )),
                },
            };
            failures.push(FailedEdit { number, failure });
        }
        spans.sort_by_key(|span| (span.cut_bytes.start(), span.cut_bytes.end()));
        failures.extend(Self::overlaps(&spans, is_numbered));
        if failures.is_empty() {
            failures.extend(Self::joined_run_failures(layout, &mut spans, is_numbered));
        }
        if failures.is_empty() {
            return Self::Candidates(spans);
        }
        failures.sort_by_key(|failed| failed.number);
        Self::Failed(failures)
    }

    /// Why the edit of `target` cannot be made when `unresolved` tells that no one section is
    /// the one it is limited to: its heading as written, or the check of its fingerprint, as
    /// `render_options` writes it.
    fn scope_failure(
        layout: &Layout,
        target: &EditTarget<'_>,
        unresolved: UnresolvedScope<'_>,
        render_options: RenderOptions,
    ) -> EditFailure {
        let heading = || target.heading_text().unwrap_or_default().to_owned();
        match unresolved {
            UnresolvedScope::HeadingNotFound { similar } => EditFailure::HeadingNotFound(
                ScopeHeadingNotFound::new(heading(), similar, layout.format()),
            ),
            UnresolvedScope::HeadingNotUnique { sections } => {
                EditFailure::HeadingNotUnique(HeadingNotUnique::new(heading(), sections))
            }
            UnresolvedScope::SectionNotAsTaken { fingerprint, found } => {
                EditFailure::SectionNotAsTaken {
                    check: Box::new(Budgeted {
                        item: FingerprintCheck::new(layout, fingerprint, &found, render_options),
                        is_included: false,
                    }),
                    render_options,
                }
            }
        }
    }

    /// Why a text sought within the section of `heading`, or of a passage's fingerprint
    /// without one, cannot be edited when it landed as `text_match`, `closest` being the
    /// lines most like it when it is found nowhere: found only with its whitespace taken
    /// loosely, its uniqueness unconfirmed, or not found, with the candidates outside that
    /// section or `closest`. A place found is taken by the caller before; here it is taken as
    /// not found.
    fn text_failure(
        layout: &Layout,
        heading: Option<&str>,
        text_match: TextMatch,
        closest: Option<LineRange>,
    ) -> TextFailure {
        match text_match {
            TextMatch::FoundLoosely { lines } => TextFailure::WhitespaceDiffers {
                lines,
                sites: vec![FailureSite::exact(layout, lines)],
            },
            TextMatch::UniquenessUnconfirmed {
                lines: candidate_ranges,
            } => TextFailure::UniquenessUnconfirmed {
                candidate_starts: candidate_ranges
                    .iter()
                    .map(|candidate_range| LineRange::from(candidate_range.start()))
                    .collect(),
                sites: FailureSite::list(layout, &candidate_ranges),
            },
            TextMatch::CandidatesOutsideScope {
                lines: candidate_ranges,
            } => TextFailure::NotFound {
                heading: heading.map(str::to_owned),
                sites: FailureSite::list(layout, &candidate_ranges),
            },
            TextMatch::NotFound | TextMatch::Found(_) | TextMatch::FoundEvery(_) => {
                TextFailure::NotFound {
                    heading: heading.map(str::to_owned),
                    sites: FailureSite::list(layout, closest.as_slice()),
                }
            }
        }
    }

    /// Why a passage from `start` through `end`, found within `search_range`, the section of
    /// its heading if it has one, cannot be edited without a fingerprint: with that section,
    /// or else the smallest that holds it under a heading above it, and its fingerprint now,
    /// and the lines the edit would replace.
    fn passage_without_fingerprint(
        layout: &Layout,
        search_range: Option<LineRange>,
        start: &MatchedText,
        end: &MatchedText,
    ) -> EditFailure {
        let lines =
            LineRange::new(start.lines().start(), end.lines().end()).unwrap_or(start.lines());
        let heading_line = match search_range {
            Some(range) => Some(range.start()),
            None => layout.enclosing_heading(lines).map(Heading::line_number),
        };
        let section = heading_line
            .and_then(|line| layout.section_starting_at(line))
            .and_then(|section| {
                let words = Fingerprint::from_section(&section)?.to_words();
                Some(Box::new(SectionFingerprint::new(
                    SectionSummary::with_minimal_path(&section),
                    words,
                )))
            });
        EditFailure::PassageWithoutFingerprint {
            lines,
            section,
            sites: vec![FailureSite::exact(layout, lines)],
        }
    }

    /// The span that the edit of `target`, at index `index`, takes, its old text found once
    /// as `matched`, through `end`, the end of its passage, for the edit of one; or why it
    /// cannot be made: a new text labeled on some lines only for an old text or end found
    /// without its line labels, lines that do not decode, or a new text the file's encoding
    /// cannot write. The new text is put in as given, or, for an old text or end found without
    /// its line labels, without the labels of its own lines.
    fn span(
        layout: &Layout,
        target: &'a EditTarget<'a>,
        matched: MatchedText,
        end: Option<MatchedText>,
        index: usize,
    ) -> Result<EditSpan<'a>, EditFailure> {
        let stripped_line_labels =
            matched.stripped_line_labels() || end.is_some_and(|end| end.stripped_line_labels());
        let new_text = if stripped_line_labels {
            match target.new_labels() {
                LineLabels::Unlabeled => target.new_text(),
                LineLabels::Labeled(unlabeled) => unlabeled.as_str(),
                LineLabels::PartlyLabeled => return Err(EditFailure::NewPartlyLabeled),
            }
        } else {
            target.new_text()
        };
        let (affected_lines, cut_bytes, new_text) =
            Self::edited_ranges(layout, matched, end, new_text);
        let encoding = *layout.encoding();
        let malformed = layout.malformed_lines(affected_lines);
        if !malformed.is_empty() {
            return Err(EditFailure::MalformedBytes {
                encoding,
                lines: LineRange::collect_runs(malformed),
            });
        }
        let new_text = EncodableText::new(encoding, new_text).map_err(|error| {
            EditFailure::UnmappableChars {
                encoding,
                chars: error.into_chars(),
            }
        })?;
        let offsets = layout.line_index();
        let cut_ends_at_line_boundary = offsets
            .line_number(cut_bytes.end())
            .is_none_or(|line| offsets.line_offset(line) == Some(cut_bytes.end()));
        Ok(EditSpan {
            index,
            affected_lines,
            cut_bytes,
            cut_ends_at_line_boundary,
            matched_text: matched,
            passage_end: end,
            new_text,
            is_every: target.is_every(),
        })
    }

    /// The spans that the edit of every place of `target`, at index `index`, takes, its old
    /// text found at `places`, in file order; or why it cannot be made: lines of any place
    /// that do not decode, all of them in one failure, or a new text the file's encoding
    /// cannot write.
    fn every_span(
        layout: &Layout,
        target: &'a EditTarget<'a>,
        places: &[MatchedText],
        index: usize,
    ) -> Result<Vec<EditSpan<'a>>, EditFailure> {
        if places.is_empty() {
            return Ok(Vec::new());
        }
        let mut malformed: Vec<LineNumber> = Vec::new();
        for matched in places {
            let (affected_lines, _, _) =
                Self::edited_ranges(layout, *matched, None, target.new_text());
            malformed.extend_from_slice(layout.malformed_lines(affected_lines));
        }
        if !malformed.is_empty() {
            malformed.sort_unstable();
            malformed.dedup();
            return Err(EditFailure::MalformedBytes {
                encoding: *layout.encoding(),
                lines: LineRange::collect_runs(&malformed),
            });
        }
        let encoding = *layout.encoding();
        let new_text = EncodableText::new(encoding, target.new_text()).map_err(|error| {
            EditFailure::UnmappableChars {
                encoding,
                chars: error.into_chars(),
            }
        })?;
        places
            .iter()
            .map(|&matched| Self::span_ready(layout, target, matched, None, index, new_text))
            .collect()
    }

    /// The span of `target` at `matched`, with `new_text` already checked to be one the
    /// file's encoding writes, and the lines already known to decode.
    fn span_ready(
        layout: &Layout,
        target: &'a EditTarget<'a>,
        matched: MatchedText,
        end: Option<MatchedText>,
        index: usize,
        new_text: EncodableText<'a>,
    ) -> Result<EditSpan<'a>, EditFailure> {
        let stripped_line_labels =
            matched.stripped_line_labels() || end.is_some_and(|end| end.stripped_line_labels());
        let prepared = if stripped_line_labels {
            match target.new_labels() {
                LineLabels::Unlabeled => target.new_text(),
                LineLabels::Labeled(unlabeled) => unlabeled.as_str(),
                LineLabels::PartlyLabeled => return Err(EditFailure::NewPartlyLabeled),
            }
        } else {
            target.new_text()
        };
        let (affected_lines, cut_bytes, prepared) =
            Self::edited_ranges(layout, matched, end, prepared);
        let new_text = if prepared == new_text.as_str() {
            new_text
        } else {
            EncodableText::new(*layout.encoding(), prepared).map_err(|error| {
                EditFailure::UnmappableChars {
                    encoding: *layout.encoding(),
                    chars: error.into_chars(),
                }
            })?
        };
        let offsets = layout.line_index();
        let cut_ends_at_line_boundary = offsets
            .line_number(cut_bytes.end())
            .is_none_or(|line| offsets.line_offset(line) == Some(cut_bytes.end()));
        Ok(EditSpan {
            index,
            affected_lines,
            cut_bytes,
            cut_ends_at_line_boundary,
            matched_text: matched,
            passage_end: end,
            new_text,
            is_every: target.is_every(),
        })
    }

    /// The lines and bytes that putting `new_text` in place of `matched`, through `end` for
    /// a passage, edits. When both start with a newline, it stays: the line before is not
    /// edited. When the text found ends with a newline and the new text does not, the next
    /// line joins the new text and is edited too, unless the new text is empty and the text
    /// starts a line, which deletes whole lines.
    fn edited_ranges(
        layout: &Layout,
        matched: MatchedText,
        end: Option<MatchedText>,
        mut new_text: &'a str,
    ) -> (LineRange, ByteRange, &'a str) {
        let mut lines = matched.lines();
        let mut bytes = matched.bytes();
        let ends_with_line_feed = end.map_or(matched.ends_with_line_feed(), |end| {
            end.ends_with_line_feed()
        });
        if let Some(end) = end
            && let Some(through_lines) = LineRange::new(lines.start(), end.lines().end())
            && let Some(through_bytes) = ByteRange::new(bytes.start(), end.bytes().end())
        {
            lines = through_lines;
            bytes = through_bytes;
        }
        let new_rest = new_text
            .strip_prefix("\r\n")
            .or_else(|| new_text.strip_prefix('\n'));
        if matched.starts_with_line_break()
            && let Some(rest) = new_rest
            && let Some(next) = lines
                .start()
                .as_u32()
                .checked_add(1)
                .and_then(LineNumber::new)
            && let Some(kept_lines) = LineRange::new(next, lines.end())
            && let Some(start) = layout.line_index().line_offset(next)
            && let Some(kept_bytes) = ByteRange::new(start, bytes.end())
        {
            lines = kept_lines;
            bytes = kept_bytes;
            new_text = rest;
        }
        let starts_line = layout.text_start(lines.start()) == Some(bytes.start());
        let is_joined = ends_with_line_feed
            && !new_text.ends_with('\n')
            && !(new_text.is_empty() && starts_line);
        if is_joined
            && let Some(next) = lines.end().as_u32().checked_add(1)
            && next <= layout.line_count()
            && let Some(joined) =
                LineNumber::new(next).and_then(|next| LineRange::new(lines.start(), next))
        {
            lines = joined;
        }
        (lines, bytes, new_text)
    }

    /// The overlaps of `spans`, in file order: a span that takes out bytes an earlier one
    /// takes too, or starts where the one before it starts, overlaps the edit of that one.
    /// The places of an edit of every place may overlap others many times, so each edit gives
    /// its first overlap only, and each pair of edits one; numbered when `is_numbered`.
    fn overlaps(spans: &[EditSpan<'a>], is_numbered: bool) -> Vec<FailedEdit> {
        let mut overlaps: Vec<(usize, usize, LineRange)> = Vec::new();
        let mut reported_other: Vec<usize> = Vec::new();
        let mut previous: Option<&EditSpan<'a>> = None;
        let mut reaching: Option<&EditSpan<'a>> = None;
        for span in spans {
            let overlapped = reaching
                .filter(|reaching| span.cut_bytes.start() < reaching.cut_bytes.end())
                .or_else(|| {
                    previous.filter(|previous| span.cut_bytes.start() == previous.cut_bytes.start())
                });
            if let Some(earlier) = overlapped {
                let (number, other) = (span.index + 1, earlier.index + 1);
                if reported_other.is_empty() {
                    reported_other = vec![
                        0;
                        spans
                            .iter()
                            .map(|span| span.index)
                            .max()
                            .map_or(0, |n| n + 1)
                    ];
                }
                let is_reported = reported_other.get(span.index).copied().unwrap_or(0) != 0
                    || reported_other.get(earlier.index).copied() == Some(number);
                if !is_reported {
                    if let Some(slot) = reported_other.get_mut(span.index) {
                        *slot = other;
                    }
                    overlaps.push((number, other, span.affected_lines));
                }
            }
            if reaching.is_none_or(|reaching| span.cut_bytes.end() > reaching.cut_bytes.end()) {
                reaching = Some(span);
            }
            previous = Some(span);
        }
        overlaps
            .into_iter()
            .map(|(number, other, lines)| FailedEdit {
                number: is_numbered.then_some(number),
                failure: EditFailure::Overlapping { lines, other },
            })
            .collect()
    }

    /// Expands runs that join the line after them, then the malformed-bytes failures of any
    /// newly included line. Failures are one per edit.
    fn joined_run_failures(
        layout: &Layout,
        spans: &mut [EditSpan<'a>],
        is_numbered: bool,
    ) -> Vec<FailedEdit> {
        Self::expand_joined_runs(layout, spans);
        let encoding = *layout.encoding();
        let mut by_edit: Vec<(usize, Vec<LineNumber>)> = Vec::new();
        for span in spans.iter() {
            let malformed = layout.malformed_lines(span.affected_lines);
            if malformed.is_empty() {
                continue;
            }
            if let Some((_, lines)) = by_edit.iter_mut().find(|(index, _)| *index == span.index) {
                lines.extend_from_slice(malformed);
            } else {
                by_edit.push((span.index, malformed.to_vec()));
            }
        }
        by_edit
            .into_iter()
            .map(|(index, mut lines)| {
                lines.sort_unstable();
                lines.dedup();
                FailedEdit {
                    number: is_numbered.then_some(index + 1),
                    failure: EditFailure::MalformedBytes {
                        encoding,
                        lines: LineRange::collect_runs(&lines),
                    },
                }
            })
            .collect()
    }

    /// When a run of spans that share a line joins the line after the run, that line is
    /// edited too: a later span may delete the line an earlier one joined, so the join is
    /// decided on the run as a whole, then the runs are formed again.
    fn expand_joined_runs(layout: &Layout, spans: &mut [EditSpan<'a>]) {
        loop {
            let groups = EditSpan::group_ranges(spans);
            let mut expanded = false;
            for group in groups {
                let Some(piece) = spans.get(group.clone()) else {
                    continue;
                };
                if !Self::run_joins_next_line(layout, piece) {
                    continue;
                }
                let Some(end) = piece.iter().map(|span| span.affected_lines.end()).max() else {
                    continue;
                };
                let Some(next) = end
                    .as_u32()
                    .checked_add(1)
                    .and_then(LineNumber::new)
                    .filter(|next| next.as_u32() <= layout.line_count())
                else {
                    continue;
                };
                if let Some(piece) = spans.get_mut(group) {
                    for span in piece.iter_mut() {
                        if span.affected_lines.end() < next
                            && let Some(joined) = LineRange::new(span.affected_lines.start(), next)
                        {
                            span.affected_lines = joined;
                            expanded = true;
                        }
                    }
                }
            }
            if !expanded {
                break;
            }
        }
    }

    /// Whether the splice of `spans`, one run that shares a line, would join the line after
    /// the run: the run's new lines do not end with a line break, and the run is not a
    /// deletion of whole lines from the start of a line.
    fn run_joins_next_line(layout: &Layout, spans: &[EditSpan<'a>]) -> bool {
        let Some(first) = spans.first() else {
            return false;
        };
        let Some(lines) = EditSpan::lines_of_run(spans) else {
            return false;
        };
        let start = lines.start();
        let Some(bytes) = layout.line_index().byte_range(lines) else {
            return false;
        };
        let mut position = layout.text_start(start).unwrap_or(bytes.start());
        let mut ends_with_line_feed = false;
        let mut is_empty = true;
        for span in spans {
            if span.cut_bytes.start() > position {
                is_empty = false;
                ends_with_line_feed = Self::offset_starts_line(layout, span.cut_bytes.start());
            }
            let new_text = span.new_text.as_str();
            if !new_text.is_empty() {
                is_empty = false;
                ends_with_line_feed = new_text.ends_with('\n');
            }
            position = span.cut_bytes.end();
        }
        if bytes.end() > position {
            is_empty = false;
            ends_with_line_feed = true;
        }
        if ends_with_line_feed {
            return false;
        }
        let starts_line = layout.text_start(start) == Some(first.cut_bytes.start());
        !(is_empty && starts_line)
    }

    /// Whether `offset` is the start of a line, so the bytes before it ended that line.
    fn offset_starts_line(layout: &Layout, offset: ByteOffset) -> bool {
        layout
            .line_index()
            .line_number(offset)
            .is_some_and(|line| layout.line_index().line_offset(line) == Some(offset))
    }
}

/// What checking one group's cuts against the file found.
#[derive(Debug)]
pub enum CutCheck<'a> {
    /// Every cut still holds: the splice cuts, in file order.
    Ready(Vec<SpliceCut<'a>>),
    /// Some cut has bytes that do not decode to the text found.
    Failed(Vec<FailedEdit>),
}

/// Whether a cut read back is the text found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutStatus {
    Matches,
    Malformed,
}

/// Checks one group of `spans` against the lines read back from the file. Cuts that
/// decode to the matched text become splice cuts; bytes that do not decode to the
/// text found are a malformed-bytes failure, one per edit.
pub fn check_cuts<'a>(
    layout: &'a Layout,
    edit_count: usize,
    spans: &'a [EditSpan<'a>],
    chunk_text: &ChunkText<'_>,
) -> CutCheck<'a> {
    let is_numbered = edit_count > 1;
    let encoding = *layout.encoding();
    let mut failures: Vec<FailedEdit> = Vec::new();
    for span in spans {
        match span.cut_status(chunk_text) {
            CutStatus::Matches => {}
            CutStatus::Malformed => {
                let number = is_numbered.then_some(span.index + 1);
                if let Some(failed) = failures.iter_mut().find(|failed| failed.number == number)
                    && let EditFailure::MalformedBytes { lines, .. } = &mut failed.failure
                {
                    if !lines.contains(&span.affected_lines) {
                        lines.push(span.affected_lines);
                    }
                    continue;
                }
                failures.push(FailedEdit {
                    number,
                    failure: EditFailure::MalformedBytes {
                        encoding,
                        lines: vec![span.affected_lines],
                    },
                });
            }
        }
    }
    if failures.is_empty() {
        CutCheck::Ready(splice_cuts(layout, spans))
    } else {
        failures.sort_by_key(|failed| failed.number);
        CutCheck::Failed(failures)
    }
}

/// The splice cuts of `spans`, each with the line ending at the start of its span.
fn splice_cuts<'a>(layout: &'a Layout, spans: &'a [EditSpan<'a>]) -> Vec<SpliceCut<'a>> {
    spans
        .iter()
        .map(|span| SpliceCut {
            bytes: span.cut_bytes,
            new_text: span.new_text,
            line_terminator: layout.replacement_terminator(span.affected_lines.start()),
        })
        .collect()
}

/// What one edit takes, plain data: its index among the edits; the old lines it affects,
/// from the line its old text starts on through the line it ends on and a line it joins; its
/// cut, the bytes of the old file it takes out; the new text, without its line labels when the
/// old text was found without its own, checked to be one the file's encoding writes; where and
/// how its old text was found, and the end of its passage for the edit of one; whether the
/// cut ends at a line boundary, where a line starts or the file ends; and which places of its
/// old text its edit takes, an edit of every place having one span for each. Only
/// [`EditPlan::new`] makes one.
#[derive(Debug, Clone, Copy)]
pub struct EditSpan<'a> {
    index: usize,
    affected_lines: LineRange,
    cut_bytes: ByteRange,
    cut_ends_at_line_boundary: bool,
    matched_text: MatchedText,
    passage_end: Option<MatchedText>,
    new_text: EncodableText<'a>,
    is_every: bool,
}

impl EditSpan<'_> {
    /// The runs of `spans`, in file order, as nonempty slices of `spans`. Line ranges are
    /// closed, so a span joins a run only if it shares a line with it; a span that starts on
    /// the line after the run ends starts a run of its own.
    #[must_use]
    pub fn groups_sharing_lines(spans: &[Self]) -> Vec<&[Self]> {
        Self::group_ranges(spans)
            .into_iter()
            .filter_map(|range| spans.get(range))
            .collect()
    }

    /// The old lines the run `spans` affects, all of them together; `None` without spans.
    #[must_use]
    pub fn lines_of_run(spans: &[Self]) -> Option<LineRange> {
        let start = spans.iter().map(|span| span.affected_lines.start()).min()?;
        let end = spans.iter().map(|span| span.affected_lines.end()).max()?;
        LineRange::new(start, end)
    }

    /// The number of the span's edit among the edits of the call, from 1.
    #[must_use]
    pub fn edit_number(&self) -> usize {
        self.index + 1
    }

    /// Whether the old text was found only without its line labels.
    #[must_use]
    pub fn stripped_line_labels(&self) -> bool {
        self.matched_text.stripped_line_labels()
            || self
                .passage_end
                .is_some_and(|end| end.stripped_line_labels())
    }

    /// Whether the span is a passage, its old text through an end found after it.
    #[must_use]
    pub fn is_passage(&self) -> bool {
        self.passage_end.is_some()
    }

    /// Whether the cut ends at a line boundary, where a line starts or the file ends.
    #[must_use]
    pub fn cut_ends_at_line_boundary(&self) -> bool {
        self.cut_ends_at_line_boundary
    }

    /// Whether the span is a place of an edit of every place.
    #[must_use]
    pub fn is_every(&self) -> bool {
        self.is_every
    }

    /// The runs of `spans` as index ranges, as [`Self::groups_sharing_lines`] groups them.
    fn group_ranges(spans: &[Self]) -> Vec<std::ops::Range<usize>> {
        let mut groups = Vec::new();
        let mut first = 0;
        while first < spans.len() {
            let mut after = first + 1;
            let mut end = spans[first].affected_lines.end();
            while spans
                .get(after)
                .is_some_and(|next| next.affected_lines.start() <= end)
            {
                end = end.max(spans[after].affected_lines.end());
                after += 1;
            }
            groups.push(first..after);
            first = after;
        }
        groups
    }

    /// Whether the cut, read back in `chunk_text`, decodes and holds the texts found: the old
    /// text at its start, and for a passage its end where it was found, the cut ending there.
    fn cut_status(&self, chunk_text: &ChunkText<'_>) -> CutStatus {
        let Some(end) = self.passage_end else {
            let Some(text) = chunk_text.decode_range(self.cut_bytes) else {
                return CutStatus::Malformed;
            };
            return if self.matched_text.matches_decoded_cut(self.cut_bytes, &text) {
                CutStatus::Matches
            } else {
                CutStatus::Malformed
            };
        };
        if self.cut_bytes.end() != end.bytes().end() {
            return CutStatus::Malformed;
        }
        let start_status = ByteRange::new(self.cut_bytes.start(), self.matched_text.bytes().end())
            .map_or(CutStatus::Malformed, |start| {
                match chunk_text.decode_range(start) {
                    Some(text) if self.matched_text.matches_decoded_cut(start, &text) => {
                        CutStatus::Matches
                    }
                    Some(_) | None => CutStatus::Malformed,
                }
            });
        if start_status != CutStatus::Matches {
            return start_status;
        }
        match chunk_text.decode_range(end.bytes()) {
            Some(text) if end.matches_decoded_cut(end.bytes(), &text) => CutStatus::Matches,
            Some(_) | None => CutStatus::Malformed,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::edit::EditTarget;
    use crate::document::edit::occurrences::{ChunkEditOccurrences, EditOccurrences};
    use crate::document::edit::result::{EditFailure, FailedEdit, TextFailure};
    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, LineRange, ScanPlan, ScanScratchPool,
    };
    use crate::document::matcher::SectionTarget;
    use crate::document::output::RenderOptions;

    use super::{CutCheck, EditPlan, EditSpan};

    const TEXT: &str = "\
# Intro\n\
alpha line\n\
beta line\n\
\n\
# Usage\n\
alpha line\n\
gamma line\n";

    /// Scans `bytes` in `encoding` as `edit` scans them, lands `edits` on the layout and
    /// plans them, `closest` standing for the lines most like each old text found nowhere;
    /// hands the layout and the plan to `check`.
    fn plan_with(
        bytes: &[u8],
        encoding: FileEncoding,
        edits: &[(Option<&str>, &str, &str)],
        closest: &[Option<LineRange>],
        check: impl FnOnce(&Layout, EditPlan<'_>),
    ) {
        let targets: Vec<EditTarget<'_>> = edits
            .iter()
            .map(|&(heading, old, new)| {
                let scope = heading
                    .map(|heading| SectionTarget::parse(heading, FileFormat::Markdown).unwrap());
                EditTarget::new(scope, old, new)
            })
            .collect();
        plan_targets(bytes, encoding, &targets, closest, check);
    }

    /// Plans `targets` on `bytes` read in `encoding`, as [`plan_with`] plans its edits.
    fn plan_targets(
        bytes: &[u8],
        encoding: FileEncoding,
        targets: &[EditTarget<'_>],
        closest: &[Option<LineRange>],
        check: impl FnOnce(&Layout, EditPlan<'_>),
    ) {
        let file = ChunkFile::write(bytes, encoding);
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: targets.iter().fold(ScanPlan::CHECKSUMS, |plan, target| {
                plan | target.scan_plan()
            }),
        };
        let overlap = targets
            .iter()
            .map(|target| target.overlap_bytes(encoding))
            .max()
            .unwrap_or_default();
        let scanned =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan_chunks(options, overlap, |chunk| {
                    ChunkEditOccurrences::search(targets, chunk)
                })
                .unwrap();
        let layout = &scanned.layout;
        let scopes = targets.iter().map(|target| target.search_scope(layout));
        let matches = EditOccurrences::new(scanned.findings).resolve(layout, targets, scopes);
        let plan = EditPlan::new(layout, targets, matches, closest, RenderOptions::new());
        check(layout, plan);
    }

    /// Plans `edits` on `TEXT`, with no lines most like an old text found nowhere.
    fn plan(edits: &[(Option<&str>, &str, &str)], check: impl FnOnce(&Layout, EditPlan<'_>)) {
        plan_with(
            TEXT.as_bytes(),
            utf8(),
            edits,
            &vec![None; edits.len()],
            check,
        );
    }

    fn lines(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    #[track_caller]
    fn spans(plan: EditPlan<'_>) -> Vec<EditSpan<'_>> {
        match plan {
            EditPlan::Candidates(spans) => spans,
            EditPlan::Failed(failures) => panic!("expected spans, got {failures:?}"),
        }
    }

    #[track_caller]
    fn failures(plan: EditPlan<'_>) -> Vec<FailedEdit> {
        match plan {
            EditPlan::Failed(failures) => failures,
            EditPlan::Candidates(spans) => panic!("expected failures, got {spans:?}"),
        }
    }

    #[track_caller]
    fn line_start(layout: &Layout, line: u32) -> u64 {
        layout
            .line_index()
            .line_offset(LineNumber::new(line).unwrap())
            .unwrap()
            .as_u64()
    }

    #[test]
    fn text_found_once_is_one_span_of_its_lines() {
        plan(&[(None, "beta line", "BETA")], |layout, plan| {
            let spans = spans(plan);
            let [span] = spans.as_slice() else {
                panic!("expected one span, got {spans:?}");
            };
            assert_eq!(span.index, 0);
            assert_eq!(span.affected_lines, lines(3, 3));
            assert_eq!(span.cut_bytes.start().as_u64(), line_start(layout, 3));
            assert_eq!(span.cut_bytes.len(), 9);
            assert_eq!(span.new_text.as_str(), "BETA");
            assert!(!span.stripped_line_labels());
            assert_eq!(span.edit_number(), 1);
            assert!(!span.cut_ends_at_line_boundary);
        });
    }

    #[test]
    fn spans_come_in_file_order_with_the_index_of_their_edit() {
        plan(
            &[(None, "gamma line", "G"), (None, "beta line", "B")],
            |_, plan| {
                let found: Vec<_> = spans(plan)
                    .iter()
                    .map(|span| (span.index, span.affected_lines, span.new_text.as_str()))
                    .collect();
                assert_eq!(found, [(1, lines(3, 3), "B"), (0, lines(7, 7), "G")]);
            },
        );
    }

    #[test]
    fn join_and_a_following_whole_line_delete_cover_the_line_after_the_run() {
        plan_with(
            b"a\nb\nc\n",
            utf8(),
            &[(None, "a\n", "A"), (None, "b\n", "")],
            &[None; 2],
            |_, plan| {
                let spans = spans(plan);
                assert_eq!(spans.len(), 2, "{spans:?}");
                let groups = EditSpan::groups_sharing_lines(&spans);
                assert_eq!(groups.len(), 1);
                assert_eq!(groups[0].len(), 2);
                let start = spans
                    .iter()
                    .map(|span| span.affected_lines.start())
                    .min()
                    .unwrap();
                let end = spans
                    .iter()
                    .map(|span| span.affected_lines.end())
                    .max()
                    .unwrap();
                assert_eq!(LineRange::new(start, end), Some(lines(1, 3)));
            },
        );
    }

    #[test]
    fn text_ending_with_a_newline_joins_the_next_line_unless_it_deletes_whole_lines() {
        plan(&[(None, "beta line\n", "BETA")], |_, plan| {
            let spans = spans(plan);
            let span = spans.first().unwrap();
            assert_eq!(span.affected_lines, lines(3, 4));
            assert!(span.cut_ends_at_line_boundary);
        });
        plan(&[(None, "beta line\n", "")], |layout, plan| {
            let spans = spans(plan);
            let span = spans.first().unwrap();
            assert_eq!(span.affected_lines, lines(3, 3));
            assert_eq!(span.cut_bytes.end().as_u64(), line_start(layout, 4));
            assert!(span.cut_ends_at_line_boundary);
        });
    }

    #[test]
    fn spans_sharing_a_line_are_one_run_and_spans_past_a_gap_are_another() {
        let text = b"one two\nthree\n\nfour\n";
        for edits in [
            [(None, "one", "1"), (None, "two", "2"), (None, "four", "4")],
            [
                (None, "two\n", "2"),
                (None, "three", "3"),
                (None, "four", "4"),
            ],
        ] {
            plan_with(text, utf8(), &edits, &[None; 3], |_, plan| {
                let spans = spans(plan);
                let groups = EditSpan::groups_sharing_lines(&spans);
                assert_eq!(groups.len(), 2, "{edits:?}");
                assert_eq!(groups[0].len(), 2, "{edits:?}");
                assert_eq!(groups[1].len(), 1, "{edits:?}");
            });
        }
    }

    #[test]
    fn newline_both_texts_start_with_stays() {
        plan(&[(None, "\nbeta line", "\nBETA")], |layout, plan| {
            let spans = spans(plan);
            let span = spans.first().unwrap();
            assert_eq!(span.affected_lines, lines(3, 3));
            assert_eq!(span.cut_bytes.start().as_u64(), line_start(layout, 3));
            assert_eq!(span.new_text.as_str(), "BETA");
        });
    }

    #[test]
    fn heading_limits_where_the_old_text_is_looked_for() {
        plan(&[(Some("Usage"), "alpha line", "A")], |_, plan| {
            let spans = spans(plan);
            assert_eq!(spans.first().unwrap().affected_lines, lines(6, 6));
        });
        plan(&[(Some("Missing"), "alpha line", "A")], |_, plan| {
            let failures = failures(plan);
            let [failed] = failures.as_slice() else {
                panic!("expected one failure, got {failures:?}");
            };
            assert_eq!(failed.number, None);
            assert!(
                matches!(failed.failure, EditFailure::HeadingNotFound(_)),
                "{failed:?}"
            );
        });
        plan(&[(Some("Intro"), "gamma line", "G")], |_, plan| {
            let failures = failures(plan);
            let Some(EditFailure::Old(TextFailure::NotFound { heading, sites })) =
                failures.first().map(|failed| &failed.failure)
            else {
                panic!("expected the text not found, got {failures:?}");
            };
            assert_eq!(heading.as_deref(), Some("Intro"));
            assert_eq!(sites.len(), 1);
        });
    }

    #[test]
    fn text_found_nowhere_shows_the_closest_lines_if_any() {
        for (closest, site_count) in [(None, 0), (Some(lines(7, 7)), 1)] {
            plan_with(
                TEXT.as_bytes(),
                utf8(),
                &[(None, "delta line", "D")],
                &[closest],
                |_, plan| {
                    let failures = failures(plan);
                    let Some(EditFailure::Old(TextFailure::NotFound { heading, sites })) =
                        failures.first().map(|failed| &failed.failure)
                    else {
                        panic!("expected the text not found, got {failures:?}");
                    };
                    assert_eq!(*heading, None);
                    assert_eq!(sites.len(), site_count);
                },
            );
        }
    }

    #[test]
    fn text_found_twice_fails_with_the_line_each_place_starts_on() {
        plan(&[(None, "alpha line", "A")], |_, plan| {
            let failures = failures(plan);
            let Some(EditFailure::Old(TextFailure::UniquenessUnconfirmed {
                candidate_starts,
                sites,
            })) = failures.first().map(|failed| &failed.failure)
            else {
                panic!("expected the text not unique, got {failures:?}");
            };
            assert_eq!(*candidate_starts, [lines(2, 2), lines(6, 6)]);
            assert_eq!(sites.len(), 2);
        });
    }

    #[test]
    fn edit_over_the_bytes_of_an_earlier_one_overlaps_it() {
        plan(
            &[(None, "alpha line\nbeta", "X"), (None, "beta line", "Y")],
            |_, plan| {
                let failures = failures(plan);
                let [failed] = failures.as_slice() else {
                    panic!("expected one failure, got {failures:?}");
                };
                assert_eq!(failed.number, Some(2));
                let EditFailure::Overlapping {
                    lines: edited,
                    other,
                } = failed.failure
                else {
                    panic!("expected an overlap, got {failed:?}");
                };
                assert_eq!(edited, lines(3, 3));
                assert_eq!(other, 1);
            },
        );
    }

    #[test]
    fn edit_of_every_place_is_one_span_for_each_place_in_file_order() {
        let targets = [
            EditTarget::new(None, "beta line", "B"),
            EditTarget::every(None, "line", "LINE"),
        ];
        let text = "# Intro\nalpha line line\nbeta line\n";
        plan_targets(text.as_bytes(), utf8(), &targets, &[None; 2], |_, plan| {
            let failures = failures(plan);
            let [failed] = failures.as_slice() else {
                panic!("expected one failure, got {failures:?}");
            };
            assert_eq!(failed.number, Some(2));
            assert!(
                matches!(
                    failed.failure,
                    EditFailure::Overlapping { other: 1, lines } if lines == self::lines(3, 3)
                ),
                "{failed:?}"
            );
        });
        let targets = [
            EditTarget::new(None, "beta", "B"),
            EditTarget::every(None, "line", "LINE"),
        ];
        plan_targets(text.as_bytes(), utf8(), &targets, &[None; 2], |_, plan| {
            let found: Vec<_> = spans(plan)
                .iter()
                .map(|span| (span.index, span.affected_lines, span.is_every()))
                .collect();
            assert_eq!(
                found,
                [
                    (1, lines(2, 2), true),
                    (1, lines(2, 2), true),
                    (0, lines(3, 3), false),
                    (1, lines(3, 3), true),
                ]
            );
        });
    }

    #[test]
    fn edit_over_several_places_of_an_edit_of_every_place_overlaps_it_once() {
        let targets = [
            EditTarget::new(None, "line line", "X"),
            EditTarget::every(None, "line", "LINE"),
        ];
        plan_targets(
            b"alpha line line\n",
            utf8(),
            &targets,
            &[None; 2],
            |_, plan| {
                let failures = failures(plan);
                let [failed] = failures.as_slice() else {
                    panic!("expected one failure, got {failures:?}");
                };
                assert_eq!(failed.number, Some(1));
                assert!(
                    matches!(failed.failure, EditFailure::Overlapping { other: 2, .. }),
                    "{failed:?}"
                );
            },
        );
    }

    #[test]
    fn edit_of_every_place_on_lines_that_do_not_decode_fails_once_with_all_of_them() {
        let targets = [EditTarget::every(None, "a", "X")];
        plan_targets(
            b"a \xff a\nb\na \xff\n",
            utf8(),
            &targets,
            &[None],
            |_, plan| {
                let failures = failures(plan);
                let [failed] = failures.as_slice() else {
                    panic!("expected one failure, got {failures:?}");
                };
                let EditFailure::MalformedBytes {
                    lines: malformed, ..
                } = &failed.failure
                else {
                    panic!("expected bytes that do not decode, got {failed:?}");
                };
                assert_eq!(*malformed, [lines(1, 1), lines(3, 3)]);
            },
        );
    }

    #[test]
    fn failures_are_numbered_and_in_the_order_of_the_edits() {
        plan(
            &[
                (None, "beta line", "B"),
                (None, "alpha line", "A"),
                (None, "delta line", "D"),
            ],
            |_, plan| {
                let failures = failures(plan);
                let found: Vec<_> = failures
                    .iter()
                    .map(|failed| {
                        let is_not_unique = matches!(
                            failed.failure,
                            EditFailure::Old(TextFailure::UniquenessUnconfirmed { .. })
                        );
                        (failed.number, is_not_unique)
                    })
                    .collect();
                assert_eq!(found, [(Some(2), true), (Some(3), false)]);
            },
        );
    }

    #[test]
    fn new_text_the_encoding_cannot_write_fails() {
        let gbk = FileEncoding::from_str("gbk").unwrap();
        let bytes = crate::document::fixture::encode_bytes(gbk, TEXT);
        plan_with(
            &bytes,
            gbk,
            &[(None, "beta line", "\u{2705}")],
            &[None],
            |_, plan| {
                let failures = failures(plan);
                let Some(EditFailure::UnmappableChars { encoding, chars }) =
                    failures.first().map(|failed| &failed.failure)
                else {
                    panic!("expected unmappable characters, got {failures:?}");
                };
                assert_eq!(*encoding, gbk);
                assert_eq!(*chars, ['\u{2705}']);
            },
        );
    }

    /// Checks `spans` against the lines `bytes` hold, read back as one chunk.
    fn check_cuts_in<'a>(
        layout: &'a Layout,
        edit_count: usize,
        spans: &'a [EditSpan<'a>],
        bytes: &[u8],
    ) -> CutCheck<'a> {
        let file = ChunkFile::write(bytes, utf8());
        let pool = ChunkPool::new();
        let len = u64::try_from(bytes.len()).unwrap();
        let all = ByteRange::new(ByteOffset::new(0), ByteOffset::new(len)).unwrap();
        let lease = file.reader().read(all, &pool).unwrap();
        super::check_cuts(layout, edit_count, spans, &lease.text())
    }

    #[test]
    fn bytes_cut_are_checked_against_the_text_found_before_they_are_written() {
        let edits = [(None, "beta line", "B"), (None, "gamma line", "G")];
        plan(&edits, |layout, plan| {
            let spans = spans(plan);
            let CutCheck::Ready(cuts) = check_cuts_in(layout, edits.len(), &spans, TEXT.as_bytes())
            else {
                panic!("expected the cuts to hold");
            };
            assert_eq!(cuts.len(), 2);
            let changed = TEXT.replace("gamma line", "GAMMA line");
            let CutCheck::Failed(failures) =
                check_cuts_in(layout, edits.len(), &spans, changed.as_bytes())
            else {
                panic!("expected the changed cut to fail");
            };
            let [failed] = failures.as_slice() else {
                panic!("expected one failure, got {failures:?}");
            };
            assert_eq!(failed.number, Some(2));
            let EditFailure::MalformedBytes { lines: edited, .. } = &failed.failure else {
                panic!("expected bytes that do not decode, got {failed:?}");
            };
            assert_eq!(*edited, [lines(7, 7)]);
        });
    }

    #[test]
    fn check_cuts_returns_out_of_order_failures_in_request_order() {
        let edits = [(None, "gamma line", "G"), (None, "beta line", "B")];
        plan(&edits, |layout, plan| {
            let spans = spans(plan);
            let changed = TEXT
                .replace("beta line", "BETA line")
                .replace("gamma line", "GAMMA line");
            let CutCheck::Failed(failures) =
                check_cuts_in(layout, edits.len(), &spans, changed.as_bytes())
            else {
                panic!("expected both cuts to fail");
            };
            let numbers: Vec<_> = failures.iter().map(|failed| failed.number).collect();
            assert_eq!(numbers, [Some(1), Some(2)]);
        });
    }

    #[test]
    fn line_break_left_in_place_is_not_part_of_the_bytes_checked() {
        let text = "keep\r\nfoo\r\nbar\r\n";
        let edits = [(None, "\r\nfoo", "\nX")];
        plan_with(text.as_bytes(), utf8(), &edits, &[None], |layout, plan| {
            let spans = spans(plan);
            let span = spans.first().unwrap();
            assert_eq!(span.affected_lines, lines(2, 2));
            assert!(!span.stripped_line_labels());
            let CutCheck::Ready(cuts) = check_cuts_in(layout, edits.len(), &spans, text.as_bytes())
            else {
                panic!("expected the cuts to hold");
            };
            assert_eq!(cuts.len(), 1);
            assert_eq!(cuts[0].bytes, span.cut_bytes);
            assert_eq!(cuts[0].new_text.as_str(), "X");
        });
    }

    #[test]
    fn line_after_a_line_that_does_not_decode_is_not_cut_for_a_text_on_it() {
        plan_with(
            b"\xffa\nZ\n",
            utf8(),
            &[(None, "a", "X")],
            &[None],
            |_, plan| {
                let failures = failures(plan);
                let Some(EditFailure::MalformedBytes {
                    lines: malformed, ..
                }) = failures.first().map(|failed| &failed.failure)
                else {
                    panic!("expected bytes that do not decode, got {failures:?}");
                };
                assert_eq!(*malformed, [lines(1, 1)]);
            },
        );
    }

    #[test]
    fn lines_that_do_not_decode_are_not_edited() {
        plan_with(
            b"# Intro\nbeta \xff line\n",
            utf8(),
            &[(None, "beta", "B")],
            &[None],
            |_, plan| {
                let failures = failures(plan);
                let Some(EditFailure::MalformedBytes {
                    lines: malformed, ..
                }) = failures.first().map(|failed| &failed.failure)
                else {
                    panic!("expected bytes that do not decode, got {failures:?}");
                };
                assert_eq!(*malformed, [lines(2, 2)]);
            },
        );
    }
}
