// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Platform-neutral value types for regular-file metadata: [`FsIdentity`], [`FileStamp`], and
//! [`FileMetadata`]. Their constructors are restricted to `crate::fs` so only OS primitives in
//! [`super::sys`] can produce them.

use std::time::SystemTime;

/// The identity of a filesystem object (a regular file, directory, device, or symbolic link): on
/// Unix the device number and the inode, on Windows the volume serial number and the file index.
/// Two handles or paths have equal identities exactly when they refer to the same object, so
/// comparing identities tells whether a path still names the file that was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FsIdentity {
    device_id: u64,
    node_id: u64,
}

impl FsIdentity {
    #[must_use]
    pub(super) const fn new(device_id: u64, node_id: u64) -> Self {
        Self { device_id, node_id }
    }
}

/// File length and timestamps: `mtime` and `ctime` on Unix, `LastWriteTime` and
/// `ChangeTime` on Windows. The change time can reveal a restored write time,
/// but two same-length writes within one clock tick can have identical stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    /// The length in bytes.
    len: u64,
    /// When the content was last written.
    modified: SystemTime,
    /// When metadata or status last changed, in nanoseconds from the system's own epoch, so it
    /// is only compared with another stamp.
    changed: i128,
}

impl FileStamp {
    #[must_use]
    pub(super) const fn new(len: u64, modified: SystemTime, changed: i128) -> Self {
        Self {
            len,
            modified,
            changed,
        }
    }

    /// The length in bytes.
    #[must_use]
    pub const fn len(self) -> u64 {
        self.len
    }
}

/// The identity and stamp of an open regular file, read together.
#[derive(Debug, Clone, Copy)]
pub struct FileMetadata {
    identity: FsIdentity,
    stamp: FileStamp,
}

impl FileMetadata {
    #[must_use]
    pub(super) const fn new(identity: FsIdentity, stamp: FileStamp) -> Self {
        Self { identity, stamp }
    }

    /// Which file it is.
    #[must_use]
    pub const fn identity(&self) -> FsIdentity {
        self.identity
    }

    /// Its length and times.
    #[must_use]
    pub const fn stamp(&self) -> FileStamp {
        self.stamp
    }
}
