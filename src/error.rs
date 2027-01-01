// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The call errors of the library: the pure leaf domain errors, the single flat root [`Error`],
//! and [`ErrorChain`] for formatting any call error and its cause chain.

use std::fmt::{self, Write as _};
use std::io;
use std::iter;
use std::panic::Location;
use std::path::{Path, PathBuf};

use crate::base::escape::Escape;

/// Displays a path in a single-line error message without changing the path
/// used for file access. Platform separators become `/`; on Unix a literal
/// backslash remains part of the file name.
#[must_use]
pub fn display_path(path: &Path) -> impl fmt::Display + '_ {
    path.escape()
}

/// The known binary format of [`EncodingError::KnownBinary`], recognized by its magic number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BinaryKind {
    /// `%PDF`.
    Pdf,
    /// `PK` and `03 04`: zip, also docx, xlsx and epub.
    Zip,
    /// `7F 45 4C 46`.
    Elf,
    /// `MZ`: a Windows program.
    WindowsProgram,
    /// `89 50 4E 47 0D 0A 1A 0A`.
    Png,
    /// `FF D8 FF`.
    Jpeg,
    /// `GIF87a` or `GIF89a`.
    Gif,
    /// `1F 8B`.
    Gzip,
    /// `SQLite format 3` and a NUL.
    Sqlite,
}

impl BinaryKind {
    /// The word the error writes for this format.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pdf => "PDF",
            Self::Zip => "zip",
            Self::Elf => "ELF",
            Self::WindowsProgram => "Windows program",
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Gzip => "gzip",
            Self::Sqlite => "SQLite",
        }
    }
}

impl fmt::Display for BinaryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Reading or verifying bytes of an opened document file failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ChecksumError {
    /// Reading the file or its metadata failed.
    #[error("cannot read file '{}'", display_path(.path))]
    Read {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of reading it.
        source: io::Error,
    },
    /// The file changed during the call: its stamp, length, or hashed bytes no longer match, a
    /// read came up short, or two adjacent chunks do not join.
    #[error("file '{}' changed while reading; run again", display_path(.path))]
    Changed {
        /// The path the file was given by.
        path: PathBuf,
    },
}

impl ChecksumError {
    /// The error of the file at `path` changing during the call.
    #[cold]
    #[must_use]
    pub(crate) fn changed(path: &Path) -> Self {
        Self::Changed {
            path: path.to_owned(),
        }
    }

    /// Maps an [`io::Error`] from reading `path` within its open-time length: a short read
    /// (`UnexpectedEof`) means the file changed.
    #[cold]
    #[must_use]
    pub(crate) fn from_io(path: &Path, source: io::Error) -> Self {
        if source.kind() == io::ErrorKind::UnexpectedEof {
            Self::changed(path)
        } else {
            Self::Read {
                path: path.to_owned(),
                source,
            }
        }
    }

    /// Whether this error indicates the file changed rather than an unrelated I/O failure.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        matches!(self, Self::Changed { .. })
    }
}

/// A call error about a document's text encoding or binary content. The `Display` is the sentence
/// after `error: `.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EncodingError {
    /// The encoding name is not one `FileEncoding` knows.
    #[error("unknown encoding '{name}'")]
    Unknown {
        /// The name as it was given.
        name: String,
    },
    /// The file starts with the magic number of a known binary format.
    #[error("file '{}' is binary ({kind}); convert it to text first", display_path(.path))]
    KnownBinary {
        /// The path the file was given by.
        path: PathBuf,
        /// The format the magic number shows.
        kind: BinaryKind,
    },
    /// The first 8192 bytes, decoded in the chosen encoding, hold a NUL or another control
    /// character.
    #[error("file '{}' is binary", display_path(.path))]
    Binary {
        /// The path the file was given by.
        path: PathBuf,
    },
    /// `edit` found a NUL after the first 8192 bytes.
    #[error("cannot write file '{}': binary data after the first 8192 bytes", display_path(.path))]
    UnexpectedNul {
        /// The path the file was given by.
        path: PathBuf,
    },
}

/// A call error about the format name. The `Display` is the sentence after `error: `.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FormatError {
    /// The format name is neither `markdown` nor `text`.
    #[error("unknown format '{name}'")]
    Unknown {
        /// The name as it was given.
        name: String,
    },
}

/// A parse failure selects heading lookup. Do not allocate a copy of the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum FingerprintError {
    /// A word is not in the word list.
    #[error("unknown word")]
    UnknownWord,
    /// Neither a short nor a long fingerprint.
    #[error("words missing or extra")]
    InvalidWordCount,
    /// The checksum does not match the preceding bits.
    #[error("check does not match")]
    ChecksumMismatch,
    /// The version is not one this build writes.
    #[error("unknown version")]
    UnsupportedVersion,
    /// The section's first line or line count is zero.
    #[error("no lines")]
    InvalidLineRange,
}

/// Maximum UTF-8 bytes of a pattern written verbatim in an error before truncating.
const MAX_DISPLAY_PATTERN_BYTES: usize = 120;

/// Formats a pattern for an error message, truncating long patterns at a UTF-8 character
/// boundary so multi-megabyte inputs do not flood stderr or MCP responses.
struct PatternSnippet<'a>(&'a str);

impl fmt::Display for PatternSnippet<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.len() <= MAX_DISPLAY_PATTERN_BYTES {
            return write!(f, "'{}'", self.0);
        }
        let mut cut = MAX_DISPLAY_PATTERN_BYTES;
        while cut > 0 && !self.0.is_char_boundary(cut) {
            cut -= 1;
        }
        let prefix = self.0.get(..cut).unwrap_or_default();
        write!(f, "'{prefix}…' ({} bytes)", self.0.len())
    }
}

/// A call error about the patterns to find: none was given, one is empty, one given as a
/// regular expression is not valid, or a non-regex pattern is too large to search. The
/// `Display` is the sentence after `error: `; why an expression is not valid is the source,
/// for the shell to write under `Caused by:`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MatcherError {
    /// `find` was given no pattern.
    #[error("no pattern provided")]
    MissingPattern,
    /// One pattern is an empty string.
    #[error("pattern cannot be empty")]
    EmptyPattern,
    /// A pattern given with `-r` is not a valid regular expression (or exceeded the regex
    /// engine's size limit).
    #[error("invalid regex pattern {}", PatternSnippet(.pattern))]
    InvalidRegex {
        /// The pattern as it was given.
        pattern: String,
        /// Why the regular expression does not compile.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A literal pattern (case-insensitive, whole-word, or whitespace phrase) is too large
    /// to compile into a matcher.
    #[error("pattern {} is too large to search", PatternSnippet(.pattern))]
    PatternTooLarge {
        /// The pattern as it was given.
        pattern: String,
    },
}

/// Validating the edits requested in an `edit` call failed before scanning the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EditError {
    /// `edit` was given no edit.
    #[error("no edit provided")]
    NoEdit,
    /// An edit's old text is empty.
    #[error("old text cannot be empty")]
    EmptyOld,
    /// The old text of an edit of every place has a line break.
    #[error("old text cannot contain line breaks when replacing all")]
    MultilineAllOld,
    /// The new text of an edit of every place has a line break.
    #[error("new text cannot contain line breaks when replacing all")]
    MultilineAllNew,
    /// The end of the passage of an edit is empty.
    #[error("end text cannot be empty")]
    EmptyEnd,
    /// The heading of an edit starts with `fp=`, or has the shape of a fingerprint without it,
    /// and does not decode.
    #[error("invalid fingerprint '{input}': {reason}")]
    InvalidFingerprint {
        /// The fingerprint as given.
        input: String,
        /// Why it does not decode.
        reason: FingerprintError,
    },
}

/// A call error of opening a document with [`Fingerpost`](crate::Fingerpost) or running `find`,
/// `read`, or `edit` on it: flat open/layout/write/format variants plus single-level transparent
/// wrappers around the five pure leaf errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The path is the empty string.
    #[error("path cannot be empty")]
    EmptyPath,
    /// The file cannot be opened: it does not exist, there is no permission, and so on.
    #[error("cannot open file '{}'", display_path(.path))]
    Open {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of opening it.
        source: io::Error,
    },
    /// The file opens, but the metadata of the handle says it is not a regular file, such as
    /// a directory.
    #[error("path '{}' is not a regular file", display_path(.path))]
    NotRegular {
        /// The path the file was given by.
        path: PathBuf,
    },
    /// The file has more lines than a file may have.
    #[error("file '{}' has more than {max_lines} lines", display_path(.path))]
    TooManyLines {
        /// The path the file was given by.
        path: PathBuf,
        /// The maximum number of lines a file may have.
        max_lines: u32,
    },
    /// An internal error: a line start does not fit the chunk's line table.
    #[error("internal error at {location}: line offset {offset} exceeds 24 bits")]
    LineOffsetOverflow {
        /// The byte offset from the start of the chunk.
        offset: u64,
        /// Where the scan tried to record this offset.
        location: &'static Location<'static>,
    },
    /// The file cannot be opened for writing or its symbolic links cannot be followed: it is
    /// read-only, there is no write permission, or it is not there.
    #[error("cannot open file '{}' for writing", display_path(.path))]
    NotWritable {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of opening it to write.
        source: io::Error,
    },
    /// A temporary file cannot be created in the file's directory, also when the directory is
    /// not writable.
    #[error("cannot create temporary file beside '{}'", display_path(.path))]
    CreateTemp {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of creating the temporary file.
        source: io::Error,
    },
    /// Writing, syncing, or swapping in the temporary file failed (the disk being full among
    /// the causes), or copying permission bits/owner or locking the original failed.
    #[error("cannot write file '{}'", display_path(.path))]
    Write {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of the step that failed.
        source: io::Error,
    },
    /// Formatting a record line internally failed.
    #[error("internal error: cannot format output")]
    OutputFormat(#[source] fmt::Error),
    /// Reading or verifying bytes of the file failed, or the file changed during the call.
    #[error(transparent)]
    Checksum(#[from] ChecksumError),
    /// The encoding name is not known, or the file is binary.
    #[error(transparent)]
    Encoding(#[from] EncodingError),
    /// The format name is not known.
    #[error(transparent)]
    Format(#[from] FormatError),
    /// A pattern is missing, empty, or cannot be compiled.
    #[error(transparent)]
    Matcher(#[from] MatcherError),
    /// An edit option is invalid.
    #[error(transparent)]
    Edit(#[from] EditError),
}

impl Error {
    /// Whether this error indicates the file changed during open or during a document operation.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        matches!(self, Self::Checksum(error) if error.is_changed())
    }
}

/// A call error laid out for the reader: `error:` and the error's own line, then, when it has
/// causes, a blank line, `Caused by:` and each cause with every line indented four spaces,
/// unnumbered. It follows `std::error::Report`; the end has no newline, the caller decides.
#[derive(Clone, Copy, Debug)]
pub struct ErrorChain<'a> {
    error: &'a dyn std::error::Error,
}

impl<'a> ErrorChain<'a> {
    /// The layout of `error` and its causes.
    #[must_use]
    pub fn new(error: &'a dyn std::error::Error) -> Self {
        Self { error }
    }
}

impl fmt::Display for ErrorChain<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "error: {}", self.error)?;
        if let Some(first) = self.error.source() {
            f.write_str("\n\nCaused by:")?;
            for cause in iter::successors(Some(first), |e| e.source()) {
                f.write_char('\n')?;
                CauseWriter::write(f, cause)?;
            }
        }
        Ok(())
    }
}

/// Writes one cause into `writer`: four spaces before each line that has text, none before an
/// empty line, ended by LF or CRLF, so no line ends in spaces. Control characters other than
/// tab, LF and CRLF are escaped so raw terminal escapes or lone CR never reach the caller.
struct CauseWriter<'a, W: ?Sized> {
    /// The writer to write to.
    writer: &'a mut W,
    /// Whether the next non-empty text on the current line needs four leading spaces.
    needs_indent: bool,
    /// Whether the previous byte was `\r`, held until the next byte shows if it is `\r\n`.
    pending_cr: bool,
}

impl<W: fmt::Write + ?Sized> CauseWriter<'_, W> {
    fn write(writer: &mut W, cause: &dyn std::error::Error) -> fmt::Result {
        let mut lines = CauseWriter {
            writer,
            needs_indent: true,
            pending_cr: false,
        };
        write!(lines, "{cause}")?;
        lines.flush_cr()
    }

    fn write_plain(&mut self, text: &str) -> fmt::Result {
        if text.is_empty() {
            return Ok(());
        }
        self.flush_cr()?;
        self.write_indent()?;
        self.writer.write_str(text)
    }

    fn flush_cr(&mut self) -> fmt::Result {
        if self.pending_cr {
            self.pending_cr = false;
            self.write_indent()?;
            self.writer.write_str("\\r")?;
        }
        Ok(())
    }

    fn write_indent(&mut self) -> fmt::Result {
        if self.needs_indent {
            self.writer.write_str("    ")?;
            self.needs_indent = false;
        }
        Ok(())
    }

    fn is_special(c: char) -> bool {
        c.is_ascii_control() && c != '\t'
    }
}

impl<W: fmt::Write + ?Sized> fmt::Write for CauseWriter<'_, W> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for part in text.split_inclusive(Self::is_special) {
            let mut chars = part.chars();
            let special = chars.next_back().filter(|&c| Self::is_special(c));
            let body = if special.is_some() {
                chars.as_str()
            } else {
                part
            };
            self.write_plain(body)?;
            match special {
                Some('\n') => {
                    if self.pending_cr {
                        self.pending_cr = false;
                        self.writer.write_str("\r\n")?;
                    } else {
                        self.writer.write_char('\n')?;
                    }
                    self.needs_indent = true;
                }
                Some('\r') => {
                    self.flush_cr()?;
                    self.pending_cr = true;
                }
                Some(c) => {
                    self.flush_cr()?;
                    self.write_indent()?;
                    write!(self.writer, "\\{:03o}", u32::from(c))?;
                }
                None => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::path::PathBuf;

    use super::{
        ChecksumError, EditError, EncodingError, Error, ErrorChain, FingerprintError, FormatError,
        MatcherError,
    };

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<Error>();
        assert_send_sync_static::<ChecksumError>();
        assert_send_sync_static::<EncodingError>();
        assert_send_sync_static::<FormatError>();
        assert_send_sync_static::<FingerprintError>();
        assert_send_sync_static::<MatcherError>();
        assert_send_sync_static::<EditError>();
    };

    #[test]
    fn error_paths_escape_line_breaks_and_preserve_file_name_characters() {
        let error = Error::NotRegular {
            path: PathBuf::from("docs\\line\nbreak.md"),
        };
        let expected = if cfg!(windows) {
            r"path 'docs/line\nbreak.md' is not a regular file"
        } else {
            r"path 'docs\line\nbreak.md' is not a regular file"
        };
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn root_error_preserves_display_and_source_transparently() {
        let path = PathBuf::from("notes/guide.md");
        let changed = Error::from(ChecksumError::Changed { path: path.clone() });
        let expected = format!("file '{}' changed while reading; run again", path.display());
        assert!(changed.is_changed(), "{changed:?}");
        assert_eq!(changed.to_string(), expected);
        assert!(std::error::Error::source(&changed).is_none());

        let no_edit = Error::from(EditError::NoEdit);
        assert!(!no_edit.is_changed(), "{no_edit:?}");
        assert_eq!(no_edit.to_string(), "no edit provided");
        assert!(std::error::Error::source(&no_edit).is_none());

        let fmt_err = Error::OutputFormat(fmt::Error);
        assert!(!fmt_err.is_changed(), "{fmt_err:?}");
        assert_eq!(fmt_err.to_string(), "internal error: cannot format output");
        assert!(std::error::Error::source(&fmt_err).is_some());
    }

    #[test]
    fn long_patterns_are_truncated_at_a_utf8_boundary_with_byte_count() {
        let pattern = "€".repeat(200);
        let error = MatcherError::PatternTooLarge { pattern };
        let rendered = error.to_string();
        assert!(rendered.contains("…' (600 bytes) is too large to search"));
        assert!(rendered.len() < 250, "{rendered}");
        assert!(!rendered.contains("regex"), "{rendered}");
    }

    /// An error whose text is its parts, each written by a `write_str` of its own.
    #[derive(Debug)]
    struct Parts(Vec<&'static str>);

    impl fmt::Display for Parts {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.0.iter().try_for_each(|part| f.write_str(part))
        }
    }

    impl std::error::Error for Parts {}

    /// An error with a text and a cause.
    #[derive(Debug)]
    struct Caused<E>(&'static str, E);

    impl<E> fmt::Display for Caused<E> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl<E: std::error::Error + 'static> std::error::Error for Caused<E> {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.1)
        }
    }

    /// Every way to cut `text` in two is written the same.
    #[track_caller]
    fn assert_cause(text: &'static str, expected: &str) {
        for cut in (0..=text.len()).filter(|&at| text.is_char_boundary(at)) {
            let (before, after) = text.split_at(cut);
            let error = Caused("root", Parts(vec![before, after]));
            assert_eq!(
                ErrorChain::new(&error).to_string(),
                format!("error: root\n\nCaused by:\n{expected}"),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn multi_line_cause_indents_text_lines_the_same_when_split() {
        assert_cause("\nalpha\n\nbeta", "\n    alpha\n\n    beta");
    }

    #[test]
    fn empty_line_that_ends_in_crlf_is_not_indented() {
        assert_cause("alpha\r\n\r\nbeta\r\n", "    alpha\r\n\r\n    beta\r\n");
    }

    #[test]
    fn control_characters_and_lone_cr_in_causes_are_escaped_across_splits() {
        assert_cause(
            "a\u{1b}[31mb\rc\u{07}d\u{7f}\r",
            r"    a\033[31mb\rc\007d\177\r",
        );
        assert_cause("\r", r"    \r");
        assert_cause("\tkeep\ttab\n", "    \tkeep\ttab\n");
    }

    #[test]
    fn several_causes_are_indented_the_same_without_numbers() {
        let error = Caused("outer", Caused("root", Parts(vec!["\nalpha\n\nbeta"])));
        assert_eq!(
            ErrorChain::new(&error).to_string(),
            "error: outer\n\nCaused by:\n    root\n\n    alpha\n\n    beta"
        );
    }
}
