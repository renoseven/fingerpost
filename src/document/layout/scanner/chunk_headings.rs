// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The walk of one chunk that keeps only its headings: every own line classified in order, as
//! the scan of the chunk classifies it, without a line table; the heading lines kept with the
//! classifier each was classified from; and the chunks the walks of the whole file walk again
//! because their walk assumed what the chunks before showed false.

use std::ops::Range;
use std::vec;

use crate::base::byte::ByteOffset;
use crate::document::chunk::{Chunk, ChunkJoint, ChunkText};
use crate::document::encoding::{FileEncoding, LineTerminator};
use crate::document::format::{Format, HeadingLevel, LineClassification};
use crate::document::layout::ScanPlan;
use crate::document::layout::sections::{ChunkHeading, HeadingLine};

use super::boundary::{self, ChunkBoundary, ReconcilableChunk};
use super::chunk_scan_state;

/// A heading line of the chunk: its index among the chunk's own lines, its level, where its
/// text without its line ending is in the chunk's text, and the classifier it was classified
/// from, when the walk kept it.
#[derive(Debug, Clone)]
struct ChunkHeadingLine<M> {
    index: u32,
    level: HeadingLevel,
    text: Range<usize>,
    before: Option<M>,
}

/// The first own line that closed a fence: its index, the classifier after it, and its
/// classification as the lines after it left it.
#[derive(Debug, Clone)]
struct FenceClose<M> {
    index: u32,
    after: M,
}

/// The walk of one exact UTF-8 chunk, `M` being the format's line classifier: each own line
/// classified in order, from the classifier the chunk starts in, the same as
/// [`ChunkScanState`](super::chunk_scan_state::ChunkScanState) classifies it, with what the line after corrects, but no row kept for
/// a line. It keeps the heading lines, made into the chunk's headings once the walk is done,
/// each with the classifier its line was classified from, so that a section can be scanned
/// again on its own from its heading line; that classifier is kept only before a line that
/// [`Format::can_produce_heading`] says may become a heading, itself or by the line after it.
/// It also keeps what the walks of the whole file compare to tell which chunks to walk again,
/// its [`ChunkBoundary`]: the classifiers it started and ended in, the classification its
/// first line gave the line before it, that of its last line, and whether it read on past its
/// own lines; and the first line that closed a fence.
#[derive(Debug, Clone)]
pub struct ChunkHeadings<M> {
    /// Where the chunk's own bytes start in the file.
    own_start: ByteOffset,
    /// The bytes of the byte order mark before the chunk's text; 0 without one.
    bom_len: usize,
    /// The classifier before the first own line.
    start: M,
    /// The classifier: the one before the next line while the own lines are walked, the one
    /// after the last of them once they are.
    classifier: M,
    fence_close: Option<FenceClose<M>>,
    line_count: u32,
    /// The heading lines, in order.
    heading_lines: Vec<ChunkHeadingLine<M>>,
    /// The headings of `lines`, made once the walk is done.
    headings: Vec<ChunkHeading>,
    /// The classification the first own line gave the line before it, when it changed it.
    previous_revision: Option<LineClassification>,
    /// The classification of the last own line walked, as the lines after it left it.
    last_line: Option<LineClassification>,
    /// Where the text of the last own line walked is in the chunk's text.
    last_text_range: Range<usize>,
    /// The classifier the last own line walked was classified from, when it was kept.
    last_before: Option<M>,
    has_classified_next_line: bool,
    joint: ChunkJoint,
}

impl<M: Format> ChunkHeadings<M> {
    /// Walks `chunk`, valid UTF-8 read in `encoding`, from `start` when it is given, as
    /// [`chunk_scan_state::initial_classifier`] starts a chunk otherwise, and makes its headings
    /// as a scan with `plan` makes them. `prior`, the walk of the same chunk before, lends
    /// what it saw from the first line that closed a fence on, when this walk reaches that
    /// line in the classifier `prior` left it in: every line after is then classified alike.
    /// `line_feeds` is lent for the indexes of the line feeds of the own text.
    #[must_use]
    pub fn new(
        chunk: &Chunk<'_>,
        start: Option<&M>,
        prior: Option<&Self>,
        encoding: FileEncoding,
        plan: ScanPlan,
        line_feeds: &mut Vec<usize>,
    ) -> Self {
        let start = chunk_scan_state::initial_classifier(chunk, start, encoding);
        let mut walk = Self {
            own_start: chunk.byte_range().start(),
            bom_len: chunk.bom_len(),
            classifier: start.clone(),
            start,
            fence_close: None,
            line_count: 0,
            heading_lines: Vec::new(),
            headings: Vec::new(),
            previous_revision: None,
            last_line: None,
            last_text_range: 0..0,
            last_before: None,
            has_classified_next_line: false,
            joint: chunk.joint(),
        };
        let text = chunk.text();
        let body = text.as_str();
        let raw = chunk.as_bytes();
        let own_text_len = chunk.own_text_len();
        let own_bytes = body.as_bytes().get(..own_text_len).unwrap_or_default();
        text.line_feeds_into(0..own_text_len, line_feeds);
        let mut line_start = 0;
        let mut is_reused = false;
        for &nl in line_feeds.iter() {
            let terminator = LineTerminator::from_lf(own_bytes, line_start, nl);
            let content_end = terminator.content_end(nl + 1);
            if walk.classify_line(body, line_start..content_end, body.get(nl + 1..), prior) {
                is_reused = true;
                break;
            }
            line_start = nl + 1;
        }
        if !is_reused && (line_start < own_text_len || (line_start == 0 && !raw.is_empty())) {
            walk.classify_line(body, line_start..own_text_len, None, prior);
        }
        walk.classify_next_line(&text, own_text_len);
        walk.heading_lines
            .retain(|line| body.get(line.text.clone()).is_some());
        let headings = walk.heading_lines.iter().filter_map(|line| {
            Some(HeadingLine {
                index: line.index,
                offset: walk.offset(line.text.start),
                level: line.level,
                text: body.get(line.text.clone())?,
            })
        });
        walk.headings = ChunkHeading::from_lines::<M>(headings, plan);
        walk
    }

    /// The classifier the chunk's first line was classified from.
    #[must_use]
    pub fn start_classifier(&self) -> &M {
        &self.start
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

    /// The number of headings.
    #[must_use]
    pub fn heading_count(&self) -> usize {
        self.headings.len()
    }

    /// The two lines the chunk joins its neighbours by.
    #[must_use]
    pub fn joint(&self) -> ChunkJoint {
        self.joint
    }

    /// The headings of the chunk, each line by its index among the chunk's own lines, and the
    /// classifier each heading line was classified from, in the same order.
    #[must_use]
    pub fn into_headings(self) -> ChunkHeadingList<M> {
        ChunkHeadingList {
            headings: self.headings,
            classifiers: HeadingClassifiers {
                heading_lines: self.heading_lines.into_iter(),
            },
        }
    }

    /// What the walk shows at the chunk's edges, for holding it against its neighbours;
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

    /// Where the line whose text starts at `text_start` in the chunk's text starts in the
    /// file: the chunk's first line at the start of its own bytes, a byte order mark included.
    fn offset(&self, text_start: usize) -> ByteOffset {
        let raw_start = if text_start == 0 {
            0
        } else {
            self.bom_len + text_start
        };
        self.own_start.add_usize(raw_start)
    }

    /// Classifies the own line `text` of `body`, `after` being the text from the line after it
    /// on when there is one, and takes the rest of `prior` once it reaches the line that
    /// closed a fence there in the same classifier. Returns whether it did.
    #[inline]
    fn classify_line(
        &mut self,
        body: &str,
        text: Range<usize>,
        after: Option<&str>,
        prior: Option<&Self>,
    ) -> bool {
        let index = self.line_count;
        let content = body.get(text.clone()).unwrap_or_default();
        let before = (M::can_produce_heading(content) || after.is_some_and(M::can_produce_heading))
            .then(|| self.classifier.clone());
        let in_fence = self.classifier.is_in_fence();
        let classified = self.classifier.classify(content);
        let current = classified.current();
        if in_fence && !self.classifier.is_in_fence() && self.fence_close.is_none() {
            self.fence_close = Some(FenceClose {
                index,
                after: self.classifier.clone(),
            });
        }
        if let Some(revision) = classified.previous_revision() {
            self.reclassify_previous(revision);
        }
        self.last_line = Some(current);
        self.last_text_range = text;
        self.last_before = before;
        self.line_count = index + 1;
        if let Some(level) = current.heading_level() {
            self.record_last_heading(level);
        }
        if let Some(prior) = prior
            && let Some(close) = &prior.fence_close
            && close.index == index
            && self.classifier == close.after
        {
            self.reuse_prior(prior, close);
            return true;
        }
        false
    }

    /// Takes the lines from `close`, the line where `prior` first closed a fence and this walk
    /// now leaves the same classifier, as `prior` saw them: that line's kind, the heading lines
    /// from it on, the last line and the classifier after it. The chunk's own text is the same
    /// in both walks, so `prior`'s places in it hold here.
    fn reuse_prior(&mut self, prior: &Self, close: &FenceClose<M>) {
        self.heading_lines.retain(|line| line.index < close.index);
        self.heading_lines.extend(
            prior
                .heading_lines
                .iter()
                .filter(|line| line.index >= close.index)
                .cloned(),
        );
        self.classifier = prior.classifier.clone();
        self.line_count = prior.line_count;
        self.last_line = prior.last_line;
        self.last_text_range = prior.last_text_range.clone();
        self.last_before.clone_from(&prior.last_before);
    }

    /// Classifies the line read on past the own lines, when one was, so that it can correct
    /// the last of them, as [`ChunkScanState`](super::chunk_scan_state::ChunkScanState) looks ahead.
    fn classify_next_line(&mut self, text: &ChunkText<'_>, own_text_len: usize) {
        if let Some(next) = boundary::following_utf8_line(text, own_text_len) {
            let mut ahead = self.classifier.clone();
            self.classify_next(&mut ahead, next);
        }
    }

    /// Classifies `next`, the line after the own lines with its line ending, from `ahead`.
    fn classify_next(&mut self, ahead: &mut M, next: &str) {
        self.has_classified_next_line = true;
        let classified = ahead.classify(LineTerminator::strip(next));
        if let Some(revision) = classified.previous_revision() {
            self.reclassify_previous(revision);
        }
    }

    /// Gives the last line walked the classification `revision` the format now gives it,
    /// holding it as a heading line or no longer as it now is one or not. Before the chunk's
    /// first line, the classification is kept for the line the chunk before ended with.
    fn reclassify_previous(&mut self, revision: LineClassification) {
        let Some(index) = self.line_count.checked_sub(1) else {
            self.previous_revision = Some(revision);
            return;
        };
        self.last_line = Some(revision);
        let is_held = self
            .heading_lines
            .last()
            .is_some_and(|line| line.index == index);
        match (revision.heading_level(), is_held) {
            (Some(level), true) => {
                if let Some(line) = self.heading_lines.last_mut() {
                    line.level = level;
                }
            }
            (Some(level), false) => self.record_last_heading(level),
            (None, true) => {
                self.heading_lines.pop();
            }
            (None, false) => {}
        }
    }

    /// Holds the last line walked as a heading line of `level`.
    fn record_last_heading(&mut self, level: HeadingLevel) {
        if let Some(index) = self.line_count.checked_sub(1) {
            self.heading_lines.push(ChunkHeadingLine {
                index,
                level,
                text: self.last_text_range.clone(),
                before: self.last_before.clone(),
            });
        }
    }
}

impl<M: Format + Sync> ReconcilableChunk<M> for ChunkHeadings<M> {
    fn boundary(&self) -> Option<ChunkBoundary<'_, M>> {
        Self::boundary(self)
    }

    fn joint(&self) -> ChunkJoint {
        Self::joint(self)
    }
}

/// What [`ChunkHeadings::into_headings`] gives: the headings of a chunk, each line by its index
/// among the chunk's own lines, and the classifier each heading line was classified from.
#[derive(Debug)]
pub struct ChunkHeadingList<M> {
    /// The headings, in order.
    pub headings: Vec<ChunkHeading>,
    /// The classifier of each heading line, in the same order.
    pub classifiers: HeadingClassifiers<M>,
}

/// The classifier each heading line of a walked chunk was classified from, in order; `None`
/// for one the walk did not keep, which [`Format::can_produce_heading`] does not let happen.
#[derive(Debug)]
pub struct HeadingClassifiers<M> {
    heading_lines: vec::IntoIter<ChunkHeadingLine<M>>,
}

impl<M> Iterator for HeadingClassifiers<M> {
    type Item = Option<M>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.heading_lines.next().map(|line| line.before)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.heading_lines.size_hint()
    }
}

impl<M> ExactSizeIterator for HeadingClassifiers<M> {}
