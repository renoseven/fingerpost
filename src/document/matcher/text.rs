// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pointing at the text of an edit: the text as given, its form with whitespace taken
//! loosely, and the text without the line labels `N:` and `N-`, as given and with whitespace
//! taken loosely, each found in each chunk as the scan goes; where it lands once the scan is
//! done, within the sections it is limited to, and whether the place it lands on may be
//! written, or, for an edit of every place, every place of the text as given; the line labels
//! of a text, taken off a new text as they are taken off the old; and, when it is found
//! nowhere, the lines most like it, worked out in three steps around the lines most like its
//! longest lines.

mod closest_lines;

use std::borrow::Cow;
use std::fmt;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::ChunkText;
use crate::document::encoding::FileEncoding;
use crate::document::layout::{Layout, LineIndex, LineRange};

use super::engine::{
    LiteralMatcher, LooseWhitespaceMatcher, MatchCompleteness, contains_crlf, for_each_crlf,
};

use closest_lines::ClosestLinesFinder;

/// Keep up to two candidates of each form per line to check uniqueness.
const OCCURRENCES_PER_LINE: usize = 2;

/// The text of an edit, compiled for its matching mode: in unique mode, four levels tried in
/// order (exact with CRLF folded to LF, loose whitespace, exact without line labels, loose
/// without line labels); in every-place mode, exact non-overlapping places only.
#[derive(Debug, Clone)]
pub struct TextTarget<'a> {
    /// The text as given.
    text: &'a str,
    /// The text as given, found by a literal engine.
    exact: ExactText,
    /// Whether this target matches one unique place (with fallback levels) or every exact
    /// non-overlapping place.
    mode: TextMatchMode,
}

impl<'a> TextTarget<'a> {
    /// The target of `text` for a unique edit, with its search forms compiled.
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        let without_line_labels = match LineLabels::new(text) {
            LineLabels::Labeled(unlabeled) if unlabeled.contains(|c: char| !c.is_whitespace()) => {
                Some(WithoutLineLabelsForms {
                    exact: ExactText::new(&unlabeled),
                    loose: Self::loose_form(&unlabeled),
                })
            }
            LineLabels::Labeled(_) | LineLabels::Unlabeled | LineLabels::PartlyLabeled => None,
        };
        Self {
            text,
            exact: ExactText::new(text),
            mode: TextMatchMode::Unique(Box::new(UniqueForms {
                loose: Self::loose_form(text),
                without_line_labels,
            })),
        }
    }

    /// The target of `text` for an edit of every place of it: the text as given alone, found
    /// without overlap from left to right.
    #[must_use]
    pub fn every_place(text: &'a str) -> Self {
        Self {
            text,
            exact: ExactText::new(text),
            mode: TextMatchMode::Every,
        }
    }

    /// Whether searching for this target needs CRLF normalization on chunks containing `\r\n`.
    #[must_use]
    pub fn needs_crlf_normalization(&self) -> bool {
        self.text.contains(['\n', '\r'])
    }

    /// The overlap in bytes for `encoding`: enough for any exact match, with extra room for
    /// loose whitespace. A loose match can extend beyond this overlap; it is then told as cut
    /// off.
    #[must_use]
    pub fn overlap_bytes(&self, encoding: FileEncoding) -> usize {
        let chars = self.text.chars().count();
        let breaks = self.text.matches('\n').count();
        let loose = match &self.mode {
            TextMatchMode::Unique(unique) => [
                unique.loose.as_ref(),
                unique
                    .without_line_labels
                    .as_ref()
                    .and_then(|forms| forms.loose.as_ref()),
            ]
            .into_iter()
            .flatten()
            .map(LooseWhitespaceMatcher::overlap_chars)
            .max()
            .unwrap_or_default(),
            TextMatchMode::Every => 0,
        };
        chars
            .saturating_add(breaks)
            .max(loose)
            .saturating_mul(encoding.max_char_len())
    }

    /// Searches one chunk (using a per-chunk [`ChunkSearchText`] so CRLF normalization is
    /// computed at most once per chunk across all edit targets) and appends candidates to
    /// `occurrences`.
    pub fn search(&self, searched: &ChunkSearchText<'_>, occurrences: &mut Vec<TextOccurrence>) {
        self.search_capped(searched, OCCURRENCES_PER_LINE, occurrences);
    }

    /// Searches one chunk for the end of a passage: every candidate, not two a line, so a
    /// later place on the same line as the start is still found after the start is known.
    pub fn search_passage_end(
        &self,
        searched: &ChunkSearchText<'_>,
        occurrences: &mut Vec<TextOccurrence>,
    ) {
        self.search_capped(searched, usize::MAX, occurrences);
    }

    /// Where this target lands on `layout`, from `occurrences` found across chunks, using
    /// `self`'s mode so unique and every-place resolutions can never be mismatched.
    #[must_use]
    pub fn resolve(
        &self,
        layout: &Layout,
        occurrences: &mut [TextOccurrence],
        search_ranges: Option<&[LineRange]>,
    ) -> TextMatch {
        match &self.mode {
            TextMatchMode::Unique(_) => self.resolve_unique(layout, occurrences, search_ranges),
            TextMatchMode::Every => self.resolve_every(layout, occurrences, search_ranges),
        }
    }

    /// Counts non-overlapping places of this target's exact form in `lines`, using the same
    /// CRLF normalization and literal engine as [`Self::search`].
    #[must_use]
    pub fn count_every_place(&self, lines: &str) -> usize {
        let normalized = NormalizedText::new(lines, self.needs_crlf_normalization());
        let text = normalized.as_str();
        let mut count = 0;
        self.exact
            .literal
            .search_non_overlapping_until(text, text.len(), |_| count += 1);
        count
    }

    /// Prepares the lines and prebuilt anchor indices once for all chunks after a miss.
    #[must_use]
    pub fn closest_lines_finder(&self) -> ClosestLinesFinder<'_> {
        ClosestLinesFinder::new(self.text)
    }

    /// The form of `text` with its whitespace taken loosely; `None` when it has no whitespace,
    /// as then that form finds what the text as given finds, or no word.
    fn loose_form(text: &str) -> Option<LooseWhitespaceMatcher> {
        text.contains(char::is_whitespace)
            .then(|| LooseWhitespaceMatcher::new(text))
            .flatten()
    }

    /// Searches one chunk, keeping at most `per_line` unique-mode candidates that start on
    /// one line.
    fn search_capped(
        &self,
        searched: &ChunkSearchText<'_>,
        per_line: usize,
        occurrences: &mut Vec<TextOccurrence>,
    ) {
        let chunk_text = searched.chunk_text();
        let raw = chunk_text.as_str();
        let own_end = chunk_text.chunk().own_text_len();
        let chunk_end = chunk_text.chunk().byte_range().end();
        match &self.mode {
            TextMatchMode::Every => {
                // Single-line `--all` patterns cannot cross chunk seams (which always fall
                // after `\n`), so non-overlapping scan avoids O(|old|) candidate amplification.
                let non_overlapping = !self.exact.has_line_feed;
                self.exact.search(
                    TextMatchLevel::Exact,
                    searched,
                    usize::MAX,
                    non_overlapping,
                    occurrences,
                );
            }
            TextMatchMode::Unique(unique) => {
                self.exact.search(
                    TextMatchLevel::Exact,
                    searched,
                    per_line,
                    false,
                    occurrences,
                );
                if let Some(forms) = &unique.without_line_labels {
                    forms.exact.search(
                        TextMatchLevel::WithoutLineLabels,
                        searched,
                        per_line,
                        false,
                        occurrences,
                    );
                }
                for (kind, loose_matcher) in [
                    (TextMatchLevel::Loose, unique.loose.as_ref()),
                    (
                        TextMatchLevel::WithoutLineLabelsLoose,
                        unique
                            .without_line_labels
                            .as_ref()
                            .and_then(|forms| forms.loose.as_ref()),
                    ),
                ] {
                    let Some(loose_matcher) = loose_matcher else {
                        continue;
                    };
                    let mut on_line = OccurrencesPerLine::new(per_line);
                    loose_matcher.search(raw, own_end, |place, completeness| {
                        let start = place.start;
                        if !on_line.has_room(raw, start) {
                            return;
                        }
                        let matched_text = raw.get(place.clone()).unwrap_or_default();
                        if let Some(bytes) = chunk_text.candidate_file_range(place) {
                            on_line.record(raw, start);
                            let completeness = match completeness {
                                MatchCompleteness::Complete => OccurrenceCompleteness::Complete,
                                MatchCompleteness::NeedsWord => {
                                    OccurrenceCompleteness::NeedsWord { chunk_end }
                                }
                                MatchCompleteness::NeedsBreak => {
                                    OccurrenceCompleteness::NeedsBreak { chunk_end }
                                }
                            };
                            occurrences.push(TextOccurrence {
                                kind,
                                bytes,
                                completeness,
                                starts_with_line_break: Self::starts_with_line_break(matched_text),
                                ends_with_line_feed: matched_text.ends_with('\n'),
                            });
                        }
                    });
                }
            }
        }
    }

    /// Resolves a unique target across its four fallback levels in order.
    fn resolve_unique(
        &self,
        layout: &Layout,
        occurrences: &mut [TextOccurrence],
        search_ranges: Option<&[LineRange]>,
    ) -> TextMatch {
        // TextOccurrence orders by level first, then file range. Collapse identical
        // overlap copies before interpreting incomplete tails at EOF.
        occurrences.sort_unstable();
        let offsets = layout.line_index();
        let mut outside = Vec::new();
        for level in occurrences.chunk_by(|a, b| a.kind == b.kind) {
            // Only the first level with candidates can supply the fallback. A match
            // inside the requested sections still wins even at a later level.
            let mut keep_outside = outside.is_empty();
            let mut inside = level.chunk_by(PartialEq::eq).filter_map(|copies| {
                let mut occurrence = copies[0];
                let lines = Self::lines_of(offsets, occurrence.bytes)?;
                match occurrence.completeness {
                    OccurrenceCompleteness::Complete => {}
                    OccurrenceCompleteness::NeedsWord { chunk_end } => {
                        offsets.line_number(chunk_end)?;
                    }
                    OccurrenceCompleteness::NeedsBreak { chunk_end } => {
                        if offsets.line_number(chunk_end).is_none() {
                            occurrence.completeness = OccurrenceCompleteness::Complete;
                        }
                    }
                }
                if search_ranges
                    .is_some_and(|ranges| !ranges.iter().any(|range| range.contains_range(lines)))
                {
                    if keep_outside && outside.last() != Some(&lines) {
                        outside.push(lines);
                    }
                    return None;
                }
                keep_outside = false;
                Some((occurrence, lines))
            });
            let Some((first, lines)) = inside.next() else {
                continue;
            };
            let second = inside.next();
            tracing::info!(
                match_level = ?MatchLevelDiagnostic(first.kind),
                "edit candidates"
            );
            if second.is_none() && first.completeness == OccurrenceCompleteness::Complete {
                if first.kind.is_loose() {
                    tracing::info!("edit rejected: whitespace differs");
                    return TextMatch::FoundLoosely { lines };
                }
                let stripped_line_labels = first.kind == TextMatchLevel::WithoutLineLabels;
                let digest = self.digest_for_level(first.kind);
                return TextMatch::Found(MatchedText {
                    lines,
                    bytes: first.bytes,
                    stripped_line_labels,
                    starts_with_line_break: first.starts_with_line_break,
                    ends_with_line_feed: first.ends_with_line_feed,
                    digest,
                });
            }
            // Count places before collapsing equal line ranges: two starts on one
            // line still prevent a write, as does a single incomplete prefix.
            let mut ranges = vec![lines];
            for (_, lines) in second.into_iter().chain(inside) {
                if ranges.last() != Some(&lines) {
                    ranges.push(lines);
                }
            }
            return TextMatch::UniquenessUnconfirmed { lines: ranges };
        }
        if outside.is_empty() {
            TextMatch::NotFound
        } else {
            TextMatch::CandidatesOutsideScope { lines: outside }
        }
    }

    /// Resolves an every-place target: keeps only complete exact occurrences inside
    /// `search_ranges`, taken left to right without overlap.
    fn resolve_every(
        &self,
        layout: &Layout,
        occurrences: &mut [TextOccurrence],
        search_ranges: Option<&[LineRange]>,
    ) -> TextMatch {
        occurrences.sort_unstable();
        let offsets = layout.line_index();
        let mut places: Vec<MatchedText> = Vec::new();
        let mut outside = Vec::new();
        let digest = self.exact.digest;
        for copies in occurrences.chunk_by(PartialEq::eq) {
            let occurrence = copies[0];
            if occurrence.kind != TextMatchLevel::Exact
                || occurrence.completeness != OccurrenceCompleteness::Complete
            {
                continue;
            }
            let Some(lines) = Self::lines_of(offsets, occurrence.bytes) else {
                continue;
            };
            if search_ranges
                .is_some_and(|ranges| !ranges.iter().any(|range| range.contains_range(lines)))
            {
                if outside.last() != Some(&lines) {
                    outside.push(lines);
                }
                continue;
            }
            if places
                .last()
                .is_some_and(|last| occurrence.bytes.start() < last.bytes.end())
            {
                continue;
            }
            places.push(MatchedText {
                lines,
                bytes: occurrence.bytes,
                stripped_line_labels: false,
                starts_with_line_break: occurrence.starts_with_line_break,
                ends_with_line_feed: occurrence.ends_with_line_feed,
                digest,
            });
        }
        if !places.is_empty() {
            tracing::info!(places = places.len(), "edit of every place");
            TextMatch::FoundEvery(places)
        } else if outside.is_empty() {
            TextMatch::NotFound
        } else {
            TextMatch::CandidatesOutsideScope { lines: outside }
        }
    }

    /// Returns the precomputed constant digest for an exact match level.
    fn digest_for_level(&self, level: TextMatchLevel) -> TextDigest {
        match level {
            TextMatchLevel::WithoutLineLabels => match &self.mode {
                TextMatchMode::Unique(unique) => unique
                    .without_line_labels
                    .as_ref()
                    .map_or(self.exact.digest, |forms| forms.exact.digest),
                TextMatchMode::Every => self.exact.digest,
            },
            TextMatchLevel::Exact
            | TextMatchLevel::Loose
            | TextMatchLevel::WithoutLineLabelsLoose => self.exact.digest,
        }
    }

    /// Whether `text` starts with a line break: a line feed, or a carriage return before one.
    /// A carriage return alone is text.
    fn starts_with_line_break(text: &str) -> bool {
        text.starts_with('\n') || text.starts_with("\r\n")
    }

    /// The lines a place takes, the bytes `bytes`: from the line of its first byte to the
    /// line of its last; `None` when they are not all in the file.
    fn lines_of(offsets: LineIndex<'_>, bytes: ByteRange) -> Option<LineRange> {
        let last_byte = bytes.end().checked_sub(1)?;
        LineRange::new(
            offsets.line_number(bytes.start())?,
            offsets.line_number(last_byte)?,
        )
    }
}

/// Mutually exclusive matching modes of a [`TextTarget`].
#[derive(Debug, Clone)]
enum TextMatchMode {
    /// One unique place, trying exact, loose whitespace, without-line-labels, and loose
    /// without-line-labels in order.
    Unique(Box<UniqueForms>),
    /// Every non-overlapping exact place as given.
    Every,
}

/// Fallback forms used only in unique-edit mode, boxed so [`TextMatchMode`] stays compact.
#[derive(Debug, Clone)]
struct UniqueForms {
    loose: Option<LooseWhitespaceMatcher>,
    without_line_labels: Option<WithoutLineLabelsForms>,
}

/// Compiled forms of a unique target after stripping every line's `N:`/`N-` label.
#[derive(Debug, Clone)]
struct WithoutLineLabelsForms {
    exact: ExactText,
    loose: Option<LooseWhitespaceMatcher>,
}

/// A form of the text of an edit found as given: its literal engine, each `\r\n` in it taken
/// as `\n`, its precomputed constant digest, and whether it starts or ends with a line break.
#[derive(Debug, Clone)]
struct ExactText {
    literal: LiteralMatcher,
    digest: TextDigest,
    has_line_feed: bool,
    starts_with_line_break: bool,
    ends_with_line_feed: bool,
}

impl ExactText {
    /// The form of `text`, compiled once along with its constant [`TextDigest`].
    fn new(text: &str) -> Self {
        let as_output = if text.contains("\r\n") {
            Cow::Owned(text.replace("\r\n", "\n"))
        } else {
            Cow::Borrowed(text)
        };
        let digest = TextDigest::new(as_output.as_ref());
        let has_line_feed = as_output.contains('\n');
        Self {
            literal: LiteralMatcher::new([as_output.as_ref()]),
            digest,
            has_line_feed,
            starts_with_line_break: TextTarget::starts_with_line_break(text),
            ends_with_line_feed: text.ends_with('\n'),
        }
    }

    /// Appends to `occurrences` each owned place of this form in `searched`, at most
    /// `per_line` starting on one line. Uses non-overlapping stepping when `non_overlapping`
    /// is set. Only consumes the per-line quota when `candidate_file_range` yields `Some`.
    fn search(
        &self,
        kind: TextMatchLevel,
        searched: &ChunkSearchText<'_>,
        per_line: usize,
        non_overlapping: bool,
        occurrences: &mut Vec<TextOccurrence>,
    ) {
        let chunk_text = searched.chunk_text();
        let text = searched.normalized_str();
        let own_end = searched.normalized_own_end();
        let mut on_line = OccurrencesPerLine::new(per_line);
        let mut visit = |place: std::ops::Range<usize>| {
            if !on_line.has_room(text, place.start) {
                return;
            }
            let source = searched.source_index(place.start)..searched.source_index(place.end);
            if let Some(bytes) = chunk_text.candidate_file_range(source) {
                on_line.record(text, place.start);
                occurrences.push(TextOccurrence {
                    kind,
                    bytes,
                    completeness: OccurrenceCompleteness::Complete,
                    starts_with_line_break: self.starts_with_line_break,
                    ends_with_line_feed: self.ends_with_line_feed,
                });
            }
        };
        if non_overlapping {
            self.literal
                .search_non_overlapping_until(text, own_end, visit);
        } else {
            self.literal
                .search_overlapping_until(text, own_end, |_, place| visit(place));
        }
    }
}

/// The line labels of a text, as `find -n` and `read -n` write them before the lines of the
/// file: blanks, if any, one or more ASCII digits, a colon or a hyphen, and one space after
/// it if there is one, such as `127:`, `127: ` or `127- `. A newline at the end stays, and the
/// empty line after it needs no label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineLabels {
    /// No line has a label.
    Unlabeled,
    /// Every line has a label: the text without them.
    Labeled(String),
    /// Some lines have a label and others do not.
    PartlyLabeled,
}

impl LineLabels {
    /// The labels of `text`, computed in a single pass with early exit on `PartlyLabeled`.
    /// A text with no line, empty or a single newline, is unlabeled.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let body = text.strip_suffix('\n').unwrap_or(text);
        let mut unlabeled = String::new();
        let mut seen_labeled = false;
        let mut seen_unlabeled = false;
        for (index, line) in body.split('\n').enumerate() {
            if let Some(label_len) = Self::label_len(line) {
                if seen_unlabeled {
                    return Self::PartlyLabeled;
                }
                if !seen_labeled {
                    seen_labeled = true;
                    unlabeled.reserve(text.len());
                }
                if index > 0 {
                    unlabeled.push('\n');
                }
                unlabeled.push_str(line.get(label_len..).unwrap_or_default());
            } else {
                if seen_labeled {
                    return Self::PartlyLabeled;
                }
                seen_unlabeled = true;
            }
        }
        if !seen_labeled {
            return Self::Unlabeled;
        }
        if body.len() < text.len() {
            unlabeled.push('\n');
        }
        Self::Labeled(unlabeled)
    }

    /// The length in bytes of the label `line` starts with; `None` when it starts with none.
    fn label_len(line: &str) -> Option<usize> {
        let numbered = line.trim_start_matches([' ', '\t']);
        let digits = numbered.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let rest = numbered.get(digits..)?.strip_prefix([':', '-'])?;
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        Some(line.len() - rest.len())
    }
}

/// Optional CRLF->LF normalization of a string with the index map back to source offsets.
#[derive(Debug, Clone)]
struct NormalizedText<'a> {
    text: Cow<'a, str>,
    /// Where each `\n` whose `\r` was left out is in `text`, in order.
    crlf_line_feeds: Vec<usize>,
}

impl<'a> NormalizedText<'a> {
    fn new(source: &'a str, normalize_crlf: bool) -> Self {
        if !normalize_crlf || !contains_crlf(source) {
            return Self {
                text: Cow::Borrowed(source),
                crlf_line_feeds: Vec::new(),
            };
        }
        let mut text = String::with_capacity(source.len());
        let mut dropped = Vec::new();
        let mut kept_from = 0;
        for_each_crlf(source, |carriage_return| {
            text.push_str(source.get(kept_from..carriage_return).unwrap_or_default());
            dropped.push(text.len());
            kept_from = carriage_return + 1;
        });
        text.push_str(source.get(kept_from..).unwrap_or_default());
        Self {
            text: Cow::Owned(text),
            crlf_line_feeds: dropped,
        }
    }

    fn as_str(&self) -> &str {
        &self.text
    }

    fn source_index(&self, index: usize) -> usize {
        index
            + self
                .crlf_line_feeds
                .partition_point(|&line_feed| line_feed < index)
    }

    /// Maps a source byte offset `source_offset` to its position in `self.text`.
    fn normalized_index(&self, source_offset: usize) -> usize {
        if self.crlf_line_feeds.is_empty() {
            return source_offset;
        }
        // `source_index(i) = i + count(lf < i)` is strictly increasing. Find the smallest `i`
        // whose `source_index(i) >= source_offset`.
        let mut lo = 0usize;
        let mut hi = self.text.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.source_index(mid) < source_offset {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    }
}

/// Per-chunk search view shared across all [`TextTarget`]s in one edit batch, so CRLF->LF
/// normalization and its offset map are constructed at most once per chunk instead of once
/// per target per chunk.
#[derive(Debug)]
pub struct ChunkSearchText<'a> {
    chunk_text: &'a ChunkText<'a>,
    normalized: NormalizedText<'a>,
    normalized_own_end: usize,
}

impl<'a> ChunkSearchText<'a> {
    /// Builds a search view of `chunk_text`. When `normalize_crlf` is `false` or the chunk
    /// contains no `\r\n`, this borrows `chunk_text` with zero allocation.
    #[must_use]
    pub fn new(chunk_text: &'a ChunkText<'a>, normalize_crlf: bool) -> Self {
        let raw = chunk_text.as_str();
        let own_end = chunk_text.chunk().own_text_len();
        let normalized = NormalizedText::new(raw, normalize_crlf);
        let normalized_own_end = normalized.normalized_index(own_end);
        Self {
            chunk_text,
            normalized,
            normalized_own_end,
        }
    }

    fn chunk_text(&self) -> &ChunkText<'_> {
        self.chunk_text
    }

    fn normalized_str(&self) -> &str {
        self.normalized.as_str()
    }

    fn normalized_own_end(&self) -> usize {
        self.normalized_own_end
    }

    /// Maps an index in `normalized_str()` back to the chunk's raw text: a `\n` whose `\r`
    /// was dropped maps back to the `\r`, so a match starting or ending there takes `\r\n`.
    fn source_index(&self, index: usize) -> usize {
        self.normalized.source_index(index)
    }
}

/// How many places of one form a line has given, so that at most `limit` are.
#[derive(Debug, Clone, Copy)]
struct OccurrencesPerLine {
    /// Where the line of the last place given ends, past its line feed.
    line_end: usize,
    /// How many places that line has given.
    count: usize,
    /// The most places one line gives.
    limit: usize,
}

impl OccurrencesPerLine {
    /// The count before any place, for at most `limit` places a line.
    fn new(limit: usize) -> Self {
        Self {
            line_end: 0,
            count: 0,
            limit,
        }
    }

    /// Whether another occurrence starting at `start` fits within the per-line limit,
    /// without consuming quota yet.
    fn has_room(&self, _text: &str, start: usize) -> bool {
        self.limit == usize::MAX || start >= self.line_end || self.count < self.limit
    }

    /// Records a confirmed occurrence starting at `start` of `text`; places come in order.
    fn record(&mut self, text: &str, start: usize) {
        if self.limit == usize::MAX {
            return;
        }
        if start < self.line_end {
            self.count += 1;
            return;
        }
        self.line_end = text
            .get(start..)
            .and_then(|rest| rest.find('\n'))
            .map_or(text.len() + 1, |index| start + index + 1);
        self.count = 1;
    }
}

/// A digest of a text found, each `\r\n` in it taken as `\n`: what the bytes an edit cuts,
/// decoded again, are checked against before they are written. It is 64-bit FNV-1a over the
/// text's UTF-8 bytes, a carriage return before a line feed left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TextDigest(u64);

impl TextDigest {
    /// The digest of no text, the FNV-1a offset basis.
    const EMPTY: Self = Self(0xcbf2_9ce4_8422_2325);

    /// The FNV-1a prime of 64 bits.
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    /// The digest of `text`.
    #[must_use]
    fn new(text: &str) -> Self {
        Self::EMPTY.extend(text)
    }

    /// The digest of the text this is the digest of with `text` after it; a carriage return
    /// that ends one of them and a line feed that starts the next are not taken together.
    #[must_use]
    fn extend(self, text: &str) -> Self {
        let bytes = text.as_bytes();
        let mut digest = self.0;
        for (index, &byte) in bytes.iter().enumerate() {
            if byte == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
                continue;
            }
            digest = (digest ^ u64::from(byte)).wrapping_mul(Self::PRIME);
        }
        Self(digest)
    }
}

/// Completeness of one [`TextOccurrence`]. Only incomplete loose prefixes carry the chunk's
/// true file end offset so `resolve` can tell real EOF from a chunk boundary even under
/// stateful encodings with redundant escape sequences, while complete hits stay chunk-independent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum OccurrenceCompleteness {
    Complete,
    NeedsWord { chunk_end: ByteOffset },
    NeedsBreak { chunk_end: ByteOffset },
}

/// A place the text of an edit was found: which form, its candidate bytes in the file,
/// completeness for loose forms, and whether the text found starts or ends with a line break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextOccurrence {
    /// The form found.
    kind: TextMatchLevel,
    /// The bytes of the place in the file, as [`ChunkText::candidate_file_range`] gives
    /// them: a candidate until the edit checks the bytes it cuts.
    bytes: ByteRange,
    /// What a loose match still needs beyond the chunk's overlap.
    completeness: OccurrenceCompleteness,
    /// Whether the text found starts with a line break, LF or CRLF.
    starts_with_line_break: bool,
    /// Whether the text found ends with a line feed.
    ends_with_line_feed: bool,
}

impl TextOccurrence {
    /// The candidate byte range of this occurrence in the file.
    #[must_use]
    pub fn byte_range(&self) -> ByteRange {
        self.bytes
    }
}

/// The form of the text of an edit a place is of, in the order the levels are tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum TextMatchLevel {
    /// The text as given.
    Exact,
    /// The text with its whitespace taken loosely.
    Loose,
    /// The text without each line's label.
    WithoutLineLabels,
    /// The text without each line's label, whitespace taken loosely.
    WithoutLineLabelsLoose,
}

impl TextMatchLevel {
    /// Whether the level takes whitespace loosely, so that a place of it is not the text and
    /// is not written.
    fn is_loose(self) -> bool {
        match self {
            Self::Exact | Self::WithoutLineLabels => false,
            Self::Loose | Self::WithoutLineLabelsLoose => true,
        }
    }

    /// The token `-v` writes for this level.
    fn diagnostic_name(self) -> &'static str {
        match self {
            Self::Exact => "Exact",
            Self::Loose => "Loose",
            Self::WithoutLineLabels => "Unprefixed",
            Self::WithoutLineLabelsLoose => "UnprefixedLoose",
        }
    }
}

/// Debug form of the match-level token written by `-v`.
struct MatchLevelDiagnostic(TextMatchLevel);

impl fmt::Debug for MatchLevelDiagnostic {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0.diagnostic_name())
    }
}

/// The one place the text of an edit lands on, to be written: its lines, its candidate bytes,
/// whether it matched only after stripping line labels, whether the text found starts or ends
/// with a line break, and the digest of that text. All fields stay private so callers cannot
/// desynchronize `bytes` or `starts_with_line_break` from `digest`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MatchedText {
    lines: LineRange,
    bytes: ByteRange,
    stripped_line_labels: bool,
    starts_with_line_break: bool,
    ends_with_line_feed: bool,
    digest: TextDigest,
}

impl MatchedText {
    /// The lines this match covers, from the line it starts on to the line of its last byte.
    #[must_use]
    pub fn lines(&self) -> LineRange {
        self.lines
    }

    /// Its candidate bytes in the file until [`Self::matches_decoded_cut`] confirms them.
    #[must_use]
    pub fn bytes(&self) -> ByteRange {
        self.bytes
    }

    /// Whether this match was found only after stripping every line's `N:` / `N-` label.
    #[must_use]
    pub fn stripped_line_labels(&self) -> bool {
        self.stripped_line_labels
    }

    /// Whether the matched text starts with a line break, LF or CRLF.
    #[must_use]
    pub fn starts_with_line_break(&self) -> bool {
        self.starts_with_line_break
    }

    /// Whether the matched text ends with a line feed.
    #[must_use]
    pub fn ends_with_line_feed(&self) -> bool {
        self.ends_with_line_feed
    }

    /// Whether `text`, what the bytes `bytes` of a cut decode to when read back, is the text
    /// found here, by its digest, each `\r\n` taken as `\n`: only then are the candidate
    /// bytes the ones to cut. `bytes` end where the place ends, and start where it starts or,
    /// when the text found starts with a line break, past that line break, which `text` then
    /// does not hold.
    #[must_use]
    pub fn matches_decoded_cut(&self, bytes: ByteRange, text: &str) -> bool {
        if bytes.end() != self.bytes.end() {
            return false;
        }
        let digest = if bytes.start() == self.bytes.start() {
            TextDigest::new(text)
        } else if self.starts_with_line_break && bytes.start() > self.bytes.start() {
            TextDigest::new("\n").extend(text)
        } else {
            return false;
        };
        digest == self.digest
    }
}

/// Where the text of an edit lands on the layout.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TextMatch {
    /// Found once at the first level that finds it where it is limited to.
    Found(MatchedText),
    /// For an edit of every place: found as given where it is limited to, at these places,
    /// in file order, none overlapping another.
    FoundEvery(Vec<MatchedText>),
    /// Found once at the first level that finds it where it is limited to, but that level
    /// takes whitespace loosely: the text there is not the text sought, and is not written.
    FoundLoosely {
        /// The lines the place takes, from the line it starts on to the line of its last byte.
        lines: LineRange,
    },
    /// Found more than once, or not known to be unique because a loose prefix was cut off.
    UniquenessUnconfirmed {
        /// Distinct candidate line ranges in order, including any incomplete prefix.
        lines: Vec<LineRange>,
    },
    /// No candidate inside the requested sections, but some outside.
    CandidatesOutsideScope {
        /// Distinct candidate ranges at the first level with any, in order.
        lines: Vec<LineRange>,
    },
    /// Found at no level; the closest lines are worked out apart from this.
    NotFound,
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::str::FromStr;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkText};
    use crate::document::encoding::FileEncoding;
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, LineRange, ReadLocation, ScanPlan,
        ScanScratchPool,
    };
    use crate::document::matcher::text::{
        ChunkSearchText, LineLabels, TextMatch, TextMatchMode, TextOccurrence, TextTarget,
    };

    const TEXT: &str = "\
before the sentence stays\n\
the actual sentence in the file is here\n\
after the sentence stays\n\
same words twice\n\
same words twice\n\
alpha\n\
beta\n      set -euo   pipefail\n\
";

    const SIMILAR: &str = "the actual sentence in the file is here today";

    fn scan<T, F>(text: &str, search: &F) -> (Layout, Vec<T>)
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        scan_bytes(text.as_bytes(), "utf-8", search)
    }

    /// The layout of `bytes` read in `encoding`, and what `search` finds in each chunk.
    fn scan_bytes<T, F>(bytes: &[u8], encoding: &str, search: &F) -> (Layout, Vec<T>)
    where
        T: Send,
        F: Fn(&ChunkText<'_>) -> T + Sync,
    {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("text.txt");
        std::fs::write(&path, bytes).unwrap();
        let encoding = FileEncoding::from_str(encoding).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(encoding)).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let scanned = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan_chunks(options, 0, search)
            .unwrap();
        (scanned.layout, scanned.findings)
    }

    fn search(target: &TextTarget<'_>, chunk: &ChunkText<'_>) -> Vec<TextOccurrence> {
        let mut occurrences = Vec::new();
        let searched = ChunkSearchText::new(chunk, target.needs_crlf_normalization());
        target.search(&searched, &mut occurrences);
        occurrences
    }

    fn resolve_in(text: &str, sought: &str, search_ranges: Option<&[LineRange]>) -> TextMatch {
        let target = TextTarget::new(sought);
        let (layout, findings) = scan(text, &|chunk| search(&target, chunk));
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        target.resolve(&layout, &mut occurrences, search_ranges)
    }

    fn resolve(sought: &str) -> TextMatch {
        resolve_in(TEXT, sought, None)
    }

    #[track_caller]
    fn line_number(line_text: &str) -> u32 {
        let index = TEXT
            .lines()
            .position(|text_line| text_line == line_text)
            .unwrap();
        u32::try_from(index).unwrap() + 1
    }

    fn lines(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }

    fn lines_between(text: &str, range: LineRange) -> String {
        let start = usize::try_from(range.start().as_u32() - 1).unwrap();
        let end = usize::try_from(range.end().as_u32()).unwrap();
        text.strip_suffix('\n')
            .unwrap_or(text)
            .split('\n')
            .skip(start)
            .take(end - start)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn closest_of(sought: &str) -> (Option<ReadLocation>, Option<LineRange>) {
        let target = TextTarget::new(sought);
        let finder = target.closest_lines_finder();
        let (layout, candidates) = scan(TEXT, &|chunk| finder.search_anchors(chunk, &[]));
        assert_eq!(candidates.len(), 1);
        let Some(window) = finder.closest_window(&layout, &candidates[0]) else {
            return (None, None);
        };
        let location = *window.location();
        let closest =
            finder.closest_lines(&window, &lines_between(TEXT, location.line_range()), &[]);
        (Some(location), closest)
    }

    /// The closest lines to `sought` in `text`, anchors starting and runs scored only in
    /// `sections`, all of `text` when empty: the lines before a neighbor is added.
    fn closest_in(text: &str, sought: &str, sections: &[LineRange]) -> Option<LineRange> {
        let target = TextTarget::new(sought);
        let finder = target.closest_lines_finder();
        let (layout, _) = scan(text, &|_| ());
        let anchor_start_ranges: Vec<ByteRange> = sections
            .iter()
            .map(|&lines| layout.line_index().byte_range(lines).unwrap())
            .collect();
        let (layout, candidates) = scan(text, &|chunk| {
            finder.search_anchors(chunk, &anchor_start_ranges)
        });
        assert_eq!(candidates.len(), 1);
        let window = finder.closest_window(&layout, &candidates[0])?;
        let body = lines_between(text, window.location().line_range());
        finder.closest_lines(&window, &body, sections)
    }

    fn numbers(lines: LineRange) -> (u32, u32) {
        (lines.start().as_u32(), lines.end().as_u32())
    }

    #[test]
    fn unique_text_is_found_exactly() {
        let sought = "before the sentence stays";
        let TextMatch::Found(place) = resolve(sought) else {
            panic!("expected the text once");
        };
        assert_eq!(
            numbers(place.lines()),
            (line_number(sought), line_number(sought))
        );
        assert_eq!(place.bytes().len(), u64::try_from(sought.len()).unwrap());
        assert!(!place.stripped_line_labels());
    }

    #[test]
    fn repeated_text_is_not_unique() {
        let TextMatch::UniquenessUnconfirmed { lines: places } = resolve("same words twice") else {
            panic!("expected the text twice");
        };
        assert_eq!(places, [lines(4, 4), lines(5, 5)]);
    }

    #[test]
    fn overlapping_starts_on_one_line_do_not_authorize_an_edit() {
        assert_eq!(
            resolve_in("aaa\n", "aa", None),
            TextMatch::UniquenessUnconfirmed {
                lines: vec![lines(1, 1)]
            }
        );
    }

    #[test]
    fn text_with_other_whitespace_is_found_loosely_and_not_to_be_written() {
        let line = line_number("      set -euo   pipefail");
        for sought in ["set -euo pipefail\n", "set -euo  pipefail"] {
            assert_eq!(
                resolve(sought),
                TextMatch::FoundLoosely {
                    lines: lines(line, line)
                },
                "{sought:?}"
            );
        }
    }

    #[test]
    fn loose_prefix_at_the_end_of_the_overlap_cannot_authorize_an_edit() {
        let target = TextTarget::new("a b");
        for before in ["", "a\tb\n"] {
            let prefix = format!("{before}a\n{}\n", " ".repeat(512));
            let (layout, _) = scan(&format!("{prefix}b\n"), &|_| ());
            let (_, findings) = scan(&prefix, &|chunk| search(&target, chunk));
            let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
            assert!(matches!(
                target.resolve(&layout, &mut occurrences, None),
                TextMatch::UniquenessUnconfirmed { .. }
            ));
        }
    }

    #[test]
    fn eof_can_replace_a_final_break_but_not_a_word() {
        assert_eq!(resolve_in("a\n  ", "a b", None), TextMatch::NotFound);
        assert_eq!(
            resolve_in("foo", "foo\n", None),
            TextMatch::FoundLoosely { lines: lines(1, 1) }
        );
    }

    #[test]
    fn stateful_encoding_with_redundant_escapes_detects_real_eof_for_loose_tails() {
        // Under ISO-2022-JP with redundant `ESC ( B`, re-encoded `candidate_file_range` ends
        // before file EOF, yet `chunk_end` equals file EOF so NeedsBreak promotes and
        // NeedsWord is discarded cleanly.
        let target_break = TextTarget::new("foo\n");
        let (layout, findings) = scan_bytes(b"\x1b(Ba\x1b(B foo", "iso-2022-jp", &|chunk| {
            search(&target_break, chunk)
        });
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        assert_eq!(
            target_break.resolve(&layout, &mut occurrences, None),
            TextMatch::FoundLoosely { lines: lines(1, 1) }
        );

        let target_word = TextTarget::new("foo bar");
        let (layout, findings) = scan_bytes(b"\x1b(Ba\x1b(B foo  ", "iso-2022-jp", &|chunk| {
            search(&target_word, chunk)
        });
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        assert_eq!(
            target_word.resolve(&layout, &mut occurrences, None),
            TextMatch::NotFound
        );
    }

    #[test]
    fn labeled_lines_are_found_as_given_without_their_labels() {
        for sought in [
            "8:alpha\n9:beta",
            "6: alpha\n7: beta",
            "6- alpha\n7: beta",
            "  6-alpha\n\t7: beta",
        ] {
            let TextMatch::Found(place) = resolve(sought) else {
                panic!("expected {sought:?} without its labels");
            };
            assert!(place.stripped_line_labels(), "{sought:?}");
            assert_eq!(
                numbers(place.lines()),
                (line_number("alpha"), line_number("beta"))
            );
            assert_eq!(place.bytes().len(), 10, "{sought:?}");
        }
    }

    #[test]
    fn labeled_lines_with_other_whitespace_are_found_loosely() {
        let alpha = line_number("alpha");
        assert_eq!(
            resolve("6: alpha\n7:  beta"),
            TextMatch::FoundLoosely {
                lines: lines(alpha, alpha + 1)
            }
        );
    }

    #[test]
    fn labels_that_leave_no_word_give_no_form_without_them() {
        for sought in ["12:", "12: \n13-\t", "7-\n"] {
            let target = TextTarget::new(sought);
            let TextMatchMode::Unique(unique) = &target.mode else {
                panic!("expected unique mode");
            };
            assert!(unique.without_line_labels.is_none(), "{sought:?}");
        }
        let target = TextTarget::new("12: alpha");
        let TextMatchMode::Unique(unique) = &target.mode else {
            panic!("expected unique mode");
        };
        let Some(forms) = &unique.without_line_labels else {
            panic!("expected stripped form");
        };
        assert!(forms.loose.is_none());
    }

    #[test]
    fn line_labels_are_on_every_line_on_some_or_on_none() {
        for (text, labels) in [
            ("", LineLabels::Unlabeled),
            ("\n", LineLabels::Unlabeled),
            ("plain\ntext\n", LineLabels::Unlabeled),
            ("2024 notes", LineLabels::Unlabeled),
            (
                "2: ALPHA\n3: BETA",
                LineLabels::Labeled("ALPHA\nBETA".to_owned()),
            ),
            ("12-a\n13:b\n", LineLabels::Labeled("a\nb\n".to_owned())),
            (
                "  7:  indented",
                LineLabels::Labeled(" indented".to_owned()),
            ),
            ("7:\n8: x", LineLabels::Labeled("\nx".to_owned())),
            ("2: ALPHA\nBETA", LineLabels::PartlyLabeled),
            ("ALPHA\n3: BETA\n", LineLabels::PartlyLabeled),
            ("2: ALPHA\n\n4: GAMMA", LineLabels::PartlyLabeled),
        ] {
            assert_eq!(LineLabels::new(text), labels, "{text:?}");
        }
    }

    #[test]
    fn exact_level_wins_over_a_loose_place() {
        let text = "a  b\na b\n";
        let TextMatch::Found(place) = resolve_in(text, "a b", None) else {
            panic!("expected the exact place");
        };
        assert!(!place.stripped_line_labels());
        assert_eq!(numbers(place.lines()), (2, 2));
    }

    #[test]
    fn inside_loose_match_beats_outside_exact_matches_but_not_the_reverse() {
        let text = "a b\na  b\na b\nother\n";
        assert_eq!(
            resolve_in(text, "a b", Some(&[lines(2, 2)])),
            TextMatch::FoundLoosely { lines: lines(2, 2) }
        );
        assert_eq!(
            resolve_in(text, "a b", Some(&[lines(4, 4)])),
            TextMatch::CandidatesOutsideScope {
                lines: vec![lines(1, 1), lines(3, 3)]
            }
        );
    }

    #[test]
    fn overlap_duplicates_do_not_hide_distinct_places_or_truncate_the_report() {
        let target = TextTarget::new("a b");
        let (layout, mut chunks) = scan("a b\na b\na b\na b\na b\na b\n", &|chunk| {
            search(&target, chunk)
        });
        let mut places = chunks.pop().unwrap();
        places.extend_from_within(..);
        places.reverse();
        assert_eq!(
            target.resolve(&layout, &mut places, None),
            TextMatch::UniquenessUnconfirmed {
                lines: (1..=6).map(|line| lines(line, line)).collect()
            }
        );
        let TextMatch::Found(place) = target.resolve(&layout, &mut places, Some(&[lines(3, 3)]))
        else {
            panic!("expected duplicate copies of one exact place to count once");
        };
        assert_eq!(place.lines(), lines(3, 3));
        assert!(!place.stripped_line_labels());
    }

    #[test]
    fn crlf_in_the_text_is_found_exactly_as_a_line_break() {
        for text in [
            "alpha beta\r\nalpha\r\nbeta\r\n",
            "alpha  beta\r\nalpha\r\nbeta\r\n",
        ] {
            for sought in ["alpha\r\nbeta", "alpha\nbeta"] {
                let TextMatch::Found(place) = resolve_in(text, sought, None) else {
                    panic!("expected {sought:?} once in {text:?}");
                };
                assert!(!place.stripped_line_labels(), "{sought:?} in {text:?}");
                assert_eq!(numbers(place.lines()), (2, 3));
                assert_eq!(place.bytes().len(), 11);
            }
        }
    }

    #[test]
    fn carriage_return_alone_is_not_a_line_break() {
        let TextMatch::Found(place) = resolve_in("a\rb\nc\n", "\rb\nc", None) else {
            panic!("expected the text once");
        };
        assert!(!place.starts_with_line_break());
        assert_eq!(numbers(place.lines()), (1, 2));
        assert_eq!(place.bytes().start().as_u64(), 1);
        let TextMatch::Found(place) = resolve_in("a\r\nb\n", "\r\nb", None) else {
            panic!("expected the text once");
        };
        assert!(place.starts_with_line_break());
        assert_eq!(place.bytes().start().as_u64(), 1);
    }

    #[test]
    fn bytes_of_a_place_are_checked_against_the_text_found_there() {
        let TextMatch::Found(place) = resolve_in("keep\r\nfoo\r\nbar\r\n", "\nfoo", None) else {
            panic!("expected the text once");
        };
        assert!(place.starts_with_line_break());
        assert!(place.matches_decoded_cut(place.bytes(), "\r\nfoo"));
        assert!(place.matches_decoded_cut(place.bytes(), "\nfoo"));
        assert!(!place.matches_decoded_cut(place.bytes(), "\r\nfoX"));
        let past_break = ByteRange::new(ByteOffset::new(6), place.bytes().end()).unwrap();
        assert!(place.matches_decoded_cut(past_break, "foo"));
        assert!(!place.matches_decoded_cut(past_break, "\r\nfoo"));
        let TextMatch::Found(place) = resolve_in("a\nb\n", "b", None) else {
            panic!("expected the text once");
        };
        let earlier = ByteRange::new(ByteOffset::new(0), ByteOffset::new(1)).unwrap();
        assert!(!place.matches_decoded_cut(earlier, "b"));
    }

    #[test]
    fn place_past_a_redundant_escape_has_candidate_bytes_from_encoding_again() {
        // `ESC ( B` before `b` switches to ASCII where the line already is, so encoding `a`
        // again puts `b` at byte 1, while the file has it at byte 7: the bytes read back
        // before a cut have to tell.
        let target = TextTarget::new("b");
        let (layout, findings) = scan_bytes(b"\x1b(Ba\x1b(Bb\n", "iso-2022-jp", &|chunk| {
            search(&target, chunk)
        });
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        let TextMatch::Found(place) = target.resolve(&layout, &mut occurrences, None) else {
            panic!("expected the text once");
        };
        let candidate = ByteRange::new(ByteOffset::new(1), ByteOffset::new(2)).unwrap();
        assert_eq!(place.bytes(), candidate);
        assert_eq!(numbers(place.lines()), (1, 1));
        assert!(place.matches_decoded_cut(candidate, "b"));
        assert!(!place.matches_decoded_cut(candidate, "a"));
    }

    #[test]
    fn search_ranges_count_only_the_places_inside_it() {
        let search_ranges = [lines(5, 7)];
        let TextMatch::Found(place) = resolve_in(TEXT, "same words twice", Some(&search_ranges))
        else {
            panic!("expected the one place inside the search_ranges");
        };
        assert_eq!(numbers(place.lines()), (5, 5));
        let outside = [lines(1, 3)];
        assert_eq!(
            resolve_in(TEXT, "alpha", Some(&outside)),
            TextMatch::CandidatesOutsideScope {
                lines: vec![lines(6, 6)]
            }
        );
    }

    /// Where every place of `sought` lands in `text`, as an edit of every place finds it.
    fn resolve_every_in(
        text: &str,
        sought: &str,
        search_ranges: Option<&[LineRange]>,
    ) -> TextMatch {
        let target = TextTarget::every_place(sought);
        let (layout, findings) = scan(text, &|chunk| search(&target, chunk));
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        target.resolve(&layout, &mut occurrences, search_ranges)
    }

    /// The first byte and the lines of each place of `found`.
    #[track_caller]
    fn every_place(found: &TextMatch) -> Vec<(u64, (u32, u32))> {
        let TextMatch::FoundEvery(places) = found else {
            panic!("expected every place, got {found:?}");
        };
        places
            .iter()
            .map(|place| (place.bytes().start().as_u64(), numbers(place.lines())))
            .collect()
    }

    #[test]
    fn every_place_is_taken_from_left_to_right_without_overlap_as_str_replace_takes_it() {
        let text = "aaaaa aa\nb aa\n";
        let found = resolve_every_in(text, "aa", None);
        assert_eq!(
            every_place(&found),
            [(0, (1, 1)), (2, (1, 1)), (6, (1, 1)), (11, (2, 2))]
        );
        assert_eq!(text.matches("aa").count(), 4);
        let TextMatch::FoundEvery(places) = found else {
            unreachable!();
        };
        assert!(places.iter().all(|place| !place.stripped_line_labels()));
    }

    #[test]
    fn every_place_search_avoids_overlapping_candidate_amplification() {
        let target = TextTarget::every_place("aa");
        let text = format!("{}\n", "a".repeat(10));
        let (_, findings) = scan(&text, &|chunk| search(&target, chunk));
        let occurrences: Vec<_> = findings.into_iter().flatten().collect();
        assert_eq!(occurrences.len(), 5);
    }

    #[test]
    fn count_every_place_matches_exact_text_on_overlapping_and_crlf_inputs() {
        assert_eq!(TextTarget::every_place("aa").count_every_place("aaa"), 1);
        assert_eq!(TextTarget::every_place("aa").count_every_place("aaaa"), 2);
        assert_eq!(
            TextTarget::every_place("a\nb").count_every_place("a\r\nb\r\na\r\nb\r\n"),
            2
        );
        assert_eq!(
            TextTarget::every_place("a\r\nb").count_every_place("a\r\nb\na\nb\n"),
            2
        );
        assert_eq!(TextTarget::every_place("a\r").count_every_place("a\r\n"), 0);
    }

    #[test]
    fn every_place_is_found_only_as_given_and_only_inside_the_search_ranges() {
        let text = "a  b\n12: a b\na b\n";
        assert_eq!(
            every_place(&resolve_every_in(text, "a b", None)),
            [(9, (2, 2)), (13, (3, 3))]
        );
        assert_eq!(resolve_every_in(text, "a   b", None), TextMatch::NotFound);
        assert_eq!(resolve_every_in(text, "9: a b", None), TextMatch::NotFound);
        assert_eq!(
            every_place(&resolve_every_in(text, "a b", Some(&[lines(3, 3)]))),
            [(13, (3, 3))]
        );
        assert_eq!(
            resolve_every_in(text, "a b", Some(&[lines(1, 1)])),
            TextMatch::CandidatesOutsideScope {
                lines: vec![lines(2, 2), lines(3, 3)]
            }
        );
    }

    #[test]
    fn every_place_across_chunks_is_counted_once() {
        let target = TextTarget::every_place("a b");
        let (layout, mut chunks) = scan("a b a b\na b\n", &|chunk| search(&target, chunk));
        let mut places = chunks.pop().unwrap();
        places.extend_from_within(..);
        places.reverse();
        assert_eq!(
            every_place(&target.resolve(&layout, &mut places, None)),
            [(0, (1, 1)), (4, (1, 1)), (8, (2, 2))]
        );
    }

    #[test]
    fn resolve_every_ignores_loose_or_unlabeled_candidates() {
        let unique = TextTarget::new("1: a b");
        let every = TextTarget::every_place("1: a b");
        let (layout, findings) = scan("a  b\na b\n", &|chunk| search(&unique, chunk));
        let mut occurrences: Vec<_> = findings.into_iter().flatten().collect();
        assert_ne!(occurrences, []);
        assert_eq!(
            every.resolve(&layout, &mut occurrences, None),
            TextMatch::NotFound
        );
    }

    #[test]
    fn absent_text_is_not_found() {
        assert_eq!(
            resolve("this exact sentence is not in the file"),
            TextMatch::NotFound
        );
    }

    #[test]
    fn similar_sentence_has_the_closest_line() {
        let (location, closest) = closest_of(SIMILAR);
        assert!(location.is_some());
        let sentence = line_number("the actual sentence in the file is here");
        assert_eq!(numbers(closest.unwrap()), (sentence, sentence));
    }

    #[test]
    fn scoped_similarity_scores_only_lines_inside_the_section() {
        // Unscoped, lines 2-3 win; in A (lines 1-2) the run cannot reach `# B`.
        let text = "# A\nalpha\n# B\n";
        let target = TextTarget::new("alpha\n# C");
        let finder = target.closest_lines_finder();
        let end = u64::try_from(text.find("# B").unwrap()).unwrap();
        let scope = ByteRange::new(ByteOffset::new(0), ByteOffset::new(end)).unwrap();
        let (layout, candidates) = scan(text, &|chunk| finder.search_anchors(chunk, &[scope]));
        assert_eq!(candidates.len(), 1);
        let window = finder.closest_window(&layout, &candidates[0]).unwrap();
        let body = lines_between(text, window.location().line_range());
        assert_eq!(
            finder.closest_lines(&window, &body, &[lines(1, 2)]),
            Some(lines(2, 2))
        );
        assert_eq!(finder.closest_lines(&window, &body, &[]), Some(lines(2, 3)));
    }

    #[test]
    fn scored_run_stays_in_one_of_the_sections() {
        // Two sections A, lines 1-2 and 4-5, with B between them. `x` puts a start at
        // line 5 and, aligned back, at line 3 in B: the runs 2-5 and 2-3 score best but
        // leave one section, so line 2 alone wins.
        let text = "# A\nalpha beta gamma delta\n# B\n# A\nx\n";
        let sought = "alpha beta gamma delta\n# Q\nx";
        assert_eq!(closest_in(text, sought, &[]), Some(lines(2, 5)));
        assert_eq!(closest_in(text, sought, &[lines(1, 5)]), Some(lines(2, 5)));
        assert_eq!(
            closest_in(text, sought, &[lines(1, 2), lines(4, 5)]),
            Some(lines(2, 2))
        );
        assert_eq!(
            closest_in(text, sought, &[lines(1, 2), lines(3, 3)]),
            Some(lines(2, 2))
        );
    }

    #[test]
    fn section_without_half_the_sought_text_has_no_closest_lines() {
        let text = "# A\nalpha beta gamma delta\n# B\n# A\nx\n";
        let sought = "alpha beta gamma delta\n# Q\nx";
        assert_eq!(closest_in(text, sought, &[lines(4, 5)]), None);
        assert_eq!(closest_in(text, sought, &[lines(3, 5)]), None);
    }

    #[test]
    fn equally_ranked_runs_keep_the_first_one_tried() {
        // One anchor points to line 1, the other to line 4. Each two-line run
        // shares six of the seven sought characters.
        let text = "aab\nxyx\naaa\nxyz\n";
        let target = TextTarget::new("aab\nxyz");
        let finder = target.closest_lines_finder();
        let (layout, candidates) = scan(text, &|chunk| finder.search_anchors(chunk, &[]));
        assert_eq!(candidates.len(), 1);
        let window = finder.closest_window(&layout, &candidates[0]).unwrap();
        assert_eq!(finder.closest_lines(&window, text, &[]), Some(lines(1, 2)));
    }

    #[test]
    fn closest_lines_returns_none_without_panicking_when_window_text_line_count_mismatches() {
        let target = TextTarget::new("alpha\nbeta");
        let finder = target.closest_lines_finder();
        let (layout, candidates) = scan("alpha\nbeta\ngamma\n", &|chunk| {
            finder.search_anchors(chunk, &[])
        });
        let window = finder.closest_window(&layout, &candidates[0]).unwrap();
        assert_eq!(finder.closest_lines(&window, "only one line\n", &[]), None);
    }

    #[test]
    fn text_sharing_less_than_half_an_anchor_has_no_closest_location() {
        let (location, closest) = closest_of("abcdzzzzqqqq");
        assert!(location.is_none());
        assert!(closest.is_none());
    }

    #[test]
    fn newline_separators_alone_do_not_pass_the_half_character_threshold() {
        // Sought text has 11 characters (6 single-char lines + 5 newlines). A candidate
        // with only 1 matching letter plus 5 newlines would have 6 shared chars, but zero
        // matching letters leaves only 5 shared newlines: 2 * 5 = 10 < 11, so None.
        let text = "a\n2\n3\n4\n5\n6\n";
        assert_eq!(
            closest_in(text, "1\n2\n3\n4\n5\n6\n", &[]),
            Some(lines(1, 6))
        );
        assert_eq!(
            closest_in("x\ny\nz\nu\nv\nw\n", "a\nb\nc\nd\ne\nf\n", &[]),
            None
        );
    }
}
