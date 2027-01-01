// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Planning for targeted `read`: deduplication of identical targets, nesting detection,
//! settlement ordering, pruning of emitted subsections from degraded parents, and omission
//! of nested targets already covered by enclosing `@more` or written lines.

use std::collections::BTreeMap;

use crate::document::layout::{LineNumber, LineRange, LineRangeSet};
use crate::document::output::Budgeted;

use super::content::TargetContent;

/// What stands for a content inside another that is not written at all, and which direct
/// subsections a section that degrades lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NestedOmissionPolicy {
    /// Keep each nested section's own `@more` and omit from a degraded parent any section
    /// given on its own: used by `find --whole`.
    KeepInner,
    /// Prefer an enclosing `@more` that already covers all lines of an unwritten nested item
    /// (except for fingerprint checks, which keep their own `@more`), and omit from a degraded
    /// parent any direct subsection whose pre-NUL lines were all written: used by `read`.
    PreferEnclosing,
}

/// Pre-settlement plan for a batch of [`TargetContent`] items: deduplicated contents,
/// their nesting graph, and the settlement order.
#[derive(Debug)]
pub struct ReadPlan {
    contents: Vec<TargetContent>,
    nesting: TargetNesting,
    order: Vec<usize>,
}

impl ReadPlan {
    /// Builds a plan from `contents`, removing duplicate targets when `deduplicate` is true.
    #[must_use]
    pub fn new(mut contents: Vec<TargetContent>, deduplicate: bool) -> Self {
        if deduplicate {
            remove_repeated(&mut contents);
        }
        let nesting = TargetNesting::new(&contents);
        let order = nesting.settle_order(&contents);
        Self {
            contents,
            nesting,
            order,
        }
    }

    /// Consumes the plan into `(items, nesting, order)`.
    #[must_use]
    pub fn into_parts(self) -> (Vec<Budgeted<TargetContent>>, TargetNesting, Vec<usize>) {
        let items = self
            .contents
            .into_iter()
            .map(|item| Budgeted {
                item,
                is_included: false,
            })
            .collect();
        (items, self.nesting, self.order)
    }
}

/// Removes the later of two targets with identical extent, coalesced unwritten lines, and
/// omitted subsections; failures, headings, and fingerprint checks are always kept.
pub fn remove_repeated(contents: &mut Vec<TargetContent>) {
    if contents.len() <= 1 {
        return;
    }
    if contents.len() == 2 {
        if contents[0].unwritten_lines().next().is_some() && same_target(&contents[0], &contents[1])
        {
            contents.pop();
        }
        return;
    }
    let mut with_lines = Vec::with_capacity(contents.len());
    with_lines.extend(
        (0..contents.len()).filter(|&index| contents[index].unwritten_lines().next().is_some()),
    );
    if with_lines.len() <= 1 {
        return;
    }
    with_lines.sort_unstable_by(|&left, &right| {
        cmp_targets(&contents[left], &contents[right]).then(left.cmp(&right))
    });
    let mut is_repeated = vec![false; contents.len()];
    let mut any_repeated = false;
    for pair in with_lines.windows(2) {
        if let [earlier, later] = *pair
            && same_target(&contents[earlier], &contents[later])
        {
            is_repeated[later] = true;
            any_repeated = true;
        }
    }
    if any_repeated {
        let mut keep = is_repeated.into_iter();
        contents.retain(|_| !keep.next().unwrap_or(false));
    }
}

/// Removes from each degraded section's omitted direct subsections those already given
/// separately under `policy`. Skips all work when `degraded_indices` is empty.
pub fn prune_emitted_subsections(
    items: &mut [Budgeted<TargetContent>],
    degraded_indices: &[usize],
    policy: NestedOmissionPolicy,
    written: &LineRangeSet,
    nul_line: Option<LineNumber>,
) {
    if items.len() <= 1 || degraded_indices.is_empty() {
        return;
    }
    let given_sections: Vec<LineNumber> = match policy {
        NestedOmissionPolicy::KeepInner => {
            let mut starts: Vec<LineNumber> = items
                .iter()
                .filter_map(|item| match &item.item {
                    TargetContent::Section(section) => {
                        section.heading.line_range().map(LineRange::start)
                    }
                    TargetContent::Lines(_)
                    | TargetContent::Fingerprint(_)
                    | TargetContent::Headings(_)
                    | TargetContent::Failed(_) => None,
                })
                .collect();
            starts.sort_unstable();
            starts
        }
        NestedOmissionPolicy::PreferEnclosing => Vec::new(),
    };
    for &index in degraded_indices {
        let Some(TargetContent::Section(section)) = items.get_mut(index).map(|i| &mut i.item)
        else {
            continue;
        };
        section.omitted_headings.retain(|listed| {
            let Some(subsection) = listed.heading().line_range() else {
                return true;
            };
            match policy {
                NestedOmissionPolicy::KeepInner => {
                    given_sections.binary_search(&subsection.start()).is_err()
                }
                NestedOmissionPolicy::PreferEnclosing => {
                    let Some(visible) = subsection.clip_before(nul_line) else {
                        return false;
                    };
                    !written.covers_range(visible)
                }
            }
        });
    }
}

/// Marks in `is_left_out` each unwritten nested section or lines item whose entire extent
/// is already covered by written lines or an earlier `@more` record in settlement `order`.
pub fn omit_covered_nested_targets(
    items: &[Budgeted<TargetContent>],
    nesting: &TargetNesting,
    order: &[usize],
    is_left_out: &mut [bool],
) {
    let can_leave_out = |index: usize| {
        let item = &items[index];
        !item.is_included
            && !is_left_out[index]
            && nesting.has_outer(index)
            && matches!(
                item.item,
                TargetContent::Section(_) | TargetContent::Lines(_)
            )
    };
    if !(0..items.len()).any(can_leave_out) {
        return;
    }
    let mut given = LineRangeSet::default();
    for step in 0..items.len() {
        let index = if order.is_empty() { step } else { order[step] };
        let item = &items[index];
        if is_left_out[index]
            || !matches!(
                item.item,
                TargetContent::Section(_) | TargetContent::Lines(_)
            )
        {
            continue;
        }
        if item.is_included {
            for run in item
                .item
                .written_lines()
                .chain(item.item.omitted_record_lines())
            {
                given.insert(run);
            }
            continue;
        }
        let Some(extent) = item.item.extent() else {
            continue;
        };
        if nesting.has_outer(index) && given.covers_range(extent) {
            is_left_out[index] = true;
        } else {
            given.insert(extent);
        }
    }
}

/// Ordering key for target deduplication: compares extent, coalesced selected runs, and
/// omitted subsection ranges so a depth-truncated section is never treated as equal to a
/// bare line range covering only its own body.
fn cmp_targets(left: &TargetContent, right: &TargetContent) -> std::cmp::Ordering {
    left.extent()
        .map(range_key)
        .cmp(&right.extent().map(range_key))
        .then_with(|| {
            left.joined_lines()
                .map(range_key)
                .cmp(right.joined_lines().map(range_key))
        })
        .then_with(|| {
            left.omitted_heading_ranges()
                .map(range_key)
                .cmp(right.omitted_heading_ranges().map(range_key))
        })
}

fn same_target(left: &TargetContent, right: &TargetContent) -> bool {
    left.extent() == right.extent()
        && left.joined_lines().eq(right.joined_lines())
        && left
            .omitted_heading_ranges()
            .eq(right.omitted_heading_ranges())
}

fn range_key(range: LineRange) -> (LineNumber, LineNumber) {
    (range.start(), range.end())
}

/// Where the contents of one result lie inside one another, by the lines each is about: for
/// each content, the section or lines it is settled after, the one holding it that ends
/// first and, of those, starts last; for a check, the one holding its section. Empty when
/// none lies inside another.
#[derive(Debug, Default)]
pub struct TargetNesting {
    outers: Vec<Option<usize>>,
}

impl TargetNesting {
    /// The nesting of `contents`, found in one pass over them in line order. Of two with the
    /// same lines, the earlier holds the later.
    #[must_use]
    pub fn new(contents: &[TargetContent]) -> Self {
        if contents.len() <= 1 {
            return Self::default();
        }
        let mut extents: Vec<(LineRange, usize)> = Vec::with_capacity(contents.len());
        extents.extend(
            contents
                .iter()
                .enumerate()
                .filter_map(|(index, content)| content.extent().map(|extent| (extent, index))),
        );
        extents.sort_unstable_by(|(left, left_index), (right, right_index)| {
            left.start()
                .cmp(&right.start())
                .then(right.end().cmp(&left.end()))
                .then(left_index.cmp(right_index))
        });
        let mut open: Vec<(LineNumber, usize)> = Vec::with_capacity(extents.len());
        let mut crossed: Option<BTreeMap<LineNumber, usize>> = None;
        let mut outers: Vec<Option<usize>> = Vec::new();
        for (extent, index) in extents {
            let is_outer = matches!(
                contents[index],
                TargetContent::Section(_) | TargetContent::Lines(_)
            );
            let outer = if let Some(map) = crossed.as_mut() {
                let outer = map.range(extent.end()..).next().map(|(_, &outer)| outer);
                if is_outer {
                    map.insert(extent.end(), index);
                }
                outer
            } else {
                while open.last().is_some_and(|&(end, _)| end < extent.start()) {
                    open.pop();
                }
                let holding = open.partition_point(|&(end, _)| end >= extent.end());
                let last = holding.checked_sub(1);
                let outer = last.map(|last| open[last].1);
                if is_outer {
                    match last.filter(|&last| open[last].0 == extent.end()) {
                        Some(last) => open[last].1 = index,
                        None if holding == open.len() => open.push((extent.end(), index)),
                        None => {
                            let mut map: BTreeMap<LineNumber, usize> = open.drain(..).collect();
                            map.insert(extent.end(), index);
                            crossed = Some(map);
                        }
                    }
                }
                outer
            };
            if let Some(outer) = outer {
                if outers.is_empty() {
                    outers = vec![None; contents.len()];
                }
                outers[index] = Some(outer);
            }
        }
        Self { outers }
    }

    /// Whether no content lies inside another.
    #[must_use]
    pub fn is_flat(&self) -> bool {
        self.outers.is_empty()
    }

    /// Whether the content at `index` lies inside a section or lines of the result.
    #[must_use]
    pub fn has_outer(&self, index: usize) -> bool {
        self.outers.get(index).is_some_and(Option::is_some)
    }

    /// The order `contents` are settled in: each in turn, except that a section or lines
    /// inside another is settled right after it, and after what is settled inside it before,
    /// in their own order; and a check once every content before it is. Empty when each is
    /// settled in turn, as when none lies inside another.
    #[must_use]
    pub fn settle_order(&self, contents: &[TargetContent]) -> Vec<usize> {
        if self.is_flat() {
            return Vec::new();
        }
        let count = contents.len();
        let is_check = |index: usize| matches!(contents[index], TargetContent::Fingerprint(_));
        let mut first_inner: Vec<Option<usize>> = vec![None; count];
        let mut next_inner: Vec<Option<usize>> = vec![None; count];
        for index in (0..count).rev() {
            if let Some(outer) = self.outers[index]
                && !is_check(index)
            {
                next_inner[index] = first_inner[outer];
                first_inner[outer] = Some(index);
            }
        }
        let mut is_settled = vec![false; count];
        let mut settled_before = 0;
        let mut order = Vec::with_capacity(count);
        let mut checks: Vec<usize> = Vec::new();
        let mut next_check = 0;
        let mut next: Vec<usize> = Vec::with_capacity(count);
        for (index, outer) in self.outers.iter().enumerate() {
            if outer.is_some() && !is_check(index) {
                continue;
            }
            if is_check(index) {
                checks.push(index);
            } else {
                next.push(index);
            }
            loop {
                while let Some(settled) = next.pop() {
                    is_settled[settled] = true;
                    order.push(settled);
                    let mark = next.len();
                    let mut inner = first_inner[settled];
                    while let Some(found) = inner {
                        next.push(found);
                        inner = next_inner[found];
                    }
                    next[mark..].reverse();
                }
                while settled_before < count && is_settled[settled_before] {
                    settled_before += 1;
                }
                match checks.get(next_check) {
                    Some(&check) if check <= settled_before => {
                        next_check += 1;
                        next.push(check);
                    }
                    Some(_) | None => break,
                }
            }
        }
        order
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::document::fixture::{original_text, scan_utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{LineRange, ScanPlan};
    use crate::document::output::RenderOptions;
    use crate::document::selection::ReadTarget;
    use crate::document::selection::content::{self, TargetContent};

    use super::{TargetNesting, remove_repeated};

    fn contents_for(line_count: u32, raw_targets: &[String]) -> Vec<TargetContent> {
        let lines: Vec<String> = (1..=line_count)
            .map(|number| format!("line {number}"))
            .collect();
        let line_refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let bytes = original_text(&line_refs).into_bytes();
        let targets: Vec<ReadTarget> =
            ReadTarget::parse_all(raw_targets, Path::new("doc.txt"), FileFormat::Plain).collect();
        let plan = targets
            .iter()
            .fold(ScanPlan::empty(), |plan, target| plan | target.scan_plan())
            | ScanPlan::OUTPUT_BYTES;
        let layout = scan_utf8(&bytes, FileFormat::Plain, plan);
        let mut out = Vec::new();
        for target in &targets {
            content::push_target_contents(
                &layout,
                target.resolve(&layout),
                None,
                RenderOptions::new(),
                None,
                &mut out,
            );
        }
        out
    }

    #[test]
    fn content_is_settled_after_the_innermost_one_holding_it() {
        let targets = ["1-10", "8-12", "9-10", "2-9", "3-4"].map(String::from);
        let contents = contents_for(20, &targets);
        let nesting = TargetNesting::new(&contents);
        assert_eq!(nesting.outers, [None, None, Some(0), Some(0), Some(3)]);
        assert_eq!(nesting.settle_order(&contents), [0, 2, 3, 4, 1]);
    }

    #[test]
    fn chain_of_contents_holds_one_outer_each() {
        let targets: Vec<String> = (1..=1600).rev().map(|end| format!("1-{end}")).collect();
        let contents = contents_for(2048, &targets);
        let nesting = TargetNesting::new(&contents);
        let expected: Vec<Option<usize>> =
            (0..1600_usize).map(|index| index.checked_sub(1)).collect();
        assert_eq!(nesting.outers, expected);
        let in_turn: Vec<usize> = (0..1600).collect();
        assert_eq!(nesting.settle_order(&contents), in_turn);
    }

    #[test]
    fn crossing_contents_hold_the_one_ending_first_as_a_search_of_all_finds() {
        let mut seed: u32 = 7;
        let ranges: Vec<(u32, u32)> = (0..300)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                let start = 1 + (seed >> 8) % 500;
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                (start, start + (seed >> 8) % 100)
            })
            .collect();
        let targets: Vec<String> = ranges
            .iter()
            .map(|(start, end)| format!("{start}-{end}"))
            .collect();
        let mut contents = contents_for(600, &targets);
        remove_repeated(&mut contents);
        let extents: Vec<LineRange> = contents
            .iter()
            .map(|content| content.extent().unwrap())
            .collect();
        let searched: Vec<Option<usize>> = extents
            .iter()
            .enumerate()
            .map(|(index, inner)| {
                (0..extents.len())
                    .filter(|&other| {
                        other != index
                            && extents[other].contains_range(*inner)
                            && (extents[other] != *inner || other < index)
                    })
                    .max_by_key(|&other| {
                        (
                            std::cmp::Reverse(extents[other].end()),
                            extents[other].start(),
                            other,
                        )
                    })
            })
            .collect();
        assert!(searched.iter().any(Option::is_some));
        assert_eq!(TargetNesting::new(&contents).outers, searched);
    }
}
