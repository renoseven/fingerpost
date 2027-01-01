// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lazily built thread pool and ordered, fallible batch execution: items run serially or in
//! parallel, always returning the first error in item order and skipping unstarted items after
//! a known failure or stop request.

use std::num::NonZeroUsize;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use rayon::iter::{IndexedParallelIterator, IntoParallelRefIterator, ParallelIterator};
use rayon::{ThreadPool, ThreadPoolBuilder};

/// Divisor applied to logical processors when computing the automatic thread count.
const AUTO_THREAD_DIVISOR: usize = 4;

/// Lazily built thread pool for ordered, fallible batch execution. The pool is built the first
/// time parallel work of two items or more is run, and kept until it is dropped. With fewer than
/// two threads, or when the pool cannot be built, there is no pool and the work runs on the
/// calling thread; the thread count only changes the speed, never the output.
#[derive(Debug)]
pub struct WorkerPool {
    /// Thread count requested when the pool was made.
    threads: NonZeroUsize,
    /// Uninitialized until first needed; `Some` if built, `None` if building failed.
    pool: OnceLock<Option<ThreadPool>>,
}

impl WorkerPool {
    /// `Some(n)` requests `n` threads; `None` is automatic:
    /// the logical processors divided by 4, at least 1. Nothing is built yet.
    #[must_use]
    pub fn new(threads: Option<NonZeroUsize>) -> Self {
        Self {
            threads: threads.unwrap_or_else(Self::automatic_thread_count),
            pool: OnceLock::new(),
        }
    }

    /// The count requested when the pool was made, unchanged if building the pool fails.
    #[must_use]
    pub const fn threads(&self) -> NonZeroUsize {
        self.threads
    }

    /// The thread count available for parallel work, without building the pool:
    /// [`WorkerPool::threads`] before the pool has been built or after it was built,
    /// or 1 after building the pool has failed.
    #[must_use]
    pub fn active_threads(&self) -> NonZeroUsize {
        match self.pool.get() {
            Some(None) => NonZeroUsize::MIN,
            None | Some(Some(_)) => self.threads,
        }
    }

    /// Applies `f` to every item and returns the results in item order.
    ///
    /// # Errors
    ///
    /// Returns the first `Err` in item order.
    pub fn try_map<T, R, E, F>(&self, items: &[T], f: F) -> Result<Vec<R>, E>
    where
        T: Sync,
        R: Send,
        E: Send,
        F: Fn(&T) -> Result<R, E> + Sync + Send,
    {
        self.try_map_init(items, || (), |(), item| f(item))
    }

    /// Applies `f` to every item with per-worker state created by `init` and returns the results
    /// in item order.
    ///
    /// Rayon can call `init` several times on one thread; serial execution calls it once for
    /// nonempty input; empty input initializes neither the state nor the pool.
    ///
    /// # Errors
    ///
    /// Returns the first `Err` in item order.
    pub fn try_map_init<T, S, R, E, I, F>(&self, items: &[T], init: I, f: F) -> Result<Vec<R>, E>
    where
        T: Sync,
        R: Send,
        E: Send,
        I: Fn() -> S + Sync + Send,
        F: Fn(&mut S, &T) -> Result<R, E> + Sync + Send,
    {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        let Some(pool) = self.parallel_pool(items.len()) else {
            let mut local = init();
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(f(&mut local, item)?);
            }
            return Ok(values);
        };
        let stop = BatchStopHandle::new();
        let results = stop.map_parallel(pool, items, init, f);
        BatchStopHandle::collect_values(results)
    }

    /// Like [`WorkerPool::try_map`], except any item may stop the batch via
    /// [`BatchStopHandle::stop`]. Returns `Ok(Some(values))` when every item ran to completion in
    /// order, or `Ok(None)` when a stop was requested and no item failed.
    ///
    /// # Errors
    ///
    /// Returns the first `Err` in item order, even if another item also requested a stop.
    pub fn try_map_until_stopped<T, R, E, F>(&self, items: &[T], f: F) -> Result<Option<Vec<R>>, E>
    where
        T: Sync,
        R: Send,
        E: Send,
        F: Fn(&T, &BatchStopHandle) -> Result<R, E> + Sync + Send,
    {
        self.try_map_init_until_stopped(items, || (), |(), item, stop| f(item, stop))
    }

    /// Like [`WorkerPool::try_map_init`], except any item may stop the batch via
    /// [`BatchStopHandle::stop`]. Returns `Ok(Some(values))` when every item ran to completion in
    /// order, or `Ok(None)` when a stop was requested and no item failed.
    ///
    /// # Errors
    ///
    /// Returns the first `Err` in item order, even if another item also requested a stop.
    pub fn try_map_init_until_stopped<T, S, R, E, I, F>(
        &self,
        items: &[T],
        init: I,
        f: F,
    ) -> Result<Option<Vec<R>>, E>
    where
        T: Sync,
        R: Send,
        E: Send,
        I: Fn() -> S + Sync + Send,
        F: Fn(&mut S, &T, &BatchStopHandle) -> Result<R, E> + Sync + Send,
    {
        if items.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let stop = BatchStopHandle::new();
        let Some(pool) = self.parallel_pool(items.len()) else {
            let mut local = init();
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                if stop.is_stopped() {
                    return Ok(None);
                }
                values.push(f(&mut local, item, &stop)?);
            }
            return Ok((!stop.is_stopped()).then_some(values));
        };
        let results = stop.map_parallel(pool, items, init, |local, item| f(local, item, &stop));
        stop.collect_unless_stopped(results)
    }

    /// Runs `f` on every item in `items` with per-worker state created by `init`, discarding unit
    /// outputs. Each item receives a [`BatchStopToken`] reporting whether an earlier item has
    /// already failed so long-running work may stop early.
    ///
    /// # Errors
    ///
    /// Returns the first `Err` in item order.
    pub fn try_for_each_init<T, S, E, I, F>(&self, items: &[T], init: I, f: F) -> Result<(), E>
    where
        T: Sync,
        E: Send,
        I: Fn() -> S + Sync + Send,
        F: Fn(&mut S, &T, BatchStopToken<'_>) -> Result<(), E> + Sync + Send,
    {
        if items.is_empty() {
            return Ok(());
        }
        let stop = BatchStopHandle::new();
        let Some(pool) = self.parallel_pool(items.len()) else {
            let mut local = init();
            for (index, item) in items.iter().enumerate() {
                f(&mut local, item, stop.token(index))?;
            }
            return Ok(());
        };
        let earliest = pool.install(|| {
            items
                .par_iter()
                .enumerate()
                .map_init(init, |local, (index, item)| {
                    stop.run_or_skip(index, || f(local, item, stop.token(index)))
                        .and_then(Result::err)
                        .map(|error| (index, error))
                })
                .reduce(|| None, BatchStopHandle::earlier_error)
        });
        earliest.map_or(Ok(()), |(_, error)| Err(error))
    }

    /// Builds the pool lazily when two or more threads are planned and returns it if available.
    fn parallel_pool(&self, item_count: usize) -> Option<&ThreadPool> {
        if item_count < 2 {
            return None;
        }
        self.get_or_init()
    }

    /// Builds the pool once when two or more threads are planned, returning it if available.
    /// A failed attempt is cached as `None`.
    fn get_or_init(&self) -> Option<&ThreadPool> {
        if self.threads.get() < 2 {
            return None;
        }
        self.pool
            .get_or_init(|| {
                ThreadPoolBuilder::new()
                    .num_threads(self.threads.get())
                    .build()
                    .inspect_err(|error| {
                        tracing::warn!(
                            threads = self.threads.get(),
                            %error,
                            "cannot build the thread pool; running on the current thread"
                        );
                    })
                    .ok()
            })
            .as_ref()
    }

    /// The most threads an automatic count uses: the logical processors divided by
    /// [`AUTO_THREAD_DIVISOR`], at least 1. A machine whose processors cannot be counted
    /// gets 1.
    fn automatic_thread_count() -> NonZeroUsize {
        thread::available_parallelism()
            .ok()
            .and_then(|n| NonZeroUsize::new(n.get() / AUTO_THREAD_DIVISOR))
            .unwrap_or(NonZeroUsize::MIN)
    }
}

/// Shared stop handle of one fallible batch.
#[derive(Debug)]
pub struct BatchStopHandle {
    /// Smallest input index that has failed so far (`usize::MAX` if none).
    failure: AtomicUsize,
    /// Whether [`BatchStopHandle::stop`] has been called to skip unstarted items.
    stopped: AtomicBool,
}

impl BatchStopHandle {
    fn new() -> Self {
        Self {
            failure: AtomicUsize::new(usize::MAX),
            stopped: AtomicBool::new(false),
        }
    }

    fn token(&self, index: usize) -> BatchStopToken<'_> {
        BatchStopToken {
            handle: self,
            index,
        }
    }

    /// Stops starting further items. Items already running still finish, and any error they
    /// return still takes precedence over the stop.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }

    fn map_parallel<T, S, R, E, I, F>(
        &self,
        pool: &ThreadPool,
        items: &[T],
        init: I,
        f: F,
    ) -> Vec<Option<Result<R, E>>>
    where
        T: Sync,
        R: Send,
        E: Send,
        I: Fn() -> S + Sync + Send,
        F: Fn(&mut S, &T) -> Result<R, E> + Sync + Send,
    {
        pool.install(|| {
            items
                .par_iter()
                .enumerate()
                .map_init(init, |local, (index, item)| {
                    self.run_or_skip(index, || f(local, item))
                })
                .collect()
        })
    }

    /// Runs `f` for item `index` unless an earlier item failed or the batch was stopped,
    /// returning `None` when skipped and recording any failure so later unstarted items can skip.
    fn run_or_skip<R, E>(
        &self,
        index: usize,
        f: impl FnOnce() -> Result<R, E>,
    ) -> Option<Result<R, E>> {
        if !self.should_start(index) {
            return None;
        }
        match f() {
            Ok(value) => Some(Ok(value)),
            Err(error) => {
                self.note_failure(index);
                Some(Err(error))
            }
        }
    }

    fn should_start(&self, index: usize) -> bool {
        !self.is_stopped() && !self.has_failure(index)
    }

    fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    fn has_failure(&self, index: usize) -> bool {
        self.failure.load(Ordering::Relaxed) < index
    }

    fn note_failure(&self, index: usize) {
        self.failure.fetch_min(index, Ordering::Relaxed);
    }

    fn collect_values<R, E>(results: Vec<Option<Result<R, E>>>) -> Result<Vec<R>, E> {
        let mut values = Vec::with_capacity(results.len());
        for result in results.into_iter().flatten() {
            values.push(result?);
        }
        Ok(values)
    }

    /// The first error in item order, or `Ok(None)` if a stop was requested with no errors, or
    /// `Ok(Some(values))` with every finished value otherwise.
    fn collect_unless_stopped<R, E>(
        &self,
        results: Vec<Option<Result<R, E>>>,
    ) -> Result<Option<Vec<R>>, E> {
        let mut values = Vec::with_capacity(results.len());
        let mut skipped = false;
        for item in results {
            match item {
                Some(Ok(value)) => values.push(value),
                Some(Err(error)) => return Err(error),
                None => skipped = true,
            }
        }
        if skipped || self.is_stopped() {
            return Ok(None);
        }
        Ok(Some(values))
    }

    fn earlier_error<E>(left: Option<(usize, E)>, right: Option<(usize, E)>) -> Option<(usize, E)> {
        match (left, right) {
            (Some(left), Some(right)) => Some(if left.0 <= right.0 { left } else { right }),
            (left, right) => left.or(right),
        }
    }
}

/// Read-only early-stop token for the current item inside a [`WorkerPool::try_for_each_init`]
/// batch.
#[derive(Debug, Clone, Copy)]
pub struct BatchStopToken<'a> {
    /// Shared stop handle of the enclosing batch.
    handle: &'a BatchStopHandle,
    /// Input index of the current item; only failures before this index trigger early stop.
    index: usize,
}

impl BatchStopToken<'_> {
    /// Whether an earlier item has already failed, so this item may stop early.
    #[must_use]
    pub fn should_stop(self) -> bool {
        self.handle.has_failure(self.index)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Barrier, OnceLock};
    use std::thread;

    use super::WorkerPool;

    fn built(pool: &WorkerPool) -> Option<usize> {
        pool.pool
            .get()
            .and_then(Option::as_ref)
            .map(rayon::ThreadPool::current_num_threads)
    }

    #[test]
    fn automatic_count_is_the_machine_limit() {
        let processors = thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let pool = WorkerPool::new(None);
        assert_eq!(pool.threads().get(), (processors / 4).max(1));
    }

    #[test]
    fn one_thread_builds_no_pool() {
        let pool = WorkerPool::new(NonZeroUsize::new(1));
        assert_eq!(pool.threads().get(), 1);
        assert_eq!(pool.active_threads().get(), 1);
        assert!(pool.pool.get().is_none());
    }

    #[test]
    fn pool_is_built_on_first_parallel_batch() {
        let pool = WorkerPool::new(NonZeroUsize::new(4));
        assert_eq!(pool.threads().get(), 4);
        assert_eq!(pool.active_threads().get(), 4);
        assert!(pool.pool.get().is_none());
        let values = pool
            .try_map(&[1_usize, 2], |&n| Ok::<_, ()>(n * 2))
            .unwrap();
        assert_eq!(values, vec![2, 4]);
        assert_eq!(pool.active_threads().get(), 4);
        assert_eq!(built(&pool), Some(4));
    }

    #[test]
    fn failed_build_falls_back_to_one_active_thread() {
        let pool = WorkerPool {
            threads: NonZeroUsize::new(8).unwrap(),
            pool: OnceLock::from(None),
        };
        assert_eq!(pool.threads().get(), 8);
        assert_eq!(pool.active_threads().get(), 1);
    }

    #[test]
    fn single_item_batch_runs_serially_without_building_pool() {
        let worker_pool = WorkerPool::new(NonZeroUsize::new(4));
        assert!(worker_pool.parallel_pool(1).is_none());
        let values = worker_pool
            .try_map(&[7_usize], |&n| Ok::<_, ()>(n * 2))
            .unwrap();
        assert_eq!(values, vec![14]);
        assert!(worker_pool.pool.get().is_none());
        assert!(worker_pool.parallel_pool(2).is_some());
    }

    #[test]
    fn try_map_init_uses_per_worker_state_and_keeps_order() {
        for threads in [1, 4] {
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let inits = AtomicUsize::new(0);
            let init = || {
                inits.fetch_add(1, Ordering::Relaxed);
                Vec::<usize>::new()
            };
            let double = |seen: &mut Vec<usize>, &n: &usize| -> Result<usize, ()> {
                assert!(seen.iter().all(|&before| before < n), "{seen:?} then {n}");
                seen.push(n);
                Ok(n * 2)
            };
            let empty = worker_pool.try_map_init(&[], init, double).unwrap();
            assert_eq!(empty, Vec::<usize>::new());
            assert_eq!(inits.load(Ordering::Relaxed), 0);
            let items: Vec<usize> = (0..64).collect();
            let doubled = worker_pool.try_map_init(&items, init, double).unwrap();
            assert_eq!(doubled, (0..64).map(|n| n * 2).collect::<Vec<_>>());
            if threads == 1 {
                assert_eq!(inits.load(Ordering::Relaxed), 1);
            }
        }
    }

    #[test]
    fn try_map_stops_after_the_first_error_and_keeps_its_order() {
        for threads in [1, 4] {
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let started = AtomicUsize::new(0);
            let items: Vec<usize> = (0..16).collect();
            let error = worker_pool
                .try_map(&items, |&n| {
                    started.fetch_add(1, Ordering::SeqCst);
                    if n == 3 || n == 7 { Err(n) } else { Ok(n * 2) }
                })
                .unwrap_err();
            assert_eq!(error, 3, "{threads} threads");
            if threads == 1 {
                assert_eq!(started.load(Ordering::SeqCst), 4);
            }
        }
    }

    #[test]
    fn try_for_each_init_reports_earliest_error_and_signals_later_items() {
        for threads in [1, 4] {
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let items: Vec<usize> = (0..16).collect();
            let error = worker_pool
                .try_for_each_init(
                    &items,
                    || 0_usize,
                    |count, &n, stop| {
                        *count += 1;
                        if stop.should_stop() {
                            return Ok(());
                        }
                        if n == 4 || n == 9 { Err(n) } else { Ok(()) }
                    },
                )
                .unwrap_err();
            assert_eq!(error, 4, "{threads} threads");
        }
    }

    #[test]
    fn try_map_until_stopped_returns_none_when_no_item_failed() {
        for threads in [1, 4] {
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let items: Vec<usize> = (0..16).collect();
            let values = worker_pool
                .try_map_until_stopped(&items, |&n, batch| -> Result<usize, ()> {
                    if n == 2 {
                        batch.stop();
                    }
                    Ok(n * 2)
                })
                .unwrap();
            assert_eq!(values, None, "{threads} threads");
        }
    }

    #[test]
    fn try_map_until_stopped_prefers_an_item_error_over_a_stop() {
        let worker_pool = WorkerPool::new(NonZeroUsize::new(2));
        let both_started = Barrier::new(2);
        let error = worker_pool
            .try_map_until_stopped(&[0_usize, 1], |&n, batch| {
                both_started.wait();
                if n == 0 {
                    batch.stop();
                    Ok(n)
                } else {
                    Err("item 1 failed")
                }
            })
            .unwrap_err();
        assert_eq!(error, "item 1 failed");
    }
}
