// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Thin, platform-neutral filesystem capability layer: OS file primitives ([`sys`]), metadata
//! value types ([`metadata`]), and RAII guards for exclusive file locks ([`lock`]) and temporary
//! files ([`temp_file`]).

mod lock;
mod metadata;
mod sys;
mod temp_file;

pub use lock::FileLock;
pub use metadata::{FileMetadata, FileStamp, FsIdentity};
pub use sys::{
    FileAccess, copy_permissions_and_owner, file_metadata, identity, is_not_regular_file_error,
    open_file, read_exact_at, symlink_identity,
};
pub use temp_file::TempFile;
