// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opens a long document and addresses it by section and fingerprint: make a [`Fingerpost`],
//! open a [`Document`] from it, read its outline or a part of it, check that a part is
//! unchanged by reading its fingerprint, find words in it, and edit it. The results are values
//! whose `Display` is the output; the shells decide where to write them.
#![deny(missing_docs)]

pub mod error;
pub mod logger;

mod base;
mod document;
mod fs;

pub use document::{
    Document, DocumentContent, DocumentEdit, DocumentOccurrences, EditOptions, FindOptions,
    ReadOptions, RenderOptions,
};

use std::fmt;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::OnceLock;

use crate::document::{ChunkReader, FileEncoding, FileFormat, Pools};
use crate::error::{ChecksumError, Error};
use crate::fs::{FileAccess, FileMetadata};

// Only 64-bit targets are supported: `u32` widens to `usize` with `as` throughout the library.
const _: () = assert!(usize::BITS == 64);

/// Shared pools for opening and operating on documents: the thread pool, the pool of chunks,
/// and the scratch tables of the scans, one per active job. A shell makes one: the command line
/// for each command, the MCP server once at startup for every tool call. It keeps nothing read
/// from a file.
pub struct Fingerpost {
    threads: Option<NonZeroUsize>,
    pools: OnceLock<Pools>,
}

impl Fingerpost {
    /// Builds a [`Fingerpost`] with defaults: threads by the machine.
    /// Shared pools are initialized on first use and the thread pool is built the first time
    /// work is split; nothing is read from a file.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            threads: None,
            pools: OnceLock::new(),
        }
    }

    /// Sets the number of threads; `None` and `Some(0)` choose it by the machine.
    #[must_use]
    pub fn threads(mut self, threads: Option<usize>) -> Self {
        self.threads = threads.and_then(NonZeroUsize::new);
        self.pools = OnceLock::new();
        self
    }

    /// Opens the file at `path` with automatic encoding detection and the format taken from the
    /// file extension. Equivalent to `self.open_with(path, DocumentOptions::new())`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::EmptyPath`], [`Error::Open`], or [`Error::NotRegular`] when the path
    /// cannot be opened as a regular file, [`Error::Checksum`] when reading fails or the file
    /// changes during open, and [`Error::Encoding`] when its bytes are binary.
    pub fn open<P: AsRef<Path>>(&self, path: P) -> Result<Document<'_>, Error> {
        self.open_with(path, DocumentOptions::new())
    }

    /// Opens the file at `path` with the per-file `options`: validates the encoding and format
    /// names (encoding first, before touching the file system), uses them or detects the encoding
    /// and takes the format from the extension, checks that `path` is a regular file and settles
    /// its encoding from its start. Nothing is scanned until a command runs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encoding`] when the encoding name is not known or the file is binary,
    /// [`Error::Format`] when the format name is not known (encoding is checked first, before
    /// opening the file), [`Error::EmptyPath`], [`Error::Open`], or [`Error::NotRegular`] when
    /// the path cannot be opened as a regular file, and [`Error::Checksum`] when reading fails
    /// or the file changes during open.
    pub fn open_with<P: AsRef<Path>>(
        &self,
        path: P,
        options: DocumentOptions<'_>,
    ) -> Result<Document<'_>, Error> {
        let encoding = options.encoding.map(FileEncoding::from_str).transpose()?;
        let format = options.format.map(FileFormat::from_str).transpose()?;
        let path = path.as_ref();
        if path.as_os_str().is_empty() {
            return Err(Error::EmptyPath);
        }
        let (handle, metadata) =
            match fs::open_file(path, FileAccess::ReadOnly).and_then(|handle| {
                let metadata = fs::file_metadata(&handle)?;
                Ok((handle, metadata))
            }) {
                Ok(opened) => opened,
                Err(error) if fs::is_not_regular_file_error(&error) => {
                    return Err(Error::NotRegular {
                        path: path.to_path_buf(),
                    });
                }
                Err(source) => {
                    return Err(Error::Open {
                        path: path.to_path_buf(),
                        source,
                    });
                }
            };
        let entry_identity = match fs::symlink_identity(path) {
            Ok(identity) => identity,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(Error::Checksum(ChecksumError::Changed {
                    path: path.to_path_buf(),
                }));
            }
            Err(source) => {
                return Err(Error::Open {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        self.open_file(
            path.to_path_buf(),
            handle,
            metadata,
            entry_identity,
            encoding,
            format,
        )
    }

    fn open_file(
        &self,
        path: PathBuf,
        handle: std::fs::File,
        metadata: FileMetadata,
        entry_identity: fs::FsIdentity,
        encoding: Option<FileEncoding>,
        format: Option<FileFormat>,
    ) -> Result<Document<'_>, Error> {
        let pools = self.pools();
        let threads = pools.worker().threads().get();
        let reader =
            ChunkReader::from_file(path, handle, metadata, entry_identity, encoding, threads)?;
        let format = format.unwrap_or_else(|| FileFormat::from_path(reader.path()));
        Ok(Document::new(reader, format, pools))
    }

    fn pools(&self) -> &Pools {
        self.pools.get_or_init(|| Pools::new(self.threads))
    }
}

impl Default for Fingerpost {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Fingerpost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pools = self.pools();
        f.debug_struct("Fingerpost")
            .field("threads", &pools.worker().threads())
            .finish_non_exhaustive()
    }
}

/// Per-file settings for [`Fingerpost::open_with`]: the encoding name and format name, not yet
/// parsed.
///
/// `DocumentOptions::new()` is the default: encoding detected and format taken from the extension.
#[derive(Clone, Copy, Debug, Default)]
pub struct DocumentOptions<'a> {
    encoding: Option<&'a str>,
    format: Option<&'a str>,
}

impl<'a> DocumentOptions<'a> {
    /// Encoding detected and format taken from the extension.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the name of the encoding to read the file in; `None` and an empty name detect it.
    #[must_use]
    pub fn encoding(mut self, encoding: Option<&'a str>) -> Self {
        self.encoding = encoding.filter(|name| !name.is_empty());
        self
    }

    /// Sets the name of the format to read the file as; `None` takes it from the extension.
    /// An empty name is kept, and [`Fingerpost::open_with`] turns it down as not known.
    #[must_use]
    pub fn format(mut self, format: Option<&'a str>) -> Self {
        self.format = format;
        self
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use crate::document::{FileEncoding, FileFormat};
    use crate::error::{EncodingError, Error, FormatError};

    use super::{DocumentOptions, Fingerpost};

    fn assert_send_sync<T: Send + Sync>() {}

    const _: fn() = || {
        assert_send_sync::<Fingerpost>();
    };

    #[test]
    fn threads_zero_is_automatic() {
        let default_threads = Fingerpost::new().pools().worker().threads();
        assert_eq!(
            Fingerpost::new()
                .threads(Some(0))
                .pools()
                .worker()
                .threads(),
            default_threads
        );
        assert_eq!(
            Fingerpost::new().threads(None).pools().worker().threads(),
            default_threads
        );
        assert_eq!(
            Fingerpost::new()
                .threads(Some(2))
                .pools()
                .worker()
                .threads()
                .get(),
            2
        );
    }

    #[test]
    fn empty_encoding_name_is_not_given() {
        let empty = DocumentOptions::new().encoding(Some(""));
        assert_eq!(empty.encoding, None);
        let unset = DocumentOptions::new().encoding(None);
        assert_eq!(unset.encoding, None);
    }

    #[test]
    fn document_debug_names_the_path_and_the_settings() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "hello\n").unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost.open(&path).unwrap();
        let shown = format!("{document:?}");
        assert!(shown.contains("notes.md"), "{shown}");
        assert!(shown.contains("Markdown"), "{shown}");
    }

    #[test]
    fn missing_path_cannot_be_opened() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("missing.md");
        let fingerpost = Fingerpost::new();
        let error = fingerpost.open(&path).unwrap_err();
        let display = error.to_string();
        assert!(display.contains("cannot open file '"), "{display}");
        assert!(matches!(error, Error::Open { .. }), "{error}");
    }

    #[test]
    fn format_name_is_stored_and_validated_before_opening() {
        let unset = DocumentOptions::new().format(None);
        assert_eq!(unset.format, None);
        let named = DocumentOptions::new().format(Some("markdown"));
        assert_eq!(named.format, Some("markdown"));
        let empty = DocumentOptions::new().format(Some(""));
        assert_eq!(empty.format, Some(""));

        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("missing.md");
        let fingerpost = Fingerpost::new();
        for given in ["rst", ""] {
            let error = fingerpost
                .open_with(&missing, DocumentOptions::new().format(Some(given)))
                .unwrap_err();
            assert!(
                matches!(
                    error,
                    Error::Format(FormatError::Unknown { ref name }) if name == given
                ),
                "{error}"
            );
        }
    }

    #[test]
    fn unknown_encoding_name_is_an_encoding_error_before_opening() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("missing.md");
        let fingerpost = Fingerpost::new();
        let error = fingerpost
            .open_with(&missing, DocumentOptions::new().encoding(Some("nope")))
            .unwrap_err();
        assert!(
            matches!(
                error,
                Error::Encoding(EncodingError::Unknown { ref name }) if name == "nope"
            ),
            "{error}"
        );
    }

    #[test]
    fn open_with_checks_encoding_before_format_and_path() {
        let dir = tempfile::TempDir::new().unwrap();
        let missing = dir.path().join("missing.md");
        let fingerpost = Fingerpost::new();
        let error = fingerpost
            .open_with(
                &missing,
                DocumentOptions::new()
                    .encoding(Some("nope"))
                    .format(Some("rst")),
            )
            .unwrap_err();
        let unknown_encoding = FileEncoding::from_str("nope").unwrap_err().to_string();
        let unknown_format = FileFormat::from_str("rst").unwrap_err().to_string();
        assert!(
            matches!(
                error,
                Error::Encoding(EncodingError::Unknown { ref name }) if name == "nope"
            ),
            "{error}"
        );
        assert_eq!(error.to_string(), unknown_encoding);

        let format_error = fingerpost
            .open_with(&missing, DocumentOptions::new().format(Some("rst")))
            .unwrap_err();
        assert!(matches!(format_error, Error::Format(_)), "{format_error}");
        assert_eq!(format_error.to_string(), unknown_format);
    }

    #[test]
    fn one_fingerpost_opens_files_with_different_encodings_and_formats() {
        let dir = tempfile::TempDir::new().unwrap();
        let utf8 = dir.path().join("utf8.txt");
        let gbk = dir.path().join("gbk.md");
        std::fs::write(&utf8, "# Heading\nhello\n").unwrap();
        let (encoded, _, _) = encoding_rs::GBK.encode("# 标题\n内容\n");
        std::fs::write(&gbk, encoded).unwrap();

        let fingerpost = Fingerpost::new();
        let first = fingerpost
            .open_with(&utf8, DocumentOptions::new().format(Some("markdown")))
            .unwrap();
        let second = fingerpost
            .open_with(
                &gbk,
                DocumentOptions::new()
                    .encoding(Some("gbk"))
                    .format(Some("text")),
            )
            .unwrap();
        assert!(format!("{first:?}").contains("Markdown"));
        assert!(format!("{second:?}").contains("Plain"));
        assert!(format!("{second:?}").contains("GBK"));
    }

    #[test]
    fn debug_names_the_settings() {
        let fingerpost = Fingerpost::new().threads(Some(3));
        let shown = format!("{fingerpost:?}");
        assert!(shown.contains("threads: 3"), "{shown}");
    }
}
