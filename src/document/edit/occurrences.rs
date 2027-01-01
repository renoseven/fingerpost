// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One flat table of old-text candidates per chunk, resolved one edit at a time.

use std::ops::Range;

use crate::document::chunk::ChunkText;
use crate::document::layout::Layout;
use crate::document::matcher::{ChunkSearchText, MatchedText, TextMatch, TextOccurrence};

use super::{EditMatch, EditTarget, SearchScope};

/// Each text sought ends at its entry in `ends`, even when it found nothing: the old text of
/// each edit, in request order, followed by the end of its passage for the edit of one.
#[derive(Debug)]
pub struct ChunkEditOccurrences {
    occurrences: Vec<TextOccurrence>,
    ends: Vec<usize>,
}

impl ChunkEditOccurrences {
    /// Searches the chunk for every target in request order, normalizing CRLF at most once
    /// per chunk across all targets.
    #[must_use]
    pub fn search(targets: &[EditTarget<'_>], chunk: &ChunkText<'_>) -> Self {
        let normalize_crlf = targets.iter().any(EditTarget::needs_crlf_normalization);
        let searched = ChunkSearchText::new(chunk, normalize_crlf);
        let mut occurrences = Vec::new();
        let slot_count = targets.iter().map(EditTarget::sought_text_count).sum();
        let mut ends = Vec::with_capacity(slot_count);
        for target in targets {
            target.search(&searched, &mut occurrences);
            ends.push(occurrences.len());
            if let Some(end) = target.passage_end() {
                end.search_passage_end(&searched, &mut occurrences);
                ends.push(occurrences.len());
            }
        }
        Self { occurrences, ends }
    }

    fn slot_range(&self, slot: usize) -> Range<usize> {
        let Some(&end) = self.ends.get(slot) else {
            return 0..0;
        };
        let start = slot
            .checked_sub(1)
            .and_then(|prev| self.ends.get(prev).copied())
            .unwrap_or(0);
        start..end
    }
}

/// Chunks in file order and the buffer shared by targets found in multiple chunks.
#[derive(Debug)]
pub struct EditOccurrences {
    chunks: Vec<ChunkEditOccurrences>,
    scratch: Vec<TextOccurrence>,
}

impl EditOccurrences {
    /// Takes the chunk tables without moving any candidates.
    #[must_use]
    pub fn new(chunks: Vec<ChunkEditOccurrences>) -> Self {
        Self {
            chunks,
            scratch: Vec::new(),
        }
    }

    /// Where each of `targets` lands on `layout`, in request order: nowhere when its one of
    /// `scopes`, in the same order, is no one section; otherwise where its old text lands there, at every place
    /// for an edit of every place, and, for a passage whose old text is found, where its end
    /// lands there among the places that start at or after the start of the old text and end
    /// at or after its end.
    #[must_use]
    pub fn resolve<'l>(
        mut self,
        layout: &Layout,
        targets: &[EditTarget<'_>],
        scopes: impl IntoIterator<Item = SearchScope<'l>>,
    ) -> Vec<EditMatch<'l>> {
        debug_assert!(self.chunks.iter().all(|chunk| {
            chunk.ends.len()
                == targets
                    .iter()
                    .map(EditTarget::sought_text_count)
                    .sum::<usize>()
        }));
        let mut next_slot = 0;
        targets
            .iter()
            .zip(scopes)
            .map(|(target, scope)| {
                let slot = next_slot;
                next_slot += target.sought_text_count();
                let search_range = match scope {
                    SearchScope::WholeFile => None,
                    SearchScope::Section(lines) => Some(lines),
                    SearchScope::Unresolved(unresolved) => {
                        return EditMatch::Unresolved(unresolved);
                    }
                };
                let ranges = search_range.as_ref().map(std::slice::from_ref);
                let start = target
                    .text()
                    .resolve(layout, self.slot_occurrences_mut(slot), ranges);
                let Some(end_target) = target.passage_end() else {
                    return EditMatch::Text {
                        search_range,
                        text_match: start,
                    };
                };
                let end = match &start {
                    TextMatch::Found(start) => {
                        let ends = self.slot_occurrences_mut(slot + 1);
                        end_target.resolve(layout, Self::keep_reaching_past(ends, start), ranges)
                    }
                    TextMatch::FoundLoosely { .. }
                    | TextMatch::UniquenessUnconfirmed { .. }
                    | TextMatch::CandidatesOutsideScope { .. }
                    | TextMatch::NotFound
                    | TextMatch::FoundEvery(_) => TextMatch::NotFound,
                };
                EditMatch::Passage {
                    search_range,
                    start,
                    end,
                }
            })
            .collect()
    }

    /// Moves those of `ends`, candidates of the end of a passage, that start at or after the
    /// start of `old`, its old text, and end at or after its end to the front, and lends them
    /// alone. Their order does not matter: resolving a text sorts its candidates.
    fn keep_reaching_past<'o>(
        ends: &'o mut [TextOccurrence],
        old: &MatchedText,
    ) -> &'o mut [TextOccurrence] {
        let mut kept = 0;
        for index in 0..ends.len() {
            let bytes = ends[index].byte_range();
            if bytes.start() >= old.bytes().start() && bytes.end() >= old.bytes().end() {
                ends.swap(kept, index);
                kept += 1;
            }
        }
        &mut ends[..kept]
    }

    /// Lends the candidates of the text sought at slot `index` as a single nonempty slice for
    /// in-place sorting. Only a text found in several chunks needs a copy, including when two
    /// chunks found the same place in their overlap.
    fn slot_occurrences_mut(&mut self, slot: usize) -> &mut [TextOccurrence] {
        let mut first = None;
        let mut count = 0;
        for (number, chunk) in self.chunks.iter().enumerate() {
            let range = chunk.slot_range(slot);
            if !range.is_empty() {
                count += range.len();
                first.get_or_insert((number, range));
            }
        }
        let Some((number, range)) = first else {
            return &mut [];
        };
        if count == range.len() {
            return self.chunks[number]
                .occurrences
                .get_mut(range)
                .unwrap_or(&mut []);
        }
        self.scratch.clear();
        self.scratch.reserve(count);
        for chunk in &self.chunks {
            if let Some(slice) = chunk.occurrences.get(chunk.slot_range(slot)) {
                self.scratch.extend_from_slice(slice);
            }
        }
        &mut self.scratch
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{LayoutOptions, LayoutScanner, ScanScratchPool};
    use crate::document::matcher::TextMatch;

    use super::{ChunkEditOccurrences, EditMatch, EditOccurrences, EditTarget, SearchScope};

    #[test]
    fn no_chunks_still_gives_each_target_an_empty_list() {
        let mut joined = EditOccurrences::new(Vec::new());
        assert_eq!(joined.slot_occurrences_mut(0), []);
        assert_eq!(joined.slot_occurrences_mut(1), []);
        assert_eq!(joined.scratch.capacity(), 0);
    }

    #[test]
    fn one_chunk_stores_empty_and_nonempty_targets_in_a_single_buffer() {
        let targets = ["x", "a", "y", "b", "z"].map(|old| EditTarget::new(None, old, ""));
        let file = ChunkFile::write(b"a b a\n", utf8());
        let pool = ChunkPool::new();
        let chunk = file.reader().read_all(&pool).unwrap();
        let found = ChunkEditOccurrences::search(&targets, &chunk.text());
        assert_eq!(found.ends, [0, 2, 2, 3, 3]);
        let candidates = found.occurrences.as_ptr();
        let mut joined = EditOccurrences::new(vec![found]);
        assert_eq!(joined.slot_occurrences_mut(1).as_ptr(), candidates);
        assert_eq!(
            joined.slot_occurrences_mut(3)[0]
                .byte_range()
                .start()
                .as_u64(),
            2
        );
        assert_eq!(joined.scratch.capacity(), 0);
    }

    #[test]
    fn chunks_borrow_isolated_hits_and_share_scratch_for_the_rest() {
        let targets = ["b", "missing", "a", "c"].map(|old| EditTarget::new(None, old, ""));
        let file = ChunkFile::write(b"a c\nb a c\n", utf8());
        let pool = ChunkPool::new();
        let search = |start, end| {
            let bytes = ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap();
            let chunk = file.reader().read(bytes, &pool).unwrap();
            ChunkEditOccurrences::search(&targets, &chunk.text())
        };
        let first = search(0, 4);
        let second = search(4, 10);
        let later = second.occurrences.as_ptr();
        let mut joined = EditOccurrences::new(vec![first, second]);
        assert_eq!(joined.slot_occurrences_mut(0).as_ptr(), later);
        assert_eq!(joined.slot_occurrences_mut(1), []);
        assert_eq!(joined.scratch.capacity(), 0);
        let whole = search(0, 10);
        let scratch = joined.slot_occurrences_mut(2).as_ptr();
        for index in [2, 3] {
            let found = joined.slot_occurrences_mut(index);
            assert_eq!(found.as_ptr(), scratch);
            assert_eq!(found, &whole.occurrences[whole.slot_range(index)]);
        }
    }

    /// Of the ends of a passage only those that reach past its old text count, picked out where
    /// they are: a chunk that has them all lends them without a copy.
    #[test]
    fn end_of_a_passage_is_looked_for_after_its_old_text_without_a_copy() {
        let targets = [EditTarget::passage(None, "b", "a", "")];
        let file = ChunkFile::write(b"a\na\nb a\n", utf8());
        let pool = ChunkPool::new();
        let search = |start, end| {
            let bytes = ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap();
            let chunk = file.reader().read(bytes, &pool).unwrap();
            ChunkEditOccurrences::search(&targets, &chunk.text())
        };
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: targets[0].scan_plan(),
        };
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        let found = search(0, 8);
        assert_eq!(found.ends, [1, 4]);
        let mut joined = EditOccurrences::new(vec![found]);
        let TextMatch::Found(old) =
            targets[0]
                .text()
                .resolve(&layout, joined.slot_occurrences_mut(0), None)
        else {
            panic!("the old text is there once");
        };
        let ends = joined.slot_occurrences_mut(1);
        let place = ends.as_ptr();
        let kept = EditOccurrences::keep_reaching_past(ends, &old);
        assert_eq!(kept.as_ptr(), place);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].byte_range().start().as_u64(), 6);
        assert_eq!(joined.scratch.capacity(), 0);

        let matches = joined.resolve(&layout, &targets, [SearchScope::WholeFile]);
        let [
            EditMatch::Passage {
                end: TextMatch::Found(end),
                ..
            },
        ] = matches.as_slice()
        else {
            panic!("expected the passage found, got {matches:?}");
        };
        assert_eq!(end.bytes().start().as_u64(), 6);
    }
}
