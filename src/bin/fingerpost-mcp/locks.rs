// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-process path locks: calls that lock one file take turns, in the order they came; calls
//! that lock different files do not wait for one another.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard, PoisonError};

use tokio::sync::{Mutex, OwnedMutexGuard};

use crate::error::ToolError;

/// The calls that lock one file: its mutex, and how many of them hold it or wait for it.
#[derive(Debug, Default)]
struct Queue {
    mutex: Arc<Mutex<()>>,
    places: usize,
}

/// One queue for each file some call locks, by the target its path leads to. The table itself
/// is never locked across an await.
#[derive(Debug, Default)]
pub struct PathLocks {
    queues: std::sync::Mutex<HashMap<PathBuf, Queue>>,
}

impl PathLocks {
    /// Builds an empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Waits for the turn of this call on the file `path` leads to. Dropping the future leaves the
    /// queue.
    ///
    /// # Errors
    ///
    /// Returns `ToolError::TaskJoinFailed` when the blocking task that canonicalizes `path` does
    /// not finish.
    pub async fn acquire(self: &Arc<Self>, path: &Path) -> Result<LockedTarget, ToolError> {
        let key = Self::resolve_key(path).await?;
        let lock = self.wait_for_turn(&key).await;
        Ok(LockedTarget {
            path: path.to_path_buf(),
            lock,
        })
    }

    /// Canonicalizes `path` off the async threads to use as the queue key, falling back to `path`
    /// as given when canonicalization fails so opening the file reports the error uniformly.
    async fn resolve_key(path: &Path) -> Result<PathBuf, ToolError> {
        let given = path.to_path_buf();
        Ok(
            tokio::task::spawn_blocking(move || std::fs::canonicalize(&given).unwrap_or(given))
                .await?,
        )
    }

    async fn wait_for_turn(self: &Arc<Self>, target: &Path) -> HeldLock {
        let place = self.join_queue(target);
        let guard = Arc::clone(&place.mutex).lock_owned().await;
        HeldLock {
            _guard: guard,
            place,
        }
    }

    /// Takes a place in the queue for `target`, opening the queue for the first one.
    fn join_queue(self: &Arc<Self>, target: &Path) -> QueuePlace {
        let mut queues = self.lock_queues();
        let queue = queues.entry(target.to_path_buf()).or_default();
        queue.places += 1;
        QueuePlace {
            locks: Arc::clone(self),
            target: target.to_path_buf(),
            mutex: Arc::clone(&queue.mutex),
        }
    }

    /// Gives a place in the queue for `target` back, closing the queue after the last one.
    fn leave_queue(&self, target: PathBuf) {
        if let Entry::Occupied(mut queue) = self.lock_queues().entry(target) {
            queue.get_mut().places -= 1;
            if queue.get().places == 0 {
                queue.remove();
            }
        }
    }

    fn lock_queues(&self) -> MutexGuard<'_, HashMap<PathBuf, Queue>> {
        self.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The place of one call in the queue for `target`, from when it starts to wait until it lets go
/// of the lock.
#[derive(Debug)]
struct QueuePlace {
    locks: Arc<PathLocks>,
    target: PathBuf,
    mutex: Arc<Mutex<()>>,
}

impl Drop for QueuePlace {
    fn drop(&mut self) {
        self.locks.leave_queue(mem::take(&mut self.target));
    }
}

/// The lock of one file, held until dropped. The fields drop in order: the mutex is free before
/// the queue can close, so no second mutex for the file exists while this one is held.
#[derive(Debug)]
struct HeldLock {
    _guard: OwnedMutexGuard<()>,
    place: QueuePlace,
}

/// A file this call has locked, until dropped.
#[derive(Debug)]
pub struct LockedTarget {
    path: PathBuf,
    lock: HeldLock,
}

impl LockedTarget {
    /// The path to open for editing.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The queue key this lock holds (the canonicalized path when resolution succeeded, otherwise
    /// the original path).
    #[must_use]
    pub fn lock_key(&self) -> &Path {
        &self.lock.place.target
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use tokio::task::JoinHandle;

    use crate::error::ToolError;
    use crate::test_support::{runtime, wait_until};

    use super::{LockedTarget, PathLocks};

    /// How many calls hold or wait for the lock of `target`.
    pub(crate) fn place_count(locks: &PathLocks, target: &Path) -> usize {
        locks
            .lock_queues()
            .get(target)
            .map_or(0, |queue| queue.places)
    }

    fn target_of(path: &Path) -> PathBuf {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    }

    async fn acquire(locks: &Arc<PathLocks>, path: &Path) -> LockedTarget {
        locks.acquire(path).await.unwrap()
    }

    fn spawn_acquire(
        locks: &Arc<PathLocks>,
        path: &Path,
    ) -> JoinHandle<Result<LockedTarget, ToolError>> {
        let locks = Arc::clone(locks);
        let path = path.to_path_buf();
        tokio::spawn(async move { locks.acquire(&path).await })
    }

    /// The call for `second` stays queued until the lock `first` led to is let go.
    async fn assert_one_after_the_other(first: &Path, second: &Path) {
        let locks = Arc::new(PathLocks::new());
        let target = target_of(first);
        let held = acquire(&locks, first).await;
        assert_eq!(held.lock_key(), target);
        assert_eq!(place_count(&locks, &target), 1);

        let waiter = spawn_acquire(&locks, second);
        assert!(
            wait_until(|| place_count(&locks, &target) == 2).await,
            "{second:?} did not join the queue of {first:?}",
        );
        assert!(
            !waiter.is_finished(),
            "{second:?} was locked while {first:?} was held",
        );

        drop(held);
        let held = waiter.await.unwrap().unwrap();
        assert_eq!(held.lock_key(), target);
        assert_eq!(place_count(&locks, &target), 1);
        drop(held);
        assert!(locks.lock_queues().is_empty());
    }

    #[test]
    fn paths_to_one_file_are_locked_one_after_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.txt");
        std::fs::write(&path, b"same").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let dotted = dir.path().join("sub").join("..").join("same.txt");
        assert_eq!(target_of(&path), std::fs::canonicalize(&path).unwrap());

        runtime().block_on(async {
            assert_one_after_the_other(&path, &path).await;
            assert_one_after_the_other(&path, &dotted).await;
            assert_one_after_the_other(&dotted, &path).await;
        });
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn link_and_its_target_are_locked_one_after_the_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("target.txt");
        let link = dir.path().join("link.md");
        create_target(&path);
        make_link(&path, &link);

        runtime().block_on(async {
            assert_one_after_the_other(&path, &link).await;
            assert_one_after_the_other(&link, &path).await;
        });
    }

    #[test]
    fn different_paths_do_not_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first.txt");
        let second = dir.path().join("second.txt");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();

        runtime().block_on(async {
            let locks = Arc::new(PathLocks::new());
            let first_held = acquire(&locks, &first).await;
            let waiter = spawn_acquire(&locks, &second);
            assert!(
                wait_until(|| waiter.is_finished()).await,
                "a different path waited for the first lock",
            );
            let second_held = waiter.await.unwrap().unwrap();
            assert_eq!(place_count(&locks, first_held.lock_key()), 1);
            assert_eq!(place_count(&locks, second_held.lock_key()), 1);
        });
    }

    #[test]
    fn path_that_cannot_be_followed_is_locked_as_given() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.txt");
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"file").unwrap();
        let through_file = file.join("child.txt");

        runtime().block_on(async {
            for path in [missing, through_file, PathBuf::new()] {
                assert!(std::fs::canonicalize(&path).is_err());
                assert_eq!(target_of(&path), path);
                assert_one_after_the_other(&path, &path).await;
            }
        });
    }

    #[test]
    fn dropping_a_waiter_leaves_the_queue_and_the_next_one_gets_its_turn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("same.txt");
        std::fs::write(&path, b"same").unwrap();

        runtime().block_on(async {
            let locks = Arc::new(PathLocks::new());
            let held = acquire(&locks, &path).await;
            let target = held.lock_key().to_path_buf();
            let dropped = spawn_acquire(&locks, &path);
            assert!(wait_until(|| place_count(&locks, &target) == 2).await);
            let next = spawn_acquire(&locks, &path);
            assert!(wait_until(|| place_count(&locks, &target) == 3).await);

            dropped.abort();
            assert!(dropped.await.unwrap_err().is_cancelled());
            assert_eq!(place_count(&locks, &target), 2);
            assert!(!next.is_finished());

            drop(held);
            drop(next.await.unwrap().unwrap());
            assert!(locks.lock_queues().is_empty());
        });
    }

    #[cfg(unix)]
    fn create_target(path: &Path) {
        std::fs::write(path, b"target").unwrap();
    }

    /// A directory, so a junction can point at it without the symlink privilege.
    #[cfg(windows)]
    fn create_target(path: &Path) {
        std::fs::create_dir(path).unwrap();
    }

    #[cfg(unix)]
    fn make_link(target: &Path, link: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A directory junction. `symlink_file` returns 1314 without
    /// `SeCreateSymbolicLinkPrivilege`, and canonicalize follows a junction.
    #[cfg(windows)]
    fn make_link(target: &Path, link: &Path) {
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap_or_else(|error| panic!("mklink: {error}"));
        assert!(
            output.status.success(),
            "mklink /J: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
