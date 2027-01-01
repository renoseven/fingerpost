// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The finished heading table, its single-pass builder, and round-trip section label paths.

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::base::escape::Escape;
use crate::document::format::{FileFormat, HeadingLevel};
use crate::document::layout::lines::{LineNumber, RollingHash};
use crate::document::syntax::{PARENT_SEPARATOR, reads_as_record_field};

use super::heading::{ChunkHeading, Heading};

/// Minimum heading count before [`HeadingTable`] considers building a lazy [`ExactTextIndex`].
/// Small documents scan linearly in sub-microsecond time without heap allocation.
const MIN_INDEX_HEADINGS: usize = 64;

/// Number of `minimal_path` fast-path queries before building [`ExactTextIndex`].
/// A single lookup or an outline alone does not need the index.
const FAST_PATH_INDEX_THRESHOLD: u32 = 12;

/// Heading count at which entering the duplicate slow path immediately builds
/// [`ExactTextIndex`] instead of running multi-depth full-table scans.
const SLOW_PATH_IMMEDIATE_HEADINGS: usize = 256;

/// The minimal or outline path label of one heading in a [`HeadingTable`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingPath {
    /// The heading line, or `Parent > Child` with the fewest ancestors needed to resolve back
    /// to this section alone; when even the full ancestor chain is not unique, the longest
    /// path a single-section scope does not take as another section alone, and `None` when
    /// every path would.
    pub text: Option<Box<str>>,
    /// Whether the label cannot cleanly resolve back to this section as required.
    pub is_ambiguous: bool,
}

/// A heading as a caller gives it, read in a document's format: each step of a parent path
/// (`A > B` means B is under A), and with a parent path the whole text read as one step too,
/// for a heading whose own text holds ` > `.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingSteps {
    steps: Vec<HeadingStep>,
    unsplit: Option<HeadingStep>,
}

impl HeadingSteps {
    /// `text` as `format` reads a requested heading: split on [`PARENT_SEPARATOR`], each step
    /// trimmed, normalized with the format's marks stripped and given the level of its marks;
    /// with a parent path, the whole text read the same way as one step too.
    #[must_use]
    pub fn new(text: &str, format: FileFormat) -> Self {
        let steps: Vec<HeadingStep> = text
            .split(PARENT_SEPARATOR)
            .map(|step| HeadingStep::new(step.trim(), format))
            .collect();
        let unsplit = (steps.len() > 1).then(|| HeadingStep::new(text.trim(), format));
        Self { steps, unsplit }
    }

    /// Whether every step is empty once normalized: the heading lands on nothing and is like
    /// none.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.steps.iter().all(|step| step.normalized.is_empty())
    }

    /// The normalized text of the last step, the heading to land on.
    #[must_use]
    pub fn last_normalized(&self) -> Option<&str> {
        self.steps.last().map(|step| step.normalized.as_str())
    }
}

/// One step of a requested heading: its text, trimmed; that text normalized the way the
/// document's format normalizes its headings; and the level its leading heading marks give.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HeadingStep {
    text: String,
    normalized: String,
    level: Option<HeadingLevel>,
}

impl HeadingStep {
    fn new(text: &str, format: FileFormat) -> Self {
        Self {
            text: text.to_owned(),
            normalized: Heading::strip_and_normalize(format, text),
            level: format.heading_mark_level(text),
        }
    }
}

/// Collects headings across chunks without rebuilding section ends or parent links until
/// [`Self::finish`] computes the entire tree in one O(H) monotonic-stack pass.
pub struct HeadingTableBuilder {
    headings: Vec<Heading>,
}

impl HeadingTableBuilder {
    /// An empty builder with room for `count` headings.
    #[must_use]
    pub fn with_capacity(count: usize) -> Self {
        Self {
            headings: Vec::with_capacity(count),
        }
    }

    /// Appends one chunk's headings numbered on from `lines_before` without rebuilding tree
    /// links.
    pub fn extend_chunk(&mut self, chunk_headings: Vec<ChunkHeading>, lines_before: u32) {
        if chunk_headings.is_empty() {
            return;
        }
        self.headings.extend(
            chunk_headings
                .into_iter()
                .filter_map(|heading| heading.into_file_heading(lines_before)),
        );
    }

    /// Appends one already-positioned file heading without rebuilding tree links.
    pub fn push(&mut self, heading: Heading) {
        self.headings.push(heading);
    }

    /// The number of headings appended so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.headings.len()
    }

    /// Returns the collected headings without running the monotonic-stack finalizer.
    /// Used by splice stretches whose headings are shifted and finalized once in `splice_many`.
    #[must_use]
    pub fn into_headings(self) -> Vec<Heading> {
        self.headings
    }

    /// Consumes the collected headings and runs one O(H) monotonic-stack pass to fill every
    /// heading's `section_heading_end` and `parent` link and record table summary flags.
    ///
    /// # Panics
    ///
    /// Panics if the heading count exceeds `u32::MAX`.
    #[must_use]
    #[track_caller]
    pub fn finish(self) -> HeadingTable {
        let mut headings = self.headings;
        let len = headings.len();
        if len == 0 {
            return HeadingTable::default();
        }
        let default_end =
            u32::try_from(len).unwrap_or_else(|_| panic!("heading table exceeds u32 index range"));
        let mut open = OpenHeadings::new();
        let mut max_depth = 0usize;
        for index in 0..len {
            let level = headings[index].level().as_u8();
            let end =
                u32::try_from(index).unwrap_or_else(|_| panic!("heading index exceeds u32 range"));
            while let Some((open_index, open_level)) = open.last() {
                if open_level < level {
                    break;
                }
                let _ = open.pop();
                if let Some(slot) = headings.get_mut(open_index) {
                    slot.set_section_heading_end(end);
                }
            }
            let parent = match open.last() {
                Some((parent_index, _)) => {
                    let one_based = u32::try_from(parent_index + 1)
                        .unwrap_or_else(|_| panic!("heading parent exceeds u32 range"));
                    NonZeroU32::new(one_based)
                }
                None => None,
            };
            headings[index].set_tree_links(default_end, parent);
            open.push((index, level));
            max_depth = max_depth.max(open.depth());
        }
        HeadingTable {
            headings,
            has_angle_bracket: OnceLock::new(),
            max_depth,
            path_queries: AtomicU32::new(0),
            exact_index: OnceLock::new(),
        }
    }
}

/// Small stack for open headings during monotonic-stack tree computation. Markdown only uses
/// levels 1..=6, so the 8-entry inline buffer avoids heap allocation for all normal documents
/// while spilling to `overflow` for arbitrary `NonZeroU8` levels up to 255.
struct OpenHeadings {
    inline: [(usize, u8); 8],
    len: usize,
    overflow: Vec<(usize, u8)>,
}

impl OpenHeadings {
    fn new() -> Self {
        Self {
            inline: [(0, 0); 8],
            len: 0,
            overflow: Vec::new(),
        }
    }

    fn depth(&self) -> usize {
        self.len + self.overflow.len()
    }

    fn last(&self) -> Option<(usize, u8)> {
        if let Some(&top) = self.overflow.last() {
            Some(top)
        } else if self.len > 0 {
            self.inline.get(self.len - 1).copied()
        } else {
            None
        }
    }

    fn pop(&mut self) -> Option<(usize, u8)> {
        if !self.overflow.is_empty() {
            self.overflow.pop()
        } else if self.len > 0 {
            self.len -= 1;
            self.inline.get(self.len).copied()
        } else {
            None
        }
    }

    fn push(&mut self, item: (usize, u8)) {
        if self.overflow.is_empty()
            && let Some(slot) = self.inline.get_mut(self.len)
        {
            *slot = item;
            self.len += 1;
        } else {
            self.overflow.push(item);
        }
    }
}

/// One distinct heading text in [`ExactTextIndex`], keyed by a representative heading index.
#[derive(Debug, Clone, Copy)]
struct TextGroup {
    /// Index of the first heading in `HeadingTable::headings` with this exact text.
    first: u32,
    /// Number of headings with this exact text.
    count: u32,
    /// Start offset in `ExactTextIndex::positions` (populated only when `count > 1`).
    positions_start: u32,
}

/// Bucket contents in [`ExactTextIndex::buckets`]. A 64-bit hash collision puts multiple
/// distinct [`TextGroup`] entries in `Many`; duplicate identical texts always share one
/// [`TextGroup`] with O(1) comparison against `headings[group.first]`.
#[derive(Debug)]
enum GroupSlot {
    One(TextGroup),
    Many(Vec<TextGroup>),
}

/// Lazily constructed O(H) exact-text index mapping heading text to its sorted heading
/// indexes in [`HeadingTable`]. Built only on demand for large tables once repeated
/// `minimal_path` queries justify its cost.
#[derive(Debug)]
struct ExactTextIndex {
    buckets: HashMap<u64, GroupSlot>,
    /// Flat sorted heading indexes for groups with `count > 1`.
    positions: Vec<u32>,
}

impl ExactTextIndex {
    /// Builds the exact-text index in two linear passes over `headings` (O(H) time, zero
    /// pairwise bucket comparisons).
    fn build(headings: &[Heading]) -> Self {
        let (mut buckets, duplicate_positions) = Self::count_groups(headings);
        if duplicate_positions == 0 {
            return Self {
                buckets,
                positions: Vec::new(),
            };
        }
        let positions = Self::populate_positions(&mut buckets, headings);
        Self { buckets, positions }
    }

    /// Returns the sorted heading indexes for `group` as either a 1-element inline slice or
    /// its slice in `self.positions`.
    fn positions_of<'a>(&'a self, group: &'a TextGroup) -> &'a [u32] {
        if group.count <= 1 {
            std::slice::from_ref(&group.first)
        } else {
            let start = group.positions_start as usize;
            let end = start + group.count as usize;
            self.positions.get(start..end).unwrap_or_default()
        }
    }

    /// Looks up the [`TextGroup`] for exact heading text `text`.
    fn group(&self, headings: &[Heading], text: &str) -> Option<TextGroup> {
        let hash = RollingHash::hash_bytes(text.as_bytes());
        match self.buckets.get(&hash)? {
            GroupSlot::One(group) if headings[group.first as usize].text() == text => Some(*group),
            GroupSlot::One(_) => None,
            GroupSlot::Many(list) => list
                .iter()
                .copied()
                .find(|group| headings[group.first as usize].text() == text),
        }
    }

    fn count_groups(headings: &[Heading]) -> (HashMap<u64, GroupSlot>, usize) {
        let mut buckets: HashMap<u64, GroupSlot> = HashMap::new();
        let mut duplicate_positions = 0usize;
        for (index, heading) in headings.iter().enumerate() {
            let Ok(index_u32) = u32::try_from(index) else {
                break;
            };
            let text = heading.text();
            let hash = RollingHash::hash_bytes(text.as_bytes());
            duplicate_positions +=
                Self::insert_group(&mut buckets, headings, hash, text, index_u32);
        }
        (buckets, duplicate_positions)
    }

    fn insert_group(
        buckets: &mut HashMap<u64, GroupSlot>,
        headings: &[Heading],
        hash: u64,
        text: &str,
        index_u32: u32,
    ) -> usize {
        let new_group = TextGroup {
            first: index_u32,
            count: 1,
            positions_start: 0,
        };
        match buckets.entry(hash) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(GroupSlot::One(new_group));
                0
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => match slot.get_mut() {
                GroupSlot::One(existing) => {
                    if headings[existing.first as usize].text() == text {
                        let added = if existing.count == 1 { 2 } else { 1 };
                        existing.count += 1;
                        added
                    } else {
                        let prev = *existing;
                        *slot.get_mut() = GroupSlot::Many(vec![prev, new_group]);
                        0
                    }
                }
                GroupSlot::Many(list) => {
                    if let Some(existing) = list
                        .iter_mut()
                        .find(|group| headings[group.first as usize].text() == text)
                    {
                        let added = if existing.count == 1 { 2 } else { 1 };
                        existing.count += 1;
                        added
                    } else {
                        list.push(new_group);
                        0
                    }
                }
            },
        }
    }

    fn populate_positions(buckets: &mut HashMap<u64, GroupSlot>, headings: &[Heading]) -> Vec<u32> {
        let mut cursor = 0u32;
        Self::for_each_group_mut(buckets, |group| {
            if group.count > 1 {
                group.positions_start = cursor;
                cursor = cursor.saturating_add(group.count);
            }
        });
        let mut positions = vec![0u32; cursor as usize];
        // Temporarily advance `positions_start` as the write cursor, then restore it below.
        for (index, heading) in headings.iter().enumerate() {
            let Ok(index_u32) = u32::try_from(index) else {
                break;
            };
            let text = heading.text();
            let hash = RollingHash::hash_bytes(text.as_bytes());
            if let Some(group) = Self::find_group_mut(buckets, headings, hash, text)
                && group.count > 1
            {
                if let Some(slot) = positions.get_mut(group.positions_start as usize) {
                    *slot = index_u32;
                }
                group.positions_start += 1;
            }
        }
        Self::for_each_group_mut(buckets, |group| {
            if group.count > 1 {
                group.positions_start -= group.count;
            }
        });
        positions
    }

    fn for_each_group_mut(
        buckets: &mut HashMap<u64, GroupSlot>,
        mut visit: impl FnMut(&mut TextGroup),
    ) {
        for slot in buckets.values_mut() {
            match slot {
                GroupSlot::One(group) => visit(group),
                GroupSlot::Many(list) => {
                    for group in list {
                        visit(group);
                    }
                }
            }
        }
    }

    fn find_group_mut<'a>(
        buckets: &'a mut HashMap<u64, GroupSlot>,
        headings: &[Heading],
        hash: u64,
        text: &str,
    ) -> Option<&'a mut TextGroup> {
        match buckets.get_mut(&hash)? {
            GroupSlot::One(group) if headings[group.first as usize].text() == text => Some(group),
            GroupSlot::One(_) => None,
            GroupSlot::Many(list) => list
                .iter_mut()
                .find(|group| headings[group.first as usize].text() == text),
        }
    }
}

/// Precomputed flags shared across candidate depths in [`HeadingTable::minimal_path`].
#[derive(Clone, Copy)]
struct PathTargetInfo {
    index: usize,
    format: FileFormat,
    is_verbatim: bool,
    has_same_text_ancestor: bool,
    step_level: Option<HeadingLevel>,
    target_matches_level: bool,
}

/// Result of checking one candidate path depth in [`HeadingTable::minimal_path`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathVerdict {
    /// Resolves to `[index]` alone in both `resolve_steps` and `resolve_scope`.
    Unique,
    /// Does not resolve uniquely to `[index]`; records safety as a fallback hint.
    Ambiguous { read_safe: bool, scope_safe: bool },
}

/// The finished headings of a file, in line order, with precomputed section boundaries and
/// parent links. Built only through [`HeadingTableBuilder::finish`] or [`Default`].
pub struct HeadingTable {
    headings: Vec<Heading>,
    /// Whether any heading's raw or NFKC text contains `'>'`; filled on the first path lookup.
    /// When `false`, unsplit literal lookups for multi-step queries cannot match anything and
    /// are skipped in O(1). Last-line reads never ask, so the scan does not walk every heading.
    has_angle_bracket: OnceLock<bool>,
    /// Maximum nesting depth of the heading tree (0 for an empty table).
    max_depth: usize,
    /// Counts `minimal_path` calls to gate lazy construction of `exact_index`.
    path_queries: AtomicU32,
    /// Lazily constructed exact-text index (never built for pure outlines or `K = 1` unique).
    exact_index: OnceLock<ExactTextIndex>,
}

impl HeadingTable {
    /// The headings, in line order.
    #[must_use]
    pub fn as_slice(&self) -> &[Heading] {
        &self.headings
    }

    /// The number of headings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.headings.len()
    }

    /// The heading on line `line`, if that line is a heading.
    #[must_use]
    pub fn heading_at(&self, line: LineNumber) -> Option<&Heading> {
        self.headings
            .binary_search_by_key(&line, Heading::line_number)
            .ok()
            .and_then(|index| self.headings.get(index))
    }

    /// The index of the first heading after the section started by `index`, or `self.len()`.
    #[must_use]
    pub fn section_heading_end(&self, index: usize) -> usize {
        self.headings
            .get(index)
            .map_or(self.headings.len(), Heading::section_heading_end)
    }

    /// The index of the immediate parent heading of `index`, in O(1).
    #[must_use]
    pub fn parent_of(&self, index: usize) -> Option<usize> {
        self.headings.get(index).and_then(Heading::parent_index)
    }

    /// The minimal unique path for the heading at `index` in a document of format `format`:
    /// adds ancestors from the immediate parent upward until the path, as a record line writes
    /// it and read back as [`Self::resolve_steps`] and [`Self::resolve_scope`] read a
    /// requested heading, lands on `index` alone both ways. When even the full ancestor path
    /// cannot, the path is ambiguous: the longest one neither way lands on one other section
    /// alone, else the longest one a scope does not, else none. A heading that already
    /// resolves uniquely on its own gets no ancestor prefix and performs no scratch allocation.
    #[must_use]
    pub fn minimal_path(&self, index: usize, format: FileFormat) -> HeadingPath {
        let queries = self
            .path_queries
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let fast_index = self.exact_index(queries >= FAST_PATH_INDEX_THRESHOLD);
        self.minimal_path_with_index(index, format, fast_index, true, queries)
    }

    /// The label the whole-document outline writes for the heading at `index`: its heading
    /// line alone. Duplicates are not marked ambiguous in the outline; only a
    /// heading line that has a character to escape, contains [`PARENT_SEPARATOR`], or reads as
    /// a record field is checked back. A checked line that does not land on `index` both ways
    /// is marked ambiguous, and omitted when a scope would take another heading alone or it
    /// reads as a field.
    #[must_use]
    pub fn outline_path(&self, index: usize, format: FileFormat) -> HeadingPath {
        let Some(text) = self.headings.get(index).map(Heading::text) else {
            return HeadingPath {
                text: None,
                is_ambiguous: false,
            };
        };
        if reads_as_record_field(text) {
            return HeadingPath {
                text: None,
                is_ambiguous: true,
            };
        }
        let unquoted = text.escape();
        let is_verbatim = unquoted.is_verbatim();
        if is_verbatim && !text.contains(PARENT_SEPARATOR) {
            return HeadingPath {
                text: Some(Box::from(text)),
                is_ambiguous: false,
            };
        }
        let steps = if is_verbatim {
            HeadingSteps::new(text, format)
        } else {
            HeadingSteps::new(&unquoted.to_string(), format)
        };
        let sections = self.resolve_steps(&steps);
        let scope = self.resolve_scope_from(&steps, &sections);
        if sections.contains(&index) && scope.contains(&index) {
            return HeadingPath {
                text: Some(Box::from(text)),
                is_ambiguous: false,
            };
        }
        HeadingPath {
            text: (!matches!(scope.as_slice(), [other] if *other != index))
                .then(|| Box::from(text)),
            is_ambiguous: true,
        }
    }

    /// The indexes of the headings `steps` lands on, in line order: each step matched as
    /// [`Self::match_step`] does, under the headings the step before landed on. Empty when the
    /// steps are blank, deeper than the heading tree, or one lands on nothing.
    #[must_use]
    pub fn resolve_steps(&self, steps: &HeadingSteps) -> Vec<usize> {
        if steps.is_blank() || steps.steps.len() > self.max_depth {
            return Vec::new();
        }
        let mut parents: Option<Vec<usize>> = None;
        for step in &steps.steps {
            let matched =
                self.match_step(&step.text, &step.normalized, step.level, parents.as_deref());
            if matched.is_empty() {
                return Vec::new();
            }
            parents = Some(matched);
        }
        parents.unwrap_or_default()
    }

    /// The indexes of the headings `steps` lands on as a single-section scope, in line order:
    /// those of [`Self::resolve_steps`], joined by those the whole text lands on as one step
    /// when that is another set, else without a heading inside one before it. Empty when
    /// [`Self::resolve_steps`] is.
    #[must_use]
    pub fn resolve_scope(&self, steps: &HeadingSteps) -> Vec<usize> {
        self.resolve_scope_from(steps, &self.resolve_steps(steps))
    }

    /// Whether any heading's raw or NFKC text contains `'>'`.
    fn has_angle_bracket(&self) -> bool {
        *self
            .has_angle_bracket
            .get_or_init(|| self.headings.iter().any(Heading::may_contain_angle_bracket))
    }

    /// Returns the lazy exact-text index if already built, or builds it when `build` is true
    /// and the table is large enough to amortize construction.
    fn exact_index(&self, should_build: bool) -> Option<&ExactTextIndex> {
        if let Some(index) = self.exact_index.get() {
            return Some(index);
        }
        if !should_build || self.headings.len() < MIN_INDEX_HEADINGS {
            return None;
        }
        Some(
            self.exact_index
                .get_or_init(|| ExactTextIndex::build(&self.headings)),
        )
    }

    /// Core implementation of [`Self::minimal_path`]; `allow_lazy_slow_index` lets tests
    /// compare indexed and unindexed paths directly on the same table.
    fn minimal_path_with_index(
        &self,
        index: usize,
        format: FileFormat,
        fast_index: Option<&ExactTextIndex>,
        allow_lazy_slow_index: bool,
        queries: u32,
    ) -> HeadingPath {
        let Some(target) = self.headings.get(index) else {
            return HeadingPath {
                text: None,
                is_ambiguous: false,
            };
        };
        let target_text = target.text();
        let is_target_verbatim = target_text.escape().is_verbatim();
        let step_level = format.heading_mark_level(target_text);
        let target_matches_level = step_level.is_some_and(|level| target.level() == level);
        let can_fast_path = is_target_verbatim
            && !target_text.contains(PARENT_SEPARATOR)
            && !reads_as_record_field(target_text)
            && Self::has_normalized_content(format, target_text);

        if can_fast_path
            && !self.has_exact_duplicate(
                fast_index,
                index,
                target_text,
                step_level,
                target_matches_level,
            )
        {
            return HeadingPath {
                text: Some(Box::from(target_text)),
                is_ambiguous: false,
            };
        }

        let ancestors = self.ancestors_nearest_first(index);
        let is_verbatim = is_target_verbatim
            && ancestors
                .iter()
                .all(|&ancestor| self.headings[ancestor].text().escape().is_verbatim());
        let has_same_text_ancestor = ancestors
            .iter()
            .any(|&ancestor| self.headings[ancestor].text() == target_text);
        let should_build_slow = allow_lazy_slow_index
            && (self.headings.len() >= SLOW_PATH_IMMEDIATE_HEADINGS || queries >= 2);
        let slow_index = fast_index.or_else(|| self.exact_index(should_build_slow));

        let info = PathTargetInfo {
            index,
            format,
            is_verbatim,
            has_same_text_ancestor,
            step_level,
            target_matches_level,
        };
        let mut read_safe_depth = None;
        let mut scope_safe_depth = None;
        for depth in usize::from(can_fast_path)..=ancestors.len() {
            let outermost = if depth == 0 {
                index
            } else {
                ancestors[depth - 1]
            };
            if reads_as_record_field(self.headings[outermost].text()) {
                continue;
            }
            match self.evaluate_candidate_depth(&ancestors[..depth], info, slow_index) {
                PathVerdict::Unique => {
                    return HeadingPath {
                        text: Some(self.join_chain(&ancestors[..depth], index).into_boxed_str()),
                        is_ambiguous: false,
                    };
                }
                PathVerdict::Ambiguous {
                    read_safe,
                    scope_safe,
                } if scope_safe => {
                    scope_safe_depth = Some(depth);
                    if read_safe {
                        read_safe_depth = Some(depth);
                    }
                }
                PathVerdict::Ambiguous { .. } => {}
            }
        }

        // Deferred depth = 0 fallback: only checked when no deeper path was safe.
        if can_fast_path
            && (read_safe_depth.is_none() || scope_safe_depth.is_none())
            && let PathVerdict::Ambiguous {
                read_safe,
                scope_safe: true,
            } = self.evaluate_candidate_depth(&[], info, slow_index)
        {
            scope_safe_depth.get_or_insert(0);
            if read_safe {
                read_safe_depth.get_or_insert(0);
            }
        }

        HeadingPath {
            text: read_safe_depth
                .or(scope_safe_depth)
                .map(|depth| self.join_chain(&ancestors[..depth], index).into_boxed_str()),
            is_ambiguous: true,
        }
    }

    /// Collects the ancestor chain of `index` from immediate parent outward in O(depth).
    fn ancestors_nearest_first(&self, index: usize) -> Vec<usize> {
        let mut ancestors = Vec::new();
        let mut cursor = index;
        while let Some(parent) = self.parent_of(cursor) {
            ancestors.push(parent);
            cursor = parent;
        }
        ancestors
    }

    fn has_exact_duplicate(
        &self,
        exact_index: Option<&ExactTextIndex>,
        index: usize,
        target_text: &str,
        step_level: Option<HeadingLevel>,
        target_matches_level: bool,
    ) -> bool {
        match exact_index {
            Some(exact) => self.has_exact_duplicate_indexed(
                exact,
                index,
                target_text,
                step_level,
                target_matches_level,
            ),
            None => self.has_exact_duplicate_linear(
                index,
                target_text,
                step_level,
                target_matches_level,
            ),
        }
    }

    fn has_exact_duplicate_linear(
        &self,
        index: usize,
        target_text: &str,
        step_level: Option<HeadingLevel>,
        target_matches_level: bool,
    ) -> bool {
        self.headings
            .iter()
            .enumerate()
            .any(|(other_index, other)| {
                other_index != index
                    && other.text() == target_text
                    && (!target_matches_level || Some(other.level()) == step_level)
            })
    }

    fn has_exact_duplicate_indexed(
        &self,
        exact: &ExactTextIndex,
        index: usize,
        target_text: &str,
        step_level: Option<HeadingLevel>,
        target_matches_level: bool,
    ) -> bool {
        let Some(group) = exact.group(&self.headings, target_text) else {
            return false;
        };
        if group.count <= 1 {
            return false;
        }
        if !target_matches_level {
            return true;
        }
        exact.positions_of(&group).iter().any(|&other| {
            let other_usize = other as usize;
            other_usize != index && Some(self.headings[other_usize].level()) == step_level
        })
    }

    /// Evaluates one candidate ancestor prefix `ancestors_nearest_first` + `info.index`. Uses
    /// the O(depth · log H) exact-chain fast path when the chain is verbatim, separator-free,
    /// non-blank, the table has no `>` heading, and `exact_index` is available; otherwise
    /// falls back to the general `HeadingSteps` + `resolve_steps` + `resolve_scope_from`.
    fn evaluate_candidate_depth(
        &self,
        ancestors_nearest_first: &[usize],
        info: PathTargetInfo,
        exact_index: Option<&ExactTextIndex>,
    ) -> PathVerdict {
        if let Some(exact) = exact_index
            && !self.has_angle_bracket()
            && info.is_verbatim
            && let Some(verdict) =
                self.try_evaluate_exact_chain(exact, ancestors_nearest_first, info)
        {
            return verdict;
        }
        let candidate = self.join_chain(ancestors_nearest_first, info.index);
        let steps = if info.is_verbatim {
            HeadingSteps::new(&candidate, info.format)
        } else {
            HeadingSteps::new(&candidate.escape().to_string(), info.format)
        };
        let sections = self.resolve_steps(&steps);
        let scope = self.resolve_scope_from(&steps, &sections);
        Self::verdict_for(info.index, &sections, &scope)
    }

    /// Fast exact-text evaluation for a verbatim candidate chain in a table without `'>'`.
    /// Returns `None` if any step has blank normalized text or is dropped by `prefer_level`,
    /// signalling the caller to run the general `HeadingSteps` path.
    fn try_evaluate_exact_chain(
        &self,
        exact: &ExactTextIndex,
        ancestors_nearest_first: &[usize],
        info: PathTargetInfo,
    ) -> Option<PathVerdict> {
        let target_text = self.headings[info.index].text();
        if !Self::has_normalized_content(info.format, target_text) {
            return None;
        }
        for &ancestor in ancestors_nearest_first {
            let text = self.headings[ancestor].text();
            if !Self::has_normalized_content(info.format, text) {
                return None;
            }
        }

        // Depth 0: only `info.index`'s own exact-text group.
        if ancestors_nearest_first.is_empty() {
            let group = exact.group(&self.headings, target_text)?;
            let positions = exact.positions_of(&group);
            let sections = self.filter_exact_positions(positions, info.step_level);
            let scope = self.filter_nested_sections(&sections);
            return Some(Self::verdict_for(info.index, &sections, &scope));
        }

        // Walk from outermost ancestor down to immediate parent (`ancestors_nearest_first[0]`).
        let mut chain_iter = ancestors_nearest_first.iter().rev().copied();
        let first_ancestor = chain_iter.next()?;
        let first_text = self.headings[first_ancestor].text();
        let first_level = info.format.heading_mark_level(first_text);
        let first_group = exact.group(&self.headings, first_text)?;
        let mut parents =
            self.filter_exact_positions(exact.positions_of(&first_group), first_level);
        if parents.binary_search(&first_ancestor).is_err() {
            return None;
        }

        for ancestor in chain_iter {
            let step_text = self.headings[ancestor].text();
            let step_level = info.format.heading_mark_level(step_text);
            let group = exact.group(&self.headings, step_text)?;
            let positions = exact.positions_of(&group);
            parents = self.match_exact_children(&parents, positions, step_level);
            if parents.binary_search(&ancestor).is_err() {
                return None;
            }
        }

        // Final step: target heading `info.index`.
        let target_group = exact.group(&self.headings, target_text)?;
        let target_positions = exact.positions_of(&target_group);

        // When `info.index` has no same-text ancestor and passes `prefer_level`, `info.index`
        // is guaranteed to appear in both `sections` and `scope`. Finding ANY other valid
        // match immediately proves `Ambiguous { read_safe: true, scope_safe: true }`.
        let can_early_stop = !info.has_same_text_ancestor
            && (info.step_level.is_none() || info.target_matches_level);
        if can_early_stop {
            let mut cursor = 0usize;
            for &parent in &parents {
                let start = (parent + 1).max(cursor);
                let end = self.section_heading_end(parent);
                if start >= end {
                    continue;
                }
                let Ok(start_u32) = u32::try_from(start) else {
                    continue;
                };
                let from = target_positions.partition_point(|&pos| pos < start_u32);
                for &pos in target_positions.get(from..).unwrap_or_default() {
                    let pos_usize = pos as usize;
                    if pos_usize >= end {
                        break;
                    }
                    if pos_usize != info.index
                        && info
                            .step_level
                            .is_none_or(|lvl| self.headings[pos_usize].level() == lvl)
                    {
                        return Some(PathVerdict::Ambiguous {
                            read_safe: true,
                            scope_safe: true,
                        });
                    }
                }
                cursor = end;
            }
            return Some(PathVerdict::Unique);
        }

        let sections = self.match_exact_children(&parents, target_positions, info.step_level);
        let scope = self.filter_nested_sections(&sections);
        Some(Self::verdict_for(info.index, &sections, &scope))
    }

    fn verdict_for(index: usize, sections: &[usize], scope: &[usize]) -> PathVerdict {
        if sections == [index] && scope == [index] {
            return PathVerdict::Unique;
        }
        let is_only_another = |found: &[usize]| matches!(found, [other] if *other != index);
        let scope_safe = !is_only_another(scope);
        let read_safe = scope_safe && !is_only_another(sections);
        PathVerdict::Ambiguous {
            read_safe,
            scope_safe,
        }
    }

    fn filter_exact_positions(
        &self,
        positions: &[u32],
        step_level: Option<HeadingLevel>,
    ) -> Vec<usize> {
        let indexes: Vec<usize> = positions.iter().map(|&p| p as usize).collect();
        self.prefer_level(step_level, indexes)
    }

    fn match_exact_children(
        &self,
        parents: &[usize],
        positions: &[u32],
        step_level: Option<HeadingLevel>,
    ) -> Vec<usize> {
        let mut matched = Vec::new();
        let mut cursor = 0usize;
        for &parent in parents {
            let start = (parent + 1).max(cursor);
            let end = self.section_heading_end(parent);
            if start >= end {
                continue;
            }
            let Ok(start_u32) = u32::try_from(start) else {
                continue;
            };
            let from = positions.partition_point(|&pos| pos < start_u32);
            for &pos in positions.get(from..).unwrap_or_default() {
                let pos_usize = pos as usize;
                if pos_usize >= end {
                    break;
                }
                matched.push(pos_usize);
            }
            cursor = end;
        }
        if matched.is_empty() {
            return matched;
        }
        self.prefer_level(step_level, matched)
    }

    /// Whether `text` has any non-whitespace content once format marks are stripped.
    fn has_normalized_content(format: FileFormat, text: &str) -> bool {
        format
            .strip_heading_marks(text)
            .chars()
            .any(|c| !c.is_whitespace())
    }

    /// Joins `ancestors_nearest_first` from outermost to immediate parent, then `index`, with
    /// [`PARENT_SEPARATOR`].
    fn join_chain(&self, ancestors_nearest_first: &[usize], index: usize) -> String {
        let len: usize = ancestors_nearest_first
            .iter()
            .map(|&ancestor| self.headings[ancestor].text().len() + PARENT_SEPARATOR.len())
            .sum::<usize>()
            + self.headings[index].text().len();
        let mut path = String::with_capacity(len);
        for &ancestor in ancestors_nearest_first.iter().rev() {
            path.push_str(self.headings[ancestor].text());
            path.push_str(PARENT_SEPARATOR);
        }
        path.push_str(self.headings[index].text());
        path
    }

    /// Computes the single-section scope from `matched_steps`, where `steps` landed: expands
    /// to the union with `steps.unsplit` when a literal heading with ` > ` matches a different
    /// set, otherwise drops nested descendants.
    fn resolve_scope_from(&self, steps: &HeadingSteps, matched_steps: &[usize]) -> Vec<usize> {
        if matched_steps.is_empty() {
            return Vec::new();
        }
        let unsplit = if self.has_angle_bracket() {
            steps.unsplit.as_ref().map_or_else(Vec::new, |whole| {
                self.match_step(&whole.text, &whole.normalized, whole.level, None)
            })
        } else {
            Vec::new()
        };
        if !unsplit.is_empty() && unsplit != matched_steps {
            let mut scope: Vec<usize> = matched_steps.iter().chain(&unsplit).copied().collect();
            scope.sort_unstable();
            scope.dedup();
            return scope;
        }
        self.filter_nested_sections(matched_steps)
    }

    /// Drops any section index in ascending `sections` that lies inside an earlier one.
    fn filter_nested_sections(&self, sections: &[usize]) -> Vec<usize> {
        let mut outer_end = None;
        sections
            .iter()
            .copied()
            .filter(|&section| {
                if outer_end.is_some_and(|end| section < end) {
                    return false;
                }
                outer_end = Some(self.section_heading_end(section));
                true
            })
            .collect()
    }

    /// Matches one step of a heading path against `self`, in line order, limited to sections
    /// under `parents` (which must be sorted in ascending index order) when given. Keeps the
    /// best comparison rank (0 exact, 1 normalized, 2 whole words) and prefers `step_level`
    /// when any match at that rank has that level.
    fn match_step(
        &self,
        step_text: &str,
        step_normalized: &str,
        step_level: Option<HeadingLevel>,
        parents: Option<&[usize]>,
    ) -> Vec<usize> {
        if step_normalized.is_empty() {
            return Vec::new();
        }
        if parents.is_none()
            && let Some(exact) = self.exact_index.get()
            && let Some(group) = exact.group(&self.headings, step_text)
        {
            return self.filter_exact_positions(exact.positions_of(&group), step_level);
        }
        let mut best_rank: u8 = 3;
        let mut matches: Vec<usize> = Vec::new();
        let mut visit = |index: usize, heading: &Heading| {
            let Some(rank) = Self::rank_within(step_text, step_normalized, heading, best_rank)
            else {
                return;
            };
            if rank < best_rank {
                best_rank = rank;
                matches.clear();
            }
            matches.push(index);
        };
        match parents {
            None => {
                for (index, heading) in self.headings.iter().enumerate() {
                    visit(index, heading);
                }
            }
            Some(parents) => {
                // `parents` is ascending, and any nested parent closes at or before its
                // enclosing parent's end, so advancing `cursor` visits every descendant once.
                let mut cursor = 0;
                for &parent in parents {
                    let start = (parent + 1).max(cursor);
                    let end = self.section_heading_end(parent);
                    if start >= end {
                        continue;
                    }
                    for (offset, heading) in self
                        .headings
                        .get(start..end)
                        .unwrap_or_default()
                        .iter()
                        .enumerate()
                    {
                        visit(start + offset, heading);
                    }
                    cursor = end;
                }
            }
        }
        if matches.is_empty() {
            return matches;
        }
        self.prefer_level(step_level, matches)
    }

    /// Comparison rank of one step against `heading` up to `max_rank`: 0 exact, 1 normalized,
    /// 2 all words. Skips more expensive checks once a strictly better rank has been found.
    fn rank_within(
        step_text: &str,
        step_normalized: &str,
        heading: &Heading,
        max_rank: u8,
    ) -> Option<u8> {
        if step_text == heading.text() {
            return Some(0);
        }
        if max_rank == 0 {
            return None;
        }
        let normalized = heading.normalized();
        if step_normalized == normalized.as_ref() {
            return Some(1);
        }
        if max_rank == 1 {
            return None;
        }
        Self::contains_all_words(normalized.as_ref(), step_normalized).then_some(2)
    }

    /// Whether every space-separated word of `want` occurs in `heading_text` without cutting
    /// into an ASCII word.
    fn contains_all_words(heading_text: &str, want: &str) -> bool {
        want.split(' ')
            .all(|word| Self::contains_word(heading_text, word))
    }

    /// Whether `word` occurs in `heading_text` without cutting into an ASCII word.
    fn contains_word(heading_text: &str, word: &str) -> bool {
        if word.is_empty() {
            return false;
        }
        let starts_word = word.chars().next().is_some_and(Self::is_ascii_word_char);
        let ends_word = word
            .chars()
            .next_back()
            .is_some_and(Self::is_ascii_word_char);
        let mut from = 0;
        while let Some(found) = heading_text.get(from..).and_then(|rest| rest.find(word)) {
            let at = from + found;
            let before = heading_text
                .get(..at)
                .and_then(|prefix| prefix.chars().next_back());
            let after = heading_text
                .get(at + word.len()..)
                .and_then(|rest| rest.chars().next());
            let cuts_before = starts_word && before.is_some_and(Self::is_ascii_word_char);
            let cuts_after = ends_word && after.is_some_and(Self::is_ascii_word_char);
            if !cuts_before && !cuts_after {
                return true;
            }
            let step = heading_text
                .get(at..)
                .and_then(|rest| rest.chars().next())
                .map_or(1, char::len_utf8);
            from = at + step;
        }
        false
    }

    /// Whether `c` is an ASCII word character.
    fn is_ascii_word_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_'
    }

    /// Filters `indexes` to `level` in place when any matched heading has that level.
    fn prefer_level(&self, level: Option<HeadingLevel>, mut indexes: Vec<usize>) -> Vec<usize> {
        let Some(level) = level else {
            return indexes;
        };
        let has_level = indexes.iter().any(|&index| {
            self.headings
                .get(index)
                .is_some_and(|heading| heading.level() == level)
        });
        if has_level {
            indexes.retain(|&index| {
                self.headings
                    .get(index)
                    .is_some_and(|heading| heading.level() == level)
            });
        }
        indexes
    }
}

impl Default for HeadingTable {
    fn default() -> Self {
        Self {
            headings: Vec::new(),
            has_angle_bracket: OnceLock::new(),
            max_depth: 0,
            path_queries: AtomicU32::new(0),
            exact_index: OnceLock::new(),
        }
    }
}

impl Clone for HeadingTable {
    fn clone(&self) -> Self {
        Self {
            headings: self.headings.clone(),
            has_angle_bracket: self.has_angle_bracket.get().copied().map_or_else(
                OnceLock::new,
                |value| {
                    let cell = OnceLock::new();
                    let _ = cell.set(value);
                    cell
                },
            ),
            max_depth: self.max_depth,
            path_queries: AtomicU32::new(0),
            exact_index: OnceLock::new(),
        }
    }
}

impl PartialEq for HeadingTable {
    fn eq(&self, other: &Self) -> bool {
        self.headings == other.headings
    }
}

impl Eq for HeadingTable {}

impl fmt::Debug for HeadingTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeadingTable")
            .field("headings", &self.headings)
            .field("has_angle_bracket", &self.has_angle_bracket.get())
            .field("max_depth", &self.max_depth)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use crate::base::byte::ByteOffset;
    use crate::document::format::{FileFormat, HeadingLevel, MarkdownFormat};
    use crate::document::layout::ScanPlan;
    use crate::document::layout::sections::heading::{ChunkHeading, HeadingLine};

    use super::{ExactTextIndex, HeadingTable, HeadingTableBuilder};

    fn build_table(entries: &[(&str, u8)]) -> HeadingTable {
        let lines = entries
            .iter()
            .enumerate()
            .map(|(idx, &(text, level))| HeadingLine {
                index: u32::try_from(idx).unwrap(),
                offset: ByteOffset::new(u64::try_from(idx).unwrap() * 32),
                level: HeadingLevel::new(level).unwrap(),
                text,
            });
        let chunk = ChunkHeading::from_lines::<MarkdownFormat>(lines, ScanPlan::HEADINGS);
        let mut builder = HeadingTableBuilder::with_capacity(entries.len());
        builder.extend_chunk(chunk, 0);
        builder.finish()
    }

    #[test]
    fn builder_handles_deep_nesting_beyond_inline_stack_and_sets_parents() {
        // 12 nested levels exercise OpenHeadings' overflow Vec (> 8 inline slots),
        // followed by a sibling at level 3 that closes levels 3..=12.
        let mut entries: Vec<(String, u8)> =
            (1u8..=12).map(|lvl| (format!("H{lvl}"), lvl)).collect();
        entries.push(("Sibling3".to_owned(), 3));
        entries.push(("Root2".to_owned(), 1));
        let borrowed: Vec<(&str, u8)> = entries
            .iter()
            .map(|(text, lvl)| (text.as_str(), *lvl))
            .collect();
        let table = build_table(&borrowed);
        assert_eq!(table.len(), 14);
        assert_eq!(table.max_depth, 12);
        // Levels 1 and 2 stay open through Sibling3 (closed at Root2 = index 13).
        assert_eq!(table.section_heading_end(0), 13);
        assert_eq!(table.parent_of(0), None);
        assert_eq!(table.section_heading_end(1), 13);
        assert_eq!(table.parent_of(1), Some(0));
        // Levels 3..=12 (indexes 2..12) close at Sibling3 (index 12).
        for idx in 2..12 {
            assert_eq!(table.section_heading_end(idx), 12, "idx={idx}");
            assert_eq!(table.parent_of(idx), Some(idx - 1), "idx={idx}");
        }
        // Sibling3 has parent level 2 (index 1) and closes at Root2 (index 13).
        assert_eq!(table.parent_of(12), Some(1));
        assert_eq!(table.section_heading_end(12), 13);
        // Root2 is top-level through EOF (14).
        assert_eq!(table.parent_of(13), None);
        assert_eq!(table.section_heading_end(13), 14);
    }

    #[test]
    fn chunked_assembly_matches_single_chunk_regardless_of_chunk_count() {
        let entries: Vec<(String, u8)> = (0..120)
            .map(|i| {
                let level = match i % 6 {
                    0 => 1,
                    1 | 3 => 2,
                    _ => 3,
                };
                (
                    format!("{} Heading {i}", "#".repeat(usize::from(level))),
                    level,
                )
            })
            .collect();
        let borrowed: Vec<(&str, u8)> = entries
            .iter()
            .map(|(text, lvl)| (text.as_str(), *lvl))
            .collect();
        let whole = build_table(&borrowed);

        for chunk_size in [1usize, 3, 17, 60] {
            let mut builder = HeadingTableBuilder::with_capacity(entries.len());
            let mut lines_before = 0u32;
            for slice in borrowed.chunks(chunk_size) {
                let lines =
                    slice
                        .iter()
                        .enumerate()
                        .map(|(local_idx, &(text, level))| HeadingLine {
                            index: u32::try_from(local_idx).unwrap(),
                            offset: ByteOffset::new(
                                (u64::from(lines_before) + u64::try_from(local_idx).unwrap()) * 32,
                            ),
                            level: HeadingLevel::new(level).unwrap(),
                            text,
                        });
                let chunk = ChunkHeading::from_lines::<MarkdownFormat>(lines, ScanPlan::HEADINGS);
                builder.extend_chunk(chunk, lines_before);
                lines_before += u32::try_from(slice.len()).unwrap();
            }
            let chunked = builder.finish();
            assert_eq!(chunked, whole, "chunk_size={chunk_size}");
            for idx in 0..whole.len() {
                assert_eq!(
                    chunked.section_heading_end(idx),
                    whole.section_heading_end(idx),
                    "chunk_size={chunk_size} idx={idx}"
                );
                assert_eq!(
                    chunked.parent_of(idx),
                    whole.parent_of(idx),
                    "chunk_size={chunk_size} idx={idx}"
                );
            }
        }
    }

    #[test]
    fn lazy_exact_index_stays_absent_for_outline_and_single_query() {
        let entries: Vec<(String, u8)> = (0..100).map(|i| (format!("## Item {i:03}"), 2)).collect();
        let borrowed: Vec<(&str, u8)> = entries
            .iter()
            .map(|(text, lvl)| (text.as_str(), *lvl))
            .collect();
        let table = build_table(&borrowed);

        // Pure outline never initializes the exact-text index.
        for idx in 0..table.len() {
            let path = table.outline_path(idx, FileFormat::Markdown);
            assert!(!path.is_ambiguous);
        }
        assert!(table.exact_index.get().is_none());

        // Single minimal_path query stays on linear fast path without building the index.
        let one = table.minimal_path(50, FileFormat::Markdown);
        assert!(!one.is_ambiguous);
        assert_eq!(one.text.as_deref(), Some("## Item 050"));
        assert!(table.exact_index.get().is_none());

        // Reaching FAST_PATH_INDEX_THRESHOLD lazily builds the index.
        for idx in 0..16 {
            let path = table.minimal_path(idx, FileFormat::Markdown);
            assert!(!path.is_ambiguous);
        }
        assert!(table.exact_index.get().is_some());
    }

    #[test]
    fn indexed_and_unindexed_minimal_path_agree_on_duplicates_and_nested_same_names() {
        let mut entries: Vec<(String, u8)> = vec![("# Handbook".to_owned(), 1)];
        for chapter in 1..=5 {
            entries.push((format!("## Chapter {chapter:03}"), 2));
            for part in 0..3 {
                entries.push((format!("### Part {part}"), 3));
                for leaf in 0..4 {
                    let name = if leaf % 2 == 1 { "Usage" } else { "Notes" };
                    entries.push((format!("#### {name}"), 4));
                }
            }
        }
        // Add nested same-name Setext headings and field-like headings.
        entries.push(("Target".to_owned(), 1));
        entries.push(("Target".to_owned(), 2));
        entries.push(("Target".to_owned(), 3));
        entries.push(("loose".to_owned(), 1));
        entries.push(("## Sub".to_owned(), 2));
        entries.push(("path=ambiguous Other".to_owned(), 1));
        entries.push(("## Sub".to_owned(), 2));
        entries.push(("#".to_owned(), 1));
        entries.push(("## Sub".to_owned(), 2));

        let borrowed: Vec<(&str, u8)> = entries
            .iter()
            .map(|(text, lvl)| (text.as_str(), *lvl))
            .collect();
        let table = build_table(&borrowed);
        let exact = ExactTextIndex::build(&table.headings);
        for idx in 0..table.len() {
            let unindexed =
                table.minimal_path_with_index(idx, FileFormat::Markdown, None, false, 1);
            let indexed =
                table.minimal_path_with_index(idx, FileFormat::Markdown, Some(&exact), false, 100);
            assert_eq!(
                indexed,
                unindexed,
                "mismatch at idx={idx} ({:?})",
                table.headings[idx].text()
            );
        }
    }

    #[test]
    fn outline_paths_keep_duplicate_titles_but_flag_ambiguous_labels() {
        let entries = [
            ("# Changelog", 1),
            ("## 1.2.0", 2),
            ("### Fixed", 3),
            ("## 1.1.0", 2),
            ("### Fixed", 3),
            ("Overview", 1),
            ("Overview", 2),
            ("#", 1),
            ("loose end", 1),
            ("path=ambiguous Other", 1),
            ("# A > B", 1),
            ("# A", 1),
            ("## B", 2),
            ("# V\u{1b}1", 1),
            ("# V\\0331", 1),
        ];
        let table = build_table(&entries);
        // Repeated headings stay unmarked in the outline, even when nested.
        for idx in [2, 4, 5, 6, 7] {
            let path = table.outline_path(idx, FileFormat::Markdown);
            assert!(!path.is_ambiguous, "idx={idx}");
            assert_eq!(path.text.as_deref(), Some(entries[idx].0));
        }
        // Field-like headings are omitted and marked ambiguous.
        for idx in [8, 9] {
            let path = table.outline_path(idx, FileFormat::Markdown);
            assert!(path.is_ambiguous, "idx={idx}");
            assert_eq!(path.text, None);
        }
        // Literal ` > ` heading checked back: resolve_steps lands on `## B`, scope lands on both.
        let sep_path = table.outline_path(10, FileFormat::Markdown);
        assert!(sep_path.is_ambiguous);
        assert_eq!(sep_path.text.as_deref(), Some("# A > B"));
        // Escaped heading `# V\x1b1` prints as `# V\0331`, which lands on the literal alone.
        let esc_path = table.outline_path(13, FileFormat::Markdown);
        assert!(esc_path.is_ambiguous);
        assert_eq!(esc_path.text, None);
    }

    #[test]
    fn indexed_and_unindexed_minimal_path_agree_across_random_trees() {
        const TEXTS: [&str; 16] = [
            "A",
            "B",
            "Usage",
            "Notes",
            "A > B",
            "X\u{1b}",
            "X\\033",
            "loose",
            "path=ambiguous X",
            "Item",
            "Part",
            "Chapter",
            "Overview",
            "fi",
            "\u{FB01}",
            "",
        ];
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % u64::try_from(bound).unwrap()).unwrap()
        };
        for _ in 0..200 {
            let count = 2 + next(20);
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let level = u8::try_from(1 + next(4)).unwrap();
                let word = TEXTS[next(TEXTS.len())];
                let text = if next(4) == 0 && !word.is_empty() {
                    // Setext-style heading without leading `#`.
                    word.to_owned()
                } else {
                    format!("{} {word}", "#".repeat(usize::from(level)))
                };
                entries.push((text, level));
            }
            let borrowed: Vec<(&str, u8)> = entries
                .iter()
                .map(|(text, lvl)| (text.as_str(), *lvl))
                .collect();
            let table = build_table(&borrowed);
            let exact = ExactTextIndex::build(&table.headings);
            for idx in 0..table.len() {
                let unindexed =
                    table.minimal_path_with_index(idx, FileFormat::Markdown, None, false, 1);
                let indexed = table.minimal_path_with_index(
                    idx,
                    FileFormat::Markdown,
                    Some(&exact),
                    false,
                    100,
                );
                assert_eq!(
                    indexed, unindexed,
                    "mismatch at idx={idx} in tree {borrowed:?}"
                );
            }
        }
    }
}
