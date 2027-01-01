// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The read of a document: its options, the targets it takes and where they land, the
//! assembly of its result, and the result, each target with its record and its lines read in,
//! a whole section with its fingerprint, a fingerprint as checking it gives it, a target inside
//! another left out, cut at the limit, and the outline after them when a fingerprint's section
//! is not found or a heading lands on nothing; or, when every target is a fingerprint, what
//! checking them gives; or, when no target is given, the outline. Multiple matches of a
//! heading are listed by heading alone above 8 KiB of selected UTF-8 text. A fallback
//! outline has its own 8 KiB cap; an explicitly requested outline does not.

mod composer;
mod content;
mod outline;
mod plan;
mod verify;

pub use composer::{ReadComposer, SelectedContent};

use std::fmt;
use std::path::Path;

use crate::base::escape::Escape;
use crate::document::fingerprint::{Fingerprint, FingerprintMatch};
use crate::document::format::FileFormat;
use crate::document::layout::{Layout, ScanPlan};
use crate::document::matcher::{
    HeadingMatch, LinesMatch, LinesTarget, SectionMatch, SectionTarget,
};
use crate::document::output::{InvalidFingerprint, Record, RecordKind, RenderOptions};
use crate::document::view::DocumentView;
use crate::error::Error;

use outline::{DocumentOutline, OutlineComposer};
use verify::Verifier;

/// Independent cap in UTF-8 output bytes for the selected lines of multiple heading matches.
const CANDIDATE_BYTES: u64 = 8 * 1024;

/// Runs `read` on `view` with `options` and `render_options`.
///
/// # Errors
///
/// Returns [`Error`] when the file cannot be read or changes during the call, or when
/// outlining or formatting fails.
pub fn run(
    view: DocumentView<'_>,
    options: &ReadOptions<'_>,
    render_options: RenderOptions,
) -> Result<DocumentContent, Error> {
    let depth = options.depth_limit();
    match ParsedRead::from_options(options, view.path(), view.format()) {
        ParsedRead::Outline => OutlineComposer::compose_view(view, depth, render_options)
            .map(DocumentContent::from_outline),
        ParsedRead::Fingerprints(targets) => Verifier::new(view, &targets, depth)
            .run(render_options)
            .map(SelectedContent::into_content),
        ParsedRead::Targets(targets) => {
            read_selected(view, &targets, depth, render_options).map(SelectedContent::into_content)
        }
    }
}

/// What `targets` give, as `read` says, when there is at least one and they are not all
/// fingerprints.
fn read_selected(
    view: DocumentView<'_>,
    targets: &[ReadTarget<'_>],
    depth: Option<usize>,
    render_options: RenderOptions,
) -> Result<SelectedContent, Error> {
    let plan = targets
        .iter()
        .fold(ScanPlan::empty(), |plan, target| plan | target.scan_plan());
    let layout = view.scan_layout(plan)?;
    let matches = targets
        .iter()
        .map(|target| target.resolve(&layout))
        .collect();
    ReadComposer::from_view(view).compose(&layout, matches, depth, render_options)
}

/// The options of `read`, borrowed as given: the parts to read, none for the outline, and
/// how many levels of sections down a section is read, or listed in the outline. The parts
/// are read in this order: sections, line numbers, then the parts of any kind.
///
/// `ReadOptions::new()` is the default: no part, so the outline, every level.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadOptions<'a> {
    sections: &'a [String],
    lines: &'a [String],
    targets: &'a [String],
    depth: Option<usize>,
}

impl<'a> ReadOptions<'a> {
    /// No part, so the outline, every level.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets parts given as sections, each by a heading or a fingerprint. `fp=` requires a
    /// fingerprint; a bare entry is a fingerprint when it decodes as one, else a heading,
    /// never line numbers.
    #[must_use]
    pub fn sections(mut self, sections: &'a [String]) -> Self {
        self.sections = sections;
        self
    }

    /// Sets line numbers or ranges. Invalid entries fail without trying another target kind.
    #[must_use]
    pub fn lines(mut self, lines: &'a [String]) -> Self {
        self.lines = lines;
        self
    }

    /// Sets positional targets. `fp=` requires a fingerprint; bare targets are tried as line
    /// numbers, a fingerprint, then a heading.
    #[must_use]
    pub fn targets(mut self, targets: &'a [String]) -> Self {
        self.targets = targets;
        self
    }

    /// Sets how many levels of sections a section is read down; `None` reads all, and 0 only
    /// its own body.
    #[must_use]
    pub fn depth(mut self, depth: Option<usize>) -> Self {
        self.depth = depth;
        self
    }

    /// How many levels of sections a section is read down; `None` for all.
    #[must_use]
    pub fn depth_limit(&self) -> Option<usize> {
        self.depth
    }

    /// Parses the requested parts once into the exact dispatch form for `Document::read`:
    /// `Outline` when empty, `Fingerprints` when every part parses as a fingerprint section
    /// target (including `fp=...` with a trailing heading), or `Targets` otherwise.
    #[must_use]
    fn parse(&self, path: &Path, format: FileFormat) -> ParsedRead<'a> {
        let total = self.sections.len() + self.lines.len() + self.targets.len();
        if total == 0 {
            return ParsedRead::Outline;
        }
        if self.lines.is_empty() {
            let mut fingerprints = Vec::with_capacity(total);
            let mut fallback: Option<Vec<ReadTarget<'a>>> = None;
            let mut push_target = |target: ReadTarget<'a>| {
                if let Some(targets) = &mut fallback {
                    targets.push(target);
                    return;
                }
                match target {
                    ReadTarget::Section(section) if section.is_fingerprint() => {
                        fingerprints.push(section);
                    }
                    other => {
                        let mut targets = Vec::with_capacity(total);
                        targets.extend(fingerprints.drain(..).map(ReadTarget::Section));
                        targets.push(other);
                        fallback = Some(targets);
                    }
                }
            };
            for section in self.sections {
                push_target(ReadTarget::section(section, format));
            }
            for target in ReadTarget::parse_all(self.targets, path, format) {
                push_target(target);
            }
            return match fallback {
                Some(targets) => ParsedRead::Targets(targets),
                None if fingerprints.is_empty() => ParsedRead::Outline,
                None => ParsedRead::Fingerprints(fingerprints),
            };
        }
        let mut parsed = Vec::with_capacity(total);
        parsed.extend(
            self.sections
                .iter()
                .map(|section| ReadTarget::section(section, format)),
        );
        for text in self.lines {
            match LinesTarget::parse_all(text, path) {
                Some(runs) => parsed.extend(runs.into_iter().map(ReadTarget::Lines)),
                None => parsed.push(ReadTarget::Invalid(InvalidReadTarget::Lines(text.clone()))),
            }
        }
        parsed.extend(ReadTarget::parse_all(self.targets, path, format));
        if parsed.is_empty() {
            return ParsedRead::Outline;
        }
        ParsedRead::Targets(parsed)
    }
}

/// Single-pass parse result of [`ReadOptions::parse`].
#[derive(Debug, Clone)]
pub enum ParsedRead<'a> {
    /// No target was given: read the document outline.
    Outline,
    /// Every target is a fingerprint section target: use the [`Verifier`] path.
    Fingerprints(Vec<SectionTarget<'a>>),
    /// One or more general targets (headings, line ranges, mixed fingerprints, invalid).
    Targets(Vec<ReadTarget<'a>>),
}

impl<'a> ParsedRead<'a> {
    /// Parses the requested parts once into the exact dispatch form for `Document::read`.
    #[must_use]
    pub fn from_options(options: &ReadOptions<'a>, path: &Path, format: FileFormat) -> Self {
        options.parse(path, format)
    }
}

/// A target of `read`, parsed: a section, a run of lines, or an invalid explicit target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadTarget<'a> {
    /// A section, by heading or by fingerprint.
    Section(SectionTarget<'a>),
    /// A run of lines, by number.
    Lines(LinesTarget),
    /// An explicit target that did not parse.
    Invalid(InvalidReadTarget),
}

impl<'a> ReadTarget<'a> {
    /// The positional targets in order. `fp=` requires a fingerprint. Bare line numbers
    /// give a target per run; any other bare target is a fingerprint or a heading.
    pub fn parse_all<'p>(
        targets: &'a [String],
        path: &'p Path,
        format: FileFormat,
    ) -> impl Iterator<Item = Self> + use<'a, 'p> {
        targets.iter().flat_map(move |target| {
            let runs = if target
                .trim_start()
                .starts_with(SectionTarget::FINGERPRINT_PREFIX)
            {
                None
            } else {
                LinesTarget::parse_all(target, path)
            };
            let single = runs.is_none().then(|| Self::section(target, format));
            runs.into_iter().flatten().map(Self::Lines).chain(single)
        })
    }

    /// What the scan builds for the target, without eagerly requesting `ROOT_BLOCKS` (fallback
    /// outlines cut root blocks on demand via `PREFIX_HASHES` only when a target misses).
    #[must_use]
    pub fn scan_plan(&self) -> ScanPlan {
        let lines = ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES;
        match self {
            Self::Invalid(_) => ScanPlan::empty(),
            Self::Lines(_) => lines,
            Self::Section(target) => lines | target.scan_plan(),
        }
    }

    /// Where the target lands on `layout`, paired so heading and fingerprint variants never
    /// produce unreachable combinations.
    #[must_use]
    pub fn resolve<'l>(&'l self, layout: &'l Layout) -> ReadMatch<'l> {
        match self {
            Self::Section(target) => match target.resolve(layout) {
                SectionMatch::Heading {
                    requested,
                    heading_match,
                } => ReadMatch::Heading {
                    target,
                    requested,
                    heading_match,
                },
                SectionMatch::Fingerprint {
                    fingerprint,
                    fingerprint_match,
                } => ReadMatch::Fingerprint {
                    fingerprint,
                    fingerprint_match,
                },
            },
            Self::Lines(target) => ReadMatch::Lines {
                target,
                lines_match: target.resolve(layout),
            },
            Self::Invalid(failure) => ReadMatch::Invalid(failure),
        }
    }

    /// A target that names a section, as [`SectionTarget::parse`] reads it, keeping the
    /// input on failure.
    fn section(text: &'a str, format: FileFormat) -> Self {
        match SectionTarget::parse(text, format) {
            Ok(section) => Self::Section(section),
            Err(reason) => Self::Invalid(InvalidReadTarget::Fingerprint(InvalidFingerprint::new(
                text, reason,
            ))),
        }
    }
}

/// Where a target of `read` lands on the layout, paired by target kind.
#[derive(Debug, Clone)]
pub enum ReadMatch<'a> {
    /// A heading target, its original text, and where it lands.
    Heading {
        /// The section target (for on-demand closest headings on a miss).
        target: &'a SectionTarget<'a>,
        /// The requested heading text as written.
        requested: &'a str,
        /// Where the heading lands.
        heading_match: HeadingMatch<'a>,
    },
    /// A fingerprint target and what checking it found.
    Fingerprint {
        /// The fingerprint pointed at.
        fingerprint: &'a Fingerprint,
        /// Its one section, or why checking found no one section.
        fingerprint_match: FingerprintMatch<'a>,
    },
    /// The lines pointed at, and where they land.
    Lines {
        /// The lines pointed at.
        target: &'a LinesTarget,
        /// Where they land.
        lines_match: LinesMatch,
    },
    /// A target that failed to parse and needs no lookup.
    Invalid(&'a InvalidReadTarget),
}

/// A malformed explicit target, kept in the order it was requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvalidReadTarget {
    /// A line specification that did not parse.
    Lines(String),
    /// A fingerprint argument that failed to decode.
    Fingerprint(InvalidFingerprint),
}

impl InvalidReadTarget {
    /// The failure record for this target.
    #[must_use]
    pub fn records(&self) -> Vec<Record<'_>> {
        match self {
            Self::Lines(_) => vec![Record {
                tail: Some(self),
                ..Record::new(RecordKind::Error)
            }],
            Self::Fingerprint(failure) => failure.records(),
        }
    }
}

impl fmt::Display for InvalidReadTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lines(input) => write!(f, "lines {} not valid", input.escape()),
            Self::Fingerprint(failure) => failure.fmt(f),
        }
    }
}

/// The result of `read`: what each target gives, or the outline when no target is given.
#[derive(Debug, Clone)]
pub struct DocumentContent {
    body: ContentBody,
}

impl DocumentContent {
    /// The content of the targets given (including fingerprint-only checks).
    #[must_use]
    fn from_selected(selected: SelectedContent) -> Self {
        Self {
            body: ContentBody::Selected(selected),
        }
    }

    /// The outline of the file, the content of a read with no target.
    #[must_use]
    fn from_outline(outline: DocumentOutline) -> Self {
        Self {
            body: ContentBody::Outline(outline),
        }
    }

    /// Whether a target failed, whether its item fits or not, or a failure concerns the whole
    /// file.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        match &self.body {
            ContentBody::Selected(selected) => selected.has_failures(),
            ContentBody::Outline(outline) => outline.has_failures(),
        }
    }

    /// The bytes `Display` writes for this content, without formatting it.
    #[must_use]
    pub fn output_len(&self) -> usize {
        match &self.body {
            ContentBody::Selected(selected) => selected.output_len(),
            ContentBody::Outline(outline) => outline.output_len(),
        }
    }

    /// Writes the content into `out`, piece by piece, as `Display` writes it, without going
    /// through a formatter.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns, or that of a record's tail.
    pub fn write_into<W: fmt::Write + ?Sized>(&self, out: &mut W) -> fmt::Result {
        match &self.body {
            ContentBody::Selected(selected) => selected.write_into(out),
            ContentBody::Outline(outline) => outline.write_into(out),
        }
    }
}

impl fmt::Display for DocumentContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_into(f)
    }
}

/// What a `read` gave.
#[derive(Debug, Clone)]
enum ContentBody {
    /// What targeted reads and fingerprint-only checks give.
    Selected(SelectedContent),
    /// The outline of the file, when no target is given.
    Outline(DocumentOutline),
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::path::PathBuf;

    use crate::Fingerpost;
    use crate::base::worker::WorkerPool;
    use crate::document::Document;
    use crate::document::ReadOptions;
    use crate::document::chunk::ChunkPool;
    use crate::document::fingerprint::Fingerprint;
    use crate::document::fixture::{
        OpenedDocument, WRITTEN_GUIDE, each_render_options, original_text,
    };
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        LayoutOptions, LayoutScanner, LineNumber, ScanPlan, ScanScratchPool,
    };
    use crate::document::output::RenderOptions;

    use super::{ContentBody, DocumentContent, InvalidReadTarget, ParsedRead, ReadTarget};

    const SECTION: &[&str] = &[
        "# Own body",
        "kept-line",
        "## Nested part",
        "nested-line",
        "### Deeper part",
        "deeper-line",
        "# Later part",
        "later-line",
    ];

    fn name_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("name");
        (dir, path)
    }

    fn opened(name: &str, text: &str) -> (tempfile::TempDir, OpenedDocument, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        (dir, OpenedDocument::new(Fingerpost::new()), path)
    }

    fn read_at(
        document: &Document<'_>,
        targets: &[String],
        depth: Option<usize>,
        render: RenderOptions,
    ) -> DocumentContent {
        super::run(
            document.view(),
            &ReadOptions::new().targets(targets).depth(depth),
            render,
        )
        .unwrap()
    }

    #[track_caller]
    fn line_ends(target: &ReadTarget) -> (u32, u32) {
        let ReadTarget::Lines(lines) = target else {
            panic!("expected lines, got {target:?}");
        };
        (
            lines.line_range().start().as_u32(),
            lines.line_range().end().as_u32(),
        )
    }

    #[track_caller]
    fn heading_text<'a>(target: &'a ReadTarget<'a>) -> &'a str {
        let ReadTarget::Section(section) = target else {
            panic!("expected a heading, got {target:?}");
        };
        section
            .heading_text()
            .unwrap_or_else(|| panic!("expected a heading, got {target:?}"))
    }

    #[track_caller]
    fn assert_written(content: &DocumentContent) {
        let display = content.to_string();
        let mut direct = String::new();
        content.write_into(&mut direct).unwrap();
        assert_eq!(direct, display);
        assert_eq!(content.output_len(), display.len());
    }

    #[test]
    fn document_content_writes_directly_what_display_writes() {
        let late_nul = format!("{WRITTEN_GUIDE}\n{}\nnul\0 here\n", "x".repeat(8200));
        for (name, text) in [("guide.md", WRITTEN_GUIDE), ("late.md", late_nul.as_str())] {
            let (_dir, held, path) = opened(name, text);
            let document = held.open(&path).unwrap();
            let targets = [
                Vec::new(),
                vec!["Intro".to_owned()],
                vec!["2-6".to_owned(), "12-13".to_owned()],
                vec!["Intro section".to_owned(), "999".to_owned(), "9".to_owned()],
            ];
            for targets in &targets {
                for render_options in each_render_options() {
                    assert_written(&read_at(&document, targets, None, render_options));
                }
            }
        }
    }

    fn section_fingerprint(path: &std::path::Path, heading_line: u32) -> String {
        let reader = crate::document::fixture::open_chunk_reader(path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        let section = layout
            .section_starting_at(LineNumber::new(heading_line).unwrap())
            .unwrap();
        Fingerprint::from_section(&section).unwrap().to_string()
    }

    #[test]
    fn read_of_fingerprints_alone_writes_what_their_parts_write() {
        let dir = tempfile::TempDir::new().unwrap();
        let other = dir.path().join("other.md");
        std::fs::write(&other, "# Other\nunrelated body\n").unwrap();
        let path = dir.path().join("guide.md");
        std::fs::write(&path, WRITTEN_GUIDE).unwrap();
        let fingerprints = [
            section_fingerprint(&path, 4),
            section_fingerprint(&path, 8),
            section_fingerprint(&other, 1),
        ];
        let edited = WRITTEN_GUIDE.replace("second intro line", "second intro line, edited");
        let changed = format!("inserted line\n{edited}");
        for text in [WRITTEN_GUIDE, changed.as_str()] {
            std::fs::write(&path, text).unwrap();
            let document_held = OpenedDocument::new(Fingerpost::new());
            let document = document_held.open(&path).unwrap();
            for handed in [&fingerprints[..], &fingerprints[..2]] {
                assert!(matches!(
                    ReadOptions::new()
                        .targets(handed)
                        .parse(&path, FileFormat::Markdown),
                    ParsedRead::Fingerprints(_)
                ));
                let targets =
                    ReadTarget::parse_all(handed, &path, FileFormat::Markdown).collect::<Vec<_>>();
                for render_options in each_render_options() {
                    for depth in [None, Some(0)] {
                        let read = read_at(&document, handed, depth, render_options);
                        let selected = DocumentContent::from_selected(
                            super::read_selected(document.view(), &targets, depth, render_options)
                                .unwrap(),
                        );
                        assert_eq!(read.to_string(), selected.to_string());
                        assert_eq!(read.has_failures(), selected.has_failures());
                        assert_written(&read);
                    }
                }
            }
        }
    }

    #[test]
    fn fingerprint_among_other_targets_is_read_as_general_targets() {
        let (_dir, held, path) = opened("guide.md", WRITTEN_GUIDE);
        let document = held.open(&path).unwrap();
        let path = document.path().to_owned();
        let fingerprint = section_fingerprint(&path, 4);
        for targets in [
            vec![fingerprint.clone(), "Intro".to_owned()],
            vec!["2".to_owned(), fingerprint],
        ] {
            assert!(matches!(
                ReadOptions::new()
                    .targets(&targets)
                    .parse(&path, FileFormat::Markdown),
                ParsedRead::Targets(_)
            ));
            let read = read_at(&document, &targets, None, RenderOptions::new());
            assert!(matches!(read.body, ContentBody::Selected(_)), "{read:?}");
        }
    }

    #[test]
    fn parse_all_without_targets_gives_no_target() {
        let (_dir, path) = name_path();
        let parsed = ReadTarget::parse_all(&[], &path, FileFormat::Markdown).collect::<Vec<_>>();
        assert!(parsed.is_empty(), "{parsed:?}");
    }

    #[test]
    fn parse_all_line_range_is_a_lines_target() {
        let (_dir, path) = name_path();
        let targets = [String::from("4-6")];
        let parsed =
            ReadTarget::parse_all(&targets, &path, FileFormat::Markdown).collect::<Vec<_>>();
        assert_eq!(parsed.len(), 1);
        assert_eq!(line_ends(&parsed[0]), (4, 6));
    }

    #[test]
    fn parse_all_keeps_lines_and_headings_in_order() {
        let (_dir, path) = name_path();
        let targets = [
            String::from("2-3,8"),
            String::from("Own body"),
            String::from("name:77"),
        ];
        let parsed =
            ReadTarget::parse_all(&targets, &path, FileFormat::Markdown).collect::<Vec<_>>();
        assert_eq!(parsed.len(), 4);
        assert_eq!(line_ends(&parsed[0]), (2, 3));
        assert_eq!(line_ends(&parsed[1]), (8, 8));
        assert_eq!(heading_text(&parsed[2]), "Own body");
        assert_eq!(line_ends(&parsed[3]), (77, 77));
    }

    #[test]
    fn each_kind_of_part_is_read_as_that_kind() {
        fn parse_targets<'a>(
            options: ReadOptions<'a>,
            path: &std::path::Path,
        ) -> Vec<ReadTarget<'a>> {
            match options.parse(path, FileFormat::Markdown) {
                ParsedRead::Targets(targets) => targets,
                other => panic!("expected Targets, got {other:?}"),
            }
        }

        let (_dir, path) = name_path();
        let year = [String::from("2024")];
        let sections = parse_targets(ReadOptions::new().sections(&year), &path);
        assert_eq!(sections.len(), 1);
        assert_eq!(heading_text(&sections[0]), "2024");
        for parsed in [
            parse_targets(ReadOptions::new().lines(&year), &path),
            parse_targets(ReadOptions::new().targets(&year), &path),
        ] {
            assert_eq!(parsed.len(), 1);
            assert_eq!(line_ends(&parsed[0]), (2024, 2024));
        }
        let fp = [String::from("fp=2024")];
        let fingerprints = parse_targets(ReadOptions::new().sections(&fp), &path);
        assert_eq!(fingerprints.len(), 1);
        let ReadTarget::Invalid(InvalidReadTarget::Fingerprint(invalid)) = &fingerprints[0] else {
            panic!("expected invalid fingerprint, got {:?}", fingerprints[0]);
        };
        assert_eq!(
            invalid.to_string(),
            "fingerprint fp=2024 not valid: unknown word"
        );
    }

    #[test]
    fn parse_all_heading_stays_a_section_target() {
        let (_dir, path) = name_path();
        let targets = [String::from("Own body")];
        let parsed =
            ReadTarget::parse_all(&targets, &path, FileFormat::Markdown).collect::<Vec<_>>();
        assert_eq!(parsed.len(), 1);
        assert_eq!(heading_text(&parsed[0]), "Own body");
    }

    #[test]
    fn parse_all_file_name_prefix_is_dropped() {
        let (_dir, path) = name_path();
        let targets = [String::from("name:77")];
        let parsed =
            ReadTarget::parse_all(&targets, &path, FileFormat::Markdown).collect::<Vec<_>>();
        assert_eq!(parsed.len(), 1);
        assert_eq!(line_ends(&parsed[0]), (77, 77));
    }

    #[test]
    fn read_without_a_failure_has_no_failures() {
        let (_dir, held, path) = opened("section.md", &original_text(SECTION));
        let document = held.open(&path).unwrap();
        let targets = [String::from("Own body")];
        let content = read_at(&document, &targets, None, RenderOptions::new());
        assert!(!content.has_failures());
        assert!(
            matches!(content.body, ContentBody::Selected(_)),
            "{content:?}"
        );
        let text = content.to_string();
        assert!(text.starts_with("@section 1-6 fp="), "{text}");
        assert!(!text.contains("@error"), "{text}");
    }

    #[test]
    fn read_without_targets_gives_the_outline() {
        let (_dir, held, path) = opened("section.md", &original_text(SECTION));
        let document = held.open(&path).unwrap();
        let content = read_at(&document, &[], None, RenderOptions::new());
        assert!(!content.has_failures());
        assert!(
            matches!(content.body, ContentBody::Outline(_)),
            "{content:?}"
        );
        let text = content.to_string();
        assert!(text.starts_with("@file 1-8 "), "{text}");
        assert!(text.contains("@section 1-6 "), "{text}");
        assert!(text.contains(" # Own body\n"), "{text}");
        assert!(!text.contains("kept-line"), "{text}");
        assert_eq!(content.output_len(), text.len());
    }

    #[test]
    fn read_failure_counts_when_the_item_is_excluded() {
        let lines = ["first-line", "second-line"];
        let (_dir, held, path) = opened("lines.txt", &original_text(&lines));
        let document = held.open(&path).unwrap();
        let targets = [String::from("9")];
        let content = read_at(
            &document,
            &targets,
            None,
            RenderOptions::new().limit(Some(1)),
        );
        assert!(content.has_failures());
        assert_eq!(content.to_string(), "@error lines 9 not found\n");
    }

    #[test]
    fn late_nul_is_a_file_failure() {
        let mut bytes = vec![b'a'; 8192];
        bytes.push(b'\n');
        bytes.extend_from_slice(b"tail\0\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("late.md");
        std::fs::write(&path, bytes).unwrap();
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let targets = [String::from("1")];
        let content = read_at(&document, &targets, None, RenderOptions::new());
        assert!(content.has_failures());
        let text = content.to_string();
        assert!(
            text.contains("@error text 2 not valid: binary from this line on\n"),
            "{text}"
        );
    }
}
