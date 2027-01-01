// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! RAII guard for an exclusive OS file lock ([`FileLock`]).

use std::fs::File;
use std::io;
use std::mem::ManuallyDrop;

use super::sys;

/// Guard holding an exclusive OS file lock on a [`File`]; unlocks automatically on drop.
#[derive(Debug)]
pub struct FileLock<'a> {
    file: &'a File,
}

impl<'a> FileLock<'a> {
    /// Acquires an exclusive lock on `file`, waiting for any other holder.
    ///
    /// # Errors
    ///
    /// Returns the OS [`io::Error`] if acquiring the lock fails.
    pub fn lock(file: &'a File) -> io::Result<Self> {
        sys::lock(file)?;
        Ok(Self { file })
    }

    /// Explicitly releases the lock and returns any OS error from unlocking.
    ///
    /// # Errors
    ///
    /// Returns the OS [`io::Error`] if releasing the lock fails.
    pub fn unlock(self) -> io::Result<()> {
        let this = ManuallyDrop::new(self);
        sys::unlock(this.file)
    }
}

impl Drop for FileLock<'_> {
    fn drop(&mut self) {
        let _ = sys::unlock(self.file);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use crate::fs::sys::{self, FileAccess};

    use super::FileLock;

    #[test]
    fn guard_unlocks_on_drop_and_explicit_unlock() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("lock.txt");
        fs::write(&path, b"alpha\n").unwrap();
        let first = sys::open_file(&path, FileAccess::ReadWrite).unwrap();
        let second = sys::open_file(&path, FileAccess::ReadWrite).unwrap();

        let guard = FileLock::lock(&first).unwrap();
        let acquired = Arc::new(AtomicBool::new(false));
        let acquired_in_waiter = Arc::clone(&acquired);
        let waiter = thread::spawn(move || {
            let guard = FileLock::lock(&second).unwrap();
            acquired_in_waiter.store(true, Ordering::Release);
            guard.unlock().unwrap();
        });

        thread::sleep(Duration::from_millis(30));
        assert!(
            !acquired.load(Ordering::Acquire),
            "second handle acquired the lock while first guard still held it"
        );

        drop(guard);
        waiter.join().unwrap();
        assert!(acquired.load(Ordering::Acquire));
    }
}
