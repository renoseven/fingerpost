// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Atomic byte-level splicing write-back for a regular file: planning and streaming temporary-file
//! writing (`writer`), exclusive-locked replacement (`replace`), and end-to-end orchestration
//! ([`FileSplicer`]).

use std::fs::File;
use std::io;
use std::path::Path;

use crate::base::byte::ByteRange;
use crate::base::worker::WorkerPool;
use crate::document::checksum::{self, ChecksumError, FileVerifier, RangeHash};
use crate::fs::{FileMetadata, FileStamp, FsIdentity};

use super::replace::StagedReplacement;
use super::writer::WritePlan;
use crate::error::Error;

/// One byte-level splice in a file: replace the bytes in `range` with `replacement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSplice<'a> {
    /// The byte range of the old file taken out.
    pub range: ByteRange,
    /// The bytes written in place of `range`.
    pub replacement: &'a [u8],
}

/// The write-back of a replacement into an opened regular file, borrowing its path, OS handle,
/// open-time metadata and path-entry identity, and a [`WorkerPool`].
#[derive(Debug, Clone, Copy)]
pub struct FileSplicer<'a> {
    path: &'a Path,
    handle: &'a File,
    metadata: FileMetadata,
    entry_identity: FsIdentity,
    pool: &'a WorkerPool,
}

impl<'a> FileSplicer<'a> {
    /// The write-back into the regular file opened at `path` with OS handle `handle`, open-time
    /// `metadata`, and open-time path-entry identity `entry_identity`, using `pool` for parallel
    /// checksum verification.
    #[must_use]
    pub fn new(
        path: &'a Path,
        handle: &'a File,
        metadata: FileMetadata,
        entry_identity: FsIdentity,
        pool: &'a WorkerPool,
    ) -> Self {
        Self {
            path,
            handle,
            metadata,
            entry_identity,
            pool,
        }
    }

    /// Writes `splices` into the file atomically through a temporary file, in file order: each
    /// splice's replacement bytes take the place of its replaced range, and every other byte is
    /// the one the checksums vouch for. `checksums` cover the file in range order.
    ///
    /// Before anything is written it checks that `checksums` start at 0, abut and end at the
    /// length at open, that the splices are in order inside the file, and that the file did
    /// not change since: a changed file costs no copy. The check that counts comes before the
    /// swap, holding the file lock: the file is the one opened, at that length, every range
    /// read again hashes the same, and the path still names it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] if reading or checking the original file fails or it
    /// changed; [`Error::NotWritable`] if the file cannot be opened for writing;
    /// [`Error::CreateTemp`] if the temporary file cannot be created; or
    /// [`Error::Write`] if writing, syncing, locking, or swapping the temporary file
    /// fails. Each of them leaves the file as it was.
    ///
    /// # Panics
    ///
    /// Panics if `checksums` do not cover the file or the splices are not in order inside the
    /// file.
    pub fn commit(self, checksums: &[RangeHash], splices: &[FileSplice<'_>]) -> Result<(), Error> {
        RangeHash::assert_coverage(checksums, self.metadata.stamp().len());
        let Some(plan) = WritePlan::new(checksums, splices) else {
            panic!("the splices are out of order or past the file");
        };
        self.verify_path()?;
        FileVerifier::new(self.path, self.handle, self.metadata.stamp())
            .verify_unchanged(checksums, self.pool)?;

        let mut staged = StagedReplacement::open(self.path, self.metadata.identity())?;
        let (original, temp) = staged.files_mut();
        plan.write_to(self.path, original, temp, self.pool)?;
        let _ = staged.commit(|original, stamp| self.verify(original, stamp, checksums))?;
        Ok(())
    }

    /// Checks that `original`, whose stamp is `stamp`, still holds the bytes `checksums` were
    /// taken of and no more, and then that the path still names it: the path comes last, so
    /// that a change of it while the bytes were read is seen.
    fn verify(
        self,
        original: &File,
        stamp: FileStamp,
        checksums: &[RangeHash],
    ) -> Result<(), ChecksumError> {
        if stamp.len() != self.metadata.stamp().len() {
            return Err(ChecksumError::changed(self.path));
        }
        checksum::verify_handle_checksums(self.path, original, checksums, self.pool)?;
        self.verify_path()
    }

    /// Checks that the path entry and the file it names are still those opened.
    fn verify_path(self) -> Result<(), ChecksumError> {
        let read_error = |source| ChecksumError::Read {
            path: self.path.to_path_buf(),
            source,
        };
        let entry_identity = symlink_path_identity(self.path).map_err(read_error)?;
        if entry_identity != Some(self.entry_identity) {
            return Err(ChecksumError::changed(self.path));
        }
        // For a non-symlink path, matching `symlink_identity` already proves the path entry
        // itself is still the opened regular file (a symlink has its own distinct identity).
        if self.entry_identity == self.metadata.identity() {
            return Ok(());
        }
        let identity = path_identity(self.path).map_err(read_error)?;
        if identity == Some(self.metadata.identity()) {
            Ok(())
        } else {
            Err(ChecksumError::changed(self.path))
        }
    }
}

/// Whether `error`, met looking a path up, says that it names nothing: it is not there, or a
/// directory on the way to it is a file by now, which Windows does not tell apart.
#[must_use]
pub fn is_missing_path(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// The identity of the file `path` names now, or `None` when `path` names nothing.
fn path_identity(path: &Path) -> io::Result<Option<FsIdentity>> {
    match crate::fs::identity(path) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if is_missing_path(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The identity of the path entry `path` itself (without following a final symbolic link), or
/// `None` when `path` names nothing.
fn symlink_path_identity(path: &Path) -> io::Result<Option<FsIdentity>> {
    match crate::fs::symlink_identity(path) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) if is_missing_path(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use crate::base::byte::{ByteOffset, ByteRange};
    use crate::base::worker::WorkerPool;
    use crate::document::checksum::{ChecksumError, RangeHash};
    use crate::document::fixture::{assert_no_temporary_file, wait_for_another_stamp};
    use crate::error::Error;
    use crate::fs::{FileAccess, FileMetadata, FsIdentity};

    use super::{FileSplice, FileSplicer, path_identity};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || assert_send_sync_static::<Error>();

    fn open_regular(path: &Path) -> (File, FileMetadata, FsIdentity) {
        let handle = crate::fs::open_file(path, FileAccess::ReadOnly).unwrap();
        let metadata = crate::fs::file_metadata(&handle).unwrap();
        let identity = crate::fs::symlink_identity(path).unwrap();
        (handle, metadata, identity)
    }

    const ORIGINAL: &[u8] = b"hello world\n";

    fn byte_range(start: u64, end: u64) -> ByteRange {
        ByteRange::new(ByteOffset::new(start), ByteOffset::new(end)).unwrap()
    }

    fn checksum_of(content: &[u8], start: u64, end: u64) -> RangeHash {
        let range = byte_range(start, end);
        let s = usize::try_from(start).unwrap();
        let e = usize::try_from(end).unwrap();
        RangeHash::from_bytes(range, &content[s..e])
    }

    fn identity_of(path: &Path) -> FsIdentity {
        crate::fs::identity(path).unwrap()
    }

    /// The path names nothing below a file, so the file it named is gone from it.
    #[test]
    fn path_whose_directory_turned_into_a_file_has_no_identity() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("docs");
        let path = folder.join("notes.md");
        fs::create_dir(&folder).unwrap();
        fs::write(&path, "text\n").unwrap();
        assert!(path_identity(&path).unwrap().is_some());
        fs::rename(&folder, dir.path().join("moved")).unwrap();
        fs::write(&folder, "a file\n").unwrap();
        assert_eq!(path_identity(&path).unwrap(), None);
    }

    /// When an entry of `dir` was last created, renamed or removed.
    fn last_written(dir: &Path) -> SystemTime {
        fs::metadata(dir).unwrap().modified().unwrap()
    }

    enum RangeHashList {
        Empty,
        StartsLater,
        Gap,
        Overlap,
        EndsEarly,
    }

    fn checksum_ranges(list: &RangeHashList, len: u64) -> Vec<(u64, u64)> {
        assert!(len >= 8);
        let half = len / 2;
        match list {
            RangeHashList::Empty => Vec::new(),
            RangeHashList::StartsLater => vec![(1, len)],
            RangeHashList::Gap => vec![(0, half), (half + 1, len)],
            RangeHashList::Overlap => vec![(0, half + 1), (half, len)],
            RangeHashList::EndsEarly => vec![(0, len.checked_sub(1).unwrap())],
        }
    }

    #[track_caller]
    fn assert_commit_rejected(list: &RangeHashList) {
        assert_eq!(ORIGINAL.get(6..11), Some(b"world".as_slice()));
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("sample.txt");
        fs::write(&file_path, ORIGINAL).unwrap();
        let identity = identity_of(&file_path);
        let (handle, metadata, entry_identity) = open_regular(&file_path);
        let len = metadata.stamp().len();
        assert_eq!(len, u64::try_from(ORIGINAL.len()).unwrap());
        let checksums: Vec<_> = checksum_ranges(list, len)
            .into_iter()
            .map(|(start, end)| checksum_of(ORIGINAL, start, end))
            .collect();
        let splice = FileSplice {
            range: byte_range(6, 11),
            replacement: b"there",
        };
        let worker_pool = WorkerPool::new(std::num::NonZeroUsize::new(1));
        let written_at = last_written(dir.path());
        wait_for_another_stamp();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = FileSplicer::new(&file_path, &handle, metadata, entry_identity, &worker_pool)
                .commit(&checksums, std::slice::from_ref(&splice));
        }))
        .is_err();
        let _ = list;
        assert!(panicked);
        assert_eq!(last_written(dir.path()), written_at, "a file was created");
        assert_eq!(fs::read(&file_path).unwrap(), ORIGINAL);
        assert_eq!(identity_of(&file_path), identity);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn commit_rejects_an_empty_checksum_list() {
        assert_commit_rejected(&RangeHashList::Empty);
    }

    #[test]
    fn commit_rejects_a_checksum_that_does_not_start_at_zero() {
        assert_commit_rejected(&RangeHashList::StartsLater);
    }

    #[test]
    fn commit_rejects_checksums_that_leave_a_gap() {
        assert_commit_rejected(&RangeHashList::Gap);
    }

    #[test]
    fn commit_rejects_overlapping_checksums() {
        assert_commit_rejected(&RangeHashList::Overlap);
    }

    #[test]
    fn commit_rejects_checksums_that_end_before_the_open_length() {
        assert_commit_rejected(&RangeHashList::EndsEarly);
    }

    /// Replaces `bytes` of a file of `ORIGINAL_LINES` with `new_text`, its checksums taken over
    /// `ranges`, and checks the file written.
    #[track_caller]
    fn assert_written(ranges: &[(u64, u64)], bytes: (u64, u64), new_text: &[u8]) {
        const ORIGINAL_LINES: &[u8] = b"aaaa\nbbbb\ncccc\ndddd\n";
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("sample.txt");
        fs::write(&file_path, ORIGINAL_LINES).unwrap();
        let (handle, open_metadata, entry_identity) = open_regular(&file_path);
        let checksums: Vec<_> = ranges
            .iter()
            .map(|&(start, end)| checksum_of(ORIGINAL_LINES, start, end))
            .collect();
        let splice = FileSplice {
            range: byte_range(bytes.0, bytes.1),
            replacement: new_text,
        };
        let worker_pool = WorkerPool::new(std::num::NonZeroUsize::new(1));
        FileSplicer::new(
            &file_path,
            &handle,
            open_metadata,
            entry_identity,
            &worker_pool,
        )
        .commit(&checksums, std::slice::from_ref(&splice))
        .unwrap();
        let mut expected = ORIGINAL_LINES.to_vec();
        let start = usize::try_from(bytes.0).unwrap();
        let end = usize::try_from(bytes.1).unwrap();
        expected.splice(start..end, new_text.iter().copied());
        assert_eq!(fs::read(&file_path).unwrap(), expected);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn splices_write_the_file_across_range_layouts() {
        let one = [(0, 20)];
        let four = [(0, 5), (5, 10), (10, 15), (15, 20)];
        let uneven = [(0, 10), (10, 15), (15, 20)];
        assert_written(&one, (6, 8), b"XXXXXX");
        assert_written(&four, (6, 8), b"XXXXXX");
        assert_written(&four, (5, 9), b"");
        assert_written(&four, (7, 12), b"joined\nlines");
        assert_written(&four, (15, 19), b"last line, longer");
        assert_written(&four, (0, 0), b"first ");
        assert_written(&uneven, (10, 15), b"c\nc\nc\n");
        assert_written(&uneven, (20, 20), b"eeee\n");
    }

    #[test]
    fn empty_file_can_be_written() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("empty.txt");
        fs::write(&file_path, b"").unwrap();
        let (handle, metadata, entry_identity) = open_regular(&file_path);
        let worker_pool = WorkerPool::new(std::num::NonZeroUsize::new(1));
        FileSplicer::new(&file_path, &handle, metadata, entry_identity, &worker_pool)
            .commit(&[], &[])
            .unwrap();
        assert_eq!(fs::read(&file_path).unwrap(), b"");
        assert_no_temporary_file(dir.path());
    }

    /// The lines of [`PlannedEdit`] files.
    const FOUR_LINES: &[u8] = b"aaaa\nbbbb\ncccc\ndddd\n";

    #[test]
    fn same_length_external_rewrite_rejects_the_whole_batch() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("batch.txt");
        let initial = b"alpha\nbeta\n";
        fs::write(&path, initial).unwrap();
        let (handle, metadata, entry_identity) = open_regular(&path);
        let checksums = [checksum_of(initial, 0, 11)];
        let splices = [
            FileSplice {
                range: byte_range(0, 5),
                replacement: b"ALPHA",
            },
            FileSplice {
                range: byte_range(6, 10),
                replacement: b"BETA",
            },
        ];

        // Same file and length, but different bytes after planning and before commit.
        let external = b"alpha\nzeta\n";
        fs::write(&path, external).unwrap();
        assert_eq!(identity_of(&path), metadata.identity());
        let workers = WorkerPool::new(std::num::NonZeroUsize::new(1));
        let error = FileSplicer::new(&path, &handle, metadata, entry_identity, &workers)
            .commit(&checksums, &splices)
            .unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Checksum(ChecksumError::Changed { path: p }) if p == &path
            ),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), external);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn short_copy_is_changed() {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("sample.txt");
        fs::write(&file_path, ORIGINAL).unwrap();
        let (handle, metadata, entry_identity) = open_regular(&file_path);
        let len = metadata.stamp().len();
        let checksums = vec![checksum_of(ORIGINAL, 0, len)];
        let splice = FileSplice {
            range: byte_range(6, 11),
            replacement: b"there",
        };
        let truncated = File::options().write(true).open(&file_path).unwrap();
        truncated.set_len(0).unwrap();
        drop(truncated);
        let worker_pool = WorkerPool::new(std::num::NonZeroUsize::new(1));
        let error = FileSplicer::new(&file_path, &handle, metadata, entry_identity, &worker_pool)
            .commit(&checksums, std::slice::from_ref(&splice))
            .unwrap_err();
        assert!(
            matches!(
                &error,
                Error::Checksum(ChecksumError::Changed { path }) if path == &file_path
            ),
            "expected ChecksumError::Changed for {file_path:?}, got {error:?}"
        );
        assert_eq!(fs::read(&file_path).unwrap(), b"");
        assert_no_temporary_file(dir.path());
    }

    /// `/proc/self/fd/N` of a deleted file opens, but the link reads as a path that is gone.
    #[cfg(target_os = "linux")]
    #[test]
    fn unresolvable_link_is_not_writable() {
        use std::io::ErrorKind;
        use std::os::fd::AsRawFd;

        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("sample.txt");
        fs::write(&file_path, ORIGINAL).unwrap();
        let kept = File::open(&file_path).unwrap();
        let link = PathBuf::from(format!("/proc/self/fd/{}", kept.as_raw_fd()));
        fs::remove_file(&file_path).unwrap();
        let (handle, metadata, entry_identity) = open_regular(&link);
        let len = metadata.stamp().len();
        let checksums = vec![checksum_of(ORIGINAL, 0, len)];
        let splice = FileSplice {
            range: byte_range(6, 11),
            replacement: b"there",
        };
        let worker_pool = WorkerPool::new(std::num::NonZeroUsize::new(1));
        let error = FileSplicer::new(&link, &handle, metadata, entry_identity, &worker_pool)
            .commit(&checksums, std::slice::from_ref(&splice))
            .unwrap_err();
        assert!(
            matches!(
                &error,
                Error::NotWritable { path, source }
                    if path == &link && source.kind() == ErrorKind::NotFound
            ),
            "expected Error::NotWritable for {link:?}, got {error:?}"
        );
        assert_eq!(
            error.to_string(),
            format!("cannot open file '{}' for writing", link.display())
        );
        assert_no_temporary_file(dir.path());
    }

    /// A file of `FOUR_LINES` opened by `path` and checksummed in the ranges `(0, 10)` and
    /// `(10, 20)`, with the edit of its last line planned.
    struct PlannedEdit {
        dir: TempDir,
        path: PathBuf,
        handle: File,
        metadata: FileMetadata,
        entry_identity: FsIdentity,
        checksums: Vec<RangeHash>,
        splice: FileSplice<'static>,
    }

    /// `FOUR_LINES` with the edit of [`PlannedEdit`].
    const EDITED_LINES: &[u8] = b"aaaa\nbbbb\ncccc\nDDDDD\n";

    impl PlannedEdit {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("sample.txt");
            fs::write(&path, FOUR_LINES).unwrap();
            Self::of_file_at(dir, path)
        }

        fn of_file_at(dir: TempDir, path: PathBuf) -> Self {
            wait_for_another_stamp();
            let (handle, metadata, entry_identity) = open_regular(&path);
            let checksums = [(0, 10), (10, 20)]
                .map(|(start, end)| checksum_of(FOUR_LINES, start, end))
                .to_vec();
            let splice = FileSplice {
                range: byte_range(15, 19),
                replacement: b"DDDDD",
            };
            Self {
                dir,
                path,
                handle,
                metadata,
                entry_identity,
                checksums,
                splice,
            }
        }

        fn commit(&self) -> Result<(), Error> {
            let splices = std::slice::from_ref(&self.splice);
            let workers = WorkerPool::new(std::num::NonZeroUsize::new(1));
            FileSplicer::new(
                &self.path,
                &self.handle,
                self.metadata,
                self.entry_identity,
                &workers,
            )
            .commit(&self.checksums, splices)
        }

        #[track_caller]
        fn assert_changed(&self, result: Result<(), Error>) {
            let error = result.unwrap_err();
            assert!(
                matches!(
                    &error,
                    Error::Checksum(ChecksumError::Changed { path })
                        if path == &self.path
                ),
                "{error:?}"
            );
            assert_no_temporary_file(self.dir.path());
        }
    }

    fn overwrite(path: &Path, bytes: &[u8]) {
        let mut file = File::options().write(true).open(path).unwrap();
        file.write_all(bytes).unwrap();
    }

    fn touch(path: &Path) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
    }

    /// A touch changes the stamp of the file and none of its bytes.
    #[test]
    fn touch_before_the_commit_does_not_refuse_it() {
        let edit = PlannedEdit::new();
        touch(&edit.path);
        edit.commit().unwrap();
        assert_eq!(fs::read(&edit.path).unwrap(), EDITED_LINES);
        assert_no_temporary_file(edit.dir.path());
    }

    /// A file changed since it was read is refused before a temporary file is made, leaving what
    /// the external writer wrote untouched.
    #[test]
    fn file_changed_before_the_commit_costs_no_copy() {
        type Change = fn(&Path);
        let changes: &[(Change, Option<&[u8]>)] = &[
            (
                |path| {
                    let mut file = File::options().append(true).open(path).unwrap();
                    file.write_all(b"more\n").unwrap();
                },
                Some(b"aaaa\nbbbb\ncccc\ndddd\nmore\n"),
            ),
            (|path| fs::write(path, b"aaaa\n").unwrap(), Some(b"aaaa\n")),
            (
                |path| overwrite(path, b"AAAA"),
                Some(b"AAAA\nbbbb\ncccc\ndddd\n"),
            ),
            (
                |path| {
                    let other = path.with_file_name("other.txt");
                    fs::write(&other, FOUR_LINES).unwrap();
                    fs::rename(&other, path).unwrap();
                },
                Some(FOUR_LINES),
            ),
            #[cfg(unix)]
            (|path| fs::remove_file(path).unwrap(), None),
            #[cfg(unix)]
            (
                |path| {
                    let moved = path.with_file_name("moved.txt");
                    fs::rename(path, &moved).unwrap();
                    std::os::unix::fs::symlink(&moved, path).unwrap();
                },
                Some(FOUR_LINES),
            ),
        ];
        for &(change, left) in changes {
            let edit = PlannedEdit::new();
            change(&edit.path);
            let written_at = last_written(edit.dir.path());
            wait_for_another_stamp();
            let result = edit.commit();
            assert_eq!(
                last_written(edit.dir.path()),
                written_at,
                "a file was created"
            );
            assert_eq!(fs::read(&edit.path).ok().as_deref(), left);
            edit.assert_changed(result);
        }
    }

    #[cfg(unix)]
    #[test]
    fn link_retargeted_before_the_commit_writes_neither_file() {
        let dir = TempDir::new().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        let link = dir.path().join("link.txt");
        fs::write(&first, FOUR_LINES).unwrap();
        fs::write(&second, FOUR_LINES).unwrap();
        std::os::unix::fs::symlink(&first, &link).unwrap();
        let edit = PlannedEdit::of_file_at(dir, link.clone());
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&second, &link).unwrap();
        edit.assert_changed(edit.commit());
        assert_eq!(fs::read(&first).unwrap(), FOUR_LINES);
        assert_eq!(fs::read(&second).unwrap(), FOUR_LINES);
        assert_eq!(fs::read_link(&edit.path).unwrap(), second);
    }

    #[test]
    fn splices_out_of_order_or_past_the_end_are_refused_before_the_copy() {
        let edit = PlannedEdit::new();
        let written_at = last_written(edit.dir.path());
        wait_for_another_stamp();
        let workers = WorkerPool::new(std::num::NonZeroUsize::new(1));
        let twice = [edit.splice, edit.splice];
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = FileSplicer::new(
                &edit.path,
                &edit.handle,
                edit.metadata,
                edit.entry_identity,
                &workers,
            )
            .commit(&edit.checksums, &twice);
        }))
        .is_err();
        assert_eq!(
            last_written(edit.dir.path()),
            written_at,
            "a file was created"
        );
        assert!(panicked);
        assert_no_temporary_file(edit.dir.path());
        assert_eq!(fs::read(&edit.path).unwrap(), FOUR_LINES);
    }

    #[test]
    fn path_turned_into_a_directory_is_changed() {
        let edit = PlannedEdit::new();
        let moved = edit.dir.path().join("moved.txt");
        fs::rename(&edit.path, &moved).unwrap();
        fs::create_dir(&edit.path).unwrap();
        edit.assert_changed(edit.commit());
        assert_eq!(fs::read(&moved).unwrap(), FOUR_LINES);
        assert_eq!(fs::read_dir(&edit.path).unwrap().count(), 0);
    }
}
