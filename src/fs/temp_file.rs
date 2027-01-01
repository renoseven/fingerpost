// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! RAII guard for a temporary file that closes its OS handle before unlinking on drop
//! ([`TempFile`]).

use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use tempfile::{Builder, TempPath};

use super::sys;

/// Number of random filename bytes placed between `prefix` and `suffix`.
const RANDOM_NAME_BYTES: usize = 12;

/// Temporary file created in a directory and automatically removed on drop unless persisted.
///
/// Closes the open file handle before unlinking the path so cleanup succeeds on Windows file
/// systems that refuse to unlink an open handle (unlike `tempfile::NamedTempFile`, which drops
/// them in the opposite order).
#[derive(Debug)]
pub struct TempFile {
    // Field order is significant: `file` must close before `path` unlinks on drop.
    file: File,
    path: TempPath,
}

impl TempFile {
    /// Creates a new temporary file in `dir` with [`RANDOM_NAME_BYTES`] random bytes
    /// between `prefix` and `suffix`.
    ///
    /// # Errors
    ///
    /// On creation failure, reports the attempted path and preserves the OS
    /// error kind and cause.
    pub fn create<P: AsRef<Path>>(dir: P, prefix: &str, suffix: &str) -> io::Result<Self> {
        let (file, path) = Builder::new()
            .prefix(prefix)
            .suffix(suffix)
            .rand_bytes(RANDOM_NAME_BYTES)
            // On Windows, tempfile_in sets FILE_ATTRIBUTE_TEMPORARY, which survives a rename.
            .make_in(dir, |path| {
                sys::create_file(path).map_err(|source| {
                    // The builder retries name collisions based on the error kind.
                    let kind = source.kind();
                    let path = path.to_owned();
                    io::Error::new(kind, TempFileCreationError { path, source })
                })
            })?
            .into_parts();
        Ok(Self { file, path })
    }

    /// Borrows the open handle of this temporary file.
    #[must_use]
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Mutably borrows the open handle of this temporary file for writing.
    #[must_use]
    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    /// Atomically renames this temporary file onto `path` and returns its open handle.
    ///
    /// If renaming fails, closes the handle before removing the temporary file and returns the
    /// OS [`io::Error`].
    ///
    /// # Errors
    ///
    /// Returns the OS [`io::Error`] of renaming the temporary file onto `path`.
    pub fn persist<P: AsRef<Path>>(mut self, path: P) -> io::Result<File> {
        // Unlike TempPath::persist, std retries with POSIX rename semantics
        // on Windows when the locked destination is still open.
        fs::rename(&self.path, path)?;
        self.path.disable_cleanup(true);
        Ok(self.file)
    }
}

/// The actual candidate path is only available inside the builder callback.
#[derive(Debug, thiserror::Error)]
#[error("temporary file path: {path:?}")]
struct TempFileCreationError {
    path: PathBuf,
    source: io::Error,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::TempFile;

    #[test]
    fn missing_directory_reports_the_attempted_temp_path_and_os_error() {
        use std::error::Error;
        use std::io;

        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing");
        let error = TempFile::create(&missing, ".test-", ".tmp").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let message = error.to_string();
        assert!(message.contains("missing"), "{message}");
        assert!(message.contains(".test-"), "{message}");
        assert!(message.contains(".tmp"), "{message}");
        let cause = error.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::NotFound);
        assert!(cause.raw_os_error().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn new_temp_file_is_private_until_permissions_are_copied() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let temp = TempFile::create(dir.path(), ".test-", ".tmp").unwrap();
        let mode = temp.file().metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn temp_file_name_has_twelve_random_bytes_between_prefix_and_suffix() {
        let dir = TempDir::new().unwrap();
        let temp = TempFile::create(dir.path(), ".test-", ".tmp").unwrap();
        let name = temp.path.file_name().unwrap().to_str().unwrap();
        let random = name
            .strip_prefix(".test-")
            .unwrap()
            .strip_suffix(".tmp")
            .unwrap();
        assert_eq!(random.len(), 12);
    }

    #[test]
    fn temp_file_is_removed_on_drop_and_swaps_on_persist() {
        use std::fs::File;
        use std::io::{Read, Write};

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("target.txt");
        fs::write(&target, b"old\n").unwrap();

        {
            let mut temp = TempFile::create(dir.path(), ".test-", ".tmp").unwrap();
            temp.file_mut().write_all(b"discarded\n").unwrap();
        }
        let entries: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(fs::read(&target).unwrap(), b"old\n");

        // The document and the lock both keep the old file open during replacement.
        let mut reader = File::open(&target).unwrap();
        let mut temp = TempFile::create(dir.path(), ".test-", ".tmp").unwrap();
        temp.file_mut().write_all(b"new\n").unwrap();
        temp.file().sync_data().unwrap();
        let persisted = temp.persist(&target).unwrap();
        drop(persisted);
        assert_eq!(fs::read(&target).unwrap(), b"new\n");
        let mut original = Vec::new();
        reader.read_to_end(&mut original).unwrap();
        assert_eq!(original, b"old\n");
    }

    #[test]
    fn failed_rename_removes_the_temporary_file_and_keeps_the_destination() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("directory");
        fs::create_dir(&target).unwrap();
        let temp = TempFile::create(dir.path(), ".test-", ".tmp").unwrap();
        let temp_path = temp.path.to_path_buf();
        assert!(temp.persist(&target).is_err());
        assert!(!temp_path.try_exists().unwrap());
        assert!(target.is_dir());
    }
}
