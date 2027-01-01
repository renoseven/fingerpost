// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Planning and streaming temporary-file assembly for a byte-level file splice: partitioning the
//! old file's checked ranges into copy and rewrite steps, writing the new file into a temporary
//! file, and verifying every old byte written against its checksum.

use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::iter::Peekable;
use std::ops::Range;
use std::path::Path;
use std::slice;

use crate::base::byte::{ByteOffset, ByteRange};
use crate::base::hash::Hasher128;
use crate::base::worker::WorkerPool;
use crate::document::checksum::{self, ChecksumError, RangeHash};

use super::file_splicer::FileSplice;
use crate::error::Error;

/// The most bytes of a rewritten range held at once, read or waiting to be written.
const REWRITE_BUFFER_LEN: usize = 64 * 1024;

/// Ordered sequence of copy and rewrite steps that construct the new file, decided in memory
/// before anything is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritePlan<'a> {
    steps: Vec<WriteStep<'a>>,
}

impl<'a> WritePlan<'a> {
    /// Plans the file covered by `checksums` (from 0 without a gap) with `splices` applied.
    /// Splices that share an old range are grouped into one rewrite step; those touching adjacent
    /// ranges stay separate. Returns `None` when the splices are out of order, overlap, or go past
    /// the end of the file.
    #[must_use]
    pub fn new(checksums: &'a [RangeHash], splices: &'a [FileSplice<'a>]) -> Option<Self> {
        let file_end = checksums
            .last()
            .map_or(ByteOffset::new(0), |last| last.range().end());
        let are_ordered =
            splices.is_sorted_by(|before, after| before.range.end() <= after.range.start());
        let are_inside = splices
            .last()
            .is_none_or(|last| last.range.end() <= file_end);
        if !are_ordered || !are_inside {
            return None;
        }
        let mut steps = Vec::new();
        let mut rest = splices;
        let mut next_old = 0;
        while let Some(first) = rest.first() {
            let mut touched = touched_ranges(checksums, first.range);
            let mut count = 1;
            while let Some(next) = rest.get(count) {
                let next_touched = touched_ranges(checksums, next.range);
                if next_touched.start >= touched.end {
                    break;
                }
                touched.end = next_touched.end;
                count += 1;
            }
            let unchanged = checksums.get(next_old..touched.start)?;
            if !unchanged.is_empty() {
                steps.push(WriteStep::Copy(unchanged));
            }
            let (region_splices, after) = rest.split_at_checked(count)?;
            steps.push(WriteStep::Rewrite {
                checksums: checksums.get(touched.clone())?,
                splices: region_splices,
            });
            next_old = touched.end;
            rest = after;
        }
        let trailing = checksums.get(next_old..)?;
        if !trailing.is_empty() {
            steps.push(WriteStep::Copy(trailing));
        }
        Some(Self { steps })
    }

    /// Streams this plan from `source` (the handle of `file`) into the empty `temp` file while no
    /// lock is held, verifying every old byte written against its checksum: rewritten ranges as
    /// they are read, copied ranges by reading back from `temp` on `worker_pool`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] if reading the original fails, it ends early, or a range
    /// does not hash as expected, and [`Error::Write`] if `temp` cannot be written or
    /// read back.
    pub fn write_to(
        &self,
        path: &Path,
        source: &File,
        temp: &mut File,
        worker_pool: &WorkerPool,
    ) -> Result<(), Error> {
        let mut read_buffer = Vec::new();
        let mut progress = WriteProgress::new();

        for step in &self.steps {
            match *step {
                WriteStep::Copy(checksums) => {
                    copy_checked_ranges(path, source, temp, checksums)?;
                    progress.record_copied(checksums);
                }
                WriteStep::Rewrite { checksums, splices } => {
                    let len =
                        rewrite_region(path, source, temp, &mut read_buffer, checksums, splices)?;
                    progress.record_rewritten(len);
                }
            }
        }

        if !progress.copied.is_empty() {
            checksum::verify_handle_checksums(path, temp, &progress.copied, worker_pool).map_err(
                |error| match error {
                    ChecksumError::Read { path, source } => Error::Write { path, source },
                    ChecksumError::Changed { path } => {
                        Error::Checksum(ChecksumError::Changed { path })
                    }
                },
            )?;
        }

        Ok(())
    }
}

/// One step of a [`WritePlan`], in file order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteStep<'a> {
    /// Unchanged old ranges copied verbatim into the new file.
    Copy(&'a [RangeHash]),
    /// Adjacent old ranges rewritten by one or more splices.
    Rewrite {
        /// The adjacent old ranges touched by `splices` (empty only when inserting into an empty
        /// file).
        checksums: &'a [RangeHash],
        /// The splices within these ranges, in file order.
        splices: &'a [FileSplice<'a>],
    },
}

/// Indexes of the old ranges `bytes` touch: from the one holding its start (or the last when it
/// starts at EOF) through the last starting before its end; at least one unless the file is empty.
fn touched_ranges(checksums: &[RangeHash], bytes: ByteRange) -> Range<usize> {
    let first = checksums
        .partition_point(|checked| checked.range().end() <= bytes.start())
        .min(checksums.len().saturating_sub(1));
    let after = checksums
        .partition_point(|checked| checked.range().start() < bytes.end())
        .max(first + 1)
        .min(checksums.len());
    first..after
}

/// Tracks offsets and copied checksums accumulated while writing the temporary file.
struct WriteProgress {
    bytes_written: u64,
    copied: Vec<RangeHash>,
}

impl WriteProgress {
    fn new() -> Self {
        Self {
            bytes_written: 0,
            copied: Vec::new(),
        }
    }

    fn record_copied(&mut self, checksums: &[RangeHash]) {
        self.copied.reserve(checksums.len());
        for checked in checksums {
            let Some(moved) = checked.moved_to(ByteOffset::new(self.bytes_written)) else {
                panic!("a copied range ends past the last offset");
            };
            self.bytes_written = moved.range().end().as_u64();
            self.copied.push(moved);
        }
    }

    fn record_rewritten(&mut self, len: u64) {
        let start = ByteOffset::new(self.bytes_written);
        let Some(end) = start.checked_add(len) else {
            panic!("a rewritten range ends past the last offset");
        };
        self.bytes_written = end.as_u64();
    }
}

/// Copies the contiguous span of `checksums` from `source` onto `temp` without buffering here.
fn copy_checked_ranges(
    path: &Path,
    source: &File,
    temp: &File,
    checksums: &[RangeHash],
) -> Result<(), Error> {
    let (Some(first), Some(last)) = (checksums.first(), checksums.last()) else {
        return Ok(());
    };
    let start = first.range().start();
    let Some(len) = last.range().end().offset_from(start) else {
        panic!("copied ranges end before they start");
    };
    copy_range(source, temp, start.as_u64(), len as u64).map_err(|source| {
        if source.kind() == io::ErrorKind::UnexpectedEof {
            ChecksumError::changed(path).into()
        } else {
            Error::Write {
                path: path.to_path_buf(),
                source,
            }
        }
    })
}

/// Streams `old_checksums` in 64 KiB blocks, verifying each old checksum while writing kept bytes
/// interleaved with `splices` into `temp`.
fn rewrite_region(
    path: &Path,
    source: &File,
    temp: &mut File,
    read_buffer: &mut Vec<u8>,
    old_checksums: &[RangeHash],
    splices: &[FileSplice<'_>],
) -> Result<u64, Error> {
    let mut region = RegionWriter::new(temp, splices);
    for &expected in old_checksums {
        let range_end = expected.range().end();
        let mut start = expected.range().start();
        let mut hasher = Hasher128::new();
        while start < range_end {
            let Some(rest) = range_end.offset_from(start) else {
                panic!("a rewritten range ends before the bytes read");
            };
            let len = rest.min(REWRITE_BUFFER_LEN);
            if read_buffer.len() < len {
                read_buffer.resize(len, 0);
            }
            let block = read_buffer.get_mut(..len).unwrap_or_default();
            crate::fs::read_exact_at(source, block, start.as_u64())
                .map_err(|source| ChecksumError::from_io(path, source))?;
            hasher.update(block);
            let Some(end) = start.checked_add_usize(len) else {
                panic!("a rewritten block ends past the last offset");
            };
            region
                .apply_old_block(start, block)
                .map_err(|source| Error::Write {
                    path: path.to_path_buf(),
                    source,
                })?;
            start = end;
        }
        if hasher.finish() != expected.hash() {
            return Err(ChecksumError::changed(path).into());
        }
    }
    region.finish().map_err(|source| Error::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Streams one rewritten region into the temporary file, interleaving kept bytes from sequential
/// old-file blocks with splice replacements.
struct RegionWriter<'a> {
    writer: BufWriter<&'a mut File>,
    splices: Peekable<slice::Iter<'a, FileSplice<'a>>>,
    /// Old-file byte offset up to which bytes have already been emitted or replaced.
    consumed: ByteOffset,
    bytes_written: u64,
}

impl<'a> RegionWriter<'a> {
    fn new(temp: &'a mut File, splices: &'a [FileSplice<'a>]) -> Self {
        // One splice cuts the region into few stretches, which are written as they are.
        let capacity = if splices.len() > 1 {
            REWRITE_BUFFER_LEN
        } else {
            0
        };
        Self {
            writer: BufWriter::with_capacity(capacity, temp),
            splices: splices.iter().peekable(),
            consumed: ByteOffset::ZERO,
            bytes_written: 0,
        }
    }

    fn apply_old_block(&mut self, block_start: ByteOffset, block: &[u8]) -> io::Result<()> {
        let block_end = block_start
            .checked_add_usize(block.len())
            .ok_or_else(|| io::Error::other("a rewritten block ends past the last offset"))?;
        self.consumed = self.consumed.max(block_start);
        while let Some(splice) = self
            .splices
            .next_if(|splice| splice.range.start() < block_end)
        {
            if let Some(kept) = ByteRange::new(self.consumed, splice.range.start()) {
                self.write_kept(block, block_start, kept)?;
            }
            self.write(splice.replacement)?;
            self.consumed = splice.range.end();
        }
        if let Some(kept) = ByteRange::new(self.consumed, block_end) {
            self.write_kept(block, block_start, kept)?;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<u64> {
        while let Some(splice) = self.splices.next() {
            self.write(splice.replacement)?;
        }
        self.writer.flush()?;
        Ok(self.bytes_written)
    }

    fn write_kept(
        &mut self,
        block: &[u8],
        block_start: ByteOffset,
        kept: ByteRange,
    ) -> io::Result<()> {
        if kept.len() == 0 {
            return Ok(());
        }
        let bytes = kept
            .start()
            .offset_from(block_start)
            .zip(kept.end().offset_from(block_start))
            .and_then(|(from, to)| block.get(from..to))
            .unwrap_or_default();
        self.write(bytes)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let added = u64::try_from(bytes.len())
            .map_err(|_| io::Error::other("a written stretch is longer than a file"))?;
        self.bytes_written = self
            .bytes_written
            .checked_add(added)
            .ok_or_else(|| io::Error::other("the written file is longer than a file"))?;
        self.writer.write_all(bytes)
    }
}

/// Copies exactly `len` bytes of `source`, starting at `offset`, onto `dest` at its current
/// position.
///
/// Uses [`io::copy`], which on Linux delegates to `copy_file_range` (sharing extents on
/// copy-on-write file systems) and on other platforms uses a stack-buffered copy loop. This
/// moves the file position of `source`; readers that only read by position are not affected.
fn copy_range(source: &File, dest: &File, offset: u64, len: u64) -> io::Result<()> {
    if len == 0 {
        return Ok(());
    }
    let mut source_file = source;
    source_file.seek(SeekFrom::Start(offset))?;
    let mut sink = dest;
    let copied = io::copy(&mut source_file.take(len), &mut sink)?;
    if copied < len {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::{self, Read, Write};
    use std::num::NonZeroUsize;

    use proptest::prelude::*;
    use tempfile::TempDir;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::checksum::{ChecksumError, RangeHash};
    use crate::document::splice::FileSplice;
    use crate::error::Error;

    use super::{WritePlan, WriteStep};

    fn byte_range(start: usize, end: usize) -> ByteRange {
        let offset = |index| ByteOffset::new(u64::try_from(index).unwrap());
        ByteRange::new(offset(start), offset(end)).unwrap()
    }

    fn indexes(bytes: ByteRange) -> std::ops::Range<usize> {
        let index = |offset: ByteOffset| usize::try_from(offset.as_u64()).unwrap();
        index(bytes.start())..index(bytes.end())
    }

    fn splice(start: usize, end: usize, new: &[u8]) -> FileSplice<'_> {
        FileSplice {
            range: byte_range(start, end),
            replacement: new,
        }
    }

    /// The checked ranges of `content` that end at each of `ends` and at its end.
    fn checksums(content: &[u8], ends: &[usize]) -> Vec<RangeHash> {
        let mut start = 0;
        ends.iter()
            .chain([&content.len()])
            .map(|&end| {
                let range = byte_range(start, end);
                start = end;
                RangeHash::from_bytes(range, &content[indexes(range)])
            })
            .collect()
    }

    /// Rewritten regions as `(first_old_index, end_old_index, splice_count)` after verifying that
    /// the plan's copy and rewrite steps partition `checksums` completely in order.
    fn regions(
        splices: &[(usize, usize)],
        checksums: &[RangeHash],
    ) -> Option<Vec<(usize, usize, usize)>> {
        let splices: Vec<FileSplice<'_>> = splices
            .iter()
            .map(|&(start, end)| splice(start, end, b"new\n"))
            .collect();
        let plan = WritePlan::new(checksums, &splices)?;
        let mut index = 0;
        let mut regions = Vec::new();
        for step in &plan.steps {
            match *step {
                WriteStep::Copy(unchanged) => {
                    assert_ne!(unchanged, []);
                    assert_eq!(unchanged, &checksums[index..index + unchanged.len()]);
                    index += unchanged.len();
                }
                WriteStep::Rewrite {
                    checksums: touched,
                    splices: region_splices,
                } => {
                    let first = index;
                    let end = first + touched.len();
                    assert_eq!(touched, &checksums[first..end]);
                    index = end;
                    regions.push((first, end, region_splices.len()));
                }
            }
        }
        assert_eq!(index, checksums.len());
        Some(regions)
    }

    #[test]
    fn splices_are_in_one_region_only_when_they_share_an_old_range() {
        let four = checksums(b"aaaa\nbbbb\ncccc\ndddd\n", &[5, 10, 15]);
        let of = |splices: &[(usize, usize)]| regions(splices, &four);
        assert_eq!(of(&[]), Some(vec![]));
        assert_eq!(of(&[(5, 10)]), Some(vec![(1, 2, 1)]));
        assert_eq!(of(&[(5, 10), (10, 15)]), Some(vec![(1, 2, 1), (2, 3, 1)]));
        assert_eq!(of(&[(5, 12), (13, 15)]), Some(vec![(1, 3, 2)]));
        assert_eq!(of(&[(4, 11), (12, 20)]), Some(vec![(0, 4, 2)]));
        assert_eq!(of(&[(0, 0), (20, 20)]), Some(vec![(0, 1, 1), (3, 4, 1)]));
        assert_eq!(of(&[(16, 17), (20, 20)]), Some(vec![(3, 4, 2)]));
        assert_eq!(regions(&[(0, 0)], &[]), Some(vec![(0, 0, 1)]));
    }

    #[test]
    fn splices_that_cannot_be_in_the_file_have_no_plan() {
        let two = checksums(b"aaaa\nbbbb\n", &[5]);
        for splices in [&[(5, 6), (0, 1)][..], &[(0, 3), (2, 4)], &[(8, 11)]] {
            assert_eq!(regions(splices, &two), None, "{splices:?}");
        }
        assert_eq!(regions(&[(0, 1)], &[]), None);
    }

    /// `content` with `splices` in it, put together in memory in one go.
    fn spliced(content: &[u8], splices: &[FileSplice<'_>]) -> Vec<u8> {
        let mut new = content.to_vec();
        for splice in splices.iter().rev() {
            new.splice(indexes(splice.range), splice.replacement.iter().copied());
        }
        new
    }

    /// The file `WritePlan::write_to` writes for `splices` in `content`.
    fn write(content: &[u8], checksums: &[RangeHash], splices: &[FileSplice<'_>]) -> Vec<u8> {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sample.txt");
        fs::write(&path, content).unwrap();
        let original = File::open(&path).unwrap();
        let temp_path = dir.path().join("temp.txt");
        let mut temp = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .unwrap();
        let plan = WritePlan::new(checksums, splices).unwrap();
        let workers = WorkerPool::new(NonZeroUsize::new(1));
        plan.write_to(&path, &original, &mut temp, &workers)
            .unwrap();
        let mut bytes = Vec::new();
        File::open(&temp_path)
            .unwrap()
            .read_to_end(&mut bytes)
            .unwrap();
        bytes
    }

    /// Many small splices in one range produce the spliced bytes.
    #[test]
    fn range_with_many_splices_writes_the_spliced_bytes() {
        let content = "0123456789\n".repeat(10_000).into_bytes();
        let splices: Vec<FileSplice<'_>> = (0..10_000)
            .map(|line| splice(line * 11, line * 11 + 3, b"new"))
            .collect();
        let checksums = checksums(&content, &[]);
        let bytes = write(&content, &checksums, &splices);
        assert_eq!(bytes, spliced(&content, &splices));
    }

    fn letters(len: usize) -> Vec<u8> {
        (b'a'..=b'z').cycle().take(len).collect()
    }

    /// An old file as its length, where its ranges end, and its splices: where each starts and
    /// ends and how long its replacement is.
    type Case = (usize, Vec<usize>, Vec<(usize, usize, usize)>);

    fn case() -> impl Strategy<Value = Case> {
        prop_oneof![0..40_usize, 60_000..140_000_usize].prop_flat_map(|len| {
            let ends = prop::collection::vec(0..=len, 0..5).prop_map(|mut ends| {
                ends.sort_unstable();
                ends
            });
            let splices =
                prop::collection::vec((0..=len, 0..=len, 0..9_usize), 0..6).prop_map(|places| {
                    let mut offsets: Vec<usize> = places
                        .iter()
                        .flat_map(|&(first, second, _)| [first, second])
                        .collect();
                    offsets.sort_unstable();
                    offsets
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(places)
                        .map(|(&[start, end], (_, _, new_len))| (start, end, new_len))
                        .collect()
                });
            (Just(len), ends, splices)
        })
    }

    proptest! {
        /// Written range by range, the file is the one put together in memory in one go, and
        /// its checksums are those of its bytes.
        #[test]
        fn file_written_in_ranges_is_the_one_spliced_in_memory(
            (len, ends, places) in case()
        ) {
            let content = letters(len);
            let checksums = checksums(&content, &ends);
            let splices: Vec<FileSplice<'_>> = places
                .iter()
                .map(|&(start, end, new_len)| splice(start, end, &b"NEW TEXT!"[..new_len]))
                .collect();
            let expected = spliced(&content, &splices);
            let bytes = write(&content, &checksums, &splices);
            prop_assert_eq!(bytes, expected);
        }
    }

    /// The range is only copied, so neither side goes through a buffer here. An I/O error in the
    /// copy step is `Error::Write`, and a shortened source file is `ChecksumError::Changed`.
    #[test]
    fn failed_copy_is_a_write_error_or_changed_when_short() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("sample.txt");
        let content = b"alpha\nbeta\n";
        fs::write(&path, content).unwrap();
        let temp_path = dir.path().join("temp.txt");
        fs::write(&temp_path, b"").unwrap();
        let checksums = checksums(content, &[]);
        let plan = WritePlan::new(&checksums, &[]).unwrap();
        let write = |original: &File, temp: &mut File| {
            plan.write_to(
                &path,
                original,
                temp,
                &WorkerPool::new(NonZeroUsize::new(1)),
            )
            .unwrap_err()
        };
        let readable = |path| File::open(path).unwrap();
        let error = write(&readable(&path), &mut readable(&temp_path));
        assert!(
            matches!(
                &error,
                Error::Write { path: shown, .. } if *shown == path
            ),
            "{error:?}"
        );
        fs::write(&path, b"short").unwrap();
        let writable = |path| File::options().read(true).write(true).open(path).unwrap();
        let error = write(&readable(&path), &mut writable(&temp_path));
        assert!(
            matches!(
                &error,
                Error::Checksum(ChecksumError::Changed { path: shown }) if *shown == path
            ),
            "{error:?}"
        );
    }

    #[test]
    fn copy_range_appends_each_range_onto_dest() {
        const LONG_LEN: usize = 2 * 64 * 1024 + 17;

        let dir = TempDir::new().unwrap();
        let bytes: Vec<u8> = (0..=250_u8).cycle().take(LONG_LEN).collect();
        let from_path = dir.path().join("from.bin");
        let to_path = dir.path().join("to.bin");
        fs::write(&from_path, &bytes).unwrap();
        fs::write(&to_path, b"").unwrap();
        let from = File::options()
            .read(true)
            .write(true)
            .open(&from_path)
            .unwrap();
        let mut to = File::options()
            .read(true)
            .write(true)
            .open(&to_path)
            .unwrap();
        let mut expected = Vec::new();
        for (from_offset, len) in [(5, LONG_LEN - 5), (0, 0), (3, 7), (LONG_LEN, 0)] {
            to.write_all(b"|").unwrap();
            super::copy_range(
                &from,
                &to,
                u64::try_from(from_offset).unwrap(),
                u64::try_from(len).unwrap(),
            )
            .unwrap();
            expected.push(b'|');
            expected.extend_from_slice(&bytes[from_offset..from_offset + len]);
        }
        assert_eq!(fs::read(&to_path).unwrap(), expected);
    }

    #[test]
    fn copy_range_past_the_end_is_unexpected_eof() {
        let dir = TempDir::new().unwrap();
        let from_path = dir.path().join("from.txt");
        let to_path = dir.path().join("to.txt");
        fs::write(&from_path, b"hello\n").unwrap();
        fs::write(&to_path, b"").unwrap();
        let from = File::open(&from_path).unwrap();
        let to = File::options()
            .read(true)
            .write(true)
            .open(&to_path)
            .unwrap();
        for (from_offset, len) in [(0, 7), (6, 1), (60, 1)] {
            let error = super::copy_range(&from, &to, from_offset, len).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::UnexpectedEof,
                "at {from_offset}"
            );
        }
    }

    /// A handle without the access a side needs fails the copy.
    #[test]
    fn copy_range_with_wrong_access_fails() {
        const LONG_LEN: usize = 2 * 64 * 1024 + 17;

        let dir = TempDir::new().unwrap();
        let bytes: Vec<u8> = (0..=250_u8).cycle().take(LONG_LEN).collect();
        let from_path = dir.path().join("from.bin");
        let to_path = dir.path().join("to.bin");
        fs::write(&from_path, &bytes).unwrap();
        fs::write(&to_path, b"").unwrap();
        let from = File::open(&from_path).unwrap();
        let to = File::options()
            .read(true)
            .write(true)
            .open(&to_path)
            .unwrap();
        let unreadable = File::options().write(true).open(&from_path).unwrap();
        let unwritable = File::options().read(true).open(&to_path).unwrap();
        let len = u64::try_from(LONG_LEN).unwrap();
        for from_offset in [0, 5] {
            assert!(super::copy_range(&unreadable, &to, from_offset, len - from_offset).is_err());
            assert!(super::copy_range(&from, &unwritable, from_offset, len - from_offset).is_err());
        }
    }

    /// `/dev/full` answers every write with a full disk.
    #[cfg(target_os = "linux")]
    #[test]
    fn copy_range_to_full_disk_is_storage_full() {
        const LONG_LEN: usize = 2 * 64 * 1024 + 17;

        let dir = TempDir::new().unwrap();
        let bytes: Vec<u8> = (0..=250_u8).cycle().take(LONG_LEN).collect();
        let from_path = dir.path().join("from.bin");
        fs::write(&from_path, &bytes).unwrap();
        let from = File::open(&from_path).unwrap();
        let full = File::options().write(true).open("/dev/full").unwrap();
        let len = u64::try_from(LONG_LEN).unwrap();
        let error = super::copy_range(&from, &full, 0, len).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull, "{error:?}");
    }
}
