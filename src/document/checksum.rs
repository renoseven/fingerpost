// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Byte-level integrity verification for an opened regular file: byte-range checksums
//! ([`RangeHash`]), streaming concurrent verification ([`FileVerifier`]), and the checksum/read
//! error ([`ChecksumError`]).

use std::fs::File;
use std::io;
use std::path::Path;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::hash::{self, Hasher128};
use crate::base::worker::WorkerPool;
use crate::fs::FileStamp;

/// The upper bound for the stack buffer used by [`verify_handle_checksums`] on a single small
/// range to avoid a heap allocation.
const SMALL_VERIFY_BUFFER_LEN: usize = 8 * 1024;

/// The block size [`verify_handle_checksums`] reads into each worker's reusable buffer while
/// streaming checksum verification.
const VERIFY_BUFFER_LEN: usize = 64 * 1024;

pub use crate::error::ChecksumError;

/// A byte range `[start, end)` in a file paired with the 128-bit hash of its raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RangeHash {
    range: ByteRange,
    hash: u128,
}

impl RangeHash {
    /// Pairs `range` with `hash`.
    #[must_use]
    pub const fn new(range: ByteRange, hash: u128) -> Self {
        Self { range, hash }
    }

    /// Hashes `bytes` and pairs the 128-bit digest with `range`.
    #[must_use]
    pub fn from_bytes(range: ByteRange, bytes: &[u8]) -> Self {
        Self::new(range, hash::hash_128(bytes))
    }

    /// Where the hashed bytes are in the file.
    #[must_use]
    pub const fn range(self) -> ByteRange {
        self.range
    }

    /// The 128-bit hash of the raw bytes in [`Self::range`].
    #[must_use]
    pub const fn hash(self) -> u128 {
        self.hash
    }

    /// The same hashed bytes relocated to start at `start`; `None` when they would end past the
    /// last offset.
    #[must_use]
    pub const fn moved_to(self, start: ByteOffset) -> Option<Self> {
        let Some(end) = start.checked_add(self.range.len()) else {
            return None;
        };
        let Some(range) = ByteRange::new(start, end) else {
            return None;
        };
        Some(Self {
            range,
            hash: self.hash,
        })
    }

    /// Checks that `checksums` start at 0, abut, and end at `len`.
    ///
    /// # Panics
    ///
    /// Panics if `checksums` do not cover `0..len`, or if `checksums` is empty when `len > 0`.
    #[track_caller]
    pub fn assert_coverage(checksums: &[Self], len: u64) {
        assert!(
            !checksums.is_empty() || len == 0,
            "the scan kept no chunk checksums"
        );
        let mut covered = 0;
        for entry in checksums {
            let bytes = entry.range();
            assert!(
                bytes.start().as_u64() == covered,
                "the scan's checksums do not cover the file"
            );
            covered = bytes.end().as_u64();
        }
        assert!(covered == len, "the scan's checksums do not cover the file");
    }
}

/// Streaming checksum and change verifier for an opened regular file.
#[derive(Debug, Clone, Copy)]
pub struct FileVerifier<'a> {
    path: &'a Path,
    handle: &'a File,
    stamp: FileStamp,
}

impl<'a> FileVerifier<'a> {
    /// Creates a verifier for the file opened at `path` with OS handle `handle` and open-time
    /// `stamp`.
    #[must_use]
    pub fn new(path: &'a Path, handle: &'a File, stamp: FileStamp) -> Self {
        Self {
            path,
            handle,
            stamp,
        }
    }

    /// Checks that the stamp of the file is still that at open. Reads no file bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if the stamp or length changed, and
    /// [`ChecksumError::Read`] if the metadata cannot be read.
    pub fn confirm_stamp_unchanged(self) -> Result<(), ChecksumError> {
        if self.read_current_stamp()? == self.stamp {
            Ok(())
        } else {
            Err(ChecksumError::changed(self.path))
        }
    }

    /// Checks the length and verifies the scanned bytes against `checksums`.
    /// A touch alone is harmless. Even identical stamps can hide a same-length
    /// rewrite within one clock tick, so always verify the bytes.
    ///
    /// # Errors
    ///
    /// Returns [`ChecksumError::Changed`] if a check fails and [`ChecksumError::Read`] if the
    /// metadata or a range cannot be read.
    ///
    /// # Panics
    ///
    /// Panics if `checksums` do not cover the file.
    pub fn verify_unchanged(
        self,
        checksums: &[RangeHash],
        pool: &WorkerPool,
    ) -> Result<(), ChecksumError> {
        RangeHash::assert_coverage(checksums, self.stamp.len());
        if self.read_current_stamp()?.len() != self.stamp.len() {
            return Err(ChecksumError::changed(self.path));
        }
        verify_handle_checksums(self.path, self.handle, checksums, pool)
    }

    fn read_current_stamp(self) -> Result<FileStamp, ChecksumError> {
        match crate::fs::file_metadata(self.handle) {
            Ok(metadata) => Ok(metadata.stamp()),
            Err(error) if crate::fs::is_not_regular_file_error(&error) => {
                Err(ChecksumError::changed(self.path))
            }
            Err(source) => Err(ChecksumError::Read {
                path: self.path.to_path_buf(),
                source,
            }),
        }
    }
}

/// Reads each range of `checksums` again from `handle` in streaming 64 KiB blocks and checks
/// that it hashes the same, reading them on the threads of `pool`. Once a range fails, those
/// after it are given up; those before it are still read to their end. The error is thus that of
/// the first range to fail in the file, on any number of threads, and a range given up never
/// stands for one that changed.
///
/// # Errors
///
/// Returns [`ChecksumError::Changed`] if the first range to fail hashes otherwise or the file
/// ends before it does, and [`ChecksumError::Read`] for any other error of reading it.
pub fn verify_handle_checksums(
    path: &Path,
    handle: &File,
    checksums: &[RangeHash],
    pool: &WorkerPool,
) -> Result<(), ChecksumError> {
    if let [checksum] = checksums {
        let run = |buffer: &mut [u8]| match reread_range(handle, *checksum, buffer, || false) {
            RereadStatus::Verified => Ok(()),
            RereadStatus::Mismatched => Err(ChecksumError::changed(path)),
            RereadStatus::Unreadable(source) => Err(ChecksumError::from_io(path, source)),
            RereadStatus::GivenUp => {
                unreachable!("a chunk was given up before any failed")
            }
        };
        if usize::try_from(checksum.range().len()).is_ok_and(|len| len <= SMALL_VERIFY_BUFFER_LEN) {
            let mut buffer = [0_u8; SMALL_VERIFY_BUFFER_LEN];
            return run(&mut buffer);
        }
        let buf_len = usize::try_from(checksum.range().len())
            .map_or(VERIFY_BUFFER_LEN, |len| len.min(VERIFY_BUFFER_LEN));
        let mut buffer = vec![0_u8; buf_len];
        return run(&mut buffer);
    }
    pool.try_for_each_init(
        checksums,
        || vec![0_u8; VERIFY_BUFFER_LEN],
        |buffer, &checksum, stop| match reread_range(handle, checksum, buffer, || {
            stop.should_stop()
        }) {
            RereadStatus::Verified | RereadStatus::GivenUp => Ok(()),
            RereadStatus::Mismatched => Err(ChecksumError::changed(path)),
            RereadStatus::Unreadable(source) => Err(ChecksumError::from_io(path, source)),
        },
    )
}

/// Reads the range of `expected` again from `handle`, a `buffer` at a time, and hashes it,
/// asking before each read whether to give up.
fn reread_range(
    handle: &File,
    expected: RangeHash,
    buffer: &mut [u8],
    should_give_up: impl Fn() -> bool,
) -> RereadStatus {
    let bytes = expected.range();
    let mut hasher = Hasher128::new();
    let mut offset = bytes.start().as_u64();
    let end = bytes.end().as_u64();
    while offset < end {
        if should_give_up() {
            return RereadStatus::GivenUp;
        }
        let piece =
            usize::try_from(end - offset).map_or(buffer.len(), |rest| rest.min(buffer.len()));
        let slice = buffer.get_mut(..piece).unwrap_or_default();
        if let Err(source) = crate::fs::read_exact_at(handle, slice, offset) {
            return RereadStatus::Unreadable(source);
        }
        hasher.update(slice);
        offset += piece as u64;
    }
    if hasher.finish() == expected.hash() {
        RereadStatus::Verified
    } else {
        RereadStatus::Mismatched
    }
}

/// What reading one range again came to.
#[derive(Debug)]
enum RereadStatus {
    /// It was read to its end and hashes as it did.
    Verified,
    /// It was read to its end and hashes otherwise: the file changed.
    Mismatched,
    /// It could not be read.
    Unreadable(io::Error),
    /// It was not read to its end, a range before it having failed: nothing is known of its
    /// bytes.
    GivenUp,
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::time::Duration;

    use tempfile::TempDir;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::fs::{FileAccess, FileStamp};

    use super::{ChecksumError, FileVerifier, RangeHash, verify_handle_checksums};

    fn verify_checksums(
        verifier: FileVerifier<'_>,
        checksums: &[RangeHash],
        pool: &WorkerPool,
    ) -> Result<(), ChecksumError> {
        RangeHash::assert_coverage(checksums, verifier.stamp.len());
        verify_handle_checksums(verifier.path, verifier.handle, checksums, pool)
    }

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || assert_send_sync_static::<ChecksumError>();

    fn open_regular(path: &Path) -> (File, FileStamp) {
        let handle = crate::fs::open_file(path, FileAccess::ReadOnly).unwrap();
        let stamp = crate::fs::file_metadata(&handle).unwrap().stamp();
        (handle, stamp)
    }

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    fn eight_checksums(bytes: &[u8]) -> Vec<RangeHash> {
        let piece = bytes.len() / 8;
        (0..8)
            .map(|index| {
                let start = index * piece;
                let end = if index == 7 {
                    bytes.len()
                } else {
                    start + piece
                };
                let range = byte_range(u64::try_from(start).unwrap(), u64::try_from(end).unwrap());
                RangeHash::from_bytes(range, &bytes[start..end])
            })
            .collect()
    }

    #[test]
    fn moved_range_hash_keeps_its_hash_and_length() {
        let hashed = RangeHash::from_bytes(byte_range(10, 20), b"0123456789");
        let later = hashed.moved_to(ByteOffset::new(32)).unwrap();
        assert_eq!(
            later,
            RangeHash::from_bytes(byte_range(32, 42), b"0123456789")
        );
        let earlier = hashed.moved_to(ByteOffset::new(0)).unwrap();
        assert_eq!(earlier.range(), byte_range(0, 10));
        assert_eq!(earlier.hash(), hashed.hash());
        assert_eq!(hashed.moved_to(ByteOffset::new(10)), Some(hashed));
        let last = ByteOffset::new(u64::MAX - 10);
        assert_eq!(
            hashed.moved_to(last).unwrap().range(),
            byte_range(u64::MAX - 10, u64::MAX)
        );
        assert_eq!(hashed.moved_to(ByteOffset::new(u64::MAX - 9)), None);
    }

    #[test]
    fn parallel_rereading_detects_mismatched_and_truncated_ranges() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("data.bin");
        let bytes = vec![b'a'; 8 * 128 * 1024];
        std::fs::write(&path, &bytes).unwrap();
        let (handle, stamp) = open_regular(&path);
        let mut mismatched = eight_checksums(&bytes);
        mismatched[3] = RangeHash::from_bytes(mismatched[3].range(), b"other bytes");
        for threads in [1, 4] {
            let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
            let error = verify_checksums(
                FileVerifier::new(&path, &handle, stamp),
                &mismatched,
                &worker_pool,
            )
            .unwrap_err();
            assert!(error.is_changed(), "{error:?}");
        }

        let valid = eight_checksums(&bytes);
        std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        let worker_pool = WorkerPool::new(NonZeroUsize::new(4));
        let error = verify_checksums(
            FileVerifier::new(&path, &handle, stamp),
            &valid,
            &worker_pool,
        )
        .unwrap_err();
        assert!(error.is_changed(), "{error:?}");
    }

    #[test]
    fn checksum_coverage_requires_the_whole_file_in_order_without_gaps() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("data.bin");
        let bytes = b"0123456789";
        std::fs::write(&path, bytes).unwrap();
        let (handle, stamp) = open_regular(&path);
        let whole = RangeHash::from_bytes(byte_range(0, 10), bytes);
        let first = RangeHash::from_bytes(byte_range(0, 5), &bytes[..5]);
        let second = RangeHash::from_bytes(byte_range(5, 10), &bytes[5..]);
        let gap_second = RangeHash::from_bytes(byte_range(6, 10), &bytes[6..]);
        let late_first = RangeHash::from_bytes(byte_range(1, 5), &bytes[1..5]);
        let worker_pool = WorkerPool::new(NonZeroUsize::new(1));
        let verify = |checksums: &[RangeHash]| {
            verify_checksums(
                FileVerifier::new(&path, &handle, stamp),
                checksums,
                &worker_pool,
            )
        };
        assert!(verify(&[whole]).is_ok());
        assert!(verify(&[first, second]).is_ok());
        for bad in [
            &[][..],
            &[first],
            &[first, gap_second],
            &[late_first, second],
        ] {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = verify(bad);
            }))
            .is_err();
            assert!(panicked);
        }

        let empty_path = dir.path().join("empty.bin");
        std::fs::write(&empty_path, b"").unwrap();
        let (empty_handle, empty_stamp) = open_regular(&empty_path);
        assert!(
            verify_checksums(
                FileVerifier::new(&empty_path, &empty_handle, empty_stamp),
                &[],
                &worker_pool,
            )
            .is_ok()
        );
    }

    #[test]
    fn single_range_reread_uses_both_stack_and_heap_buffers() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("large.bin");
        let bytes = vec![b'x'; 20 * 1024];
        std::fs::write(&path, &bytes).unwrap();
        let (handle, stamp) = open_regular(&path);
        let checksum = RangeHash::from_bytes(byte_range(0, bytes.len() as u64), &bytes);
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        assert!(
            verify_checksums(
                FileVerifier::new(&path, &handle, stamp),
                &[checksum],
                &worker_pool,
            )
            .is_ok()
        );
    }

    #[test]
    fn matching_stamp_does_not_hide_a_same_length_rewrite() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, b"0123456789").unwrap();
        let (handle, stamp) = open_regular(&path);
        let verifier = FileVerifier::new(&path, &handle, stamp);
        let pool = WorkerPool::new(Some(NonZeroUsize::MIN));

        // Model two writes in one clock tick without relying on their timing.
        let stale = RangeHash::from_bytes(byte_range(0, 10), b"012345678X");
        verifier.confirm_stamp_unchanged().unwrap();
        let error = verifier.verify_unchanged(&[stale], &pool).unwrap_err();
        assert!(matches!(error, ChecksumError::Changed { path: p } if p == path));
    }

    #[test]
    fn stamp_and_unchanged_distinguish_touch_from_content_change() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("data.bin");
        let bytes = b"0123456789";
        std::fs::write(&path, bytes).unwrap();
        let (handle, stamp) = open_regular(&path);
        let checksums = [RangeHash::from_bytes(byte_range(0, 10), bytes)];
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let verifier = FileVerifier::new(&path, &handle, stamp);

        assert!(verifier.confirm_stamp_unchanged().is_ok());
        assert!(verifier.verify_unchanged(&checksums, &worker_pool).is_ok());

        // Touching the file changes its stamp without altering bytes: confirm_stamp_unchanged
        // rejects it while verify_unchanged accepts the matching bytes.
        let earlier = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        assert!(verifier.confirm_stamp_unchanged().unwrap_err().is_changed());
        assert!(verifier.verify_unchanged(&checksums, &worker_pool).is_ok());

        // A same-length in-place rewrite changes the bytes and fails verify_unchanged.
        std::fs::write(&path, b"9876543210").unwrap();
        assert!(
            verifier
                .verify_unchanged(&checksums, &worker_pool)
                .unwrap_err()
                .is_changed()
        );

        // A length change fails without needing checksums to mismatch.
        std::fs::write(&path, b"0123456789extra").unwrap();
        assert!(
            verifier
                .verify_unchanged(&checksums, &worker_pool)
                .unwrap_err()
                .is_changed()
        );
    }
}
