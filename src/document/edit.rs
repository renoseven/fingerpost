// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The edit of a document: its options, each edit's old text and the one section it is
//! limited to, where it lands, whether the edits can be made together and with what, the
//! assembly of the result, and the result: the lines the edits take up now, which edits each
//! run of them holds and how far the lines after them moved, and the lines each edit of every
//! place replaced its old text on; or why none was made, with the current text to copy an old
//! text from, cut at the limit.

mod batch;
mod composer;
mod editor;
mod occurrences;
mod plan;
mod result;

use std::fmt;

pub use crate::error::EditError;

use crate::document::encoding::FileEncoding;
use crate::document::fingerprint::{Fingerprint, FingerprintMatch, FingerprintState};
use crate::document::format::FileFormat;
use crate::document::layout::{Layout, LineNumber, LineRange, ScanPlan, SectionSummary};
use crate::document::matcher::{
    ChunkSearchText, HeadingMatch, LineLabels, SectionMatch, SectionTarget, TextMatch,
    TextOccurrence, TextTarget,
};
use crate::document::output::{RecordSink, RenderOptions, SizedSection};
use crate::document::view::DocumentView;
use crate::error::Error;

use editor::{EditPreparation, Editor};
use result::EditChange;

/// The options of `edit`, borrowed as given, in order.
#[derive(Debug, Clone, Default)]
pub struct EditOptions<'a> {
    edits: Vec<EditOption<'a>>,
}

impl<'a> EditOptions<'a> {
    /// The options with no edit yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an edit: `old`, the exact text to edit, looked for only in `section` when it is
    /// given, and `new`, the text to put in its place, an empty one deleting it. `section` is
    /// read as `read` reads a positional target that is not line numbers: `fp=` requires a
    /// fingerprint, other words that decode as one are one, the rest are heading words.
    /// Nothing is written unless the section of a fingerprint is as it was when the
    /// fingerprint was taken, where it was or moved.
    #[must_use]
    pub fn edit(self, section: Option<&'a str>, old: &'a str, new: &'a str) -> Self {
        self.push(section, old, new, EditOptionKind::One)
    }

    /// Adds an edit of every place of `old`: each place it is found at as given, in
    /// `section`, read as [`EditOptions::edit`] reads it, when it is given, the whole file
    /// otherwise, taken from left to right without overlap, gets `new` in its place. Neither
    /// text may have a line break.
    #[must_use]
    pub fn edit_all(self, section: Option<&'a str>, old: &'a str, new: &'a str) -> Self {
        self.push(section, old, new, EditOptionKind::Every)
    }

    /// Adds an edit of a passage given by its two ends: from the start of `old` through the
    /// end of `end`, each found once in `section`, `end` at or after `old`, gets `new` in its
    /// place. `section` has to be a fingerprint, read as [`EditOptions::edit`] reads it: it
    /// vouches for the lines between, which are not given.
    #[must_use]
    pub fn edit_passage(
        self,
        section: Option<&'a str>,
        old: &'a str,
        end: &'a str,
        new: &'a str,
    ) -> Self {
        self.push(section, old, new, EditOptionKind::Passage(end))
    }

    fn push(
        mut self,
        section: Option<&'a str>,
        old: &'a str,
        new: &'a str,
        kind: EditOptionKind<'a>,
    ) -> Self {
        self.edits.push(EditOption {
            section,
            old,
            new,
            kind,
        });
        self
    }

    /// The edits, read in a document of format `format`.
    ///
    /// # Errors
    ///
    /// Returns [`EditError::NoEdit`] when there is no edit,
    /// [`EditError::EmptyOld`] when an old text is empty,
    /// [`EditError::InvalidFingerprint`] when a section with `fp=`, or bare with the
    /// shape of one, does not decode, [`EditError::EmptyEnd`] when the end of a passage
    /// is empty, and
    /// [`EditError::MultilineAllOld`] / [`EditError::MultilineAllNew`] when the old
    /// or new text of an edit of every place has a line break; the first edit that fails
    /// gives the error.
    fn parse(&self, format: FileFormat) -> Result<Vec<EditTarget<'a>>, EditError> {
        if self.edits.is_empty() {
            return Err(EditError::NoEdit);
        }
        self.edits
            .iter()
            .map(|option| {
                let &EditOption {
                    section,
                    old,
                    new,
                    kind,
                } = option;
                if old.is_empty() {
                    return Err(EditError::EmptyOld);
                }
                let scope = section
                    .map(|text| {
                        SectionTarget::parse(text, format).map_err(|reason| {
                            EditError::InvalidFingerprint {
                                input: text.to_owned(),
                                reason,
                            }
                        })
                    })
                    .transpose()?;
                match kind {
                    EditOptionKind::One => Ok(EditTarget::new(scope, old, new)),
                    EditOptionKind::Every if old.contains('\n') => Err(EditError::MultilineAllOld),
                    EditOptionKind::Every if new.contains('\n') => Err(EditError::MultilineAllNew),
                    EditOptionKind::Every => Ok(EditTarget::every(scope, old, new)),
                    EditOptionKind::Passage("") => Err(EditError::EmptyEnd),
                    EditOptionKind::Passage(end) => Ok(EditTarget::passage(scope, old, end, new)),
                }
            })
            .collect()
    }
}

/// One edit as given: its section, by a heading or a fingerprint, if any, its old text, its
/// new text, and which form of edit it asks for.
#[derive(Debug, Clone, Copy)]
struct EditOption<'a> {
    section: Option<&'a str>,
    old: &'a str,
    new: &'a str,
    kind: EditOptionKind<'a>,
}

/// Which form an [`EditOption`] asked for, before parse seals it as [`EditTargetKind`].
#[derive(Debug, Clone, Copy)]
enum EditOptionKind<'a> {
    One,
    Every,
    Passage(&'a str),
}

/// The result of `edit`: what each run of edits that share a line takes up now, or why no
/// edit was made.
#[derive(Debug, Clone)]
pub struct DocumentEdit {
    change: EditChange,
}

impl DocumentEdit {
    /// Builds a [`DocumentEdit`] from its prepared [`EditChange`].
    #[must_use]
    fn from_change(change: EditChange) -> Self {
        Self { change }
    }

    /// Whether no edit was made.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        matches!(self.change, EditChange::Failed { .. })
    }

    /// The bytes `Display` writes for this result, without formatting it.
    #[must_use]
    pub fn output_len(&self) -> usize {
        RecordSink::count_bytes_or_zero(|out| self.change.write_records(out, None))
    }

    /// Writes the result into `out`, piece by piece, as `Display` writes it, without going
    /// through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        self.change
            .write_records(&mut RecordSink::writing(out), None)
    }

    /// Writes the result as [`Self::write_into`] does, but appends `hint` after a semicolon
    /// to each malformed-bytes error.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_with_malformed_bytes_hint<W: fmt::Write + ?Sized>(
        &self,
        out: &mut W,
        hint: &str,
    ) -> fmt::Result {
        self.change
            .write_records(&mut RecordSink::writing(out), Some(hint))
    }
}

impl fmt::Display for DocumentEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// Runs `edit` on `view` with `options` and `render_options`.
///
/// # Errors
///
/// Returns [`Error::Edit`] for invalid edits before scanning, or file/encoding/output/splice
/// errors if the file cannot be read, spliced, or written.
pub fn run(
    view: DocumentView<'_>,
    options: &EditOptions<'_>,
    render_options: RenderOptions,
) -> Result<DocumentEdit, Error> {
    let targets = EditTarget::parse_options(options, view.format())?;
    match Editor::new(view, &targets).prepare(render_options)? {
        EditPreparation::Prepared(edit) => edit.commit(),
        EditPreparation::Failed(failed) => Ok(failed),
    }
}

/// The three forms of an edit.
#[derive(Debug, Clone)]
enum EditTargetKind<'a> {
    /// The one place the old text is found at.
    One,
    /// Every place the old text is found at as given.
    Every,
    /// The passage from the start of `text` through the end of the boxed target.
    Passage(Box<TextTarget<'a>>),
}

/// One edit, parsed: the section its old text is limited to, by heading or by fingerprint,
/// if any, the old and new texts, and the form of the edit.
#[derive(Debug, Clone)]
pub struct EditTarget<'a> {
    scope: Option<SectionTarget<'a>>,
    text: TextTarget<'a>,
    new_text: &'a str,
    new_labels: LineLabels,
    kind: EditTargetKind<'a>,
}

impl<'a> EditTarget<'a> {
    /// The edits in `options`, parsed for `format`.
    ///
    /// # Errors
    ///
    /// Returns [`EditError::NoEdit`] when there is no edit,
    /// [`EditError::EmptyOld`] when an old text is empty,
    /// [`EditError::InvalidFingerprint`] when a section with `fp=`, or bare with the
    /// shape of one, does not decode, [`EditError::EmptyEnd`] when the end of a passage
    /// is empty, and
    /// [`EditError::MultilineAllOld`] / [`EditError::MultilineAllNew`] when the old
    /// or new text of an edit of every place has a line break; the first edit that fails
    /// gives the error.
    pub fn parse_options(
        options: &EditOptions<'a>,
        format: FileFormat,
    ) -> Result<Vec<Self>, EditError> {
        options.parse(format)
    }

    /// The edit of `old` with `new_text`, limited to the section of `scope` when it is given.
    #[must_use]
    fn new(scope: Option<SectionTarget<'a>>, old: &'a str, new_text: &'a str) -> Self {
        Self {
            scope,
            text: TextTarget::new(old),
            new_text,
            new_labels: LineLabels::new(new_text),
            kind: EditTargetKind::One,
        }
    }

    /// The edit of every place of `old` with `new_text`, limited as [`EditTarget::new`] limits
    /// an edit; `old` is looked for only as given.
    #[must_use]
    fn every(scope: Option<SectionTarget<'a>>, old: &'a str, new_text: &'a str) -> Self {
        Self {
            scope,
            text: TextTarget::every_place(old),
            new_text,
            new_labels: LineLabels::Unlabeled,
            kind: EditTargetKind::Every,
        }
    }

    /// The edit of the passage from the start of `old` through the end of `end` with
    /// `new_text`, both limited as [`EditTarget::new`] limits an edit. It is made only when
    /// `scope` is a fingerprint; found under any other, it fails with that section's.
    #[must_use]
    fn passage(
        scope: Option<SectionTarget<'a>>,
        old: &'a str,
        end: &'a str,
        new_text: &'a str,
    ) -> Self {
        Self {
            scope,
            text: TextTarget::new(old),
            new_text,
            new_labels: LineLabels::new(new_text),
            kind: EditTargetKind::Passage(Box::new(TextTarget::new(end))),
        }
    }

    /// The old text.
    #[must_use]
    fn text(&self) -> &TextTarget<'a> {
        &self.text
    }

    /// The end of the passage, for the edit of one.
    #[must_use]
    fn passage_end(&self) -> Option<&TextTarget<'a>> {
        match &self.kind {
            EditTargetKind::Passage(end) => Some(end.as_ref()),
            EditTargetKind::One | EditTargetKind::Every => None,
        }
    }

    /// The new text as given.
    #[must_use]
    fn new_text(&self) -> &'a str {
        self.new_text
    }

    /// The line labels of the new text.
    #[must_use]
    fn new_labels(&self) -> &LineLabels {
        &self.new_labels
    }

    /// Whether this edit takes every place of its old text.
    #[must_use]
    fn is_every(&self) -> bool {
        matches!(self.kind, EditTargetKind::Every)
    }

    /// Whether the edit is limited by a fingerprint.
    #[must_use]
    fn is_limited_by_fingerprint(&self) -> bool {
        self.scope
            .as_ref()
            .is_some_and(SectionTarget::is_fingerprint)
    }

    /// Whether searching for this edit's old text or passage end needs CRLF normalization.
    #[must_use]
    fn needs_crlf_normalization(&self) -> bool {
        self.text.needs_crlf_normalization()
            || self
                .passage_end()
                .is_some_and(TextTarget::needs_crlf_normalization)
    }

    /// How many texts are looked for: the old text, and the end of a passage.
    #[must_use]
    fn sought_text_count(&self) -> usize {
        1 + usize::from(self.passage_end().is_some())
    }

    /// The text a suggestion is sought for when `edit_match` finds no place: the end of a
    /// passage whose old text was found, the old text otherwise.
    #[must_use]
    fn missing_text(&self, edit_match: &EditMatch<'_>) -> &TextTarget<'a> {
        match edit_match {
            EditMatch::Passage {
                start: TextMatch::Found(_),
                ..
            } => self.passage_end().unwrap_or_else(|| self.text()),
            EditMatch::Passage {
                start:
                    TextMatch::FoundLoosely { .. }
                    | TextMatch::UniquenessUnconfirmed { .. }
                    | TextMatch::CandidatesOutsideScope { .. }
                    | TextMatch::NotFound
                    | TextMatch::FoundEvery(_),
                ..
            }
            | EditMatch::Unresolved(_)
            | EditMatch::Text { .. } => self.text(),
        }
    }

    /// What the scan builds for the edit: the headings, for the sections an edit is limited
    /// to and the headings of the places a failure shows; the value and written columns, to
    /// read lines back and splice the new ones in; the lines that did not decode, which are
    /// not edited; for an edit limited by heading words, the headings' normalized text; and,
    /// for one limited by a fingerprint, what checking it reads.
    #[must_use]
    fn scan_plan(&self) -> ScanPlan {
        let plan = ScanPlan::HEADINGS
            | ScanPlan::PREFIX_HASHES
            | ScanPlan::OUTPUT_BYTES
            | ScanPlan::MALFORMED_LINES;
        match &self.scope {
            None => plan,
            Some(target) => plan | target.scan_plan(),
        }
    }

    /// Bytes to read past each chunk for an exact match across the boundary, with extra
    /// room for loose whitespace, for the longer of the old text and the end of a passage.
    /// A loose match can extend beyond this overlap.
    #[must_use]
    fn overlap_bytes(&self, encoding: FileEncoding) -> usize {
        let end = self
            .passage_end()
            .map_or(0, |end| end.overlap_bytes(encoding));
        self.text().overlap_bytes(encoding).max(end)
    }

    /// Appends the places of the old text to this chunk's candidates.
    fn search(&self, searched: &ChunkSearchText<'_>, occurrences: &mut Vec<TextOccurrence>) {
        self.text().search(searched, occurrences);
    }

    /// Where the edit looks for its old text on `layout`: nowhere when its heading lands on no
    /// section, or on more than one as resolving it as a scope gives them, or when the section
    /// of its fingerprint is not one section as it was, where it was or moved. Searches no
    /// text and reads no file.
    #[must_use]
    fn search_scope<'l>(&'l self, layout: &'l Layout) -> SearchScope<'l> {
        let Some(target) = &self.scope else {
            return SearchScope::WholeFile;
        };
        match target.resolve_scope(layout) {
            SectionMatch::Heading {
                heading_match: HeadingMatch::Found(sections),
                ..
            } => match sections.as_slice() {
                [] => SearchScope::Unresolved(UnresolvedScope::HeadingNotFound { similar: None }),
                [section] => SearchScope::Section(section.line_range_or_first()),
                candidates => SearchScope::Unresolved(UnresolvedScope::HeadingNotUnique {
                    sections: candidates.iter().map(SizedSection::from).collect(),
                }),
            },
            SectionMatch::Heading {
                heading_match: HeadingMatch::NotFound,
                ..
            } => {
                let similar = target.closest_section(layout);
                SearchScope::Unresolved(UnresolvedScope::HeadingNotFound {
                    similar: similar.as_ref().map(SectionSummary::with_minimal_path),
                })
            }
            SectionMatch::Fingerprint {
                fingerprint,
                fingerprint_match,
            } => match &fingerprint_match {
                FingerprintMatch::Found(section)
                    if section.state() != FingerprintState::Changed =>
                {
                    SearchScope::Section(section.section().line_range_or_first())
                }
                FingerprintMatch::Found(_)
                | FingerprintMatch::NotUnique(_)
                | FingerprintMatch::NotFound => {
                    SearchScope::Unresolved(UnresolvedScope::SectionNotAsTaken {
                        fingerprint,
                        found: fingerprint_match,
                    })
                }
            },
        }
    }

    /// The heading words as they were written, when the edit is limited by them.
    fn heading_text(&self) -> Option<&str> {
        self.scope.as_ref().and_then(SectionTarget::heading_text)
    }
}

/// An edit of every place, numbered, with the text it looks for and the lines it is limited
/// to.
#[derive(Debug, Clone, Copy)]
struct EveryEditScope<'a> {
    number: usize,
    target: &'a TextTarget<'a>,
    scope: Option<LineRange>,
}

/// Where an edit looks for its old text, settled on the layout before any text is searched.
#[derive(Debug, Clone)]
enum SearchScope<'l> {
    /// It is not limited to a section.
    WholeFile,
    /// The lines of the one section it is limited to.
    Section(LineRange),
    /// It is limited to a section, and no one section is it: nothing is searched for it.
    Unresolved(UnresolvedScope<'l>),
}

/// Why no one section is the one an edit is limited to.
#[derive(Debug, Clone)]
enum UnresolvedScope<'l> {
    /// Its heading lands on no section.
    HeadingNotFound {
        /// The section of the heading most like it; `None` when none is like it.
        similar: Option<SectionSummary>,
    },
    /// Its heading lands on more than one section: on sections none of which holds another,
    /// or read as a parent path and read as one heading on different sections.
    HeadingNotUnique {
        /// Those sections, in line order.
        sections: Vec<SizedSection>,
    },
    /// The section of its fingerprint is not one section as it was: it changed, or no one
    /// section is it.
    SectionNotAsTaken {
        /// The fingerprint.
        fingerprint: &'l Fingerprint,
        /// What checking it on the layout found.
        found: FingerprintMatch<'l>,
    },
}

/// Where an edit lands on the layout.
#[derive(Debug, Clone)]
enum EditMatch<'l> {
    /// Nowhere: no one section is the one it is limited to.
    Unresolved(UnresolvedScope<'l>),
    /// Where its old text lands.
    Text {
        /// The lines of the one section it is limited to; `None` without one.
        search_range: Option<LineRange>,
        /// Where the old text lands within them.
        text_match: TextMatch,
    },
    /// Where its passage lands.
    Passage {
        /// The lines of the one section it is limited to; `None` without one.
        search_range: Option<LineRange>,
        /// Where its old text, the start of the passage, lands within them.
        start: TextMatch,
        /// Where its end lands within them, at or after the start; not found when the start
        /// is not.
        end: TextMatch,
    },
}

impl EditMatch<'_> {
    /// The sections a suggestion is sought in: `None` skips the search, an empty slice
    /// searches the whole file, and section ranges restrict both the anchor starts and the
    /// runs scored around them, each run to one section.
    #[must_use]
    fn similarity_scope(&self) -> Option<Vec<LineRange>> {
        match self {
            Self::Text {
                search_range,
                text_match: TextMatch::NotFound,
            }
            | Self::Passage {
                search_range,
                start: TextMatch::NotFound,
                ..
            } => Some(search_range.iter().copied().collect()),
            Self::Passage {
                search_range: None,
                start: TextMatch::Found(_),
                end: TextMatch::NotFound,
            } => Some(Vec::new()),
            Self::Passage {
                search_range: Some(range),
                start: TextMatch::Found(start),
                end: TextMatch::NotFound,
            } => {
                // The end of a passage is after its old text: with no line of the section
                // left there, nothing is like it.
                let after = start.lines().end().as_u32().checked_add(1);
                let first = range.start().max(after.and_then(LineNumber::new)?);
                LineRange::new(first, range.end()).map(|lines| vec![lines])
            }
            Self::Unresolved(_) | Self::Text { .. } | Self::Passage { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::document::format::FileFormat;

    use super::{EditError, EditOptions};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<EditError>();
    };

    #[test]
    fn parse_refuses_an_edit_list_with_no_edit() {
        let error = EditOptions::new().parse(FileFormat::Markdown).unwrap_err();
        assert!(matches!(error, EditError::NoEdit), "{error}");
    }

    #[test]
    fn parse_keeps_the_old_and_new_text_of_one_edit() {
        let targets = EditOptions::new()
            .edit(None, "old", "new")
            .parse(FileFormat::Markdown)
            .unwrap();
        assert_eq!(targets.len(), 1);
    }
}
