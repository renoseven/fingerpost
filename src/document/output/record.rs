// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How one record line of output is written: flat and led by `@`, with the label of `@file`.

mod line_list;

use std::fmt;
use std::path::{Path, PathBuf};

use crate::base::escape::Escape;
use crate::document::encoding::FileEncoding;
use crate::document::fingerprint::{FingerprintState, FingerprintWords};
use crate::document::layout::{Layout, LineEnding, LineRange, Section, SectionSummary, WholeFile};
use crate::document::syntax::{
    AMBIGUOUS_PATH_FIELD, FINGERPRINT_PREFIX, LOOSE_FLAG, PARENT_KEY, STATE_KEY,
};
use crate::error::Error;

use super::DecimalInt;

use line_list::{LineList, LineListForm};

/// The label of `@file`, plain data: the file name, without its directory, and how the file
/// was read, each part only when it is written.
#[derive(Debug, Clone)]
pub struct FileLabel {
    file_name: PathBuf,
    encoding: Option<FileEncoding>,
    line_ending: Option<LineEnding>,
}

impl FileLabel {
    /// The label of the file at `path` as `layout` scanned it. It keeps the file name of
    /// `path` only. It keeps the encoding only when it is not UTF-8 or `encoding_specified`
    /// is true; and the line ending only when the layout covers the whole file and that
    /// ending is CRLF or mixed. A selected-section layout does not invent LF.
    #[must_use]
    pub fn new(layout: &Layout, path: &Path, encoding_specified: bool) -> Self {
        let encoding = *layout.encoding();
        let line_ending = layout.whole_file().map(WholeFile::line_ending);
        Self {
            file_name: PathBuf::from(path.file_name().unwrap_or_default()),
            encoding: (!encoding.is_utf8() || encoding_specified).then_some(encoding),
            line_ending: match line_ending {
                Some(LineEnding::Crlf | LineEnding::Mixed) => line_ending,
                Some(LineEnding::Lf) | None => None,
            },
        }
    }

    /// The `@file` record of this label, with only its file name and how the file was read
    /// filled in.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        Record {
            path: Some(&self.file_name),
            encoding: self.encoding,
            line_ending: self.line_ending,
            ..Record::new(RecordKind::File)
        }
    }
}

/// A section summary paired with its raw byte size in the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SizedSection {
    heading: SectionSummary,
    size: u64,
}

impl SizedSection {
    /// The section's heading and line range.
    #[must_use]
    pub fn heading(&self) -> &SectionSummary {
        &self.heading
    }

    /// The `@section 9-11 bytes=53 ### Fixed` record of the section.
    #[must_use]
    pub fn record(&self) -> Record<'_> {
        Record {
            byte_size: Some(self.size),
            ..Record::section(&self.heading)
        }
    }

    /// The `@section 9-11 ### Fixed` record of the section, without its size.
    #[must_use]
    pub fn heading_record(&self) -> Record<'_> {
        Record::section(&self.heading)
    }

    /// The `@more section 9-11 bytes=53 ### Fixed` record of an omitted section.
    #[must_use]
    pub fn more_record(&self) -> Record<'_> {
        Record::more_section_with_size(&self.heading, self.size)
    }

    /// The `@similar section 9-11 bytes=53 ### Fixed` record of a similar section.
    #[must_use]
    pub fn similar_record(&self) -> Record<'_> {
        Record {
            byte_size: Some(self.size),
            ..Record::similar_section(&self.heading)
        }
    }
}

impl From<&Section<'_>> for SizedSection {
    fn from(section: &Section<'_>) -> Self {
        Self {
            heading: SectionSummary::with_minimal_path(section),
            size: section.byte_size().unwrap_or(0),
        }
    }
}

/// One record line, plain data, flat: no indent, and a label at the end without quotes. The
/// fields after `kind` come in the order the record line writes them; an empty one is not
/// written.
///
/// `Record::new` gives a record with only its kind, and struct update syntax fills in the
/// rest: `Record { label: Some(heading), lines: &lines, ..Record::new(RecordKind::Section) }`.
#[derive(Clone, Copy)]
pub struct Record<'a> {
    /// The kind, written after `@`.
    pub kind: RecordKind,
    /// The word before the lines of `@more`, `@similar` and `@error`, such as `section` or
    /// `pattern`; also written alone, as in `@more text`.
    pub subject: Option<RecordSubject>,
    /// The lines, written plain after the kind, as in `77-205`, with adjacent ranges joined.
    pub lines: &'a [LineRange],
    /// Additional line ranges written right after `lines` as part of them, joined across
    /// the boundary without allocating a combined list.
    pub extra_lines: &'a [LineRange],
    /// Whether a list of lines that would leave out at least two joined segments between the
    /// first 64 and the last is written as the first 64 segments, `,…,`, the last segment, the
    /// total lines as `hits=`, and the first unwritten line as `next=`. Used on `@pattern`,
    /// `@more` and `@replaced` when a limit is set.
    pub summarize_lines: bool,
    /// The numbers of the edits a record of a call with several edits is about, from 1, in
    /// order, written as `edit=2` or `edit=1,2`; none is written when empty.
    pub edit_numbers: &'a [usize],
    /// How many of the edits of a call were written, and of how many, written as
    /// `applied=0 of=2`.
    pub applied: Option<AppliedCounts>,
    /// How an edit's old text differs from the one place of the file it is found at only
    /// loosely, written as `kind=`.
    pub mismatch: Option<MismatchKind>,
    /// How many lines a pattern of a find is found on, written as `hits=`, 0 included; not
    /// written again when a summarized list of lines already ends with it.
    pub found_line_count: Option<usize>,
    /// When summarizing, `hits=` uses this count instead of the physical line sum. Find
    /// wrapped hits set it to the number of match starts.
    pub summary_hits: Option<usize>,
    /// How many places an edit of every place of its old text replaced, written as `count=`.
    pub count: Option<usize>,
    /// How many places of the old text remain after all edits, written as `remaining=`.
    pub remaining: Option<usize>,
    /// The file size in bytes, written as `bytes=`.
    pub byte_size: Option<u64>,
    /// The two counts of the outline's `@more`.
    pub omitted_counts: Option<OmittedCounts>,
    /// The encoding the file was read in, written as `encoding=`.
    pub encoding: Option<FileEncoding>,
    /// The line ending of the file, written as `newline=`.
    pub line_ending: Option<LineEnding>,
    /// The fingerprint, written as `fp=…` from the words it was written in once.
    pub fingerprint: Option<&'a FingerprintWords>,
    /// The state checking found, written as `state=`.
    pub state: Option<FingerprintState>,
    /// How the heading line above the section checking found where it was, with the same
    /// lines, compares with the one its fingerprint kept, written as `parent=`.
    pub parent: Option<ParentState>,
    /// How many lines the lines after an edit moved by, written as `shift=`, 0 included.
    pub shift: Option<i64>,
    /// Whether an edit's text was found only once the line labels of its lines were taken
    /// off, written as `loose`.
    pub is_loose: bool,
    /// Whether even the full ancestor path cannot resolve back to this section alone,
    /// written as `path=ambiguous`.
    pub is_path_ambiguous: bool,
    /// The label, last but for the tail: the heading, the pattern or the text a record is
    /// about, written plain. An empty label is not written. When both `label` and `path` are
    /// set, `label` is written first.
    pub label: Option<&'a str>,
    /// The file name of `@file`, written plain after `label` when both are set. An empty
    /// path is not written.
    pub path: Option<&'a Path>,
    /// What ends the record, written through `Display`: typically `not found`, `not unique`
    /// or `not valid`, with the reason after a colon. [`Record::write_not_found`] writes the
    /// word `not found` for callers that assemble that ending themselves.
    pub tail: Option<&'a dyn fmt::Display>,
}

impl Record<'_> {
    /// A record of `kind`, with every other field empty.
    #[must_use]
    pub fn new(kind: RecordKind) -> Self {
        Self {
            kind,
            subject: None,
            lines: &[],
            extra_lines: &[],
            summarize_lines: false,
            edit_numbers: &[],
            applied: None,
            mismatch: None,
            found_line_count: None,
            summary_hits: None,
            count: None,
            remaining: None,
            byte_size: None,
            omitted_counts: None,
            encoding: None,
            line_ending: None,
            fingerprint: None,
            state: None,
            parent: None,
            shift: None,
            is_loose: false,
            is_path_ambiguous: false,
            label: None,
            path: None,
            tail: None,
        }
    }

    /// The `@pattern` record of `pattern`, found on `found_line_count` lines.
    #[must_use]
    pub fn pattern(pattern: &str, found_line_count: usize) -> Record<'_> {
        Record {
            label: Some(pattern),
            found_line_count: Some(found_line_count),
            ..Record::new(RecordKind::Pattern)
        }
    }

    /// A `@section` record of `heading`, with its name and lines.
    #[must_use]
    pub fn section(heading: &SectionSummary) -> Record<'_> {
        Record {
            is_path_ambiguous: heading.is_path_ambiguous(),
            label: heading.label(),
            lines: heading.as_line_range_slice(),
            ..Record::new(RecordKind::Section)
        }
    }

    /// A `@section` record of `heading` above text that starts with its heading line, with
    /// its lines; with its name only when the heading line alone does not lead back to it.
    #[must_use]
    pub fn section_above_heading(heading: &SectionSummary) -> Record<'_> {
        if heading.is_heading_unique() {
            Record {
                lines: heading.as_line_range_slice(),
                ..Record::new(RecordKind::Section)
            }
        } else {
            Self::section(heading)
        }
    }

    /// A `@more section` record of `heading`, with its name and lines.
    #[must_use]
    pub fn more_section(heading: &SectionSummary) -> Record<'_> {
        Record {
            subject: Some(RecordSubject::Section),
            ..Self::section(heading).with_kind(RecordKind::More)
        }
    }

    /// A `@more section` record of `heading`, with its name, lines, and size.
    #[must_use]
    pub fn more_section_with_size(heading: &SectionSummary, size: u64) -> Record<'_> {
        Record {
            byte_size: Some(size),
            ..Self::more_section(heading)
        }
    }

    /// A `@more text` record for `lines`.
    #[must_use]
    pub fn more_text(lines: &[LineRange]) -> Record<'_> {
        Record {
            subject: Some(RecordSubject::Text),
            lines,
            ..Record::new(RecordKind::More)
        }
    }

    /// A `@similar section` record of `heading`, with its name and lines.
    #[must_use]
    pub fn similar_section(heading: &SectionSummary) -> Record<'_> {
        Record {
            subject: Some(RecordSubject::Section),
            ..Self::section(heading).with_kind(RecordKind::Similar)
        }
    }

    /// Writes `not found`, the word that ends the `@error` of something not found. It is the
    /// only place the word is written.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_not_found<W: fmt::Write + ?Sized>(out: &mut W) -> fmt::Result {
        out.write_str("not found")
    }

    /// Writes `lines` as a record writes them: `79`, `5-613`, or `10,22-33,40`.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_lines<W: fmt::Write + ?Sized>(out: &mut W, lines: &[LineRange]) -> fmt::Result {
        let _ = LineList::new(lines, &[], false).write_into(out)?;
        Ok(())
    }

    /// The bytes `Display` writes for this record. Counting and writing share [`Self::emit`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::OutputFormat`] when a tail fails to format.
    pub fn output_len(&self) -> Result<usize, Error> {
        self.count_len().map_err(Error::OutputFormat)
    }

    /// Writes the record line into `out`, piece by piece, as `Display` writes it, without
    /// going through a formatter; only a `tail` is formatted. Counting uses the same
    /// [`Self::emit`] with a counting receiver.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of `tail`'s `Display`.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.emit(out)
    }

    /// The same fields with `kind` replaced.
    fn with_kind(mut self, kind: RecordKind) -> Self {
        self.kind = kind;
        self
    }

    /// Counts the UTF-8 bytes [`Self::emit`] writes into a counting receiver.
    fn count_len(&self) -> Result<usize, fmt::Error> {
        let mut len = 0;
        self.emit(&mut CountLen(&mut len))?;
        Ok(len)
    }

    /// Writes or counts this record through `out`. Field order, empty-field omission,
    /// summarized `hits=` and the sign of `shift=` live only here.
    fn emit<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        out.write_str("@")?;
        out.write_str(self.kind.as_str())?;
        if let Some(subject) = self.subject {
            out.write_str(" ")?;
            out.write_str(subject.as_str())?;
        }
        let mut has_omitted_lines = false;
        if !self.lines.is_empty() || !self.extra_lines.is_empty() {
            out.write_str(" ")?;
            has_omitted_lines = LineList::new(self.lines, self.extra_lines, self.summarize_lines)
                .with_found_line_count(self.summary_hits)
                .write_into(out)?
                == LineListForm::Summarized;
        }
        if let Some((first, rest)) = self.edit_numbers.split_first() {
            out.write_str(" edit=")?;
            DecimalInt::from(*first).write_into(out)?;
            for &number in rest {
                out.write_str(",")?;
                DecimalInt::from(number).write_into(out)?;
            }
        }
        if let Some(applied) = self.applied {
            out.write_str(" applied=")?;
            DecimalInt::from(applied.applied).write_into(out)?;
            out.write_str(" of=")?;
            DecimalInt::from(applied.total).write_into(out)?;
        }
        if let Some(mismatch) = self.mismatch {
            out.write_str(" kind=")?;
            out.write_str(mismatch.as_str())?;
        }
        if !has_omitted_lines && let Some(found_line_count) = self.found_line_count {
            out.write_str(" hits=")?;
            DecimalInt::from(found_line_count).write_into(out)?;
        }
        if let Some(count) = self.count {
            out.write_str(" count=")?;
            DecimalInt::from(count).write_into(out)?;
        }
        if let Some(remaining) = self.remaining {
            out.write_str(" remaining=")?;
            DecimalInt::from(remaining).write_into(out)?;
        }
        if let Some(byte_size) = self.byte_size {
            out.write_str(" bytes=")?;
            DecimalInt::from(byte_size).write_into(out)?;
        }
        if let Some(counts) = self.omitted_counts {
            out.write_str(" sections=")?;
            DecimalInt::from(counts.sections).write_into(out)?;
            out.write_str(" blocks=")?;
            DecimalInt::from(counts.blocks).write_into(out)?;
        }
        if let Some(encoding) = self.encoding {
            out.write_str(" encoding=")?;
            out.write_str(encoding.name())?;
        }
        if let Some(line_ending) = self.line_ending {
            out.write_str(" newline=")?;
            out.write_str(line_ending.as_str())?;
        }
        self.emit_suffix(out)
    }

    /// Writes the trailing protocol fields (fingerprint, state, parent, shift, flags, label,
    /// path, and free-form tail) and ends the record with a newline.
    fn emit_suffix<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        if let Some(fingerprint) = self.fingerprint {
            out.write_str(" ")?;
            out.write_str(FINGERPRINT_PREFIX)?;
            fingerprint.write_into(out)?;
        }
        if let Some(state) = self.state {
            out.write_str(" ")?;
            out.write_str(STATE_KEY)?;
            out.write_str(state.as_str())?;
        }
        if let Some(parent) = self.parent {
            out.write_str(" ")?;
            out.write_str(PARENT_KEY)?;
            out.write_str(parent.as_str())?;
        }
        if let Some(shift) = self.shift {
            out.write_str(" shift=")?;
            if shift < 0 {
                out.write_str("-")?;
            }
            DecimalInt::from(shift.unsigned_abs()).write_into(out)?;
        }
        if self.is_loose {
            out.write_str(" ")?;
            out.write_str(LOOSE_FLAG)?;
        }
        if self.is_path_ambiguous {
            out.write_str(" ")?;
            out.write_str(AMBIGUOUS_PATH_FIELD)?;
        }
        if let Some(name) = self.label.filter(|label| !label.is_empty()) {
            out.write_str(" ")?;
            write!(out, "{}", name.escape())?;
        }
        if let Some(path) = self.path.filter(|path| !path.as_os_str().is_empty()) {
            out.write_str(" ")?;
            write!(out, "{}", path.escape())?;
        }
        if let Some(tail) = self.tail {
            out.write_str(" ")?;
            write!(out, "{tail}")?;
        }
        out.write_str("\n")
    }
}

impl fmt::Display for Record<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

impl fmt::Debug for Record<'_> {
    /// The fields of the record; the tail, a `dyn Display` that writes on demand, only as
    /// whether there is one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("kind", &self.kind)
            .field("subject", &self.subject)
            .field("lines", &self.lines)
            .field("extra_lines", &self.extra_lines)
            .field("summarize_lines", &self.summarize_lines)
            .field("edit_numbers", &self.edit_numbers)
            .field("applied", &self.applied)
            .field("mismatch", &self.mismatch)
            .field("found_line_count", &self.found_line_count)
            .field("summary_hits", &self.summary_hits)
            .field("count", &self.count)
            .field("remaining", &self.remaining)
            .field("byte_size", &self.byte_size)
            .field("omitted_counts", &self.omitted_counts)
            .field("encoding", &self.encoding)
            .field("line_ending", &self.line_ending)
            .field("fingerprint", &self.fingerprint)
            .field("state", &self.state)
            .field("parent", &self.parent)
            .field("shift", &self.shift)
            .field("is_loose", &self.is_loose)
            .field("is_path_ambiguous", &self.is_path_ambiguous)
            .field("label", &self.label)
            .field("path", &self.path)
            .field("has_tail", &self.tail.is_some())
            .finish_non_exhaustive()
    }
}

/// Where a result's records and the lines of the file under them go: written into a sink `W`
/// piece by piece, or counted in bytes without writing.
pub struct RecordSink<'a, W: fmt::Write + ?Sized> {
    dest: SinkDest<'a, W>,
}

impl<'a, W: fmt::Write + ?Sized> RecordSink<'a, W> {
    /// Writes each record and line into `out`.
    #[must_use]
    pub fn writing(out: &'a mut W) -> Self {
        Self {
            dest: SinkDest::Write(out),
        }
    }

    /// The writer, when this sink writes rather than counts.
    pub fn writer(&mut self) -> Option<&mut W> {
        match &mut self.dest {
            SinkDest::Write(out) => Some(*out),
            SinkDest::Count(_) => None,
        }
    }

    /// Whether this sink counts bytes rather than writing them.
    #[must_use]
    pub fn is_counting(&self) -> bool {
        matches!(self.dest, SinkDest::Count(_))
    }

    /// Adds `size` to the count, when this sink counts rather than writes.
    pub fn add_count(&mut self, size: usize) {
        if let SinkDest::Count(len) = &mut self.dest {
            **len += size;
        }
    }

    /// Writes or counts `record`.
    ///
    /// # Errors
    ///
    /// Returns the error of the sink when writing, or of a failing tail.
    pub fn write(&mut self, record: &Record<'_>) -> fmt::Result {
        match &mut self.dest {
            SinkDest::Write(out) => record.write_into(*out),
            SinkDest::Count(len) => {
                **len += record.count_len()?;
                Ok(())
            }
        }
    }
}

impl RecordSink<'_, dyn fmt::Write> {
    /// Counts into `len`.
    #[must_use]
    pub fn counting(len: &mut usize) -> RecordSink<'_, dyn fmt::Write> {
        RecordSink {
            dest: SinkDest::Count(len),
        }
    }

    /// The UTF-8 bytes `write` writes, counted by handing it a counting sink. Fails when a
    /// record's tail fails to format, rather than reporting 0.
    ///
    /// # Errors
    ///
    /// Returns the error of measuring or formatting a record line.
    pub fn try_count_bytes(
        write: impl FnOnce(&mut RecordSink<'_, dyn fmt::Write>) -> fmt::Result,
    ) -> Result<usize, fmt::Error> {
        let mut len = 0;
        write(&mut RecordSink::counting(&mut len))?;
        Ok(len)
    }

    /// Capacity hint: the counted bytes, or 0 when formatting fails. Budget paths use
    /// [`Self::try_count_bytes`] instead.
    #[must_use]
    pub fn count_bytes_or_zero(
        write: impl FnOnce(&mut RecordSink<'_, dyn fmt::Write>) -> fmt::Result,
    ) -> usize {
        Self::try_count_bytes(write).unwrap_or(0)
    }
}

impl<W: fmt::Write + ?Sized> fmt::Debug for RecordSink<'_, W> {
    /// Which of the two it is, and the count so far; the sink is not shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.dest {
            SinkDest::Write(_) => f.debug_tuple("Write").finish_non_exhaustive(),
            SinkDest::Count(len) => f.debug_tuple("Count").field(*len).finish(),
        }
    }
}

enum SinkDest<'a, W: fmt::Write + ?Sized> {
    Write(&'a mut W),
    Count(&'a mut usize),
}

/// Counts the bytes written, without keeping them.
struct CountLen<'a>(&'a mut usize);

impl fmt::Write for CountLen<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        *self.0 += text.len();
        Ok(())
    }
}

/// The kind of a record, the word after `@`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordKind {
    /// `@file`: the file.
    File,
    /// `@section`: a section.
    Section,
    /// `@block`: a block.
    Block,
    /// `@lines`: a run of lines.
    Lines,
    /// `@pattern`: a pattern of a find.
    Pattern,
    /// `@text`: the lines of the file follow.
    Text,
    /// `@removed`: lines gone or deleted.
    Removed,
    /// `@edited`: the lines an edit takes up now.
    Edited,
    /// `@saved`: the edit is written, and the text below is what the file holds now.
    Saved,
    /// `@replaced`: the lines an edit of every place of its old text replaced it on.
    Replaced,
    /// `@write`: how many of the edits of a call were written.
    Write,
    /// `@more`: what was not written.
    More,
    /// `@error`: not found, not valid, or failed.
    Error,
    /// `@similar`: the heading most like the one asked for.
    Similar,
}

impl RecordKind {
    /// The word written after `@`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Section => "section",
            Self::Block => "block",
            Self::Lines => "lines",
            Self::Pattern => "pattern",
            Self::Text => "text",
            Self::Removed => "removed",
            Self::Edited => "edited",
            Self::Saved => "saved",
            Self::Replaced => "replaced",
            Self::Write => "write",
            Self::More => "more",
            Self::Error => "error",
            Self::Similar => "similar",
        }
    }
}

/// The word before the lines of a record, the thing the record is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RecordSubject {
    /// `section`: a section.
    Section,
    /// `text`: lines of the file.
    Text,
    /// `lines`: line numbers asked for.
    Lines,
    /// `pattern`: a pattern of a find.
    Pattern,
    /// `old`: the text an edit looks for.
    Old,
    /// `new`: the new text.
    New,
    /// `end`: the end of the passage an edit takes.
    End,
}

impl RecordSubject {
    /// The word written in the record.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Section => "section",
            Self::Text => "text",
            Self::Lines => "lines",
            Self::Pattern => "pattern",
            Self::Old => "old",
            Self::New => "new",
            Self::End => "end",
        }
    }
}

/// How an edit's old text differs from the one place of the file it is found at only loosely,
/// the word after `kind=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MismatchKind {
    /// `whitespace`: in its whitespace only.
    Whitespace,
}

impl MismatchKind {
    /// The word written after `kind=`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whitespace => "whitespace",
        }
    }
}

/// How the heading line above a section checked where it was, with the same lines, compares
/// with the one its fingerprint kept, the word after `parent=`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ParentState {
    /// `different`: its digest is not the one kept.
    Different,
}

impl ParentState {
    /// The word written after `parent=`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Different => "different",
        }
    }
}

/// The two counts of the outline's `@more`: the sections and blocks not listed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct OmittedCounts {
    /// The sections not listed.
    pub sections: usize,
    /// The blocks not listed.
    pub blocks: usize,
}

/// The two counts of `@write`: the edits of a call that were written, and all its edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AppliedCounts {
    /// The edits written.
    pub applied: usize,
    /// The edits of the call.
    pub total: usize,
}

#[cfg(test)]
mod tests {
    use std::fmt;
    use std::num::NonZeroUsize;
    use std::path::Path;
    use std::str::FromStr;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::encoding::FileEncoding;
    use crate::document::fingerprint::{Fingerprint, FingerprintState, FingerprintWords};
    use crate::document::fixture::{ChunkFile, line_range};
    use crate::document::format::FileFormat;
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::{
        LayoutOptions, LayoutScanner, LineEnding, LineNumber, LineRange, ScanPlan, SectionSummary,
    };
    use crate::error::Error;

    use super::{
        AppliedCounts, MismatchKind, OmittedCounts, ParentState, Record, RecordKind, RecordSink,
        RecordSubject,
    };

    /// The words of the fingerprint of the one section of `# hello`.
    fn section_words() -> FingerprintWords {
        let file = ChunkFile::write(b"# hello\n", FileEncoding::from_str("utf-8").unwrap());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        Fingerprint::from_section(&layout.section_starting_at(LineNumber::FIRST).unwrap())
            .unwrap()
            .to_words()
    }

    /// The record line as `Display` writes it, after checking that `write_into` writes the
    /// same bytes and `output_len` counts them.
    #[track_caller]
    fn written(record: &Record<'_>) -> String {
        let display = record.to_string();
        let mut direct = String::new();
        record.write_into(&mut direct).unwrap();
        assert_eq!(direct, display);
        assert_eq!(record.output_len().unwrap(), display.len());
        display
    }

    #[test]
    fn record_writes_each_kind_directly_as_display_writes_it() {
        let words = section_words();
        let fingerprint = words.to_string();
        let lines = [line_range(2, 4), line_range(5, 5), line_range(9, 9)];
        let tail: &dyn fmt::Display = &"not found";
        let kinds = [
            RecordKind::File,
            RecordKind::Section,
            RecordKind::Block,
            RecordKind::Lines,
            RecordKind::Pattern,
            RecordKind::Text,
            RecordKind::Removed,
            RecordKind::Edited,
            RecordKind::Saved,
            RecordKind::Replaced,
            RecordKind::Write,
            RecordKind::More,
            RecordKind::Error,
            RecordKind::Similar,
        ];
        for kind in kinds {
            let word = kind.as_str();
            assert_eq!(written(&Record::new(kind)), format!("@{word}\n"));
            let named = Record {
                subject: Some(RecordSubject::Section),
                label: Some("it's\u{1b}"),
                lines: &lines,
                summarize_lines: true,
                fingerprint: Some(&words),
                state: Some(FingerprintState::Moved),
                tail: Some(tail),
                ..Record::new(kind)
            };
            assert_eq!(
                written(&named),
                format!("@{word} section 2-5,9 fp={fingerprint} state=moved it's\\033 not found\n")
            );
            let counted = Record {
                path: Some(Path::new("dir/it's.md")),
                lines: &lines[..1],
                edit_numbers: &[12],
                byte_size: Some(1234),
                omitted_counts: Some(OmittedCounts {
                    sections: 3,
                    blocks: 10,
                }),
                encoding: Some(FileEncoding::from_str("gbk").unwrap()),
                line_ending: Some(LineEnding::Mixed),
                shift: Some(-10),
                is_loose: true,
                ..Record::new(kind)
            };
            assert_eq!(
                written(&counted),
                format!(
                    "@{word} 2-4 edit=12 bytes=1234 sections=3 blocks=10 encoding=GBK newline=mixed shift=-10 loose dir/it's.md\n"
                )
            );
        }
    }

    #[test]
    fn record_writes_a_record_line_in_field_order() {
        let words = section_words();
        let encoding = FileEncoding::from_str("utf-8").unwrap();
        assert_eq!(encoding.name(), "UTF-8");
        let lines = [line_range(1, 3), line_range(4, 4)];
        let tail: &dyn fmt::Display = &"not unique";
        let record = Record {
            label: Some("a'b\n"),
            path: Some(Path::new("doc.md")),
            lines: &lines,
            edit_numbers: &[2],
            applied: Some(AppliedCounts {
                applied: 0,
                total: 3,
            }),
            mismatch: Some(MismatchKind::Whitespace),
            count: Some(5),
            byte_size: Some(12),
            omitted_counts: Some(OmittedCounts {
                sections: 2,
                blocks: 1,
            }),
            encoding: Some(encoding),
            line_ending: Some(LineEnding::Crlf),
            fingerprint: Some(&words),
            state: Some(FingerprintState::Changed),
            shift: Some(3),
            is_loose: true,
            tail: Some(tail),
            ..Record::new(RecordKind::Edited)
        };
        let mut expected = String::from(
            "@edited 1-4 edit=2 applied=0 of=3 kind=whitespace count=5 bytes=12 sections=2 blocks=1 \
             encoding=UTF-8 newline=crlf fp=",
        );
        expected.push_str(&words.to_string());
        expected.push_str(r" state=changed shift=3 loose a'b\n doc.md not unique");
        expected.push('\n');
        assert_eq!(written(&record), expected);
    }

    #[test]
    fn record_writes_parent_different_right_after_the_state_and_only_when_set() {
        let lines = [line_range(5, 6)];
        let same = Record {
            lines: &lines,
            state: Some(FingerprintState::Same),
            label: Some("# 1.1.1 > ## Fixed"),
            ..Record::new(RecordKind::Section)
        };
        assert_eq!(
            written(&same),
            "@section 5-6 state=same # 1.1.1 > ## Fixed\n"
        );
        let under_another_parent = Record {
            parent: Some(ParentState::Different),
            shift: Some(0),
            is_path_ambiguous: true,
            ..same
        };
        assert_eq!(
            written(&under_another_parent),
            "@section 5-6 state=same parent=different shift=0 path=ambiguous # 1.1.1 > ## Fixed\n"
        );
    }

    #[test]
    fn record_summarizes_line_tables_longer_than_66_segments() {
        let ranges: Vec<LineRange> = (0..67)
            .map(|i| {
                let start = i * 3 + 1;
                if i == 0 {
                    line_range(start, start + 1)
                } else {
                    line_range(start, start)
                }
            })
            .collect();
        let exact_64 = Record {
            label: Some("hit"),
            lines: &ranges[..64],
            summarize_lines: true,
            ..Record::new(RecordKind::Pattern)
        };
        let exact_text = written(&exact_64);
        assert!(!exact_text.contains('…'), "{exact_text}");
        assert!(!exact_text.contains("hits="), "{exact_text}");
        let exact_66 = Record {
            lines: &ranges[..66],
            ..exact_64
        };
        let exact_text = written(&exact_66);
        assert!(!exact_text.contains('…'), "{exact_text}");
        assert!(exact_text.ends_with(",193,196 hit\n"), "{exact_text}");

        let summarized = Record {
            label: Some("hit"),
            lines: &ranges,
            summarize_lines: true,
            ..Record::new(RecordKind::Pattern)
        };
        let text = written(&summarized);
        assert!(text.contains(",…,199 hits=68 next=193 hit\n"), "{text}");

        let full = Record {
            label: Some("hit"),
            lines: &ranges,
            summarize_lines: false,
            ..Record::new(RecordKind::Pattern)
        };
        let full_text = written(&full);
        assert!(!full_text.contains('…'), "{full_text}");
        assert!(full_text.ends_with(",193,196,199 hit\n"), "{full_text}");

        let split = Record {
            subject: Some(RecordSubject::Text),
            lines: &ranges[..1],
            extra_lines: &ranges[1..],
            summarize_lines: true,
            ..Record::new(RecordKind::More)
        };
        let split_text = written(&split);
        assert!(
            split_text.contains(",…,199 hits=68 next=193\n"),
            "{split_text}"
        );
    }

    #[test]
    fn record_joins_ranges_adjacent_across_the_two_slices_before_summarizing() {
        let ranges: Vec<LineRange> = (0..68).map(|i| line_range(i * 2 + 1, i * 2 + 1)).collect();
        let mut across = ranges.clone();
        across[32] = line_range(65, 66);
        let joined_64 = Record {
            subject: Some(RecordSubject::Text),
            lines: &across[..33],
            extra_lines: &across[33..65],
            found_line_count: Some(66),
            summarize_lines: true,
            ..Record::new(RecordKind::More)
        };
        let text = written(&joined_64);
        assert!(text.contains(",65-67,"), "{text}");
        assert!(!text.contains('…'), "{text}");
        assert!(text.ends_with(",129 hits=66\n"), "{text}");

        let joined_67 = Record {
            extra_lines: &across[33..],
            ..joined_64
        };
        let text = written(&joined_67);
        assert!(text.contains(",65-67,"), "{text}");
        assert!(text.ends_with(",…,135 hits=69 next=131\n"), "{text}");
        assert_eq!(text.matches("hits=").count(), 1, "{text}");
    }

    #[test]
    fn record_sink_counts_utf8_bytes_and_zero_in_all_when_a_tail_fails() {
        struct FailingTail;
        impl fmt::Display for FailingTail {
            fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
                Err(fmt::Error)
            }
        }
        let lines = [line_range(3, 4)];
        let named = Record {
            label: Some("marker «§» …"),
            lines: &lines,
            ..Record::new(RecordKind::Section)
        };
        let display = written(&named);
        assert!(display.len() > display.chars().count());
        let counted = RecordSink::<dyn fmt::Write>::count_bytes_or_zero(|out| {
            out.write(&named)?;
            out.write(&named)
        });
        assert_eq!(counted, display.len() * 2);

        let failing = Record {
            tail: Some(&FailingTail),
            ..named
        };
        assert!(matches!(failing.output_len(), Err(Error::OutputFormat(_))));
        let counted = RecordSink::<dyn fmt::Write>::count_bytes_or_zero(|out| {
            out.write(&named)?;
            out.write(&failing)?;
            out.write(&named)
        });
        assert_eq!(counted, 0);
    }

    #[test]
    fn record_writes_hits_once_and_zero_too() {
        let none = Record {
            label: Some("hit"),
            found_line_count: Some(0),
            ..Record::new(RecordKind::Pattern)
        };
        assert_eq!(written(&none), "@pattern hits=0 hit\n");
        let ranges: Vec<LineRange> = (0..67).map(|i| line_range(i * 2 + 1, i * 2 + 1)).collect();
        let listed = Record {
            subject: Some(RecordSubject::Pattern),
            label: Some("hit"),
            lines: &ranges[..2],
            found_line_count: Some(2),
            summarize_lines: true,
            ..Record::new(RecordKind::More)
        };
        assert_eq!(written(&listed), "@more pattern 1,3 hits=2 hit\n");
        let summarized = Record {
            lines: &ranges,
            found_line_count: Some(67),
            ..listed
        };
        let text = written(&summarized);
        assert!(text.ends_with(",…,133 hits=67 next=129 hit\n"), "{text}");
        assert_eq!(text.matches("hits=").count(), 1, "{text}");
    }

    #[test]
    fn record_joins_adjacent_line_ranges_and_keeps_a_gap() {
        let adjacent = [line_range(1, 3), line_range(4, 4)];
        let joined = Record {
            lines: &adjacent,
            ..Record::new(RecordKind::Lines)
        };
        assert_eq!(written(&joined), "@lines 1-4\n");

        let gap = [line_range(1, 1), line_range(3, 3)];
        let separate = Record {
            lines: &gap,
            ..Record::new(RecordKind::Lines)
        };
        assert_eq!(written(&separate), "@lines 1,3\n");
    }

    #[test]
    fn record_writes_a_shift_of_zero_and_leaves_out_loose_when_exact() {
        let lines = [line_range(77, 77)];
        let record = Record {
            lines: &lines,
            shift: Some(0),
            ..Record::new(RecordKind::Edited)
        };
        assert_eq!(written(&record), "@edited 77 shift=0\n");
        let longer = Record {
            shift: Some(1_000_000),
            ..record
        };
        assert_eq!(written(&longer), "@edited 77 shift=1000000\n");
        let shorter = Record {
            shift: Some(-1),
            is_loose: true,
            ..record
        };
        assert_eq!(written(&shorter), "@edited 77 shift=-1 loose\n");
    }

    #[test]
    fn record_writes_every_edit_number_the_write_counts_and_the_kind_of_a_mismatch() {
        let lines = [line_range(1, 2)];
        let merged = Record {
            lines: &lines,
            edit_numbers: &[1, 2, 10],
            shift: Some(0),
            ..Record::new(RecordKind::Edited)
        };
        assert_eq!(written(&merged), "@edited 1-2 edit=1,2,10 shift=0\n");
        let alone = Record {
            edit_numbers: &[2],
            ..merged
        };
        assert_eq!(written(&alone), "@edited 1-2 edit=2 shift=0\n");
        let unnumbered = Record {
            edit_numbers: &[],
            ..merged
        };
        assert_eq!(written(&unnumbered), "@edited 1-2 shift=0\n");
        let places = [
            line_range(52, 52),
            line_range(70, 70),
            line_range(70, 70),
            line_range(81, 81),
            line_range(82, 83),
        ];
        let replaced = Record {
            lines: &places,
            edit_numbers: &[2],
            count: Some(35),
            remaining: Some(12),
            shift: Some(0),
            ..Record::new(RecordKind::Replaced)
        };
        assert_eq!(
            written(&replaced),
            "@replaced 52,70,81-83 edit=2 count=35 remaining=12 shift=0\n"
        );
        let none_written = Record {
            applied: Some(AppliedCounts {
                applied: 0,
                total: 12,
            }),
            ..Record::new(RecordKind::Write)
        };
        assert_eq!(written(&none_written), "@write applied=0 of=12\n");
        let tail: &dyn fmt::Display = &"not found";
        let loose = Record {
            subject: Some(RecordSubject::Old),
            lines: &lines,
            mismatch: Some(MismatchKind::Whitespace),
            tail: Some(tail),
            ..Record::new(RecordKind::Error)
        };
        assert_eq!(
            written(&loose),
            "@error old 1-2 kind=whitespace not found\n"
        );
    }

    #[test]
    fn record_writes_the_object_word_before_the_label() {
        let words = [
            (RecordSubject::Section, "section"),
            (RecordSubject::Text, "text"),
            (RecordSubject::Lines, "lines"),
            (RecordSubject::Pattern, "pattern"),
            (RecordSubject::Old, "old"),
            (RecordSubject::New, "new"),
        ];
        for (object, word) in words {
            assert_eq!(object.as_str(), word);
            let record = Record {
                subject: Some(object),
                label: Some("x"),
                ..Record::new(RecordKind::More)
            };
            assert_eq!(written(&record), format!("@more {word} x\n"));
        }
        let end = Record {
            subject: Some(RecordSubject::End),
            label: Some("x"),
            ..Record::new(RecordKind::Error)
        };
        assert_eq!(RecordSubject::End.as_str(), "end");
        assert_eq!(written(&end), "@error end x\n");
    }

    #[test]
    fn helpers_empty_fields_and_extreme_shift_write_the_same_bytes_as_display() {
        assert_eq!(
            written(&Record::pattern("pipe", 2)),
            "@pattern hits=2 pipe\n"
        );
        let lines = [line_range(4, 6)];
        assert_eq!(written(&Record::more_text(&lines)), "@more text 4-6\n");
        let mut not_found = String::new();
        Record::write_not_found(&mut not_found).unwrap();
        assert_eq!(not_found, "not found");
        let mut listed = String::new();
        Record::write_lines(&mut listed, &lines).unwrap();
        assert_eq!(listed, "4-6");
        let empty_label = Record {
            label: Some(""),
            extra_lines: &lines,
            ..Record::new(RecordKind::Lines)
        };
        assert_eq!(written(&empty_label), "@lines 4-6\n");
        let empty_path = Record {
            path: Some(Path::new("")),
            ..Record::new(RecordKind::File)
        };
        assert_eq!(written(&empty_path), "@file\n");
        let min_shift = Record {
            shift: Some(i64::MIN),
            ..Record::new(RecordKind::Edited)
        };
        assert_eq!(written(&min_shift), format!("@edited shift={}\n", i64::MIN));
        let debug = format!("{:?}", Record::new(RecordKind::File));
        assert!(debug.contains("has_tail: false"), "{debug}");
        let mut sink_len = 0;
        RecordSink::counting(&mut sink_len)
            .write(&Record::new(RecordKind::File))
            .unwrap();
        assert_eq!(sink_len, "@file\n".len());
        assert_eq!(
            RecordSink::try_count_bytes(|out| out.write(&Record::new(RecordKind::Section)))
                .unwrap(),
            "@section\n".len()
        );
    }

    #[test]
    fn more_counts_default_to_zero() {
        let counts = OmittedCounts::default();
        assert_eq!((counts.sections, counts.blocks), (0, 0));
    }

    #[test]
    fn record_writes_path_ambiguous_before_label_and_bytes_on_more_section() {
        let file = ChunkFile::write(
            b"# Release\n## Fixed\none\n## Fixed\ntwo\n",
            FileEncoding::from_str("utf-8").unwrap(),
        );
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let layout =
            LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap();
        let first = layout
            .section_starting_at(LineNumber::new(2).unwrap())
            .unwrap();
        let heading = SectionSummary::with_minimal_path(&first);
        assert!(heading.is_path_ambiguous());
        assert_eq!(
            written(&Record::section(&heading)),
            "@section 2-3 path=ambiguous # Release > ## Fixed\n"
        );
        assert_eq!(
            written(&Record::more_section_with_size(
                &heading,
                first.byte_size().unwrap_or(0)
            )),
            "@more section 2-3 bytes=13 path=ambiguous # Release > ## Fixed\n"
        );
        assert_eq!(
            written(&Record::similar_section(&heading)),
            "@similar section 2-3 path=ambiguous # Release > ## Fixed\n"
        );
        assert_eq!(
            written(&Record::section_above_heading(&heading)),
            "@section 2-3 path=ambiguous # Release > ## Fixed\n"
        );
        let release = layout.section_starting_at(LineNumber::FIRST).unwrap();
        let unique = SectionSummary::with_minimal_path(&release);
        assert!(unique.is_heading_unique());
        assert_eq!(
            written(&Record::section_above_heading(&unique)),
            "@section 1-5\n"
        );
    }
}
