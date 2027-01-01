// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Generic thread-safe object pool with RAII leases: returned items are kept up to a retained
//! limit unless they have grown past their reuse threshold, and reused items are reset when
//! taken.

use std::mem;
use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, PoisonError};

/// An item whose heap allocations can be reused across calls through a [`Pool`].
pub trait Reusable: Default {
    /// Whether this item is still within its reuse budget and may return to the pool.
    fn is_reusable(&self) -> bool;

    /// Clears logical contents while keeping reusable allocations before handing a reused item
    /// out from [`Pool::take`].
    fn reset(&mut self) {}
}

/// An item leased from a [`Pool`]. Dropping the lease returns the item to the pool when it is
/// still reusable and the pool has room; otherwise it is dropped outside the lock.
#[derive(Debug)]
pub struct Lease<'p, T: Reusable> {
    pool: &'p Pool<T>,
    value: T,
}

impl<T: Reusable> Deref for Lease<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T: Reusable> DerefMut for Lease<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.value
    }
}

impl<T: Reusable> Drop for Lease<'_, T> {
    fn drop(&mut self) {
        if !self.value.is_reusable() {
            return;
        }
        let mut free = self
            .pool
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if free.len() < self.pool.limit.get() {
            free.push(mem::take(&mut self.value));
        }
        // When the pool is already at its limit, `free` unlocks when `drop` returns and
        // `self.value` is dropped right after, outside the lock.
    }
}

/// Thread-safe pool of reusable `T` allocations.
///
/// Taking a [`Lease`] pops a spare item and resets it outside the lock, or creates a default one
/// when none is spare. Dropping the lease returns the item to the pool when
/// [`Reusable::is_reusable`] is true and the spare count is below `limit`; otherwise the item is
/// dropped outside the pool lock.
#[derive(Debug)]
pub struct Pool<T: Reusable> {
    free: Mutex<Vec<T>>,
    limit: NonZeroUsize,
}

impl<T: Reusable> Pool<T> {
    /// An empty pool that keeps every reusable item handed back.
    #[must_use]
    pub fn new() -> Self {
        Self {
            free: Mutex::new(Vec::new()),
            limit: NonZeroUsize::MAX,
        }
    }

    /// An empty pool that keeps at most `limit` spare items.
    #[must_use]
    pub fn with_limit(limit: NonZeroUsize) -> Self {
        Self {
            free: Mutex::new(Vec::new()),
            limit,
        }
    }

    /// Takes a spare item from the pool (resetting it before return), or a fresh default one
    /// when none is spare.
    #[must_use]
    pub fn take(&self) -> Lease<'_, T> {
        let spare = self
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop();
        let value = match spare {
            Some(mut value) => {
                value.reset();
                value
            }
            None => T::default(),
        };
        Lease { pool: self, value }
    }
}

impl<T: Reusable> Default for Pool<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::PoisonError;

    use super::{Pool, Reusable};

    fn spare_count<T: Reusable>(pool: &Pool<T>) -> usize {
        pool.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[derive(Debug, Default)]
    struct Buffer {
        data: Vec<u8>,
        reusable: bool,
        resets: usize,
    }

    impl Buffer {
        fn reusable() -> Self {
            Self {
                data: Vec::new(),
                reusable: true,
                resets: 0,
            }
        }
    }

    impl Reusable for Buffer {
        fn is_reusable(&self) -> bool {
            self.reusable
        }

        fn reset(&mut self) {
            self.data.clear();
            self.resets += 1;
        }
    }

    #[test]
    fn returned_item_is_reset_on_take_and_keeps_its_capacity() {
        let pool = Pool::<Buffer>::new();
        {
            let mut lease = pool.take();
            assert_eq!(lease.resets, 0);
            *lease = Buffer::reusable();
            lease.data.reserve_exact(64);
            lease.data.extend_from_slice(b"hello");
        }
        assert_eq!(spare_count(&pool), 1);
        let lease = pool.take();
        assert_eq!(lease.resets, 1);
        assert_eq!(lease.data, [] as [u8; 0]);
        assert!(lease.data.capacity() >= 64);
    }

    #[test]
    fn two_leases_at_once_hold_two_items() {
        let pool = Pool::<Buffer>::new();
        let mut first = pool.take();
        let mut second = pool.take();
        first.reusable = true;
        second.reusable = true;
        drop(first);
        drop(second);
        assert_eq!(spare_count(&pool), 2);
    }

    #[test]
    fn non_reusable_item_is_dropped_instead_of_returning() {
        let pool = Pool::<Buffer>::new();
        {
            let mut lease = pool.take();
            lease.reusable = false;
            lease.data.reserve_exact(64);
        }
        assert_eq!(spare_count(&pool), 0);
    }

    #[test]
    fn pool_keeps_no_more_spare_items_than_its_limit() {
        let pool = Pool::<Buffer>::with_limit(NonZeroUsize::MIN);
        let mut first = pool.take();
        let mut second = pool.take();
        first.reusable = true;
        second.reusable = true;
        drop(first);
        drop(second);
        assert_eq!(spare_count(&pool), 1);
        let _kept = pool.take();
        assert_eq!(spare_count(&pool), 0);
    }
}
