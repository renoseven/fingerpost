// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Segments: the six runs of lines the body of a section of 4096 bytes or more is cut into for
//! its fingerprint, each but the first starting at a paragraph, list item or nested heading
//! chosen by its content, each kept as a digest of 24 bits; and the lines of the section now
//! that hold what changed in them, with the nearest line with text on either side that does not.

use std::iter;
use std::ops::Range;

use crate::base::byte::ByteRange;
use crate::document::layout::{LineHashes, LineIndex, LineNumber, LineRange, Section};

use super::{Digest, Fingerprint};

/// The number of segments a body is cut into.
pub const SEGMENT_COUNT: usize = 6;

/// The bits of a segment's digest.
pub const SEGMENT_BITS: u32 = 24;

/// The bits of the key a unit is chosen by.
const KEY_BITS: u32 = 64;

/// The digests of the six segments of a section's body, in order; a segment without lines has the
/// digest of no lines.
///
/// The body, the lines after the heading, is made of units: each nested heading line, and
/// each run of paragraph lines between blank lines and headings, cut again before each line
/// that starts a list item. It is cut before five of them: the unit before which it is cut for
/// the `k`-th time, `k` from 1 to 5, is of those that start between `(2k − 1) / 12` and
/// `(2k + 1) / 12` of the body's bytes in, the one whose lines have the least digest. So a
/// change in one unit moves no cut but where that unit is the one chosen, and each segment is
/// whole units. A window without a unit cuts nothing, and the segment it would start has no
/// lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Segments([Digest; SEGMENT_COUNT]);

impl Segments {
    /// The segments of the body of `section`, computed by streaming logical units with zero
    /// heap allocation.
    #[must_use]
    pub fn new(section: &Section<'_>) -> Self {
        let Some((offsets, hashes, body_lines, body_bytes)) = body_parts(section) else {
            return Self([empty_segment_digest(); SEGMENT_COUNT]);
        };
        let cut = cut_segments(
            offsets,
            hashes,
            body_lines,
            body_bytes,
            offsets.logical_unit_ranges(body_lines),
        );
        Self(cut.map(|segment| segment.map_or_else(empty_segment_digest, |segment| segment.digest)))
    }

    /// Computes the current segments of `section` and, when `kept` is given, the partial
    /// changed ranges against `kept`, cutting the body at most once.
    #[must_use]
    pub fn of_section_and_partial_changes(
        kept: Option<&Self>,
        section: &Section<'_>,
    ) -> (Self, Option<Vec<ChangedRange>>) {
        let Some(kept) = kept else {
            return (Self::new(section), None);
        };
        let Some(body) = Body::from_section(section) else {
            return (Self([empty_segment_digest(); SEGMENT_COUNT]), None);
        };
        let cut = body.cut();
        let current =
            Self(cut.map(|segment| {
                segment.map_or_else(empty_segment_digest, |segment| segment.digest)
            }));
        let ranges = kept.partial_change_ranges_from_cut(&body, cut);
        (current, ranges)
    }

    /// The digests, in order.
    #[must_use]
    pub fn digests(&self) -> &[Digest; SEGMENT_COUNT] {
        &self.0
    }

    /// The lines of `section` as it is now that hold what changed in these segments, as
    /// [`Segments::changed_segments`] finds them, each from its first unit through its last,
    /// in order, each with the nearest line with text on either side that holds no change, as
    /// [`ChangedRange`] tells. `None` when no lines hold a change, when all of the body does,
    /// or when a deletion, reordering, or duplicate overwrite cannot be isolated without
    /// missing changes.
    #[must_use]
    pub fn partial_change_ranges(&self, section: &Section<'_>) -> Option<Vec<ChangedRange>> {
        let body = Body::from_section(section)?;
        let cut = body.cut();
        self.partial_change_ranges_from_cut(&body, cut)
    }

    /// Locates partial changes from an already-cut `body` and `cut`.
    fn partial_change_ranges_from_cut(
        &self,
        body: &Body<'_>,
        cut: [Option<Segment>; SEGMENT_COUNT],
    ) -> Option<Vec<ChangedRange>> {
        let mut nonempty = [None; SEGMENT_COUNT];
        let mut nonempty_count = 0usize;
        for segment in cut.into_iter().flatten() {
            nonempty[nonempty_count] = Some(segment);
            nonempty_count += 1;
        }
        let (changed, changed_count) =
            self.changed_segments(body, nonempty.get(..nonempty_count).unwrap_or_default())?;
        let mut changed_line_count = 0u32;
        for slot in changed.iter().take(changed_count).flatten() {
            changed_line_count = changed_line_count.saturating_add(slot.line_count());
        }
        if changed_count == 0 || changed_line_count == body.lines.line_count() {
            return None;
        }
        let lines = body.section_lines;
        let offsets = body.offsets;
        let mut ranges = Vec::with_capacity(changed_count);
        for index in 0..changed_count {
            let segment_lines = changed.get(index).copied().flatten()?;
            let first_unchanged = index
                .checked_sub(1)
                .and_then(|previous| changed.get(previous).copied().flatten())
                .map_or(lines.start().as_u32(), |previous| {
                    previous.end().as_u32().saturating_add(1)
                });
            let last_unchanged = changed
                .get(index + 1)
                .copied()
                .flatten()
                .map_or(lines.end().as_u32(), |next| {
                    next.start().as_u32().saturating_sub(1)
                });
            ranges.push(ChangedRange {
                lines: body.unit_lines_of(segment_lines),
                unchanged_before: (first_unchanged..segment_lines.start().as_u32())
                    .rev()
                    .find_map(|number| {
                        LineNumber::new(number).filter(|&line| offsets.has_text(line))
                    }),
                unchanged_after: (segment_lines.end().as_u32().saturating_add(1)..=last_unchanged)
                    .find_map(|number| {
                        LineNumber::new(number).filter(|&line| offsets.has_text(line))
                    }),
            });
        }
        Some(ranges)
    }

    /// The lines of `body`, cut as it is now into `segments`, that hold what changed in these:
    /// each run of segments next to each other that do not match a kept digest in strictly
    /// increasing order, less the lines at either end of it that are whole the segment of
    /// these that comes there, as [`Segments::trim_unchanged_ends`] finds them. `None` when a
    /// deletion, a reordering, or a rewritten copy of another kept segment would otherwise be
    /// left unreported.
    fn changed_segments(
        &self,
        body: &Body<'_>,
        segments: &[Option<Segment>],
    ) -> Option<([Option<LineRange>; SEGMENT_COUNT], usize)> {
        let matched = self.match_kept_indices(segments)?;
        let mut accounted = [false; SEGMENT_COUNT];
        for kept in matched.iter().copied().flatten() {
            if let Some(slot) = accounted.get_mut(kept) {
                *slot = true;
            }
        }
        let mut changed = [None; SEGMENT_COUNT];
        let mut changed_count = 0usize;
        let mut first = 0usize;
        while first < segments.len() {
            let run_changed = matched.get(first).copied().flatten().is_none();
            let mut after = first + 1;
            while after < segments.len()
                && matched.get(after).copied().flatten().is_none() == run_changed
            {
                after += 1;
            }
            if !run_changed {
                first = after;
                continue;
            }
            let before = first
                .checked_sub(1)
                .and_then(|previous| matched.get(previous).copied().flatten());
            let next_kept = matched.get(after).copied().flatten();
            let from = before.map_or(0, |index| index + 1);
            let to = next_kept.unwrap_or(SEGMENT_COUNT);
            if from > to {
                return None;
            }
            let indices = from..to;
            let run_first = segments.get(first).copied().flatten()?;
            let run_last = segments.get(after.checked_sub(1)?).copied().flatten()?;
            let lines = LineRange::new(run_first.lines.start(), run_last.lines.end())?;
            match self.trim_unchanged_ends(body, lines, indices.clone(), &mut accounted) {
                Some(lines) => {
                    changed[changed_count] = Some(lines);
                    changed_count += 1;
                }
                None if self.has_unaccounted_nonempty(indices, accounted) => return None,
                None => {}
            }
            first = after;
        }
        Some((changed, changed_count))
    }

    /// Finds an order-preserving one-to-one assignment of every current segment whose digest
    /// appears in `self.0` to a kept slot in `0..SEGMENT_COUNT`, such that no non-empty kept
    /// segment is silently skipped without a changed run covering its gap.
    ///
    /// Returns `None` when segments were reordered, duplicated beyond their kept multiplicity,
    /// or deleted between two adjacent kept segments (or at an unmatched-free end).
    fn match_kept_indices(
        &self,
        segments: &[Option<Segment>],
    ) -> Option<[Option<usize>; SEGMENT_COUNT]> {
        let mut assigned = [None; SEGMENT_COUNT];
        self.assign_kept_from(segments, 0, None, 0, &mut assigned)
            .then_some(assigned)
    }

    /// Backtracking search for [`Self::match_kept_indices`] over at most 6 segments.
    fn assign_kept_from(
        &self,
        segments: &[Option<Segment>],
        cur_index: usize,
        prev_matched_cur: Option<usize>,
        next_kept: usize,
        assigned: &mut [Option<usize>; SEGMENT_COUNT],
    ) -> bool {
        let Some(segment) = segments.get(cur_index).copied().flatten() else {
            // If the last current segment was matched (no trailing changed run), every
            // remaining kept slot after it must be empty.
            let has_trailing_changed_run = segments.is_empty()
                || prev_matched_cur.is_none_or(|prev| prev + 1 < segments.len());
            return has_trailing_changed_run || self.all_empty_in(next_kept..SEGMENT_COUNT);
        };
        let empty = empty_segment_digest();
        let appears_in_kept = segment.digest != empty && self.0.contains(&segment.digest);
        if !appears_in_kept {
            assigned[cur_index] = None;
            return self.assign_kept_from(
                segments,
                cur_index + 1,
                prev_matched_cur,
                next_kept,
                assigned,
            );
        }
        let has_changed_run_before =
            prev_matched_cur.map_or(cur_index > 0, |prev| cur_index > prev + 1);
        for kept_index in next_kept..SEGMENT_COUNT {
            if self.0[kept_index] != segment.digest {
                continue;
            }
            if !has_changed_run_before && !self.all_empty_in(next_kept..kept_index) {
                // Any later kept_index would also include this non-empty gap.
                break;
            }
            assigned[cur_index] = Some(kept_index);
            if self.assign_kept_from(
                segments,
                cur_index + 1,
                Some(cur_index),
                kept_index + 1,
                assigned,
            ) {
                return true;
            }
            assigned[cur_index] = None;
        }
        false
    }

    /// Whether every kept slot in `range` is an empty segment.
    fn all_empty_in(&self, range: Range<usize>) -> bool {
        let empty = empty_segment_digest();
        self.0
            .get(range)
            .unwrap_or_default()
            .iter()
            .all(|&digest| digest == empty)
    }

    /// Whether any kept slot in `range` is non-empty and was not matched or trimmed off.
    fn has_unaccounted_nonempty(
        &self,
        range: Range<usize>,
        accounted: [bool; SEGMENT_COUNT],
    ) -> bool {
        let empty = empty_segment_digest();
        range.into_iter().any(|index| {
            self.0.get(index).is_some_and(|&digest| digest != empty)
                && !accounted.get(index).copied().unwrap_or(true)
        })
    }

    /// What is left of `run`, segments of `body` next to each other that all changed, once the
    /// lines at either end of it that are whole a segment of these are taken off: from the
    /// front, the lines from its start to before the first line of a unit, or through its end,
    /// whose digest is that of the first of `indices`, the segments of these that can be in
    /// it, and so on with the next; then the same from the back. A segment of these without
    /// lines is taken off as none. `None` when nothing is left.
    fn trim_unchanged_ends(
        &self,
        body: &Body<'_>,
        run: LineRange,
        mut indices: Range<usize>,
        accounted: &mut [bool; SEGMENT_COUNT],
    ) -> Option<LineRange> {
        let empty = empty_segment_digest();
        let mut first = run.start().as_u32();
        let mut last = run.end().as_u32();
        while first <= last {
            let Some(index) = indices.clone().next() else {
                break;
            };
            let Some(&digest) = self.0.get(index) else {
                break;
            };
            let cut = if digest == empty {
                Some(first)
            } else {
                body.unit_starts(first + 1, last)
                    .chain(iter::once(last + 1))
                    .find(|&cut| body.digest(first, cut - 1) == Some(digest))
            };
            let Some(cut) = cut else {
                break;
            };
            if let Some(slot) = accounted.get_mut(index) {
                *slot = true;
            }
            indices.next();
            first = cut;
        }
        while first <= last {
            let Some(index) = indices.clone().next_back() else {
                break;
            };
            let Some(&digest) = self.0.get(index) else {
                break;
            };
            let cut = if digest == empty {
                Some(last + 1)
            } else {
                body.unit_starts(first + 1, last)
                    .rev()
                    .chain(iter::once(first))
                    .find(|&cut| body.digest(cut, last) == Some(digest))
            };
            let Some(cut) = cut else {
                break;
            };
            if let Some(slot) = accounted.get_mut(index) {
                *slot = true;
            }
            indices.next_back();
            last = cut - 1;
        }
        LineRange::new(LineNumber::new(first)?, LineNumber::new(last)?)
    }
}

impl From<[Digest; SEGMENT_COUNT]> for Segments {
    /// The segments read back from a fingerprint, their digests as they are.
    fn from(digests: [Digest; SEGMENT_COUNT]) -> Self {
        Self(digests)
    }
}

/// The digest of a segment without lines.
fn empty_segment_digest() -> Digest {
    Digest::hash(0, 0, SEGMENT_BITS)
}

/// Extracts the validated line index, line hashes, body line range, and body byte range for a
/// heading section on a whole-file layout that has [`Fingerprint::SCAN_PLAN`].
fn body_parts<'a>(
    section: &Section<'a>,
) -> Option<(LineIndex<'a>, LineHashes<'a>, LineRange, ByteRange)> {
    section.heading()?;
    let layout = section.layout();
    if !layout.has_plan(Fingerprint::SCAN_PLAN) {
        return None;
    }
    let hashes = layout.line_hashes()?;
    let section_lines = section.line_range()?;
    let body_lines = section_lines
        .start()
        .as_u32()
        .checked_add(1)
        .and_then(LineNumber::new)
        .and_then(|start| LineRange::new(start, section_lines.end()))?;
    let offsets = layout.line_index();
    let body_bytes = offsets.byte_range(body_lines)?;
    Some((offsets, hashes, body_lines, body_bytes))
}

/// Cuts a section body into up to [`SEGMENT_COUNT`] segments from a stream of its logical
/// units. Shared by zero-allocation [`Segments::new`] and [`Body::cut`].
fn cut_segments(
    offsets: LineIndex<'_>,
    hashes: LineHashes<'_>,
    body_lines: LineRange,
    body_bytes: ByteRange,
    units: impl Iterator<Item = LineRange>,
) -> [Option<Segment>; SEGMENT_COUNT] {
    let mut segments = [None; SEGMENT_COUNT];
    let body_start = body_bytes.start();
    let body_len = u128::from(body_bytes.len());
    let mut starts: [Option<(u64, LineNumber)>; SEGMENT_COUNT] = [None; SEGMENT_COUNT];
    starts[0] = Some((0, body_lines.start()));
    if body_len > 0 {
        for unit in units {
            let offset = offsets
                .line_offset(unit.start())
                .map_or(0, |offset| offset.saturating_distance_from(body_start));
            let window = (12 * u128::from(offset) + body_len) / (2 * body_len);
            let Some(slot) = usize::try_from(window)
                .ok()
                .filter(|&window| window > 0)
                .and_then(|window| starts.get_mut(window))
            else {
                continue;
            };
            let key = Digest::from_lines(hashes, unit, KEY_BITS).as_u64();
            if slot.is_none_or(|(least, _)| key < least) {
                *slot = Some((key, unit.start()));
            }
        }
    }
    for (index, slot) in segments.iter_mut().enumerate() {
        let Some((_, start)) = starts[index] else {
            continue;
        };
        let end = starts
            .get(index + 1..)
            .unwrap_or_default()
            .iter()
            .flatten()
            .next()
            .and_then(|&(_, next)| LineNumber::new(next.as_u32() - 1))
            .unwrap_or(body_lines.end());
        *slot = LineRange::new(start, end).map(|lines| Segment {
            lines,
            digest: Digest::from_lines(hashes, lines, SEGMENT_BITS),
        });
    }
    segments
}

/// The body of a section, the lines after its heading: its section lines, its body lines and
/// byte range, its logical units in order, and the layout's index and hashes views.
struct Body<'a> {
    section_lines: LineRange,
    lines: LineRange,
    bytes: ByteRange,
    offsets: LineIndex<'a>,
    hashes: LineHashes<'a>,
    units: Vec<LineRange>,
}

impl<'a> Body<'a> {
    /// The body of `section`; `None` when `section` has no heading, no body lines, does not
    /// cover the whole file, or lacks [`Fingerprint::SCAN_PLAN`].
    fn from_section(section: &Section<'a>) -> Option<Self> {
        let section_lines = section.line_range()?;
        let (offsets, hashes, lines, bytes) = body_parts(section)?;
        let units = offsets.logical_unit_ranges(lines).collect();
        Some(Self {
            section_lines,
            lines,
            bytes,
            offsets,
            hashes,
            units,
        })
    }

    /// The segments of this body in order, `None` for one without lines.
    fn cut(&self) -> [Option<Segment>; SEGMENT_COUNT] {
        cut_segments(
            self.offsets,
            self.hashes,
            self.lines,
            self.bytes,
            self.units.iter().copied(),
        )
    }

    /// The lines of `lines` from its first unit through its last; `lines` when it has no unit.
    fn unit_lines_of(&self, lines: LineRange) -> LineRange {
        let from = self
            .units
            .partition_point(|unit| unit.start() < lines.start());
        let to = self
            .units
            .partition_point(|unit| unit.start() <= lines.end());
        let inside = self.units.get(from..to).unwrap_or_default();
        inside
            .first()
            .zip(inside.last())
            .and_then(|(first, last)| LineRange::new(first.start(), last.end().min(lines.end())))
            .unwrap_or(lines)
    }

    /// The first lines of the units of this body that start from line `first` through line
    /// `last`.
    fn unit_starts(&self, first: u32, last: u32) -> impl DoubleEndedIterator<Item = u32> + '_ {
        let low = self
            .units
            .partition_point(|unit| unit.start().as_u32() < first);
        let high = self
            .units
            .partition_point(|unit| unit.start().as_u32() <= last);
        self.units
            .get(low..high)
            .unwrap_or_default()
            .iter()
            .map(|unit| unit.start().as_u32())
    }

    /// The digest of lines `first` through `last` as a segment's; `None` when they are no lines.
    fn digest(&self, first: u32, last: u32) -> Option<Digest> {
        let lines = LineRange::new(LineNumber::new(first)?, LineNumber::new(last)?)?;
        Some(Digest::from_lines(self.hashes, lines, SEGMENT_BITS))
    }
}

/// One segment of a body: all its lines through the line before the next segment or the end
/// of the section, and the 24-bit digest of all its lines.
#[derive(Debug, Clone, Copy)]
struct Segment {
    lines: LineRange,
    digest: Digest,
}

/// Lines of a section's body that hold what changed, as [`Segments::partial_change_ranges`]
/// tells them: from their first unit through their last, and on either side the nearest line
/// with text of the section that holds no change, short of the next lines that do. A line on a
/// side is `None` when the lines next to them on that side hold a change too, with no such line
/// between them, or the section has no such line there. The heading line of the section is in
/// no segment, and its digest is the one kept: it can be the line before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChangedRange {
    lines: LineRange,
    unchanged_before: Option<LineNumber>,
    unchanged_after: Option<LineNumber>,
}

impl ChangedRange {
    /// The lines that hold a change, from their first unit through their last.
    #[must_use]
    pub fn lines(self) -> LineRange {
        self.lines
    }

    /// The nearest line with text before them that did not change.
    #[must_use]
    pub fn unchanged_before(self) -> Option<LineNumber> {
        self.unchanged_before
    }

    /// The nearest line with text after them that did not change.
    #[must_use]
    pub fn unchanged_after(self) -> Option<LineNumber> {
        self.unchanged_after
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::num::NonZeroUsize;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::fingerprint::Digest;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, LineRange, ScanPlan, ScanScratchPool,
        Section,
    };

    use super::{Body, SEGMENT_COUNT, Segment, Segments, empty_segment_digest};

    fn line_no(number: u32) -> LineNumber {
        LineNumber::new(number).unwrap()
    }

    fn line_range(first: u32, last: u32) -> LineRange {
        LineRange::new(line_no(first), line_no(last)).unwrap()
    }

    fn scan(text: &str) -> Layout {
        let file = ChunkFile::write(text.as_bytes(), utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    fn section_at(layout: &Layout, line: u32) -> Section<'_> {
        layout.section_starting_at(line_no(line)).unwrap()
    }

    fn large_section_text() -> String {
        let mut text = String::from("# Large\n");
        for index in 1..=80 {
            let _ = writeln!(text, "- item {index:02} {}", "x".repeat(60));
            text.push('\n');
        }
        text
    }

    #[test]
    fn streaming_segments_match_collected_body_cut() {
        let layout = scan(&large_section_text());
        let section = section_at(&layout, 1);
        let streamed = Segments::new(&section);
        let (combined, ranges) =
            Segments::of_section_and_partial_changes(Some(&streamed), &section);
        assert_eq!(streamed, combined);
        assert_eq!(ranges, None);
        assert_eq!(streamed.digests().len(), SEGMENT_COUNT);
        assert!(
            streamed
                .digests()
                .iter()
                .all(|&digest| digest != empty_segment_digest())
        );
    }

    #[test]
    fn section_without_body_has_empty_segment_digests() {
        let layout = scan("# Only\n");
        let section = section_at(&layout, 1);
        let segments = Segments::new(&section);
        assert!(
            segments
                .digests()
                .iter()
                .all(|&digest| digest == empty_segment_digest())
        );
        assert_eq!(segments.partial_change_ranges(&section), None);
    }

    #[test]
    fn editing_one_item_isolates_a_partial_range_with_unchanged_neighbors() {
        let original = large_section_text();
        let before = scan(&original);
        let segments = Segments::new(&section_at(&before, 1));
        let edited = original.replace(
            &format!("- item 40 {}", "x".repeat(60)),
            &format!("- item 40 {}", "y".repeat(60)),
        );
        let after = scan(&edited);
        let changed = section_at(&after, 1);
        let (fresh, ranges) = Segments::of_section_and_partial_changes(Some(&segments), &changed);
        assert_eq!(fresh, Segments::new(&changed));
        let ranges = ranges.expect("single item edit should isolate a partial range");
        assert_eq!(ranges.len(), 1, "{ranges:?}");
        assert!(ranges[0].lines().contains(line_no(80)), "{ranges:?}");
        assert!(ranges[0].unchanged_before().is_some());
        assert!(ranges[0].unchanged_after().is_some());
    }

    #[test]
    fn swapping_two_segments_and_editing_another_covers_the_whole_section() {
        let original = large_section_text();
        let before = scan(&original);
        let section = section_at(&before, 1);
        let body = Body::from_section(&section).unwrap();
        let cut: Vec<Segment> = body.cut().into_iter().flatten().collect();
        assert_eq!(cut.len(), SEGMENT_COUNT);
        let first = cut[0].lines;
        let last = cut[SEGMENT_COUNT - 1].lines;
        let mid_line = cut[2].lines.start().as_u32() as usize;
        let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
        let first_range = (first.start().as_u32() as usize - 1)..(first.end().as_u32() as usize);
        let last_range = (last.start().as_u32() as usize - 1)..(last.end().as_u32() as usize);
        let first_block = lines[first_range.clone()].to_vec();
        let last_block = lines[last_range.clone()].to_vec();
        lines[mid_line - 1] = lines[mid_line - 1].replace('x', "y");
        lines.splice(last_range, first_block);
        lines.splice(first_range, last_block);
        let swapped = format!("{}\n", lines.join("\n"));
        let after = scan(&swapped);
        let segments = Segments::new(&section);
        assert_eq!(segments.partial_change_ranges(&section_at(&after, 1)), None);
    }

    #[test]
    fn deleting_one_segment_and_editing_another_covers_the_whole_section() {
        // Six units placed one per window so deleting the short u1 (100 B) leaves u0, u2, u3,
        // and u5 with identical segment digests while u4 is edited.
        let make_unit = |tag: char, len: usize| format!("- {}\n", tag.to_string().repeat(len - 3));
        let u0 = make_unit('a', 1850);
        let u1 = make_unit('b', 100);
        let u2 = make_unit('c', 1300);
        let u3 = make_unit('d', 1300);
        let u4 = make_unit('e', 1300);
        let u4_edited = make_unit('E', 1300);
        let u5 = make_unit('f', 1800);

        let original = format!("# Large\n{u0}{u1}{u2}{u3}{u4}{u5}");
        let edited = format!("# Large\n{u0}{u2}{u3}{u4_edited}{u5}");

        let before = scan(&original);
        let after = scan(&edited);
        let before_sec = section_at(&before, 1);
        let after_sec = section_at(&after, 1);
        let old_segments = Segments::new(&before_sec);
        let new_segments = Segments::new(&after_sec);
        assert!(
            old_segments
                .digests()
                .iter()
                .all(|&digest| digest != empty_segment_digest())
        );
        // u0 (slot 0) and u2 (slot 2) both survive with verbatim digests despite u1's deletion.
        assert!(new_segments.digests().contains(&old_segments.digests()[0]));
        assert!(new_segments.digests().contains(&old_segments.digests()[2]));
        assert_eq!(old_segments.partial_change_ranges(&after_sec), None);
    }

    #[test]
    fn overwriting_a_segment_with_a_copy_of_another_and_editing_a_third_covers_whole_section() {
        let original = large_section_text();
        let before = scan(&original);
        let section = section_at(&before, 1);
        let body = Body::from_section(&section).unwrap();
        let cut: Vec<Segment> = body.cut().into_iter().flatten().collect();
        assert_eq!(cut.len(), SEGMENT_COUNT);
        let seg0 = cut[0].lines;
        let seg1 = cut[1].lines;
        let edit_line = cut[4].lines.start().as_u32() as usize;
        let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
        lines[edit_line - 1] = lines[edit_line - 1].replace('x', "y");
        let copy0 =
            lines[(seg0.start().as_u32() as usize - 1)..(seg0.end().as_u32() as usize)].to_vec();
        lines.splice(
            (seg1.start().as_u32() as usize - 1)..(seg1.end().as_u32() as usize),
            copy0,
        );
        let edited = format!("{}\n", lines.join("\n"));
        let after = scan(&edited);
        let segments = Segments::new(&section);
        assert_eq!(segments.partial_change_ranges(&section_at(&after, 1)), None);
    }

    fn make_segment(first: u32, last: u32, tag: u64) -> Segment {
        Segment {
            lines: line_range(first, last),
            digest: Digest::from_bits(tag),
        }
    }

    #[test]
    fn ordered_matching_respects_duplicates_order_and_empty_gaps() {
        let empty = empty_segment_digest();
        let d = Digest::from_bits;
        let kept_dup = Segments([d(1), d(1), d(2), d(3), d(4), d(5)]);

        // Editing the first of two identical segments aligns the second copy to slot 1.
        let cur_edit_first = [
            Some(make_segment(2, 5, 99)),
            Some(make_segment(6, 9, 1)),
            Some(make_segment(10, 13, 2)),
            Some(make_segment(14, 17, 3)),
            Some(make_segment(18, 21, 4)),
            Some(make_segment(22, 25, 5)),
        ];
        assert_eq!(
            kept_dup.match_kept_indices(&cur_edit_first),
            Some([None, Some(1), Some(2), Some(3), Some(4), Some(5)])
        );

        // Deleting one of two identical segments while editing the last segment fails gap check.
        let cur_delete_dup = [
            Some(make_segment(2, 5, 1)),
            Some(make_segment(6, 9, 2)),
            Some(make_segment(10, 13, 3)),
            Some(make_segment(14, 17, 4)),
            Some(make_segment(18, 21, 99)),
        ];
        assert_eq!(kept_dup.match_kept_indices(&cur_delete_dup), None);

        // Swapping segments 2 and 3 while editing segment 1 fails monotonicity.
        let kept_distinct = Segments([d(1), d(2), d(3), d(4), d(5), d(6)]);
        let cur_swap = [
            Some(make_segment(2, 5, 1)),
            Some(make_segment(6, 9, 99)),
            Some(make_segment(10, 13, 4)),
            Some(make_segment(14, 17, 3)),
            Some(make_segment(18, 21, 5)),
            Some(make_segment(22, 25, 6)),
        ];
        assert_eq!(kept_distinct.match_kept_indices(&cur_swap), None);

        // An empty slot between two kept segments is NOT a deletion.
        let kept_with_empty = Segments([d(1), empty, d(3), d(4), d(5), d(6)]);
        let cur_with_empty = [
            Some(make_segment(2, 5, 1)),
            Some(make_segment(6, 9, 3)),
            Some(make_segment(10, 13, 99)),
            Some(make_segment(14, 17, 5)),
            Some(make_segment(18, 21, 6)),
        ];
        assert_eq!(
            kept_with_empty.match_kept_indices(&cur_with_empty),
            Some([Some(0), Some(2), None, Some(4), Some(5), None])
        );
    }

    #[test]
    fn fully_trimmed_run_with_remaining_nonempty_kept_segment_falls_back_to_whole_section() {
        // Construct a body where lines 2..=3 match kept[1], kept[2] is a non-empty deleted
        // segment, and lines 4..=5 are edited (not in kept). When the run 2..=3 is trimmed
        // completely by kept[1], kept[2] remains unaccounted so changed_segments returns None.
        let text = "# Head\nalpha\nbeta\ngamma\ndelta\n";
        let layout = scan(text);
        let section = section_at(&layout, 1);
        let body = Body::from_section(&section).unwrap();
        let d_ab = body.digest(2, 3).unwrap();
        let d_deleted = Digest::from_bits(0x0012_3456);
        let d_other = Digest::from_bits(0x0065_4321);
        let d_anchor = Digest::from_bits(0x0077_8899);
        let empty = empty_segment_digest();
        let kept = Segments([
            d_other,
            d_ab,
            d_deleted,
            d_anchor,
            Digest::from_bits(0x0011_2233),
            empty,
        ]);
        let segments = [
            Some(Segment {
                lines: line_range(2, 2),
                digest: d_other,
            }),
            Some(Segment {
                lines: line_range(2, 3),
                digest: Digest::from_bits(0x00AA_BBCC),
            }),
            Some(Segment {
                lines: line_range(4, 4),
                digest: d_anchor,
            }),
            Some(Segment {
                lines: line_range(5, 5),
                digest: Digest::from_bits(0x00DD_EEFF),
            }),
        ];
        assert!(kept.changed_segments(&body, &segments).is_none());
    }
}
