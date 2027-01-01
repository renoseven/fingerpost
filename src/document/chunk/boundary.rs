// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Line-boundary searches of one open of the file: what a search that ran past one window
//! found, kept for the other chunks of that open, which direction a thread is walking, and the
//! search itself, one window at a time.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::checksum::ChecksumError;

use super::newline::Newline;
use super::{Chunk, buffer_len};

/// How many bytes at a time a search reads while it looks for the newline next to a nominal
/// boundary: 64 KiB, a whole number of code units of any encoding.
const WINDOW_LEN: u64 = 64 * 1024;

/// How many long-line intervals one open remembers in each direction.
const CACHED_WALKS: usize = 16;

/// Rounds `offset` down to a multiple of `unit_len`.
fn align_down(offset: ByteOffset, unit_len: u64) -> ByteOffset {
    offset - offset.as_u64() % unit_len
}

/// Bytes of one previous line, keyed by its half-open file range.
///
/// Stored as `Arc<[u8]>` so concurrent chunk readers clone only the reference count under the
/// cache mutex instead of allocating and copying a multi-megabyte line while holding the lock.
#[derive(Debug, Clone)]
struct CachedPreviousLine {
    range: ByteRange,
    bytes: Arc<[u8]>,
}

/// The forward answers one open remembers. A walk clones this once at the start so
/// `scan_line_end` can query it without locking.
#[derive(Debug, Default, Clone)]
struct ForwardCache {
    /// Every offset at or after this one has no newline before the length at open.
    no_newline_from: Option<ByteOffset>,
    /// Forward walks that found a newline past the first window.
    forward_walks: Vec<ForwardWalk>,
}

impl ForwardCache {
    /// The known forward result for `from`, or `None` on a cache miss.
    fn line_end_from(&self, from: ByteOffset) -> Option<CachedLineEnd> {
        if self.no_newline_from.is_some_and(|start| from >= start) {
            return Some(CachedLineEnd::NoNewline);
        }
        self.forward_walks
            .iter()
            .find(|walk| walk.covers_from(from))
            .map(|walk| CachedLineEnd::Found(walk.line_end))
    }

    fn note_no_newline(&mut self, from: ByteOffset) {
        self.no_newline_from = Some(self.no_newline_from.map_or(from, |start| start.min(from)));
    }

    fn note_line_end(
        &mut self,
        searched_from: ByteOffset,
        newline_start: ByteOffset,
        line_end: ByteOffset,
    ) {
        remember_walk(
            &mut self.forward_walks,
            ForwardWalk {
                searched_from,
                newline_start,
                line_end,
            },
            |walk| walk.line_end.saturating_distance_from(walk.searched_from),
        );
    }
}

#[derive(Debug, Clone, Copy)]
struct ForwardWalk {
    searched_from: ByteOffset,
    newline_start: ByteOffset,
    line_end: ByteOffset,
}

impl ForwardWalk {
    /// Whether a search from `from` lies in the closed interval `[searched_from, newline_start]`.
    fn covers_from(self, from: ByteOffset) -> bool {
        self.searched_from <= from && from <= self.newline_start
    }
}

#[derive(Debug, Clone, Copy)]
struct BackwardWalk {
    line_start: ByteOffset,
    searched_before: ByteOffset,
}

impl BackwardWalk {
    /// Whether a lookup for the line that ends at `before` can use this walk: the line
    /// starts strictly before `before`, and the walk reached `before`.
    fn covers_before(self, before: ByteOffset) -> bool {
        self.line_start < before && before <= self.searched_before
    }

    /// Whether a backward scan whose window ends at `window_end` can stop on this walk:
    /// the line starts strictly before `window_end`, and `window_end` is strictly before
    /// the offset the walk searched to. Equality is not a hit: the earlier walk stopped at
    /// `searched_before - 1`, so a newline ending at `searched_before` was not seen.
    fn covers_window_end(self, window_end: ByteOffset) -> bool {
        self.line_start < window_end && window_end < self.searched_before
    }
}

/// A cached answer for a forward newline search.
#[derive(Debug, Clone, Copy)]
enum CachedLineEnd {
    /// The first newline ends at this offset.
    Found(ByteOffset),
    /// No newline exists before the length at open.
    NoNewline,
}

impl CachedLineEnd {
    fn into_option(self) -> Option<ByteOffset> {
        match self {
            Self::Found(end) => Some(end),
            Self::NoNewline => None,
        }
    }
}

/// Keeps `walk` among the longest [`CACHED_WALKS`] intervals.
fn remember_walk<T: Copy>(slots: &mut Vec<T>, walk: T, span: impl Fn(&T) -> u64) {
    if slots.len() < CACHED_WALKS {
        slots.push(walk);
        return;
    }
    if let Some((index, shortest)) = slots.iter().enumerate().min_by_key(|(_, held)| span(held))
        && span(&walk) > span(shortest)
        && let Some(slot) = slots.get_mut(index)
    {
        *slot = walk;
    }
}

/// The line-boundary cache of one open of the file: the searches remembered for its chunks, and,
/// in each direction, whether a thread is walking past one window and the condition the threads
/// waiting for that walk are woken by. The chunk reader holds one for each open.
#[derive(Debug, Default)]
pub struct LineBoundaryCache {
    state: Mutex<LineBoundaryState>,
    forward_completed: Condvar,
    backward_completed: Condvar,
}

impl LineBoundaryCache {
    /// The cache of an open that has searched nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared handle to the cached previous line when it covers exactly `range`.
    pub fn previous_line_bytes(&self, range: ByteRange) -> Option<Arc<[u8]>> {
        self.lock().previous_line_bytes(range)
    }

    /// Remembers `bytes` as the previous line for `range`.
    pub fn note_previous_line(&self, range: ByteRange, bytes: &[u8]) {
        self.lock().note_previous_line(range, bytes);
    }

    /// Takes the answer `answered` finds in the cache, or, when there is none and no thread is
    /// walking in `direction`, marks that direction as walking and hands back the guard with
    /// the snapshot `snapshot(&state)`. While a thread is walking it waits, and asks
    /// the cache again when woken.
    fn start_walk<T, S>(
        &self,
        direction: WalkDirection,
        answered: impl Fn(&LineBoundaryState) -> Option<T>,
        snapshot: impl FnOnce(&LineBoundaryState) -> S,
    ) -> WalkStart<'_, T, S> {
        let mut state = self.lock();
        loop {
            if let Some(found) = answered(&state) {
                return WalkStart::Answered(found);
            }
            let walk = direction.in_progress(&mut state);
            if !*walk {
                *walk = true;
                let stop = snapshot(&state);
                return WalkStart::Walking(
                    LineBoundaryGuard {
                        boundaries: self,
                        direction,
                    },
                    stop,
                );
            }
            state = direction
                .completed(self)
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// The remembered searches and the walks. A poisoned lock still holds them: a panic while
    /// walking must not make the next chunk search as if nothing had been read.
    fn lock(&self) -> MutexGuard<'_, LineBoundaryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the lock of [`LineBoundaryCache`] guards: cached long-line walks, the last oversized
/// previous line, and per-direction in-progress flags.
///
/// A search that finds a newline in the first window is not stored: those windows do not overlap.
/// Forward keeps both the earliest tail without a newline and up to [`CACHED_WALKS`] long-line
/// intervals ending at a newline. Backward keeps up to [`CACHED_WALKS`] walks to a line start.
#[derive(Debug, Default)]
struct LineBoundaryState {
    /// Forward answers: the no-newline tail and the long-line intervals.
    forward: ForwardCache,
    /// Backward walks to a line start, longest kept first when the table is full.
    backward_walks: Vec<BackwardWalk>,
    /// The last previous line read for a chunk, so later chunks that start at the same line
    /// do not read those bytes again.
    previous_line: Option<CachedPreviousLine>,
    forward_in_progress: bool,
    backward_in_progress: bool,
}

impl LineBoundaryState {
    /// Where the line ending at `before` starts, when a search already walked that far.
    fn line_start_before(&self, before: ByteOffset) -> Option<ByteOffset> {
        self.backward_walks
            .iter()
            .find(|walk| walk.covers_before(before))
            .map(|walk| walk.line_start)
    }

    fn note_line_start(&mut self, line_start: ByteOffset, searched_before: ByteOffset) {
        remember_walk(
            &mut self.backward_walks,
            BackwardWalk {
                line_start,
                searched_before,
            },
            |walk| {
                walk.searched_before
                    .saturating_distance_from(walk.line_start)
            },
        );
    }

    /// The cached previous line when it covers exactly `range`.
    fn previous_line_bytes(&self, range: ByteRange) -> Option<Arc<[u8]>> {
        self.previous_line
            .as_ref()
            .and_then(|cached| (cached.range == range).then(|| Arc::clone(&cached.bytes)))
    }

    fn note_previous_line(&mut self, range: ByteRange, bytes: &[u8]) {
        self.previous_line = Some(CachedPreviousLine {
            range,
            bytes: Arc::from(bytes),
        });
    }
}

/// The direction of a walk past one window; it picks both the busy bit and the condition of
/// that direction.
#[derive(Debug, Clone, Copy)]
enum WalkDirection {
    Forward,
    Backward,
}

impl WalkDirection {
    /// The busy bit of this direction in `state`.
    fn in_progress(self, state: &mut LineBoundaryState) -> &mut bool {
        match self {
            Self::Forward => &mut state.forward_in_progress,
            Self::Backward => &mut state.backward_in_progress,
        }
    }

    /// The condition the threads waiting for a walk in this direction are woken by.
    fn completed(self, boundaries: &LineBoundaryCache) -> &Condvar {
        match self {
            Self::Forward => &boundaries.forward_completed,
            Self::Backward => &boundaries.backward_completed,
        }
    }
}

/// How a walk past one window starts: the cache already answers, or this thread walks with a
/// snapshot of the cache's stop boundaries.
enum WalkStart<'a, T, S> {
    Answered(T),
    Walking(LineBoundaryGuard<'a>, S),
}

/// The walk of one direction past one window: dropping it, also when the walk returns an
/// error, clears that direction's busy bit and wakes whoever waits for it. The cache keeps what
/// was noted.
struct LineBoundaryGuard<'a> {
    boundaries: &'a LineBoundaryCache,
    direction: WalkDirection,
}

impl Drop for LineBoundaryGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.boundaries.lock();
        *self.direction.in_progress(&mut state) = false;
        self.direction.completed(self.boundaries).notify_all();
    }
}

/// One search for the line boundaries next to some offsets of an open, borrowing what it
/// reads with: the boundary cache of that open, `read_at`, which fills a buffer with the bytes
/// at an offset, the chunk whose read buffer holds each window, the length at open and the
/// newline of the encoding. It holds no lock while it reads the file.
pub struct LineBoundaryFinder<'a, 'c, 'b, R> {
    boundaries: &'a LineBoundaryCache,
    read_at: R,
    file_end: ByteOffset,
    newline: Newline,
    buffer: &'c mut Chunk<'b>,
}

impl<'a, 'c, 'b, R> LineBoundaryFinder<'a, 'c, 'b, R>
where
    R: Fn(&mut [u8], ByteOffset) -> Result<(), ChecksumError>,
{
    /// The search of an open whose boundary cache is `boundaries`, reading with `read_at` into
    /// the read buffer of `buffer`, within `len` bytes, for `newline`.
    pub fn new(
        boundaries: &'a LineBoundaryCache,
        read_at: R,
        buffer: &'c mut Chunk<'b>,
        len: u64,
        newline: Newline,
    ) -> Self {
        Self {
            boundaries,
            read_at,
            file_end: ByteOffset::new(len),
            newline,
            buffer,
        }
    }

    /// The file offset just past the first newline whose code unit starts at or after `from`,
    /// or `None` if there is none before the length at open. A search that walks past the
    /// first window remembers either the no-newline tail or the long-line interval, so other
    /// chunks of this open do not re-read the same span.
    pub fn find_line_end(&mut self, from: ByteOffset) -> Result<Option<ByteOffset>, ChecksumError> {
        if let Some(known) = self.boundaries.lock().forward.line_end_from(from) {
            return Ok(known.into_option());
        }
        let newline = self.newline;
        let unit_len = newline.unit_len() as u64;
        let window_start = align_down(from, unit_len);
        if window_start >= self.file_end {
            return Ok(None);
        }
        let window_end = window_start.saturating_add(WINDOW_LEN).min(self.file_end);
        let skip = buffer_len(window_start, from.max(window_start));
        let window = self.read_window(window_start, window_end)?;
        if let Some(start) = newline.find(window, window_start, skip) {
            return Ok(Some(window_start.add_usize(start) + unit_len));
        }
        if window_end == self.file_end {
            self.boundaries.lock().forward.note_no_newline(from);
            return Ok(None);
        }
        let boundaries = self.boundaries;
        let (_guard, stop) = match boundaries.start_walk(
            WalkDirection::Forward,
            |state| state.forward.line_end_from(from),
            |state| state.forward.clone(),
        ) {
            WalkStart::Answered(known) => return Ok(known.into_option()),
            WalkStart::Walking(guard, stop) => (guard, stop),
        };
        let found = self.scan_line_end(window_end, &stop)?;
        let mut state = boundaries.lock();
        match found {
            Some(line_end) => {
                state
                    .forward
                    .note_line_end(from, line_end - unit_len, line_end);
            }
            None => state.forward.note_no_newline(from),
        }
        Ok(found)
    }

    /// The file offset where the line that ends at `before` starts: just past the last newline
    /// whose code unit ends strictly before `before`, or 0. A search that walks past one window
    /// remembers the line start, so another chunk does not, and waits when a walk is already
    /// going.
    pub fn find_line_start_before(
        &mut self,
        before: ByteOffset,
    ) -> Result<ByteOffset, ChecksumError> {
        if let Some(start) = self.boundaries.lock().line_start_before(before) {
            return Ok(start);
        }
        let newline = self.newline;
        let unit_len = newline.unit_len() as u64;
        let Some(search_end) = before.checked_sub(1) else {
            return Ok(ByteOffset::ZERO);
        };
        let window_start = align_down(before.saturating_sub(WINDOW_LEN), unit_len);
        let limit = buffer_len(window_start, search_end);
        let window = self.read_window(window_start, before)?;
        if let Some(start) = newline.rfind(window, window_start, limit) {
            return Ok(window_start.add_usize(start) + unit_len);
        }
        if window_start == ByteOffset::ZERO {
            self.boundaries
                .lock()
                .note_line_start(ByteOffset::ZERO, before);
            return Ok(ByteOffset::ZERO);
        }
        let boundaries = self.boundaries;
        let (_guard, cached) = match boundaries.start_walk(
            WalkDirection::Backward,
            |state| state.line_start_before(before),
            |state| state.backward_walks.clone(),
        ) {
            WalkStart::Answered(start) => return Ok(start),
            WalkStart::Walking(guard, cached) => (guard, cached),
        };
        let line_start = self.scan_line_start(search_end, window_start, &cached)?;
        boundaries.lock().note_line_start(line_start, before);
        Ok(line_start)
    }

    /// The newline at or after the first window, searching from `window_start`, which that
    /// window already passed. `None` when none remains before the length at open.
    fn scan_line_end(
        &mut self,
        mut window_start: ByteOffset,
        stop: &ForwardCache,
    ) -> Result<Option<ByteOffset>, ChecksumError> {
        let newline = self.newline;
        let unit_len = newline.unit_len() as u64;
        while window_start < self.file_end {
            if let Some(known) = stop.line_end_from(window_start) {
                return Ok(known.into_option());
            }
            let window_end = window_start.saturating_add(WINDOW_LEN).min(self.file_end);
            let window = self.read_window(window_start, window_end)?;
            if let Some(start) = newline.find(window, window_start, 0) {
                return Ok(Some(window_start.add_usize(start) + unit_len));
            }
            window_start = window_end;
        }
        Ok(None)
    }

    /// Where the line ending at `search_end + 1` starts, searching backward from `window_end`.
    fn scan_line_start(
        &mut self,
        search_end: ByteOffset,
        mut window_end: ByteOffset,
        cached: &[BackwardWalk],
    ) -> Result<ByteOffset, ChecksumError> {
        let newline = self.newline;
        let unit_len = newline.unit_len() as u64;
        while window_end > ByteOffset::ZERO {
            if let Some(walk) = cached
                .iter()
                .copied()
                .find(|walk| walk.covers_window_end(window_end))
            {
                return Ok(walk.line_start);
            }
            let window_start = align_down(window_end.saturating_sub(WINDOW_LEN), unit_len);
            let limit = buffer_len(window_start, search_end.min(window_end));
            let window = self.read_window(window_start, window_end)?;
            if let Some(start) = newline.rfind(window, window_start, limit) {
                return Ok(window_start.add_usize(start) + unit_len);
            }
            window_end = window_start;
        }
        Ok(ByteOffset::ZERO)
    }

    /// Reads the bytes from `start` to `end` into the read buffer and returns them.
    fn read_window(&mut self, start: ByteOffset, end: ByteOffset) -> Result<&[u8], ChecksumError> {
        let len = buffer_len(start, end);
        let buffer = self.buffer.prepare_buffer(start, len);
        (self.read_at)(buffer, start)?;
        Ok(buffer)
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::sync::{Mutex, PoisonError};
    use std::thread;
    use std::time::Duration;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::Chunk;
    use crate::document::chunk::newline::Newline;

    use super::{
        BackwardWalk, LineBoundaryCache, LineBoundaryFinder, LineBoundaryState, WINDOW_LEN,
        WalkDirection, WalkStart,
    };

    fn has_no_newline_from(state: &LineBoundaryState, from: ByteOffset) -> bool {
        state
            .forward
            .no_newline_from
            .is_some_and(|start| from >= start)
    }

    #[test]
    fn walk_marks_only_its_direction_and_its_guard_keeps_the_cache() {
        let boundaries = LineBoundaryCache::new();
        let WalkStart::Walking(forward, ()) =
            boundaries.start_walk(WalkDirection::Forward, |_| None::<()>, |_| ())
        else {
            panic!("the forward walk did not start");
        };
        assert!(boundaries.lock().forward_in_progress);
        assert!(!boundaries.lock().backward_in_progress);
        let WalkStart::Walking(backward, ()) =
            boundaries.start_walk(WalkDirection::Backward, |_| None::<()>, |_| ())
        else {
            panic!("the backward walk waited for the forward one");
        };
        boundaries
            .lock()
            .forward
            .note_no_newline(ByteOffset::new(10));
        boundaries
            .lock()
            .note_line_start(ByteOffset::new(3), ByteOffset::new(9));
        drop(forward);
        assert!(!boundaries.lock().forward_in_progress);
        assert!(boundaries.lock().backward_in_progress);
        drop(backward);
        assert!(!boundaries.lock().backward_in_progress);
        let state = boundaries.lock();
        assert!(has_no_newline_from(&state, ByteOffset::new(10)));
        assert_eq!(
            state.line_start_before(ByteOffset::new(9)),
            Some(ByteOffset::new(3))
        );
    }

    #[test]
    fn forward_cache_keeps_the_earliest_tail_and_the_backward_one_the_longest_walk() {
        let boundaries = LineBoundaryCache::new();
        let mut state = boundaries.lock();
        state.forward.note_no_newline(ByteOffset::new(50));
        state.forward.note_no_newline(ByteOffset::new(80));
        assert!(has_no_newline_from(&state, ByteOffset::new(50)));
        assert!(!has_no_newline_from(&state, ByteOffset::new(49)));
        state.note_line_start(ByteOffset::new(10), ByteOffset::new(100));
        state.note_line_start(ByteOffset::new(60), ByteOffset::new(100));
        assert_eq!(
            state.line_start_before(ByteOffset::new(70)),
            Some(ByteOffset::new(10))
        );
        state.note_line_start(ByteOffset::ZERO, ByteOffset::new(200));
        assert_eq!(
            state.line_start_before(ByteOffset::new(150)),
            Some(ByteOffset::ZERO)
        );
        assert_eq!(state.line_start_before(ByteOffset::new(201)), None);
    }

    #[test]
    fn previous_line_cache_shares_the_same_allocation_across_lookups() {
        let boundaries = LineBoundaryCache::new();
        let range = ByteRange::new(ByteOffset::new(10), ByteOffset::new(15)).unwrap();
        let other = ByteRange::new(ByteOffset::new(10), ByteOffset::new(16)).unwrap();
        boundaries.note_previous_line(range, b"hello");
        let first = boundaries.previous_line_bytes(range).unwrap();
        let second = boundaries.previous_line_bytes(range).unwrap();
        assert_eq!(&*first, b"hello");
        assert!(Arc::ptr_eq(&first, &second));
        assert!(boundaries.previous_line_bytes(other).is_none());
    }

    #[test]
    fn forward_walk_caches_long_line_end_for_later_offsets() {
        let cache = LineBoundaryCache::new();
        let len = 4 * WINDOW_LEN;
        let newline_at = ByteOffset::new(3 * WINDOW_LEN + 100);
        let reads = AtomicUsize::new(0);
        let read_at = |buffer: &mut [u8], offset: ByteOffset| {
            reads.fetch_add(1, Ordering::SeqCst);
            buffer.fill(b'a');
            if let Some(rel) = newline_at.offset_from(offset)
                && rel < buffer.len()
            {
                buffer[rel] = b'\n';
            }
            Ok(())
        };
        let mut chunk = Chunk::default();
        let mut finder =
            LineBoundaryFinder::new(&cache, &read_at, &mut chunk, len, Newline::LINE_FEED);
        let expected = Some(newline_at + 1);
        assert_eq!(finder.find_line_end(ByteOffset::ZERO).unwrap(), expected);
        let first_reads = reads.load(Ordering::SeqCst);
        assert_eq!(
            finder.find_line_end(ByteOffset::new(WINDOW_LEN)).unwrap(),
            expected
        );
        assert_eq!(
            finder
                .find_line_end(ByteOffset::new(2 * WINDOW_LEN))
                .unwrap(),
            expected
        );
        assert_eq!(reads.load(Ordering::SeqCst), first_reads);
    }

    #[test]
    fn walk_that_fails_wakes_the_waiting_walker_and_notes_nothing() {
        let boundaries = LineBoundaryCache::new();
        let path = Path::new("boundaries.txt");
        let len = 3 * WINDOW_LEN;
        let (walking, walking_seen) = mpsc::channel();
        let (fail, failing) = mpsc::channel::<()>();
        let failing = Mutex::new(failing);
        let checks = AtomicUsize::new(0);
        thread::scope(|scope| {
            let walker = scope.spawn(|| {
                let mut buffer = Chunk::default();
                let read_at = |buffer: &mut [u8], offset: ByteOffset| {
                    if offset >= ByteOffset::new(WINDOW_LEN) {
                        walking.send(()).unwrap();
                        failing
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .recv()
                            .unwrap();
                        return Err(ChecksumError::Changed {
                            path: path.to_owned(),
                        });
                    }
                    buffer.fill(b'a');
                    Ok(())
                };
                LineBoundaryFinder::new(&boundaries, read_at, &mut buffer, len, Newline::LINE_FEED)
                    .find_line_end(ByteOffset::ZERO)
            });
            walking_seen.recv_timeout(Duration::from_secs(60)).unwrap();
            let waiter = scope.spawn(|| {
                match boundaries.start_walk(
                    WalkDirection::Forward,
                    |state| {
                        checks.fetch_add(1, Ordering::SeqCst);
                        has_no_newline_from(state, ByteOffset::ZERO).then_some(())
                    },
                    |_| (),
                ) {
                    WalkStart::Answered(()) => false,
                    WalkStart::Walking(_guard, ()) => true,
                }
            });
            while checks.load(Ordering::SeqCst) == 0 {
                thread::yield_now();
            }
            // The waiter asked the cache under the lock and holds it until it waits, so it is
            // waiting once this thread can take the lock.
            assert!(boundaries.lock().forward_in_progress);
            fail.send(()).unwrap();
            let error = walker.join().unwrap().unwrap_err();
            assert!(matches!(error, ChecksumError::Changed { .. }), "{error:?}");
            assert!(
                waiter.join().unwrap(),
                "the waiter took an answer the failed walk never noted"
            );
            assert!(checks.load(Ordering::SeqCst) >= 2);
        });
        let state = boundaries.lock();
        assert!(!state.forward_in_progress);
        assert!(!has_no_newline_from(&state, ByteOffset::ZERO));
    }

    #[test]
    fn backward_walk_covers_the_search_end_but_not_the_window_that_ends_there() {
        let walk = BackwardWalk {
            line_start: ByteOffset::new(100_001),
            searched_before: ByteOffset::new(200_001),
        };
        assert!(walk.covers_before(ByteOffset::new(200_001)));
        assert!(!walk.covers_window_end(ByteOffset::new(200_001)));
        assert!(walk.covers_window_end(ByteOffset::new(200_000)));
        assert!(!walk.covers_before(ByteOffset::new(200_002)));
    }

    /// A later backward walk whose window ends at the earlier search's `before` must still
    /// see a newline that ends at that offset. The earlier search stopped at `before - 1`,
    /// so that newline was outside its window.
    #[test]
    fn later_backward_search_sees_the_newline_at_the_cached_search_end() {
        let cache = LineBoundaryCache::new();
        let mut bytes = vec![b'a'; 300_000];
        bytes[100_000] = b'\n';
        bytes[200_000] = b'\n';
        bytes[265_536] = b'\n';
        let len = bytes.len() as u64;
        let read_at = |buffer: &mut [u8], offset: ByteOffset| {
            let start = usize::try_from(offset.as_u64()).unwrap();
            buffer.copy_from_slice(&bytes[start..start + buffer.len()]);
            Ok(())
        };
        let mut chunk = Chunk::default();
        let mut finder =
            LineBoundaryFinder::new(&cache, &read_at, &mut chunk, len, Newline::LINE_FEED);
        assert_eq!(
            finder
                .find_line_start_before(ByteOffset::new(200_001))
                .unwrap(),
            ByteOffset::new(100_001)
        );
        assert_eq!(
            finder
                .find_line_start_before(ByteOffset::new(265_537))
                .unwrap(),
            ByteOffset::new(200_001)
        );
    }
}
