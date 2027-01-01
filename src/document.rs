// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Document domain: 13 single-responsibility functional submodules plus [`view`] and the opened
//! document [`Document`] directly providing full document functionality (`path`, `find`, `read`,
//! `edit`).

mod checksum;
mod chunk;
mod edit;
mod encoding;
mod fingerprint;
mod format;
mod layout;
mod matcher;
mod output;
mod search;
mod selection;
mod splice;
mod syntax;
mod view;

pub use chunk::ChunkReader;
pub use edit::{DocumentEdit, EditOptions};
pub use encoding::FileEncoding;
pub use format::FileFormat;
pub use output::RenderOptions;
pub use search::FindOptions;
pub use selection::{DocumentContent, ReadOptions};
pub use view::Pools;

use std::fmt;
use std::path::Path;

use crate::error::Error;

use layout::LineNumber;
use output::RecordSink;
use search::{FindOccurrences, FindTarget, SearchResult, Searcher};
use selection::{ReadComposer, SelectedContent};
use view::DocumentView;

/// An opened document borrowed from a [`Fingerpost`](crate::Fingerpost): run [`Document::find`],
/// [`Document::read`], or [`Document::edit`] on it. It keeps nothing read from the file; each
/// call scans it again.
pub struct Document<'f> {
    reader: ChunkReader,
    format: FileFormat,
    pools: &'f Pools,
}

impl<'f> Document<'f> {
    /// Creates an opened [`Document`] from the already-opened reader, resolved format, and
    /// shared pools owned by [`Fingerpost`](crate::Fingerpost).
    #[must_use]
    pub(super) fn new(reader: ChunkReader, format: FileFormat, pools: &'f Pools) -> Self {
        Self {
            reader,
            format,
            pools,
        }
    }
    /// The path the document was opened by, as it was given: the one its errors show.
    #[must_use]
    pub fn path(&self) -> &Path {
        self.reader.path()
    }

    /// Finds the patterns of `options` in this document: how many lines each is found on, and
    /// those lines, each once, after its number when `render_options` asks for line numbers,
    /// grouped by the smallest section they are in, the first 40 of a pattern read in and the
    /// rest by number, cut at the limit of `render_options`. A pattern found nowhere is a
    /// failure in the result. With the brief form there are no sections, so only a missing
    /// pattern can require a heading scan.
    ///
    /// When `options` asks for the sections of the hits (`whole`), the find runs as without
    /// them, and then each section the written lines are grouped under follows, read whole as
    /// [`Self::read`] gives a section by its heading without line numbers, in what the find
    /// output leaves of the limit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Matcher`] when a pattern does not compile, [`Error::Checksum`] when
    /// reading fails or the file changes during the call, or other [`Error`] variants if
    /// scanning or formatting fails.
    pub fn find(
        &self,
        options: &FindOptions<'_>,
        render_options: RenderOptions,
    ) -> Result<DocumentOccurrences, Error> {
        let view = self.view();
        let target = FindTarget::from_options(options)?;
        if !options.is_whole() || render_options.is_brief() {
            let found = Searcher::new(view, &target)
                .run(render_options)?
                .into_found();
            return Ok(DocumentOccurrences {
                found,
                sections: None,
            });
        }
        let result = Searcher::new(view, &target)
            .keep_layout(ReadComposer::SECTIONS_PLAN)
            .run(render_options)?;
        let sections = self.read_found_sections(&result, render_options.line_number(false))?;
        Ok(DocumentOccurrences {
            found: result.into_found(),
            sections,
        })
    }

    /// Reads the parts `options` points at in this document: each section, with its fingerprint
    /// when it is given whole, as many levels down as `options` says; the lines as their
    /// numbers are written; and the verification of each fingerprint. With no part pointed at,
    /// it is the outline of the file that is given, as many levels down as `options` says, not
    /// the file. When every part is a fingerprint, the read is a check of them.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when the file cannot be read, outlined, formatted, or changes during the
    /// call.
    pub fn read(
        &self,
        options: &ReadOptions<'_>,
        render_options: RenderOptions,
    ) -> Result<DocumentContent, Error> {
        selection::run(self.view(), options, render_options)
    }

    /// Makes the edits of `options` in this document and writes the file back, all of them or
    /// none.
    ///
    /// Everything that can fail short of the write itself, the lines read back, the new layout
    /// and the result among it, is done before the write: an error means that nothing was
    /// written, whichever step it comes from.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Edit`] when an edit option is invalid, or other [`Error`] variants when
    /// reading, scanning, splicing, formatting, or writing fails; each leaves the file as it was.
    pub fn edit(
        &self,
        options: &EditOptions<'_>,
        render_options: RenderOptions,
    ) -> Result<DocumentEdit, Error> {
        edit::run(self.view(), options, render_options)
    }

    /// Borrows this document's reader, format, and shared pools as a [`DocumentView`] for the
    /// lower functional submodules.
    #[must_use]
    fn view(&self) -> DocumentView<'_> {
        DocumentView::new(&self.reader, self.format, self.pools)
    }

    /// The sections the written lines of `result` are grouped under, each read whole, after
    /// `found` under the limit of `render_options`, as [`ReadComposer::compose_sections`]
    /// gives them; `None` when no written line is in a section with a heading.
    fn read_found_sections(
        &self,
        result: &SearchResult,
        render_options: RenderOptions,
    ) -> Result<Option<SelectedContent>, Error> {
        let view = self.view();
        let found = result.found();
        let heading_lines: Vec<LineNumber> = found.section_heading_lines().collect();
        if heading_lines.is_empty() {
            return Ok(None);
        }
        let written_size = if render_options.size_limit().is_some() {
            found.try_output_len()? as u64
        } else {
            0
        };
        if let Some(layout) = result.layout()
            && ReadComposer::layout_serves_sections(layout, &heading_lines)
        {
            return ReadComposer::from_view(view)
                .compose_sections(layout, heading_lines, render_options, written_size)
                .map(Some);
        }
        let layout = view.scan_layout(ReadComposer::SECTIONS_PLAN)?;
        if let Some(previous) = result.layout()
            && !layout.matches_previous_scan(previous)
        {
            return Err(self.reader.changed_error().into());
        }
        ReadComposer::from_view(view)
            .compose_sections(&layout, heading_lines, render_options, written_size)
            .map(Some)
    }
}

impl fmt::Debug for Document<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Document")
            .field("path", &self.reader.path())
            .field("format", &self.format)
            .field("encoding", &self.reader.specified_encoding())
            .finish_non_exhaustive()
    }
}

/// What [`Document::find`](crate::Document::find) gives: each pattern and its omissions,
/// the failures of the whole file and a shared excerpt, and, when asked for, the sections that
/// excerpt is grouped under, read whole after it all.
#[derive(Debug, Clone)]
pub struct DocumentOccurrences {
    found: FindOccurrences,
    sections: Option<SelectedContent>,
}

impl DocumentOccurrences {
    /// Whether a pattern failed, whether its item fits or not, or a failure concerns the
    /// whole file.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.found.has_failures()
    }

    /// The bytes `Display` writes for these occurrences, without formatting them.
    #[must_use]
    pub fn output_len(&self) -> usize {
        let found = self.found.output_len();
        found
            + self
                .sections
                .as_ref()
                .map_or(0, SelectedContent::output_len)
    }

    /// Writes the occurrences into `out`, piece by piece, as `Display` writes them, without
    /// going through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.write_records(&mut RecordSink::writing(out))
    }

    /// Writes or counts the occurrences, then the sections, into `out`.
    fn write_records<W: fmt::Write + ?Sized>(&self, out: &mut RecordSink<'_, W>) -> fmt::Result {
        self.found.write_records(out)?;
        if let Some(sections) = &self.sections {
            sections.write_records(out)?;
        }
        Ok(())
    }
}

impl fmt::Display for DocumentOccurrences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

#[cfg(test)]
mod fixture {
    use std::fmt::Write as _;
    use std::io::Write;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::thread;
    use std::time::Duration;

    use tempfile::TempDir;

    use crate::base::worker::WorkerPool;
    use crate::error::Error;
    use crate::fs;
    use crate::{DocumentOptions, Fingerpost};

    use super::Document;
    use super::checksum::ChecksumError;
    use super::chunk::{ChunkPool, ChunkReader};
    use super::encoding::FileEncoding;
    use super::format::FileFormat;
    use super::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, LineRange, ScanPlan, ScanScratchPool,
    };
    use super::output::{ExcerptBuffers, RenderOptions};
    use super::search::FindOptions;
    use super::selection::ReadOptions;

    /// A Markdown guide a result writes every kind of name and line of the file from: lines before
    /// the first heading, punctuation a pattern escapes, lines that end in CRLF, a heading with an
    /// apostrophe and one with a control character, a long line, and a last line without a
    /// newline. Each line but the headings has `pipe` or not, so `find` both hits and misses.
    pub const WRITTEN_GUIDE: &str = "\
preface before any heading\n\
version 1.2 of the pipe\n\
\n\
# Intro\n\
intro mentions the pipe\r\n\
second intro line\r\n\
\n\
## It's nested\n\
nested pipe line\n\
\n\
# Odd\u{1b}heading\n\
the pipe at the end of a line that runs on and on, and on and on, and on and on, and on\n\
last line without a newline";

    /// Length of each numbered line in [`numbered_file_bytes`], including the newline.
    pub const NUMBERED_LINE_LEN: usize = 64;

    /// Bytes of a numbered file of [`NUMBERED_LINE_LEN`]-byte lines that fills 8 MiB.
    pub const NUMBERED_FILE_BYTES: usize = 8 * 1024 * 1024;

    /// The options a result is written with where each way of writing it is tried: the default,
    /// `-b`, `-n` and both, with no limit and with limits that cut the output at once, midway,
    /// and late.
    #[must_use]
    pub fn each_render_options() -> Vec<RenderOptions> {
        let mut each = Vec::new();
        for limit in [None, Some(1), Some(120), Some(400)] {
            for (brief, line_number) in [(false, false), (true, false), (false, true), (true, true)]
            {
                each.push(
                    RenderOptions::new()
                        .limit(limit)
                        .brief(brief)
                        .line_number(line_number),
                );
            }
        }
        each
    }

    /// A `Fingerpost` held for one test. Documents opened from it borrow this value, so the
    /// pools drop when the test drops it.
    #[derive(Debug)]
    pub struct OpenedDocument {
        fingerpost: Fingerpost,
    }

    impl OpenedDocument {
        /// A holder of `fingerpost`.
        #[must_use]
        pub fn new(fingerpost: Fingerpost) -> Self {
            Self { fingerpost }
        }

        /// Opens the document at `path` from the `Fingerpost` this value holds.
        ///
        /// # Errors
        ///
        /// Returns the error of opening the file.
        pub fn open(&self, path: &Path) -> Result<Document<'_>, Error> {
            self.fingerpost.open(path)
        }

        /// Opens the document at `path` with per-file `options` from the `Fingerpost` this value
        /// holds.
        ///
        /// # Errors
        ///
        /// Returns the error of opening the file.
        pub fn open_with(
            &self,
            path: &Path,
            options: DocumentOptions<'_>,
        ) -> Result<Document<'_>, Error> {
            self.fingerpost.open_with(path, options)
        }
    }

    /// Opens the regular file at `path` for unit tests and settles its encoding via
    /// [`ChunkReader::from_file`] on one thread with no shared guess.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] when opening or reading the file fails or it changes
    /// during open, and [`Error::Encoding`] for a binary file.
    pub fn open_chunk_reader<P: AsRef<Path>>(
        path: P,
        encoding: Option<FileEncoding>,
    ) -> Result<ChunkReader, Error> {
        let path = path.as_ref();
        let (handle, metadata, entry_identity) = fs::open_file(path, fs::FileAccess::ReadOnly)
            .and_then(|handle| {
                let metadata = fs::file_metadata(&handle)?;
                let entry_identity = fs::symlink_identity(path)?;
                Ok((handle, metadata, entry_identity))
            })
            .map_err(|source| ChecksumError::Read {
                path: path.to_path_buf(),
                source,
            })?;
        ChunkReader::from_file(
            path.to_path_buf(),
            handle,
            metadata,
            entry_identity,
            encoding,
            1,
        )
    }

    /// Writes `text` to `name` inside a fresh temporary directory and returns `(dir, holder, path)`.
    #[must_use]
    pub fn opened(
        name: &str,
        text: &str,
        fingerpost: Fingerpost,
    ) -> (TempDir, OpenedDocument, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        (dir, OpenedDocument::new(fingerpost), path)
    }

    /// Runs plain `find`, whole-word `find`, and section `read` on `document`.
    #[must_use]
    pub fn find_sections_and_read(
        document: &Document<'_>,
        pattern: &str,
        heading: &str,
        limit: Option<u64>,
    ) -> (String, String, String) {
        let patterns = [pattern.to_owned()];
        let headings = [heading.to_owned()];
        let render = RenderOptions::new().limit(limit);
        let options = FindOptions::new(&patterns);
        let plain = document.find(&options, render).unwrap().to_string();
        let with = document
            .find(&options.whole(true), render)
            .unwrap()
            .to_string();
        let section = document
            .read(
                &ReadOptions::new().sections(&headings),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        (with, plain, section)
    }

    /// Bytes written to a file in a temporary directory and opened by a chunk reader in a given
    /// encoding. The reader is dropped, closing the file, before the directory is removed.
    #[derive(Debug)]
    pub struct ChunkFile {
        reader: ChunkReader,
        _dir: TempDir,
    }

    impl ChunkFile {
        /// Writes `bytes` to a new file and opens it in `encoding`.
        ///
        /// # Panics
        ///
        /// Panics if the file cannot be written or opened.
        #[must_use]
        pub fn write(bytes: &[u8], encoding: FileEncoding) -> Self {
            let dir = TempDir::new().unwrap();
            let path = dir.path().join("chunks.txt");
            std::fs::write(&path, bytes).unwrap();
            let reader = open_chunk_reader(&path, Some(encoding)).unwrap();
            Self { reader, _dir: dir }
        }

        /// The reader of the file.
        #[must_use]
        pub fn reader(&self) -> &ChunkReader {
            &self.reader
        }
    }

    /// UTF-8, the encoding the unit tests use unless a case says otherwise.
    #[must_use]
    pub fn utf8() -> FileEncoding {
        "utf-8".parse().unwrap()
    }

    /// Encodes `text` in `encoding`, panicking if any character cannot be written.
    ///
    /// # Panics
    ///
    /// Panics if `encoding` cannot write a character of `text`.
    #[must_use]
    pub fn encode_bytes(encoding: FileEncoding, text: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        let unmappable = encoding.encode_into(text, &mut bytes);
        assert!(
            unmappable.is_empty(),
            "encoding {} could not write {:?}",
            encoding.name(),
            unmappable
        );
        bytes
    }

    /// How many buffers `buffers` holds.
    #[must_use]
    pub fn held_buffer_count(buffers: &ExcerptBuffers) -> usize {
        (0..usize::MAX)
            .take_while(|&index| buffers.holds_slice(index, 0, 0))
            .count()
    }

    /// Writes numbered line `number` into `buf`: `L` then seven digits, padded to
    /// [`NUMBERED_LINE_LEN`] with `x` and a newline.
    pub fn push_numbered(buf: &mut Vec<u8>, number: u32) {
        let start = buf.len();
        write!(buf, "L{number:07} ").unwrap();
        buf.resize(start + NUMBERED_LINE_LEN - 1, b'x');
        buf.push(b'\n');
    }

    /// The text of numbered line `number`.
    #[must_use]
    pub fn numbered_line(number: u32) -> String {
        let mut bytes = Vec::new();
        push_numbered(&mut bytes, number);
        String::from_utf8(bytes).unwrap()
    }

    /// Bytes of a file of [`NUMBERED_FILE_BYTES`] filled with numbered lines.
    #[must_use]
    pub fn numbered_file_bytes() -> Vec<u8> {
        let mut bytes = Vec::with_capacity(NUMBERED_FILE_BYTES);
        let line_count = u32::try_from(NUMBERED_FILE_BYTES / NUMBERED_LINE_LEN).unwrap();
        for number in 1..=line_count {
            push_numbered(&mut bytes, number);
        }
        bytes
    }

    /// A file of more than 8 MiB, cut into chunks on any number of threads, with the pattern
    /// on every third line, twice on some, so that lines next to every chunk seam hold it;
    /// every fifth line ends with CRLF, and the last line holds the pattern and has no
    /// newline. With `nul`, a line in the middle holds a NUL and the pattern.
    #[must_use]
    pub fn chunked_brief_text(nul: bool) -> String {
        let mut text = String::new();
        let mut number = 0u32;
        while text.len() < 9 * 1024 * 1024 {
            number += 1;
            let hit = match number % 15 {
                0 => " €— and €—",
                3 | 6 | 9 | 12 => " €—",
                _ => "",
            };
            let ending = if number.is_multiple_of(5) {
                "\r\n"
            } else {
                "\n"
            };
            write!(text, "line {number}{hit} of the file{ending}").unwrap();
            if nul && number == 150_000 {
                text.push_str("a \0 in the middle €—\n");
            }
        }
        text.push_str("last €— without a newline");
        text
    }

    /// Scans `bytes` as UTF-8 in `format` with `plan`, on one thread.
    #[must_use]
    pub fn scan_utf8(bytes: &[u8], format: FileFormat, plan: ScanPlan) -> Layout {
        let file = ChunkFile::write(bytes, utf8());
        scan_reader(file.reader(), format, plan, 1)
    }

    /// Scans the file `reader` holds, on `threads` threads.
    #[must_use]
    pub fn scan_reader(
        reader: &ChunkReader,
        format: FileFormat,
        plan: ScanPlan,
        threads: usize,
    ) -> Layout {
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(NonZeroUsize::new(threads));
        let options = LayoutOptions { format, plan };
        LayoutScanner::new(reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    /// Waits until the system clock that stamps files has moved on, so that the next change
    /// of a file shows in its stamp.
    pub fn wait_for_another_stamp() {
        thread::sleep(Duration::from_millis(20));
    }

    /// Temporary files `StagedReplacement` writes beside the file it replaces.
    #[track_caller]
    pub fn assert_no_temporary_file(dir: &Path) {
        let needle = b".fingerpost-";
        for entry in std::fs::read_dir(dir).unwrap() {
            let name = entry.unwrap().file_name();
            let bytes = name.as_encoded_bytes();
            let found = bytes.windows(needle.len()).any(|window| window == needle);
            assert!(!found, "left behind {}", Path::new(&name).display());
        }
    }

    /// Joins `lines` with a newline after each, including the last.
    #[must_use]
    pub fn original_text(lines: &[&str]) -> String {
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    /// The inclusive line range from `start` to `end`.
    #[must_use]
    pub fn line_range(start: u32, end: u32) -> LineRange {
        LineRange::new(
            LineNumber::new(start).unwrap(),
            LineNumber::new(end).unwrap(),
        )
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::str::FromStr;
    use std::time::{Duration, SystemTime};

    use crate::document::output::RenderOptions;
    use crate::{DocumentOptions, Fingerpost};

    use super::fixture::{OpenedDocument, find_sections_and_read};
    use super::{FileEncoding, FileFormat, FindOptions, ReadOptions};

    #[test]
    fn find_whole_on_a_sparse_multi_chunk_file_still_writes_section_fingerprints() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("sparse.md");
        let mut text = String::from("# Notes\n");
        while text.len() < 9 * 1024 * 1024 {
            text.push_str("pad line xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
        }
        text.push_str("## Part\nsecond line\n");
        std::fs::write(&path, text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let patterns = ["second".to_owned()];
        let with = document
            .find(
                &FindOptions::new(&patterns).whole(true),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(with.contains(" fp="), "{with}");
        let (expected, plain, read_out) = find_sections_and_read(&document, "second", "Part", None);
        assert_eq!(with, format!("{plain}{read_out}"));
        assert_eq!(expected, with);
    }

    #[test]
    fn find_whole_on_a_sparse_layout_writes_the_section_file_bytes() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("sparse-whole.md");
        let mut text = String::from("# Notes\n");
        while text.len() < 9 * 1024 * 1024 {
            text.push_str("pad line xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
        }
        let parent = "## Parent\n\nUNIQUE_NEEDLE_XYZ parent hit\n\n### Child\n\nUNIQUE_NEEDLE_XYZ child hit\n\nmore child text\n";
        let child = "### Child\n\nUNIQUE_NEEDLE_XYZ child hit\n\nmore child text\n";
        text.push_str(parent);
        std::fs::write(&path, &text).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let patterns = ["UNIQUE_NEEDLE_XYZ".to_owned()];
        let output = document
            .find(
                &FindOptions::new(&patterns).whole(true),
                RenderOptions::new().limit(Some(220)),
            )
            .unwrap()
            .to_string();
        assert!(
            !output.contains("bytes=0"),
            "sparse --whole wrote bytes=0: {output}"
        );
        assert!(
            output.contains(&format!("bytes={} ## Parent", parent.len())),
            "{output}"
        );
        assert!(
            output.contains(&format!("bytes={} ### Child", child.len())),
            "{output}"
        );
        let file_bytes = std::fs::read(&path).unwrap();
        let parent_at = file_bytes
            .windows(parent.len())
            .rposition(|window| window == parent.as_bytes())
            .unwrap();
        let child_at = file_bytes
            .windows(child.len())
            .rposition(|window| window == child.as_bytes())
            .unwrap();
        assert_eq!(file_bytes.len() - parent_at, parent.len());
        assert_eq!(file_bytes.len() - child_at, child.len());
    }

    fn write_sparse_parent_hash_file() -> (tempfile::TempDir, std::path::PathBuf, u64) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("sparse-parent-hash.md");
        let parent_line = "# Parent\n";
        let mut text = String::from(parent_line);
        while text.len() < 9 * 1024 * 1024 {
            text.push_str("pad line xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\n");
        }
        text.push_str("### Child\n\nUNIQUE_NEEDLE_XYZ child hit\n\nmore child text\n");
        std::fs::write(&path, &text).unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(60 * 60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        (dir, path, parent_line.len() as u64)
    }

    #[test]
    fn find_whole_on_a_sparse_layout_matches_read_section_fingerprint() {
        let (_dir, path, _parent_len) = write_sparse_parent_hash_file();
        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let patterns = ["UNIQUE_NEEDLE_XYZ".to_owned()];

        let expected_section = document
            .read(
                &ReadOptions::new().sections(&["### Child".to_owned()]),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let expected_header = expected_section
            .lines()
            .find(|line| line.starts_with("@section ") && line.contains(" fp="))
            .unwrap();

        let control = document
            .find(
                &FindOptions::new(&patterns).whole(true),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        assert!(control.contains(expected_header), "{control}");
    }

    #[test]
    fn empty_encoding_name_is_detected() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "hello\n").unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost
            .open_with(&path, DocumentOptions::new().encoding(Some("")))
            .unwrap();
        assert_eq!(document.view().specified_encoding(), None);
    }

    #[test]
    fn known_encoding_name_becomes_that_encoding() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("notes.md");
        std::fs::write(&path, "hello\n").unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost
            .open_with(&path, DocumentOptions::new().encoding(Some("gbk")))
            .unwrap();
        let gbk = FileEncoding::from_str("gbk").unwrap();
        assert_eq!(document.view().specified_encoding(), Some(gbk));
        assert_eq!(gbk.name(), "GBK");
    }

    #[test]
    fn opened_documents_resolve_format_settings() {
        let dir = tempfile::TempDir::new().unwrap();
        let notes_md = dir.path().join("notes.md");
        let notes_txt = dir.path().join("notes.txt");
        std::fs::write(&notes_md, "# First\n").unwrap();
        std::fs::write(&notes_txt, "second\n").unwrap();
        let fingerpost = Fingerpost::new();
        let format_of = |options: DocumentOptions<'_>, path: &Path| {
            fingerpost.open_with(path, options).unwrap().view().format()
        };
        assert_eq!(
            format_of(DocumentOptions::new(), &notes_md),
            FileFormat::Markdown
        );
        assert_eq!(
            format_of(DocumentOptions::new().format(Some("text")), &notes_md),
            FileFormat::Plain,
        );
        assert_eq!(
            format_of(DocumentOptions::new().format(Some("markdown")), &notes_txt),
            FileFormat::Markdown,
        );

        let first = fingerpost.open(&notes_md).unwrap();
        let second = fingerpost.open(&notes_txt).unwrap();
        assert_eq!(first.view().format(), FileFormat::Markdown);
        assert_eq!(second.view().format(), FileFormat::Plain);
    }
}
