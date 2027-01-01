// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Byte positions in the file, counted from its first byte, a byte order mark included.

use std::ops::{Add, AddAssign, Sub, SubAssign};

/// A byte position in the file, from 0; a byte order mark at the start counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteOffset(u64);

impl ByteOffset {
    /// The first byte of the file (offset 0).
    pub const ZERO: Self = Self(0);

    /// The position `offset` bytes from the start of the file.
    #[must_use]
    pub const fn new(offset: u64) -> Self {
        Self(offset)
    }

    /// The number of bytes from the start of the file.
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }

    /// Advances this offset by `delta` bytes, or `None` on overflow.
    #[must_use]
    pub const fn checked_add(self, delta: u64) -> Option<Self> {
        match self.0.checked_add(delta) {
            Some(offset) => Some(Self(offset)),
            None => None,
        }
    }

    /// Advances this offset by a buffer length or index `delta`, or `None` on overflow.
    #[must_use]
    pub const fn checked_add_usize(self, delta: usize) -> Option<Self> {
        const { assert!(size_of::<usize>() <= size_of::<u64>()) };
        self.checked_add(delta as u64)
    }

    /// Advances this offset by a buffer length or index `delta`.
    #[must_use]
    pub const fn add_usize(self, delta: usize) -> Self {
        const { assert!(size_of::<usize>() <= size_of::<u64>()) };
        Self(self.0 + delta as u64)
    }

    /// Moves this offset backward by `delta` bytes, or `None` on underflow.
    #[must_use]
    pub const fn checked_sub(self, delta: u64) -> Option<Self> {
        match self.0.checked_sub(delta) {
            Some(offset) => Some(Self(offset)),
            None => None,
        }
    }

    /// Advances this offset by `delta` bytes, saturating at `u64::MAX`.
    #[must_use]
    pub const fn saturating_add(self, delta: u64) -> Self {
        Self(self.0.saturating_add(delta))
    }

    /// Moves this offset backward by `delta` bytes, saturating at `0`.
    #[must_use]
    pub const fn saturating_sub(self, delta: u64) -> Self {
        Self(self.0.saturating_sub(delta))
    }

    /// The distance in bytes from `base` to `self`, or `None` if `self` is before `base`.
    #[must_use]
    pub const fn distance_from(self, base: Self) -> Option<u64> {
        self.0.checked_sub(base.0)
    }

    /// The distance in bytes from `base` to `self`, or `0` if `self` is before `base`.
    #[must_use]
    pub const fn saturating_distance_from(self, base: Self) -> u64 {
        self.0.saturating_sub(base.0)
    }

    /// The distance in bytes from `base` to `self` as a `usize`, or `None` if `self` is
    /// before `base` or the distance does not fit in a `usize`.
    #[must_use]
    pub fn offset_from(self, base: Self) -> Option<usize> {
        self.distance_from(base)
            .and_then(|delta| usize::try_from(delta).ok())
    }
}

impl Add<u64> for ByteOffset {
    type Output = Self;

    #[inline]
    fn add(self, delta: u64) -> Self {
        Self(self.0 + delta)
    }
}

impl AddAssign<u64> for ByteOffset {
    #[inline]
    fn add_assign(&mut self, delta: u64) {
        self.0 += delta;
    }
}

impl Sub<u64> for ByteOffset {
    type Output = Self;

    #[inline]
    fn sub(self, delta: u64) -> Self {
        Self(self.0 - delta)
    }
}

impl SubAssign<u64> for ByteOffset {
    #[inline]
    fn sub_assign(&mut self, delta: u64) {
        self.0 -= delta;
    }
}

impl Sub<Self> for ByteOffset {
    type Output = u64;

    #[inline]
    fn sub(self, rhs: Self) -> u64 {
        self.0 - rhs.0
    }
}

/// The bytes `[start, end)` of the file. `start` is never past `end`. Ranges order by start,
/// then by end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ByteRange {
    start: ByteOffset,
    end: ByteOffset,
}

impl ByteRange {
    /// The bytes from `start` up to `end`, or `None` if `end` is before `start`.
    #[must_use]
    pub const fn new(start: ByteOffset, end: ByteOffset) -> Option<Self> {
        if start.0 <= end.0 {
            Some(Self { start, end })
        } else {
            None
        }
    }

    /// The first byte of the range.
    #[must_use]
    pub const fn start(self) -> ByteOffset {
        self.start
    }

    /// The byte just past the range.
    #[must_use]
    pub const fn end(self) -> ByteOffset {
        self.end
    }

    /// The number of bytes in the range.
    #[must_use]
    pub const fn len(self) -> u64 {
        self.end.as_u64() - self.start.as_u64()
    }

    /// Whether `offset` lies within `[start, end)`.
    #[must_use]
    pub const fn contains(self, offset: ByteOffset) -> bool {
        self.start.0 <= offset.0 && offset.0 < self.end.0
    }

    /// Whether every byte of `inner` lies within this range (`start <= inner.start` and
    /// `inner.end <= end`).
    #[must_use]
    pub const fn contains_range(self, inner: Self) -> bool {
        self.start.0 <= inner.start.0 && inner.end.0 <= self.end.0
    }
}

#[cfg(test)]
mod tests {
    use super::{ByteOffset, ByteRange};

    #[test]
    fn byte_offset_checked_arithmetic_guards_underflow_and_overflow() {
        let base = ByteOffset::new(10);
        assert_eq!(ByteOffset::ZERO, ByteOffset::new(0));
        assert_eq!(base + 5, ByteOffset::new(15));
        assert_eq!(base - 4, ByteOffset::new(6));
        assert_eq!(ByteOffset::new(15) - base, 5);
        let mut cursor = base;
        cursor += 5;
        assert_eq!(cursor, ByteOffset::new(15));
        cursor -= 3;
        assert_eq!(cursor, ByteOffset::new(12));
        assert_eq!(base.add_usize(7), ByteOffset::new(17));
        assert_eq!(base.checked_add(5), Some(ByteOffset::new(15)));
        assert_eq!(base.checked_add_usize(5), Some(ByteOffset::new(15)));
        assert_eq!(ByteOffset::new(u64::MAX).checked_add(1), None);
        assert_eq!(ByteOffset::new(u64::MAX).checked_add_usize(1), None);
        assert_eq!(base.checked_sub(4), Some(ByteOffset::new(6)));
        assert_eq!(base.checked_sub(11), None);
        assert_eq!(
            ByteOffset::new(u64::MAX).saturating_add(1),
            ByteOffset::new(u64::MAX)
        );
        assert_eq!(base.saturating_sub(20), ByteOffset::ZERO);
        assert_eq!(ByteOffset::new(15).distance_from(base), Some(5));
        assert_eq!(ByteOffset::new(9).distance_from(base), None);
        assert_eq!(ByteOffset::new(15).saturating_distance_from(base), 5);
        assert_eq!(ByteOffset::new(9).saturating_distance_from(base), 0);
        assert_eq!(ByteOffset::new(15).offset_from(base), Some(5));
        assert_eq!(base.offset_from(base), Some(0));
        assert_eq!(ByteOffset::new(9).offset_from(base), None);
    }

    #[test]
    fn byte_range_enforces_start_not_past_end() {
        let empty = ByteRange::new(ByteOffset::new(4), ByteOffset::new(4)).unwrap();
        assert_eq!(empty.start(), ByteOffset::new(4));
        assert_eq!(empty.end(), ByteOffset::new(4));
        assert_eq!(empty.len(), 0);
        assert!(!empty.contains(ByteOffset::new(4)));
        assert!(empty.contains_range(empty));

        let range = ByteRange::new(ByteOffset::new(4), ByteOffset::new(10)).unwrap();
        assert_eq!(range.len(), 6);
        assert!(!range.contains(ByteOffset::new(3)));
        assert!(range.contains(ByteOffset::new(4)));
        assert!(range.contains(ByteOffset::new(9)));
        assert!(!range.contains(ByteOffset::new(10)));
        assert!(range.contains_range(empty));
        assert!(
            !range.contains_range(ByteRange::new(ByteOffset::new(4), ByteOffset::new(11)).unwrap())
        );

        assert_eq!(
            ByteRange::new(ByteOffset::new(10), ByteOffset::new(4)),
            None
        );
    }
}
