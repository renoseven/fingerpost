// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Thin OS-specific file primitives on [`std::fs::File`] and [`Path`]: opening existing
//! files, creating new files, reading file identities and regular-file metadata,
//! positional reads, exclusive file locks that do not block Windows readers, and Unix
//! permission/owner copying.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

use super::metadata::{FileMetadata, FileStamp, FsIdentity};

#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
use windows as imp;

/// Marker payload carried inside an [`io::Error`] when an open handle is not a regular file.
#[derive(Debug, thiserror::Error)]
#[error("not a regular file")]
struct NotRegularFileError;

/// Access requested when opening an existing path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileAccess {
    /// Open read-only.
    ReadOnly,
    /// Open read-write, without creating or truncating.
    ReadWrite,
}

impl FileAccess {
    /// Sets the access mode without creating or truncating the file.
    #[must_use]
    fn open_options(self) -> OpenOptions {
        let mut options = OpenOptions::new();
        options.read(true).write(self == Self::ReadWrite);
        options
    }
}

/// Opens an existing file without creating or truncating it.
///
/// A read-only open can also return a directory handle. Use [`file_metadata`]
/// to require a regular file. On Unix, opening a FIFO never waits for a peer.
///
/// # Errors
///
/// Returns the OS error if `path` cannot be opened with the requested access.
pub fn open_file<P: AsRef<Path>>(path: P, access: FileAccess) -> io::Result<File> {
    imp::open_file(path.as_ref(), access)
}

/// Atomically creates a new read-write file without overwriting an existing entry.
/// On Unix the requested mode is `0o600`, subject to the process umask.
///
/// # Errors
///
/// Returns the OS error if `path` already exists or creation otherwise fails.
pub fn create_file<P: AsRef<Path>>(path: P) -> io::Result<File> {
    imp::create_file(path.as_ref())
}

/// Returns the identity of the object `path` resolves to, following symbolic links.
/// Unlike [`file_metadata`], this does not require a regular file.
///
/// # Errors
///
/// Returns the OS error if the target cannot be resolved or inspected.
pub fn identity<P: AsRef<Path>>(path: P) -> io::Result<FsIdentity> {
    imp::identity(path.as_ref())
}

/// Returns the identity of the directory entry a rename would replace.
/// If the final component is a symbolic link, this identifies the link itself
/// rather than its target. See [`identity`] to follow the link.
///
/// # Errors
///
/// Returns the OS error if the entry cannot be located or inspected.
pub fn symlink_identity<P: AsRef<Path>>(path: P) -> io::Result<FsIdentity> {
    imp::symlink_identity(path.as_ref())
}

/// Returns the identity and change stamp of the open file, even if its path
/// now names a different object.
///
/// # Errors
///
/// Returns [`io::ErrorKind::InvalidInput`] for a non-regular file, or the OS
/// error if the file type or metadata cannot be read.
pub fn file_metadata(file: &File) -> io::Result<FileMetadata> {
    imp::file_metadata(file)
}

/// Returns `true` only when [`file_metadata`] rejected a non-regular file.
/// Other [`io::ErrorKind::InvalidInput`] errors do not match.
#[must_use]
pub fn is_not_regular_file_error(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<NotRegularFileError>)
}

/// Fills `buf` starting at byte `offset`, regardless of the current file position.
/// On Windows this also moves the file position.
///
/// # Errors
///
/// Returns [`io::ErrorKind::UnexpectedEof`] if the file ends before `buf` is
/// full. Other read errors propagate unchanged.
pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    imp::read_exact_at(file, buf, offset)
}

/// Waits for an exclusive lock on `file`.
///
/// Unix locks are advisory. Windows locks a single byte far beyond EOF
/// so the lock does not block reads of the file contents.
///
/// # Errors
///
/// Returns the OS error of acquiring the lock.
pub fn lock(file: &File) -> io::Result<()> {
    imp::lock(file)
}

/// Releases the exclusive lock acquired by [`lock`] on `file`.
///
/// # Errors
///
/// Returns the OS error of releasing the lock.
pub fn unlock(file: &File) -> io::Result<()> {
    imp::unlock(file)
}

/// Copies ownership and permission bits from `source` to `dest` on Unix.
/// On Windows this does nothing and returns `Ok(None)`.
///
/// If the OS denies the ownership change, the permission bits are still
/// copied. `Ok(Some(error))` lets the caller report the denial.
///
/// # Errors
///
/// Returns errors reading metadata or setting permissions, and any ownership
/// error other than [`io::ErrorKind::PermissionDenied`].
pub fn copy_permissions_and_owner(source: &File, dest: &File) -> io::Result<Option<io::Error>> {
    imp::copy_permissions_and_owner(source, dest)
}

#[cfg(unix)]
mod unix {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
    use std::path::Path;

    use super::{FileAccess, FileMetadata, FileStamp, FsIdentity, NotRegularFileError};

    pub fn open_file(path: &Path, access: FileAccess) -> io::Result<File> {
        access
            .open_options()
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    }

    pub fn create_file(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
    }

    pub fn identity(path: &Path) -> io::Result<FsIdentity> {
        let metadata = fs::metadata(path)?;
        Ok(FsIdentity::new(metadata.dev(), metadata.ino()))
    }

    pub fn symlink_identity(path: &Path) -> io::Result<FsIdentity> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(FsIdentity::new(metadata.dev(), metadata.ino()))
    }

    pub fn file_metadata(file: &File) -> io::Result<FileMetadata> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                NotRegularFileError,
            ));
        }
        let identity = FsIdentity::new(metadata.dev(), metadata.ino());
        let stamp = FileStamp::new(
            metadata.len(),
            metadata.modified()?,
            i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec()),
        );
        Ok(FileMetadata::new(identity, stamp))
    }

    pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
        file.read_exact_at(buf, offset)
    }

    pub fn lock(file: &File) -> io::Result<()> {
        file.lock()
    }

    pub fn unlock(file: &File) -> io::Result<()> {
        file.unlock()
    }

    pub fn copy_permissions_and_owner(source: &File, dest: &File) -> io::Result<Option<io::Error>> {
        let metadata = source.metadata()?;
        // Changing ownership can clear the setuid and setgid bits. Restore the mode last.
        let denied_chown =
            match std::os::unix::fs::fchown(dest, Some(metadata.uid()), Some(metadata.gid())) {
                Ok(()) => None,
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => Some(error),
                Err(error) => return Err(error),
            };
        dest.set_permissions(metadata.permissions())?;
        Ok(denied_chown)
    }
}

#[cfg(windows)]
mod windows {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::mem;
    use std::os::windows::fs::{FileExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    use windows_sys::Win32::Foundation::{NO_ERROR, SetLastError};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DEVICE, FILE_ATTRIBUTE_DIRECTORY,
        FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_TYPE_DISK,
        FILE_TYPE_UNKNOWN, FileBasicInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
        GetFileType, LOCKFILE_EXCLUSIVE_LOCK, LockFileEx, UnlockFileEx,
    };
    use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

    use super::{FileAccess, FileMetadata, FileStamp, FsIdentity, NotRegularFileError};

    /// The high 32 bits of the locked byte's offset, `1 << 62`: past the end of any real file,
    /// so the mandatory Windows lock never blocks a read of the content.
    const LOCK_OFFSET_HIGH: u32 = 1 << (62 - 32);

    /// The low 32 bits of the locked byte's offset, `1 << 62`.
    const LOCK_OFFSET_LOW: u32 = 0;

    pub fn open_file(path: &Path, access: FileAccess) -> io::Result<File> {
        let mut options = access.open_options();
        if access == FileAccess::ReadOnly {
            // Allow directory handles so file_metadata can distinguish them from access errors.
            options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
        }
        options.open(path)
    }

    pub fn create_file(path: &Path) -> io::Result<File> {
        File::create_new(path)
    }

    pub fn identity(path: &Path) -> io::Result<FsIdentity> {
        identity_with_flags(path, FILE_FLAG_BACKUP_SEMANTICS)
    }

    pub fn symlink_identity(path: &Path) -> io::Result<FsIdentity> {
        identity_with_flags(
            path,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        )
    }

    pub fn file_metadata(file: &File) -> io::Result<FileMetadata> {
        let handle = FileHandle(file);
        if !handle.is_disk_file()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                NotRegularFileError,
            ));
        }
        let information = handle.file_information()?;
        let is_regular =
            information.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_DEVICE) == 0;
        if !is_regular {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                NotRegularFileError,
            ));
        }
        let basic = handle.basic_info()?;
        let identity = FsIdentity::new(
            u64::from(information.dwVolumeSerialNumber),
            (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
        );
        let modified = file.metadata()?.modified()?;
        let stamp = FileStamp::new(
            (u64::from(information.nFileSizeHigh) << 32) | u64::from(information.nFileSizeLow),
            modified,
            i128::from(basic.ChangeTime) * 100,
        );
        Ok(FileMetadata::new(identity, stamp))
    }

    pub fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let mut rest = buf;
        let mut position = offset;
        while !rest.is_empty() {
            match file.seek_read(rest, position) {
                Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                Ok(read) => {
                    position = position
                        .checked_add(read as u64)
                        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
                    rest = mem::take(&mut rest).get_mut(read..).unwrap_or_default();
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn lock_overlapped() -> OVERLAPPED {
        OVERLAPPED {
            Anonymous: OVERLAPPED_0 {
                Anonymous: OVERLAPPED_0_0 {
                    Offset: LOCK_OFFSET_LOW,
                    OffsetHigh: LOCK_OFFSET_HIGH,
                },
            },
            ..OVERLAPPED::default()
        }
    }

    #[expect(
        unsafe_code,
        reason = "Windows calls LockFileEx at offset 1 << 62 so the mandatory lock never blocks readers; std::fs::File::lock locks the whole file"
    )]
    pub fn lock(file: &File) -> io::Result<()> {
        let mut overlapped = lock_overlapped();
        // SAFETY: the handle comes from `file`, an open file the caller borrows for the
        // whole call; `overlapped` is a live, initialized `OVERLAPPED` that only gives the
        // offset, and the handle is synchronous, so the call returns only once the lock is
        // held and does not keep the pointer.
        let locked = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK,
                0,
                1,
                0,
                &raw mut overlapped,
            )
        };
        if locked == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[expect(
        unsafe_code,
        reason = "Windows calls UnlockFileEx at offset 1 << 62 to release the byte-range lock acquired by lock"
    )]
    pub fn unlock(file: &File) -> io::Result<()> {
        let mut overlapped = lock_overlapped();
        // SAFETY: the handle comes from `file`, an open file the caller borrows for the
        // whole call and that holds the lock on the same byte; `overlapped` is a live,
        // initialized `OVERLAPPED` that only gives the offset, and the handle is
        // synchronous, so the call returns only once the lock is released and does not keep
        // the pointer.
        let unlocked = unsafe { UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &raw mut overlapped) };
        if unlocked == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "Unix returns metadata and permission errors; Windows shares the signature"
    )]
    pub fn copy_permissions_and_owner(
        _source: &File,
        _dest: &File,
    ) -> io::Result<Option<io::Error>> {
        Ok(None)
    }

    /// Reads the identity without requesting data access, even if another
    /// handle denies shared reads and writes.
    fn identity_with_flags(path: &Path, flags: u32) -> io::Result<FsIdentity> {
        let mut options = OpenOptions::new();
        options.access_mode(0);
        options.custom_flags(flags);
        let file = options.open(path)?;
        let information = FileHandle(&file).file_information()?;
        Ok(FsIdentity::new(
            u64::from(information.dwVolumeSerialNumber),
            (u64::from(information.nFileIndexHigh) << 32) | u64::from(information.nFileIndexLow),
        ))
    }

    /// Borrows an open Windows file handle to query its type, file information, and basic times.
    #[derive(Clone, Copy)]
    struct FileHandle<'a>(&'a File);

    #[expect(
        unsafe_code,
        reason = "Windows calls SetLastError, GetFileType, GetFileInformationByHandle, and GetFileInformationByHandleEx; the standard library equivalents are unusable here"
    )]
    impl FileHandle<'_> {
        /// Whether this handle is on a disk, not a pipe or a character device, whose file
        /// information cannot be read.
        fn is_disk_file(self) -> io::Result<bool> {
            // SAFETY: the call takes a plain number and only sets this thread's last-error code.
            unsafe { SetLastError(NO_ERROR) };
            // SAFETY: the handle comes from `self.0`, an open file the caller borrows for the
            // whole call.
            let file_type = unsafe { GetFileType(self.0.as_raw_handle()) };
            if file_type == FILE_TYPE_UNKNOWN {
                // A failed call and a type Windows does not know give the same value; only a
                // failed call sets the last error.
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(0) {
                    return Err(error);
                }
            }
            Ok(file_type == FILE_TYPE_DISK)
        }

        /// Reads the Windows file information of this open handle.
        fn file_information(self) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
            let mut information = BY_HANDLE_FILE_INFORMATION::default();
            // SAFETY: the handle comes from `self.0`, an open file the caller borrows for the
            // whole call; `information` is a live, writable `BY_HANDLE_FILE_INFORMATION` that
            // the call fills and does not keep.
            let ok =
                unsafe { GetFileInformationByHandle(self.0.as_raw_handle(), &raw mut information) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(information)
        }

        /// Reads the times of this open handle, `ChangeTime` among them, which
        /// `GetFileInformationByHandle` does not give.
        fn basic_info(self) -> io::Result<FILE_BASIC_INFO> {
            let mut basic = FILE_BASIC_INFO::default();
            #[expect(
                clippy::cast_possible_truncation,
                reason = "FILE_BASIC_INFO is a fixed Win32 struct whose size fits in u32"
            )]
            let len = mem::size_of::<FILE_BASIC_INFO>() as u32;
            // SAFETY: the handle comes from `self.0`, an open file the caller borrows for the
            // whole call; `basic` is a live, writable `FILE_BASIC_INFO` of `len` bytes, the
            // size the `FileBasicInfo` class fills, and the call does not keep the pointer.
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    self.0.as_raw_handle(),
                    FileBasicInfo,
                    (&raw mut basic).cast(),
                    len,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(basic)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::{ErrorKind, Write};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use super::{
        FileAccess, file_metadata, identity, is_not_regular_file_error, lock, open_file,
        read_exact_at, symlink_identity, unlock,
    };

    const CONTENT: &[u8] = b"hello\n";

    #[track_caller]
    fn write_file(dir: &Path) -> PathBuf {
        let path = dir.join("document.txt");
        fs::write(&path, CONTENT).unwrap();
        path
    }

    fn file_of(dir: &Path, name: &str, bytes: &[u8]) -> File {
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        File::options().read(true).write(true).open(path).unwrap()
    }

    #[test]
    fn regular_file_opens_with_its_length_and_identity() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        let file = open_file(&path, FileAccess::ReadOnly).unwrap();
        let opened = file_metadata(&file).unwrap();
        assert_eq!(opened.stamp().len(), u64::try_from(CONTENT.len()).unwrap());
        assert_eq!(opened.identity(), identity(&path).unwrap());
        let reread = file_metadata(&file).unwrap();
        assert_eq!(reread.identity(), opened.identity());
        assert_eq!(reread.stamp(), opened.stamp());
    }

    #[test]
    fn file_opened_to_write_keeps_its_content() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        let before = file_metadata(&open_file(&path, FileAccess::ReadOnly).unwrap()).unwrap();
        let mut file = open_file(&path, FileAccess::ReadWrite).unwrap();
        let metadata = file_metadata(&file).unwrap();
        assert_eq!(metadata.identity(), before.identity());
        assert_eq!(metadata.stamp(), before.stamp());
        assert_eq!(fs::read(&path).unwrap(), CONTENT);
        file.write_all(b"H").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"Hello\n");
    }

    #[test]
    fn exclusive_creation_leaves_an_existing_file_untouched() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        let error = super::create_file(&path).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), CONTENT);
    }

    #[test]
    fn directory_is_not_a_regular_file() {
        let dir = TempDir::new().unwrap();
        let handle = open_file(dir.path(), FileAccess::ReadOnly).unwrap();
        let error = file_metadata(&handle).unwrap_err();
        assert!(is_not_regular_file_error(&error));
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert!(!is_not_regular_file_error(&std::io::Error::new(
            ErrorKind::InvalidInput,
            "other"
        )));
        assert!(open_file(dir.path(), FileAccess::ReadWrite).is_err());
    }

    #[test]
    fn path_that_cannot_be_opened_is_an_error_not_a_missing_file() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing.txt");
        for error in [
            open_file(&missing, FileAccess::ReadOnly).unwrap_err(),
            open_file(&missing, FileAccess::ReadWrite).unwrap_err(),
        ] {
            assert_eq!(error.kind(), ErrorKind::NotFound);
        }
        assert!(!missing.exists());
    }

    #[test]
    fn in_place_rewrite_changes_the_stamp_even_with_the_write_time_set_back() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        let before_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let before = file_metadata(&File::open(&path).unwrap()).unwrap();
        thread::sleep(Duration::from_millis(20));
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        file.write_all(b"HELLO\n").unwrap();
        file.set_modified(before_modified).unwrap();
        drop(file);
        let after_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let after = file_metadata(&File::open(&path).unwrap()).unwrap();
        assert_eq!(after.identity(), before.identity());
        assert_eq!(after.stamp().len(), before.stamp().len());
        assert_eq!(after_modified, before_modified);
        assert_ne!(after.stamp(), before.stamp());
    }

    /// Windows cannot read the file information of a pipe: that still reports not-regular.
    #[test]
    fn pipe_is_not_a_regular_file() {
        let (reader, _writer) = std::io::pipe().unwrap();
        #[cfg(unix)]
        let handle = std::os::fd::OwnedFd::from(reader);
        #[cfg(windows)]
        let handle = std::os::windows::io::OwnedHandle::from(reader);
        let error = file_metadata(&File::from(handle)).unwrap_err();
        assert!(is_not_regular_file_error(&error));
    }

    #[test]
    fn directory_has_its_own_identity() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        assert_ne!(identity(dir.path()).unwrap(), identity(&path).unwrap());
    }

    #[test]
    fn missing_path_has_no_identity() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing.txt");
        for error in [
            identity(&missing).unwrap_err(),
            symlink_identity(&missing).unwrap_err(),
        ] {
            assert_eq!(error.kind(), ErrorKind::NotFound);
        }
    }

    #[test]
    fn read_by_position_fills_the_buffer_or_is_an_unexpected_end() {
        let dir = TempDir::new().unwrap();
        let file = file_of(dir.path(), "from.txt", b"hello\n");
        let mut buf = [0; 4];
        read_exact_at(&file, &mut buf, 2).unwrap();
        assert_eq!(&buf, b"llo\n");
        read_exact_at(&file, &mut [], 6).unwrap();
        for offset in [3, 6, 60] {
            let error = read_exact_at(&file, &mut buf, offset).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::UnexpectedEof, "at {offset}");
        }
    }

    #[test]
    fn exclusive_lock_blocks_another_locker_until_unlocked_without_blocking_readers() {
        let dir = TempDir::new().unwrap();
        let path = write_file(dir.path());
        let first = open_file(&path, FileAccess::ReadWrite).unwrap();
        let second = open_file(&path, FileAccess::ReadWrite).unwrap();
        let reader = open_file(&path, FileAccess::ReadOnly).unwrap();

        lock(&first).unwrap();
        let mut buf = [0; CONTENT.len()];
        read_exact_at(&reader, &mut buf, 0).unwrap();
        assert_eq!(&buf, CONTENT);

        let acquired = Arc::new(AtomicBool::new(false));
        let acquired_in_waiter = Arc::clone(&acquired);
        let waiter = thread::spawn(move || {
            lock(&second).unwrap();
            acquired_in_waiter.store(true, Ordering::Release);
            unlock(&second).unwrap();
        });

        thread::sleep(Duration::from_millis(30));
        assert!(
            !acquired.load(Ordering::Acquire),
            "second handle acquired the lock while first still held it"
        );

        unlock(&first).unwrap();
        waiter.join().unwrap();
        assert!(acquired.load(Ordering::Acquire));

        lock(&first).unwrap();
        unlock(&first).unwrap();
    }

    #[cfg(unix)]
    mod unix {
        use std::fs::{self, File};
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        use std::process::Command;

        use tempfile::TempDir;

        use super::write_file;
        use crate::fs::sys::{
            FileAccess, copy_permissions_and_owner, file_metadata, identity,
            is_not_regular_file_error, open_file, symlink_identity,
        };

        #[test]
        fn fifo_is_not_a_regular_file_and_opens_without_its_other_end() {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("pipe");
            let status = Command::new("mkfifo").arg(&path).status().unwrap();
            assert!(status.success(), "{status}");
            let read = open_file(&path, FileAccess::ReadOnly).unwrap();
            assert!(is_not_regular_file_error(
                &file_metadata(&read).unwrap_err()
            ));
            let read_write = open_file(&path, FileAccess::ReadWrite).unwrap();
            assert!(is_not_regular_file_error(
                &file_metadata(&read_write).unwrap_err()
            ));
        }

        #[test]
        fn identity_of_an_entry_is_that_of_the_link_not_of_its_target() {
            let dir = TempDir::new().unwrap();
            let path = write_file(dir.path());
            let link = dir.path().join("link.txt");
            symlink(&path, &link).unwrap();
            let target_identity = identity(&path).unwrap();
            assert_eq!(symlink_identity(&path).unwrap(), target_identity);
            assert_eq!(identity(&link).unwrap(), target_identity);
            assert_ne!(symlink_identity(&link).unwrap(), target_identity);
            fs::remove_file(&path).unwrap();
            assert!(identity(&link).is_err());
            assert!(symlink_identity(&link).is_ok());
        }

        /// The root directory belongs to root: a user who is not root cannot give a file its
        /// owner, and that alone is skipped; the permission bits are still set.
        #[test]
        fn owner_not_permitted_is_skipped_and_the_permission_bits_are_set() {
            let dir = TempDir::new().unwrap();
            let temp_path = dir.path().join("temp");
            fs::write(&temp_path, b"").unwrap();
            let temp = File::options().write(true).open(&temp_path).unwrap();
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600)).unwrap();
            let original = File::open("/").unwrap();
            let original_metadata = original.metadata().unwrap();
            let user = temp.metadata().unwrap().uid();
            let denied = copy_permissions_and_owner(&original, &temp).unwrap();
            let after = temp.metadata().unwrap();
            assert_eq!(
                after.permissions().mode() & 0o7777,
                original_metadata.permissions().mode() & 0o7777
            );
            if user != 0 && original_metadata.uid() != user {
                assert_eq!(after.uid(), user);
                assert!(denied.is_some());
            }
        }
    }

    #[cfg(windows)]
    mod windows {
        use std::fs::OpenOptions;
        use std::os::windows::fs::OpenOptionsExt;

        use tempfile::TempDir;

        use super::write_file;
        use crate::fs::sys::{file_metadata, identity};

        #[test]
        fn file_held_without_sharing_has_an_identity() {
            let dir = TempDir::new().unwrap();
            let path = write_file(dir.path());
            let held = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&path)
                .unwrap();
            assert_eq!(
                identity(&path).unwrap(),
                file_metadata(&held).unwrap().identity()
            );
        }
    }
}
