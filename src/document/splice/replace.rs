// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Replacing a file atomically through a temporary file beside it, under an exclusive file lock.

use std::borrow::Cow;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use crate::document::checksum::ChecksumError;
use crate::fs::{FileAccess, FileLock, FileStamp, FsIdentity, TempFile};

use super::file_splicer::is_missing_path;
use crate::error::Error;

/// Prefix for sibling temporary files created beside the replaced target.
const TEMP_FILE_PREFIX: &str = ".fingerpost-";

/// Suffix for sibling temporary files created beside the replaced target.
const TEMP_FILE_SUFFIX: &str = ".tmp";

/// How many symbolic links [`StagedReplacement::open`] follows to find the file it swaps onto.
const MAX_SYMLINK_DEPTH: u32 = 40;

/// How many times [`StagedReplacement::commit`] checks a file that is written, or only touched,
/// during each check before it takes the file as changed.
const MAX_CHECKS: u32 = 3;

/// Staged atomic replacement of a regular file through a temporary file beside it.
///
/// 1. [`StagedReplacement::open`]: follows symbolic links from `display_path`, opens the target
///    read-write without creating or truncating it, confirms its [`FsIdentity`], and creates
///    `.fingerpost-<random>.tmp` beside it.
/// 2. Caller fills the temporary file through [`StagedReplacement::files_mut`] while unlocked.
/// 3. [`StagedReplacement::commit`]: syncs the temporary file, acquires an exclusive lock on the
///    original, and up to [`MAX_CHECKS`] times reads the stamp, copies permissions/owner on Unix,
///    runs `verify`, and renames the temporary file onto the target if the stamp stayed unchanged.
///
/// Dropping before the rename closes and removes the temporary file first, then closes the
/// original handle, leaving the target untouched.
#[derive(Debug)]
pub struct StagedReplacement<'a> {
    // Declared first so the sibling temp file is closed and unlinked before `target.file` closes.
    temp: TempFile,
    target: Target<'a>,
}

impl<'a> StagedReplacement<'a> {
    /// Follows symbolic links from `display_path`, opens the target read-write, confirms its
    /// identity, and creates the sibling temporary file. Errors report `display_path`.
    pub fn open(display_path: &'a Path, identity: FsIdentity) -> Result<Self, Error> {
        let target = Target::open(display_path, identity)?;
        let temp = target
            .path
            .parent()
            // Only a root has no parent, and a root is not a regular file.
            .ok_or_else(|| io::Error::from(io::ErrorKind::IsADirectory))
            .and_then(|dir| TempFile::create(dir, TEMP_FILE_PREFIX, TEMP_FILE_SUFFIX))
            .map_err(|source| {
                target.step_error(
                    "cannot create a temporary file beside the file",
                    source,
                    |path, source| Error::CreateTemp { path, source },
                )
            })?;
        Ok(Self { temp, target })
    }

    /// The opened original handle and the writable temporary file to populate before committing.
    #[must_use]
    pub fn files_mut(&mut self) -> (&File, &mut File) {
        (&self.target.file, self.temp.file_mut())
    }

    /// Syncs the temporary file, locks the original exclusively, verifies it under the lock via
    /// `verify` (up to [`MAX_CHECKS`] passes while the stamp changes), and atomically renames the
    /// temporary file onto the target, returning the new file's open handle.
    pub fn commit(
        self,
        mut verify: impl FnMut(&File, FileStamp) -> Result<(), ChecksumError>,
    ) -> Result<File, Error> {
        let Self { temp, target } = self;
        temp.file()
            .sync_data()
            .map_err(|source| target.write_error("cannot sync the temporary file", source))?;
        let lock = target.lock()?;
        // Rebound after `lock`: closes and unlinks `temp` before `lock` unlocks `target.file` on
        // early return or unwind.
        let temp = temp;

        for _ in 0..MAX_CHECKS {
            let stamp = target.read_stamp()?;
            target.copy_permissions_and_owner(temp.file())?;
            verify(&target.file, stamp)?;
            if target.read_stamp()? == stamp {
                let written = target.swap(temp)?;
                if let Err(error) = lock.unlock() {
                    tracing::warn!(
                        path = ?target.path,
                        %error,
                        "cannot unlock the file"
                    );
                }
                return Ok(written);
            }
        }
        Err(target.changed_error().into())
    }
}

/// The resolved target file opened read-write, together with its display path and expected
/// identity for in-place checks and error reporting.
#[derive(Debug)]
struct Target<'a> {
    display_path: &'a Path,
    path: Cow<'a, Path>,
    identity: FsIdentity,
    file: File,
}

impl<'a> Target<'a> {
    fn open(display_path: &'a Path, identity: FsIdentity) -> Result<Self, Error> {
        let not_writable = |source| -> Error {
            log_not_replaced(display_path, "cannot open the file for writing");
            Error::NotWritable {
                path: display_path.to_path_buf(),
                source,
            }
        };
        let path = follow_symlinks(display_path).map_err(not_writable)?;
        let file = crate::fs::open_file(&path, FileAccess::ReadWrite).map_err(not_writable)?;
        match crate::fs::file_metadata(&file) {
            Ok(metadata) if metadata.identity() == identity => {}
            Ok(_) => {
                log_not_replaced(display_path, "the file changed");
                return Err(ChecksumError::changed(display_path).into());
            }
            Err(error) if crate::fs::is_not_regular_file_error(&error) => {
                log_not_replaced(display_path, "the file changed");
                return Err(ChecksumError::changed(display_path).into());
            }
            Err(source) => return Err(not_writable(source)),
        }
        Ok(Self {
            display_path,
            path,
            identity,
            file,
        })
    }

    fn lock(&self) -> Result<FileLock<'_>, Error> {
        FileLock::lock(&self.file)
            .map_err(|source| self.write_error("cannot lock the file", source))
    }

    /// The stamp of `self.file` now, confirming `self.path` still names `self.identity`.
    fn read_stamp(&self) -> Result<FileStamp, ChecksumError> {
        let read_error = |source| {
            log_not_replaced(self.display_path, "cannot read the metadata of the file");
            ChecksumError::Read {
                path: self.display_path.to_path_buf(),
                source,
            }
        };
        match crate::fs::file_metadata(&self.file) {
            Ok(metadata) if self.is_in_place().map_err(read_error)? => Ok(metadata.stamp()),
            Ok(_) => Err(self.changed_error()),
            Err(error) if crate::fs::is_not_regular_file_error(&error) => Err(self.changed_error()),
            Err(source) => Err(read_error(source)),
        }
    }

    /// Whether `self.path` still names the file itself, not another one or a link to it.
    fn is_in_place(&self) -> io::Result<bool> {
        match crate::fs::symlink_identity(&self.path) {
            Ok(found) => Ok(found == self.identity),
            Err(error) if is_missing_path(&error) => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn copy_permissions_and_owner(&self, temp: &File) -> Result<(), Error> {
        match crate::fs::copy_permissions_and_owner(&self.file, temp) {
            Ok(Some(error)) => {
                tracing::info!(
                    path = ?self.path,
                    %error,
                    "cannot give the temporary file the original owner"
                );
                Ok(())
            }
            Ok(None) => Ok(()),
            Err(source) => Err(self.write_error(
                "cannot give the temporary file the permissions and owner of the file",
                source,
            )),
        }
    }

    fn swap(&self, temp: TempFile) -> Result<File, Error> {
        temp.persist(&self.path).map_err(|error| {
            self.step_error(
                "cannot swap the temporary file onto the file",
                error,
                |path, source| Error::Write { path, source },
            )
        })
    }

    #[cold]
    fn changed_error(&self) -> ChecksumError {
        log_not_replaced(self.display_path, "the file changed");
        ChecksumError::changed(self.display_path)
    }

    #[cold]
    fn write_error(&self, step: &str, source: io::Error) -> Error {
        log_not_replaced(self.display_path, step);
        Error::Write {
            path: self.display_path.to_path_buf(),
            source,
        }
    }

    /// Maps `source`: a missing path means `Changed` only when the target is no longer in place.
    #[cold]
    fn step_error(
        &self,
        step: &str,
        source: io::Error,
        to_error: impl FnOnce(PathBuf, io::Error) -> Error,
    ) -> Error {
        if is_missing_path(&source) && matches!(self.is_in_place(), Ok(false)) {
            self.changed_error().into()
        } else {
            log_not_replaced(self.display_path, step);
            to_error(self.display_path.to_path_buf(), source)
        }
    }
}

#[cold]
fn log_not_replaced(display_path: &Path, step: &str) {
    tracing::info!(
        path = ?display_path,
        step,
        "nothing is written"
    );
}

/// Follows `path` through symbolic links, reading each link and joining a relative one to
/// the link's parent, to the path of the file the system opens.
fn follow_symlinks(path: &Path) -> io::Result<Cow<'_, Path>> {
    let mut followed = Cow::Borrowed(path);
    for _ in 0..=MAX_SYMLINK_DEPTH {
        if !fs::symlink_metadata(&followed)?.file_type().is_symlink() {
            return Ok(followed);
        }
        let link_target = fs::read_link(&followed)?;
        followed = Cow::Owned(match followed.parent() {
            Some(parent) => parent.join(link_target),
            None => link_target,
        });
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, File};
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    #[cfg(windows)]
    use std::process::{Child, Command, Stdio};
    #[cfg(windows)]
    use std::thread;
    #[cfg(windows)]
    use std::time::Instant;
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use crate::document::checksum::ChecksumError;
    use crate::document::fixture::wait_for_another_stamp;
    use crate::fs::{FileAccess, FileStamp, FsIdentity};

    use super::{MAX_CHECKS, StagedReplacement};
    use crate::error::Error;

    const ORIGINAL: &[u8] = b"original bytes\n";
    const REPLACEMENT: &[u8] = b"replacement bytes\n";
    const INJECTED_MSG: &str = "injected test failure";

    /// The env var that names the file the Windows reader test reads.
    #[cfg(windows)]
    const READ_VAR: &str = "FINGERPOST_FS_READ";

    /// The env var that names where that reader writes the bytes it read.
    #[cfg(windows)]
    const COPY_VAR: &str = "FINGERPOST_FS_COPY";

    /// Test-harness filter for `reader_helper_reads_file_named_by_env`.
    #[cfg(windows)]
    const READ_HELPER: &str =
        "document::splice::replace::tests::reader_helper_reads_file_named_by_env";

    fn injected_error(path: &Path) -> ChecksumError {
        ChecksumError::Read {
            path: path.to_path_buf(),
            source: io::Error::other(INJECTED_MSG),
        }
    }

    #[track_caller]
    fn assert_injected<T>(result: Result<T, Error>) {
        match result {
            Err(Error::Checksum(ChecksumError::Read { source, .. }))
                if source.to_string() == INJECTED_MSG => {}
            Err(error) => panic!("{error:?}"),
            Ok(_) => panic!("returned Ok"),
        }
    }

    #[track_caller]
    fn assert_changed<T>(result: Result<T, Error>) {
        match result {
            Err(Error::Checksum(ChecksumError::Changed { .. })) => {}
            Err(error) => panic!("{error:?}"),
            Ok(_) => panic!("returned Ok"),
        }
    }

    #[track_caller]
    fn write_original(dir: &Path) -> PathBuf {
        let path = dir.join("document.txt");
        fs::write(&path, ORIGINAL).unwrap();
        path
    }

    #[track_caller]
    fn identity_of(path: &Path) -> FsIdentity {
        crate::fs::identity(path).unwrap()
    }

    /// The names in `dir`, sorted.
    #[track_caller]
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[track_caller]
    fn assert_no_temporary_file(dir: &Path) {
        let left: Vec<_> = names(dir)
            .into_iter()
            .filter(|name| name.starts_with(".fingerpost-"))
            .collect();
        assert!(left.is_empty(), "left behind {left:?}");
    }

    #[track_caller]
    fn assert_original_kept(dir: &Path, path: &Path, identity: FsIdentity) {
        assert_eq!(fs::read(path).unwrap(), ORIGINAL);
        assert_eq!(identity_of(path), identity);
        assert_no_temporary_file(dir);
    }

    #[track_caller]
    fn read_all(file: &File) -> Vec<u8> {
        let len = usize::try_from(crate::fs::file_metadata(file).unwrap().stamp().len()).unwrap();
        let mut buf = vec![0; len];
        crate::fs::read_exact_at(file, &mut buf, 0).unwrap();
        buf
    }

    /// Runs one full `StagedReplacement` transaction with custom `write` and `verify` callbacks.
    fn replace_with(
        path: &Path,
        identity: FsIdentity,
        write: impl FnOnce(&File, &mut File) -> Result<(), Error>,
        verify: impl FnMut(&File, FileStamp) -> Result<(), ChecksumError>,
    ) -> Result<File, Error> {
        let mut staged = StagedReplacement::open(path, identity)?;
        let (original, temp) = staged.files_mut();
        write(original, temp)?;
        staged.commit(verify)
    }

    /// Replaces the file at `path`, taken to have been read as it is now, by `REPLACEMENT`.
    fn replace(
        path: &Path,
        verify: impl FnMut(&File, FileStamp) -> Result<(), ChecksumError>,
    ) -> Result<File, Error> {
        let identity = identity_of(path);
        replace_with(
            path,
            identity,
            |_original, temp| {
                temp.write_all(REPLACEMENT).unwrap();
                Ok(())
            },
            verify,
        )
    }

    /// Sets when `path` was last written to `age` seconds ago, as a touch does.
    fn touch(path: &Path, age: u64) {
        let file = File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }

    #[test]
    fn fill_fails_before_writing() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let identity = identity_of(&path);
        let result = replace_with(
            &path,
            identity,
            |_original, _temp| Err(injected_error(&path).into()),
            |_file, _stamp| Ok(()),
        );
        assert_injected(result);
        assert_original_kept(dir.path(), &path, identity);
    }

    #[test]
    fn fill_fails_after_writing() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let identity = identity_of(&path);
        let result = replace_with(
            &path,
            identity,
            |_original, temp| {
                temp.write_all(b"partial").unwrap();
                Err(injected_error(&path).into())
            },
            |_file, _stamp| Ok(()),
        );
        assert_injected(result);
        assert_original_kept(dir.path(), &path, identity);
    }

    #[test]
    fn verification_failure_before_reading_preserves_the_original_file() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let identity = identity_of(&path);
        assert_injected(replace(&path, |_file, _stamp| Err(injected_error(&path))));
        assert_original_kept(dir.path(), &path, identity);
    }

    #[test]
    fn verification_failure_after_reading_preserves_the_original_file() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let identity = identity_of(&path);
        let result = replace(&path, |file, stamp| {
            assert_eq!(read_all(file), ORIGINAL);
            assert_eq!(stamp.len(), u64::try_from(ORIGINAL.len()).unwrap());
            Err(injected_error(&path))
        });
        assert_injected(result);
        assert_original_kept(dir.path(), &path, identity);
    }

    /// `/proc/self/comm` is a regular file in a directory where no file can be created, which
    /// the system reports as a missing one.
    #[cfg(target_os = "linux")]
    #[test]
    fn directory_that_takes_no_file_is_not_a_changed_file() {
        let result = replace(Path::new("/proc/self/comm"), |_file, _stamp| Ok(()));
        let Err(Error::CreateTemp { source, .. }) = result else {
            panic!("{result:?}");
        };
        assert!(source.to_string().contains("/proc/self/"), "{source}");
    }

    #[test]
    fn staged_replacement_writes_the_new_bytes() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let beside = dir.path().join("beside.txt");
        fs::write(&beside, b"beside\n").unwrap();
        let before = identity_of(&path);
        let beside_before = identity_of(&beside);
        let written = replace(&path, |_file, _stamp| Ok(())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        assert_eq!(names(dir.path()), ["beside.txt", "document.txt"]);
        assert_eq!(fs::read(&beside).unwrap(), b"beside\n");
        assert_eq!(identity_of(&beside), beside_before);
        let metadata = crate::fs::file_metadata(&written).unwrap();
        assert_eq!(metadata.identity(), identity_of(&path));
        assert_ne!(metadata.identity(), before);
        assert_eq!(
            metadata.stamp().len(),
            u64::try_from(REPLACEMENT.len()).unwrap()
        );
        assert_eq!(read_all(&written), REPLACEMENT);
    }

    /// What another program does to the file once `verify` has read it: every one is seen
    /// before the swap, and what that program wrote stays.
    #[test]
    fn change_after_verify_read_the_file_is_not_overwritten() {
        type Change = fn(&Path);
        let changes: [(Change, Option<&[u8]>); 5] = [
            (
                |path| {
                    let mut file = File::options().append(true).open(path).unwrap();
                    file.write_all(b"more\n").unwrap();
                },
                Some(b"original bytes\nmore\n"),
            ),
            (
                |path| fs::write(path, b"short\n").unwrap(),
                Some(b"short\n"),
            ),
            (
                |path| {
                    let mut file = File::options().write(true).open(path).unwrap();
                    file.write_all(b"ORIGINAL").unwrap();
                },
                Some(b"ORIGINAL bytes\n"),
            ),
            (
                |path| {
                    let other = path.with_file_name("other.txt");
                    fs::write(&other, ORIGINAL).unwrap();
                    fs::rename(&other, path).unwrap();
                },
                Some(ORIGINAL),
            ),
            (|path| fs::remove_file(path).unwrap(), None),
        ];
        for (change, left) in changes {
            let dir = TempDir::new().unwrap();
            let path = write_original(dir.path());
            wait_for_another_stamp();
            let mut checks = 0;
            let result = replace(&path, |file, stamp| {
                checks += 1;
                if checks > 1 {
                    // Written in place: the second check reads what is there now.
                    assert_ne!(read_all(file), ORIGINAL);
                    return Err(injected_error(&path));
                }
                assert_eq!(read_all(file), ORIGINAL);
                assert_eq!(stamp.len(), u64::try_from(ORIGINAL.len()).unwrap());
                change(&path);
                Ok(())
            });
            assert!(result.is_err(), "{left:?} was overwritten");
            assert_eq!(fs::read(&path).ok().as_deref(), left);
            assert_no_temporary_file(dir.path());
        }
    }

    /// The path of a link names the link itself, and a rename onto it would not write the
    /// file the link leads to.
    #[cfg(unix)]
    #[test]
    fn file_replaced_by_a_link_to_itself_is_changed() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let moved = dir.path().join("moved.txt");
        assert_changed(replace(&path, |_file, _stamp| {
            fs::rename(&path, &moved).unwrap();
            std::os::unix::fs::symlink(&moved, &path).unwrap();
            Ok(())
        }));
        assert_eq!(fs::read_link(&path).unwrap(), moved);
        assert_eq!(fs::read(&moved).unwrap(), ORIGINAL);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn touch_while_verify_runs_only_has_the_file_checked_again() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let mut checks = 0;
        replace(&path, |_file, _stamp| {
            checks += 1;
            if checks == 1 {
                touch(&path, 60);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(checks, 2);
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn file_touched_at_every_check_is_given_up() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let identity = identity_of(&path);
        let checks = Cell::new(0);
        assert_changed(replace(&path, |_file, _stamp| {
            checks.set(checks.get() + 1);
            touch(&path, u64::from(checks.get()) * 60);
            Ok(())
        }));
        assert_eq!(checks.get(), MAX_CHECKS);
        assert_original_kept(dir.path(), &path, identity);
    }

    /// The path led to another file by the time it was opened to write.
    #[test]
    fn path_that_names_another_file_than_the_one_read_is_changed() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let kept = crate::fs::open_file(&path, FileAccess::ReadOnly).unwrap();
        let identity = identity_of(&path);
        fs::rename(&path, dir.path().join("moved.txt")).unwrap();
        fs::write(&path, b"another file\n").unwrap();
        let result = replace_with(
            &path,
            identity,
            |_original, _temp| Ok(()),
            |_file, _stamp| Ok(()),
        );
        assert_changed(result);
        assert_eq!(fs::read(&path).unwrap(), b"another file\n");
        assert_eq!(read_all(&kept), ORIGINAL);
        assert_eq!(names(dir.path()), ["document.txt", "moved.txt"]);
    }

    /// Opening a FIFO to write waits for a reader, unless it is opened not to.
    #[cfg(unix)]
    #[test]
    fn path_that_names_a_fifo_by_now_does_not_wait() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let _kept = File::open(&path).unwrap();
        let identity = identity_of(&path);
        fs::remove_file(&path).unwrap();
        let status = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
        let result = replace_with(
            &path,
            identity,
            |_original, _temp| Ok(()),
            |_file, _stamp| Ok(()),
        );
        assert_changed(result);
        assert_eq!(names(dir.path()), ["document.txt"]);
    }

    /// Another handle cannot take the lock from before the check until after the swap, and can
    /// again once the replacement is over, however it ended.
    #[cfg(unix)]
    #[test]
    fn lock_is_held_while_verify_runs_and_free_afterwards() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        for ends_well in [false, true] {
            let other = File::open(&path).unwrap();
            let result = replace(&path, |_file, _stamp| {
                assert!(matches!(
                    other.try_lock(),
                    Err(fs::TryLockError::WouldBlock)
                ));
                if ends_well {
                    Ok(())
                } else {
                    Err(injected_error(&path))
                }
            });
            assert_eq!(result.is_ok(), ends_well);
            other.try_lock().unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
    }

    #[cfg(windows)]
    #[test]
    fn reader_helper_reads_file_named_by_env() {
        let Some(source_path) = std::env::var_os(READ_VAR) else {
            return;
        };
        let copy = std::env::var_os(COPY_VAR).unwrap();
        fs::write(copy, fs::read(source_path).unwrap()).unwrap();
    }

    #[cfg(windows)]
    fn reader_stderr(child: &mut Child) -> Vec<u8> {
        let mut stderr = Vec::new();
        if let Some(mut stream) = child.stderr.take() {
            std::io::copy(&mut stream, &mut stderr).unwrap();
        }
        if let Some(mut stream) = child.stdout.take() {
            std::io::copy(&mut stream, &mut std::io::sink()).unwrap();
        }
        stderr
    }

    #[cfg(windows)]
    fn read_while_locked(path: &Path, copy: &Path) {
        let mut command = Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os() {
            if key.as_encoded_bytes().starts_with(b"FINGERPOST_") {
                command.env_remove(key);
            }
        }
        command
            .args([READ_HELPER, "--exact"])
            .env(READ_VAR, path)
            .env(COPY_VAR, copy)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() >= Duration::from_secs(10) {
                let _kill = child.kill();
                let status = child.wait().unwrap();
                let stderr = String::from_utf8_lossy(&reader_stderr(&mut child)).into_owned();
                panic!(
                    "the reader did not finish within 10s; it then exited with {status}: {stderr}"
                );
            }
            thread::sleep(Duration::from_millis(20));
        };
        let stderr = String::from_utf8_lossy(&reader_stderr(&mut child)).into_owned();
        assert!(
            status.success(),
            "the reader exited with {status}: {stderr}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn staged_replacement_swaps_under_the_lock() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        let kept = crate::fs::open_file(&path, FileAccess::ReadOnly).unwrap();
        let before = crate::fs::file_metadata(&kept).unwrap().identity();
        let copy = dir.path().join("read-copy.bin");
        replace(&path, |_file, _stamp| {
            read_while_locked(&path, &copy);
            assert_eq!(fs::read(&copy).unwrap(), ORIGINAL);
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        assert_ne!(before, identity_of(&path));
        assert_eq!(read_all(&kept), ORIGINAL);
        assert_no_temporary_file(dir.path());
    }

    #[test]
    fn long_file_name_is_replaced() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("n".repeat(180));
        fs::write(&path, ORIGINAL).unwrap();
        replace(&path, |_file, _stamp| Ok(())).unwrap();
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        assert_no_temporary_file(dir.path());
    }

    #[cfg(unix)]
    #[test]
    fn forty_symlink_hops_succeed_and_forty_one_fail() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new().unwrap();
        let real = write_original(dir.path());
        let mut current = real.clone();
        for hop in 1..=40 {
            let link = dir.path().join(format!("link-{hop}"));
            symlink(&current, &link).unwrap();
            current = link;
        }
        // Test our link walker, not the kernel's lower lookup limit on macOS.
        replace_with(
            &current,
            identity_of(&real),
            |_original, temp| {
                temp.write_all(REPLACEMENT).unwrap();
                Ok(())
            },
            |_file, _stamp| Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read(&real).unwrap(), REPLACEMENT);

        let too_deep = dir.path().join("link-41");
        symlink(&current, &too_deep).unwrap();
        let result = replace_with(
            &too_deep,
            identity_of(&real),
            |_original, _temp| Ok(()),
            |_file, _stamp| Ok(()),
        );
        let Err(Error::NotWritable { source, .. }) = result else {
            panic!("{result:?}");
        };
        assert_eq!(source.to_string(), "too many levels of symbolic links");
    }

    /// A link in one directory to a file in another, by a relative path: the temporary file is
    /// made beside the file, and the link and what is beside it stay.
    #[cfg(unix)]
    #[test]
    fn relative_link_into_another_directory_is_followed_and_kept() {
        let dir = TempDir::new().unwrap();
        let (links, files) = (dir.path().join("links"), dir.path().join("files"));
        fs::create_dir(&links).unwrap();
        fs::create_dir(&files).unwrap();
        let real = write_original(&files);
        let link = links.join("link.txt");
        std::os::unix::fs::symlink("../files/document.txt", &link).unwrap();
        let link_identity = crate::fs::symlink_identity(&link).unwrap();
        replace_with(
            &link,
            identity_of(&link),
            |_original, temp| {
                assert_eq!(names(&links), ["link.txt"]);
                assert_eq!(names(&files).len(), 2);
                temp.write_all(REPLACEMENT).unwrap();
                Ok(())
            },
            |_file, _stamp| Ok(()),
        )
        .unwrap();
        assert_eq!(fs::read(&real).unwrap(), REPLACEMENT);
        assert_eq!(crate::fs::symlink_identity(&link).unwrap(), link_identity);
        assert_eq!(names(&links), ["link.txt"]);
        assert_eq!(names(&files), ["document.txt"]);
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Writing to a file and setting its owner both clear the set-user-ID bit.
    #[cfg(unix)]
    #[test]
    fn every_permission_bit_is_kept() {
        for mode in [0o600, 0o644, 0o4755, 0o2755] {
            let dir = TempDir::new().unwrap();
            let path = write_original(dir.path());
            set_mode(&path, mode);
            assert_eq!(mode_of(&path), mode);
            replace(&path, |_file, _stamp| Ok(())).unwrap();
            assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
            assert_eq!(mode_of(&path), mode, "{mode:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn permission_bits_changed_while_verify_runs_are_kept() {
        let dir = TempDir::new().unwrap();
        let path = write_original(dir.path());
        set_mode(&path, 0o644);
        wait_for_another_stamp();
        let mut checks = 0;
        replace(&path, |_file, _stamp| {
            checks += 1;
            if checks == 1 {
                set_mode(&path, 0o640);
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), REPLACEMENT);
        assert_eq!(mode_of(&path), 0o640);
    }
}
