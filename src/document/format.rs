// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How each format writes a document: the format a document is written in, from its name or
//! the file's extension, and the error of a format name that is not known; which kind each
//! line is, and the level of a heading, bound together, for a line and for the line before it
//! that the line changes; the marks in a heading's text, the marks that give a requested
//! heading its level, and where a block's name comes from.

mod markdown;

pub use markdown::MarkdownFormat;

use std::ffi::OsStr;
use std::num::NonZeroU8;
use std::path::Path;
use std::str::FromStr;

/// The extensions of Markdown files, compared without regard to ASCII case.
const MARKDOWN_EXTENSIONS: [&str; 4] = ["md", "mdc", "mdx", "markdown"];

pub use crate::error::FormatError;

/// The format a document is written in. The formats reserved for later, such as `asciidoc`
/// and `rst`, are read as [`FileFormat::Plain`] until they are implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FileFormat {
    /// Markdown, `--format markdown`.
    Markdown,
    /// Plain text, `--format text`: no headings.
    Plain,
}

impl FileFormat {
    /// The format of a file by its extension: [`FileFormat::Markdown`] for `.md`, `.mdc`, `.mdx`
    /// and `.markdown`, [`FileFormat::Plain`] for any other extension and for none.
    #[must_use]
    pub fn from_path(path: &Path) -> Self {
        let is_markdown = path
            .extension()
            .and_then(OsStr::to_str)
            .is_some_and(|extension| {
                MARKDOWN_EXTENSIONS
                    .iter()
                    .any(|markdown_extension| extension.eq_ignore_ascii_case(markdown_extension))
            });
        if is_markdown {
            Self::Markdown
        } else {
            Self::Plain
        }
    }

    /// Whether the format has headings at all: Markdown does; plain text, and so every
    /// format read as it, has none, and a heading requested in it lands on nothing.
    #[must_use]
    pub fn has_headings(self) -> bool {
        match self {
            Self::Markdown => true,
            Self::Plain => false,
        }
    }

    /// The level the heading marks at the start of a requested heading give, such as 2 for
    /// `## Daily use` in Markdown; `None` without marks, and always `None` in a format that has
    /// no heading marks.
    #[must_use]
    pub fn heading_mark_level(self, text: &str) -> Option<HeadingLevel> {
        match self {
            Self::Markdown => MarkdownFormat::heading_mark_level(text),
            Self::Plain => PlainFormat::heading_mark_level(text),
        }
    }

    /// Strips the heading marks of this format from `text`, such as the `#` around a
    /// Markdown heading, as [`Format::strip_heading_marks`] does.
    #[must_use]
    pub fn strip_heading_marks(self, text: &str) -> &str {
        match self {
            Self::Markdown => MarkdownFormat::strip_heading_marks(text),
            Self::Plain => PlainFormat::strip_heading_marks(text),
        }
    }

    /// The part of a line of `kind` a block's name is taken from, with this format's markup at
    /// its start taken off, as [`Format::block_name_source`] does.
    #[must_use]
    pub fn block_name_source(self, kind: LineKind, line_text: &str) -> Option<&str> {
        match self {
            Self::Markdown => MarkdownFormat::block_name_source(kind, line_text),
            Self::Plain => PlainFormat::block_name_source(kind, line_text),
        }
    }
}

impl FromStr for FileFormat {
    type Err = FormatError;

    /// Takes a format name: `markdown` or `text`. Case and surrounding ASCII whitespace do
    /// not matter.
    ///
    /// # Errors
    ///
    /// Returns [`FormatError::Unknown`] with `name` as given for any other name,
    /// including `md` and the reserved formats such as `asciidoc` and `rst`.
    fn from_str(name: &str) -> Result<Self, FormatError> {
        let trimmed_name = name.trim_ascii();
        if trimmed_name.eq_ignore_ascii_case("markdown") {
            Ok(Self::Markdown)
        } else if trimmed_name.eq_ignore_ascii_case("text") {
            Ok(Self::Plain)
        } else {
            Err(FormatError::Unknown {
                name: name.to_owned(),
            })
        }
    }
}

/// The kind of a line, as its format reads it. Plain text has only [`LineKind::Blank`] and
/// [`LineKind::Text`]; the other kinds are Markdown's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LineKind {
    /// A line that is empty once whitespace is taken off, outside a fenced code block and the
    /// front matter.
    Blank,
    /// Ordinary text: a line of a paragraph, an HTML tag such as `<h2>Basics</h2>`, and any line
    /// no other kind takes.
    Text,
    /// A heading line of any level: `#` through `######` at the start, or the line above a `=`
    /// or `-` underline in Markdown. Its [`HeadingLevel`] is kept alongside the heading, not in
    /// the line kind.
    Heading,
    /// A line entirely of `=` or of `-` that makes the line above it a heading; it is not a
    /// heading itself.
    SetextUnderline,
    /// A line that opens or closes a fenced code block.
    FenceMarker,
    /// A line inside a fenced code block, blank lines included, or a line of indented code.
    Code,
    /// A line of the front matter, its opening and closing `---` included.
    FrontMatter,
    /// A row of a table: one that starts with `|`, a delimiter row such as `|---|---|`, the
    /// header above a delimiter row, or a row with `|` right after another row.
    Table,
    /// A line that starts a list item, such as `- ` or `1. `.
    ListItem,
    /// A link reference definition, such as `[name]: https://example.com`.
    LinkDefinition,
    /// A thematic break, such as `***` or `- - -`.
    ThematicBreak,
    /// A line that is only bold text, such as `**A short title**`; it is not a heading.
    Bold,
}

impl LineKind {
    /// Every line kind, at the index of its compact code (`0..Self::ALL.len()`).
    pub const ALL: [Self; 12] = [
        Self::Blank,
        Self::Text,
        Self::Heading,
        Self::SetextUnderline,
        Self::FenceMarker,
        Self::Code,
        Self::FrontMatter,
        Self::Table,
        Self::ListItem,
        Self::LinkDefinition,
        Self::ThematicBreak,
        Self::Bold,
    ];

    /// The compact zero-based code of this kind, in `0..Self::ALL.len()`.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Blank => 0,
            Self::Text => 1,
            Self::Heading => 2,
            Self::SetextUnderline => 3,
            Self::FenceMarker => 4,
            Self::Code => 5,
            Self::FrontMatter => 6,
            Self::Table => 7,
            Self::ListItem => 8,
            Self::LinkDefinition => 9,
            Self::ThematicBreak => 10,
            Self::Bold => 11,
        }
    }

    /// The kind with compact code `code`, or `None` when `code` is out of range.
    #[must_use]
    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Blank),
            1 => Some(Self::Text),
            2 => Some(Self::Heading),
            3 => Some(Self::SetextUnderline),
            4 => Some(Self::FenceMarker),
            5 => Some(Self::Code),
            6 => Some(Self::FrontMatter),
            7 => Some(Self::Table),
            8 => Some(Self::ListItem),
            9 => Some(Self::LinkDefinition),
            10 => Some(Self::ThematicBreak),
            11 => Some(Self::Bold),
            _ => None,
        }
    }

    /// Whether a line of this kind is part of body content: every line but a blank line, a
    /// heading and the underline of one. Blank lines in fenced code are [`LineKind::Code`],
    /// so they stay part of body content.
    #[must_use]
    pub const fn is_body_content(self) -> bool {
        match self {
            Self::Blank | Self::Heading | Self::SetextUnderline => false,
            Self::Text
            | Self::FenceMarker
            | Self::Code
            | Self::FrontMatter
            | Self::Table
            | Self::ListItem
            | Self::LinkDefinition
            | Self::ThematicBreak
            | Self::Bold => true,
        }
    }
}

const _: () = {
    let mut index = 0usize;
    let mut code = 0u8;
    while index < LineKind::ALL.len() {
        let kind = LineKind::ALL[index];
        assert!(kind.code() == code);
        assert!(
            matches!(LineKind::from_code(code), Some(decoded) if decoded.code() == kind.code())
        );
        index += 1;
        code += 1;
    }
    assert!(LineKind::from_code(code).is_none());
};

/// The level of a heading, starting at 1; 1 is the outermost.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HeadingLevel(NonZeroU8);

impl HeadingLevel {
    /// Level `level`, or `None` when `level` is 0.
    #[must_use]
    pub const fn new(level: u8) -> Option<Self> {
        match NonZeroU8::new(level) {
            Some(level) => Some(Self(level)),
            None => None,
        }
    }

    /// The level, from 1 on.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self.0.get()
    }
}

/// Plain text. Lines are only blank or not blank; there are no headings, so no marks to strip
/// and no heading marks in a request; a block's name comes from its line as it is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlainFormat;

impl Format for PlainFormat {
    fn classify(&mut self, line_text: &str) -> ClassifiedLine {
        let Some(&first) = line_text.as_bytes().first() else {
            return ClassifiedLine::BLANK;
        };
        // Every non-ASCII Unicode White_Space code point (U+0085, U+00A0, U+1680,
        // U+2000..=U+200A, U+2028, U+2029, U+202F, U+205F, U+3000) has UTF-8 lead byte
        // 0xC2 or 0xE1..=0xE3.
        if first.is_ascii_graphic()
            || (first >= 0x80 && !matches!(first, 0xC2 | 0xE1..=0xE3))
            || !line_text.trim_start().is_empty()
        {
            ClassifiedLine::TEXT
        } else {
            ClassifiedLine::BLANK
        }
    }

    /// Always: plain text has no state.
    fn is_reset_by(_kind: LineKind) -> bool {
        true
    }

    fn block_name_source(_kind: LineKind, line_text: &str) -> Option<&str> {
        Some(line_text)
    }
}

/// The way one format writes a document. A value is the line classifier and its state, as a
/// value: it starts at the beginning of a file through `Default`, or after a blank line
/// through [`Format::state_after_blank`], and is fed the lines in order. It is `Clone` and
/// `PartialEq`, so that a scan can start a chunk in the state the chunk before ended in and
/// tell whether two scans are in the same state; two equal states classify every line after
/// alike. The other associated functions do not depend on where a line is.
pub trait Format: Clone + PartialEq + Default + Send {
    /// Classifies the next line, given without its line ending. Some kinds are known only
    /// when the next line comes, such as a heading underlined by `===`, so the result can
    /// also change the kind of the line before.
    #[must_use]
    fn classify(&mut self, line_text: &str) -> ClassifiedLine;

    /// Whether the next line is read inside a fenced code block; defaults to false for formats
    /// without fences.
    #[must_use]
    fn is_in_fence(&self) -> bool {
        false
    }

    /// Whether the next line is read inside a provisional block: one that only the first
    /// line of a file can open, and that is a block only if a closing line comes. Its lines
    /// are classified as inside it until then; if no closing line comes before the end of the
    /// file, every line from the first is classified again from [`Format::state_after_blank`].
    /// A block that ends with the file when unclosed, such as fenced code, is not provisional.
    /// Defaults to false for formats without a provisional block.
    #[must_use]
    fn is_in_provisional_block(&self) -> bool {
        false
    }

    /// Whether `line_text`, without its line ending, is the delimiter line that opens a
    /// provisional block at the start of a file and closes it later, as
    /// [`Format::is_in_provisional_block`] says. Defaults to false for formats without a
    /// provisional block.
    #[must_use]
    fn is_provisional_block_delimiter(_line_text: &str) -> bool {
        false
    }

    /// Whether the first line of a file, of `kind` after classification and reading `line_text`
    /// without its line ending, was an unclosed provisional opener that fell back to an
    /// ordinary line when classified from [`Format::state_after_blank`]. Only a line that
    /// [`Format::is_provisional_block_delimiter`] accepts can be one; a closed provisional
    /// block's first line returns false. Defaults to false for formats without a provisional
    /// block.
    #[must_use]
    fn is_unclosed_provisional_opener(_kind: LineKind, _line_text: &str) -> bool {
        false
    }

    /// The classifier after a blank line that does not start the file: as it is at the start
    /// of the file, fed one empty line.
    #[must_use]
    fn state_after_blank() -> Self {
        let mut format = Self::default();
        let _ = format.classify("");
        format
    }

    /// Whether a line of `kind`, as classification leaves it, puts the classifier in the state
    /// [`Format::state_after_blank`] gives, whatever state it was in before: then the lines
    /// after it classify the same whatever came before it.
    #[must_use]
    fn is_reset_by(kind: LineKind) -> bool;

    /// Whether classifying the line `text` starts with may produce a heading kind on this line
    /// or on the line before it, whatever state the classifier is in. A line for which this is
    /// false does neither. Only how the line starts is looked at, so `text` may run on past
    /// the line's end. Defaults to false for formats without headings.
    #[must_use]
    fn can_produce_heading(_text: &str) -> bool {
        false
    }

    /// Strips this format's marks from a heading's text, such as the `#` around a Markdown
    /// heading, before the text is normalized. Defaults to returning `text` unchanged.
    #[must_use]
    fn strip_heading_marks(text: &str) -> &str {
        text
    }

    /// The level the heading marks at the start of a requested heading give; `None` without
    /// marks, and defaults to `None` for formats without heading marks.
    #[must_use]
    fn heading_mark_level(_text: &str) -> Option<HeadingLevel> {
        None
    }

    /// The raw source slice of a block's name from a line of `kind` reading `line_text`
    /// without its line ending, with this format's leading markup taken off; `None` if the
    /// line is never a name's source.
    #[must_use]
    fn block_name_source(kind: LineKind, line_text: &str) -> Option<&str>;
}

/// What [`Format::classify`] tells about a line: its own classification, and the one the
/// line before has now when this line changed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassifiedLine {
    current: LineClassification,
    previous_revision: Option<LineClassification>,
}

impl ClassifiedLine {
    const BLANK: Self = Self::new(LineClassification::BLANK);
    const TEXT: Self = Self::new(LineClassification::TEXT);
    const FENCE_MARKER: Self = Self::new(LineClassification::FENCE_MARKER);
    const CODE: Self = Self::new(LineClassification::CODE);
    const FRONT_MATTER: Self = Self::new(LineClassification::FRONT_MATTER);
    const TABLE: Self = Self::new(LineClassification::TABLE);
    const LIST_ITEM: Self = Self::new(LineClassification::LIST_ITEM);
    const LINK_DEFINITION: Self = Self::new(LineClassification::LINK_DEFINITION);
    const THEMATIC_BREAK: Self = Self::new(LineClassification::THEMATIC_BREAK);
    const BOLD: Self = Self::new(LineClassification::BOLD);

    /// A line classified `current` that leaves the line before as it was.
    #[must_use]
    pub const fn new(current: LineClassification) -> Self {
        Self {
            current,
            previous_revision: None,
        }
    }

    /// A line classified `current` that changes the line before to `previous`, such as a
    /// `===` underline that makes the line above it a heading, or a delimiter row that makes
    /// the line above it a table header.
    #[must_use]
    pub const fn revising_previous(
        current: LineClassification,
        previous: LineClassification,
    ) -> Self {
        Self {
            current,
            previous_revision: Some(previous),
        }
    }

    /// The classification of this line.
    #[must_use]
    pub const fn current(self) -> LineClassification {
        self.current
    }

    /// The classification the line before has now, when this line changed it.
    #[must_use]
    pub const fn previous_revision(self) -> Option<LineClassification> {
        self.previous_revision
    }
}

/// The kind of a line together with its heading level: a [`LineKind::Heading`] always has a
/// level, and no other kind has one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineClassification {
    kind: LineKind,
    heading_level: Option<HeadingLevel>,
}

impl LineClassification {
    /// A blank line.
    pub const BLANK: Self = Self::plain(LineKind::Blank);
    /// An ordinary text line.
    pub const TEXT: Self = Self::plain(LineKind::Text);
    /// A setext heading underline.
    pub const SETEXT_UNDERLINE: Self = Self::plain(LineKind::SetextUnderline);
    /// A fenced code block delimiter line.
    pub const FENCE_MARKER: Self = Self::plain(LineKind::FenceMarker);
    /// A code line.
    pub const CODE: Self = Self::plain(LineKind::Code);
    /// A front-matter line.
    pub const FRONT_MATTER: Self = Self::plain(LineKind::FrontMatter);
    /// A table line.
    pub const TABLE: Self = Self::plain(LineKind::Table);
    /// A list item line.
    pub const LIST_ITEM: Self = Self::plain(LineKind::ListItem);
    /// A link reference definition line.
    pub const LINK_DEFINITION: Self = Self::plain(LineKind::LinkDefinition);
    /// A thematic break line.
    pub const THEMATIC_BREAK: Self = Self::plain(LineKind::ThematicBreak);
    /// A standalone bold line.
    pub const BOLD: Self = Self::plain(LineKind::Bold);

    const fn plain(kind: LineKind) -> Self {
        Self {
            kind,
            heading_level: None,
        }
    }

    /// A heading line of `level`.
    #[must_use]
    pub const fn heading(level: HeadingLevel) -> Self {
        Self {
            kind: LineKind::Heading,
            heading_level: Some(level),
        }
    }

    /// The kind of the line.
    #[must_use]
    pub const fn kind(self) -> LineKind {
        self.kind
    }

    /// The level of the line when it is a heading; `None` otherwise.
    #[must_use]
    pub const fn heading_level(self) -> Option<HeadingLevel> {
        self.heading_level
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::str::FromStr;

    use super::{
        ClassifiedLine, FileFormat, Format, FormatError, HeadingLevel, LineClassification,
        LineKind, PlainFormat,
    };

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || assert_send_sync_static::<FormatError>();

    #[test]
    fn zero_is_not_a_level_and_levels_above_six_are_allowed() {
        assert_eq!(HeadingLevel::new(0), None);
        assert_eq!(HeadingLevel::new(1).map(HeadingLevel::as_u8), Some(1));
        assert_eq!(HeadingLevel::new(7).map(HeadingLevel::as_u8), Some(7));
        assert_eq!(HeadingLevel::new(255).map(HeadingLevel::as_u8), Some(255));
    }

    #[test]
    fn plain_format_classifies_blank_whitespace_and_text() {
        let mut format = PlainFormat;
        for blank in [
            "",
            "   ",
            "\t",
            "\u{0085}",
            "\u{00a0}",
            "\u{1680}",
            "\u{2003}",
            "\u{3000}",
            " \t\u{00a0}\u{3000}",
        ] {
            assert_eq!(
                format.classify(blank).current().kind(),
                LineKind::Blank,
                "{blank:?}"
            );
        }
        for text in ["# title", "a", "  indented", "\u{00a0}a", "αβγ", "€—", "é"] {
            assert_eq!(
                format.classify(text).current().kind(),
                LineKind::Text,
                "{text:?}"
            );
        }
        let mut buf = [0u8; 4];
        for c in '\u{80}'..=char::MAX {
            if c.is_whitespace() {
                let first = c.encode_utf8(&mut buf).as_bytes()[0];
                assert!(
                    matches!(first, 0xC2 | 0xE1..=0xE3),
                    "U+{:04X} has unguarded UTF-8 lead byte {first:#x}",
                    u32::from(c)
                );
            }
        }
    }

    #[test]
    fn heading_always_has_a_level_and_no_other_kind_has_one() {
        let non_headings = [
            (LineKind::Blank, LineClassification::BLANK),
            (LineKind::Text, LineClassification::TEXT),
            (
                LineKind::SetextUnderline,
                LineClassification::SETEXT_UNDERLINE,
            ),
            (LineKind::FenceMarker, LineClassification::FENCE_MARKER),
            (LineKind::Code, LineClassification::CODE),
            (LineKind::FrontMatter, LineClassification::FRONT_MATTER),
            (LineKind::Table, LineClassification::TABLE),
            (LineKind::ListItem, LineClassification::LIST_ITEM),
            (
                LineKind::LinkDefinition,
                LineClassification::LINK_DEFINITION,
            ),
            (LineKind::ThematicBreak, LineClassification::THEMATIC_BREAK),
            (LineKind::Bold, LineClassification::BOLD),
        ];
        assert_eq!(non_headings.len(), LineKind::ALL.len() - 1);
        for (kind, line) in non_headings {
            assert_ne!(kind, LineKind::Heading);
            assert_eq!(line.kind(), kind);
            assert_eq!(line.heading_level(), None, "{kind:?}");
        }
        for level in [1, 2, 6, 7] {
            let level = HeadingLevel::new(level).unwrap();
            let heading = LineClassification::heading(level);
            assert_eq!(heading.kind(), LineKind::Heading);
            assert_eq!(heading.heading_level(), Some(level));
        }
    }

    #[test]
    fn line_and_the_revision_of_the_line_before_each_carry_their_level() {
        let underline = LineClassification::SETEXT_UNDERLINE;
        let title = LineClassification::heading(HeadingLevel::new(2).unwrap());
        let classified = ClassifiedLine::revising_previous(underline, title);
        assert_eq!(classified.current(), underline);
        assert_eq!(classified.previous_revision(), Some(title));
        let heading = ClassifiedLine::new(title);
        assert_eq!(heading.current().heading_level(), HeadingLevel::new(2));
        assert_eq!(heading.previous_revision(), None);
        assert_eq!(
            ClassifiedLine::TEXT,
            ClassifiedLine::new(LineClassification::TEXT)
        );
    }

    #[test]
    fn plain_text_keeps_a_hash() {
        assert_eq!(FileFormat::Plain.heading_mark_level("# title"), None);
        assert_eq!(FileFormat::Plain.strip_heading_marks("# title"), "# title");
    }

    #[test]
    fn only_markdown_has_headings() {
        assert!(FileFormat::Markdown.has_headings());
        assert!(!FileFormat::Plain.has_headings());
    }

    #[test]
    fn markdown_heading_marks_give_the_level() {
        assert_eq!(
            FileFormat::Markdown.heading_mark_level("## Daily usage"),
            HeadingLevel::new(2)
        );
        assert_eq!(
            FileFormat::Markdown.strip_heading_marks("## Daily usage"),
            "Daily usage"
        );
    }

    #[test]
    fn block_name_source_follows_the_classified_line_kind() {
        assert_eq!(
            FileFormat::Markdown.block_name_source(LineKind::FenceMarker, "```rust"),
            None
        );
        assert_eq!(
            FileFormat::Markdown.block_name_source(LineKind::Code, "```"),
            Some("```")
        );
        assert_eq!(
            FileFormat::Markdown.block_name_source(LineKind::ListItem, "  - item"),
            Some("item")
        );
        assert_eq!(
            FileFormat::Markdown.block_name_source(LineKind::Code, "  - item"),
            Some("  - item")
        );
        assert_eq!(
            FileFormat::Plain.block_name_source(LineKind::Text, "- item"),
            Some("- item")
        );
    }

    #[test]
    fn file_format_parses_names_in_any_case() {
        for name in ["markdown", "Markdown", "MARKDOWN"] {
            assert_eq!(
                FileFormat::from_str(name).unwrap(),
                FileFormat::Markdown,
                "{name}"
            );
        }
        for name in ["text", "Text", "TEXT"] {
            assert_eq!(
                FileFormat::from_str(name).unwrap(),
                FileFormat::Plain,
                "{name}"
            );
        }
    }

    #[test]
    fn file_format_rejects_an_unknown_format() {
        let error = FileFormat::from_str("rst").unwrap_err();
        assert!(matches!(
            &error,
            FormatError::Unknown { name } if name == "rst"
        ));
        assert_eq!(error.to_string(), "unknown format 'rst'");
    }

    #[test]
    fn format_follows_the_extension() {
        for path in ["dir/a.md", "dir/a.mdc", "dir/a.mdx", "dir/a.markdown"] {
            assert_eq!(
                FileFormat::from_path(Path::new(path)),
                FileFormat::Markdown,
                "{path}"
            );
        }
        for path in [
            "dir/a.txt",
            "dir/a.adoc",
            "dir/a.rst",
            "dir/a.org",
            "dir/a.tex",
            "dir/a",
        ] {
            assert_eq!(
                FileFormat::from_path(Path::new(path)),
                FileFormat::Plain,
                "{path}"
            );
        }
    }

    #[test]
    fn every_kind_round_trips_through_its_compact_code() {
        for (index, &kind) in LineKind::ALL.iter().enumerate() {
            let code = u8::try_from(index).unwrap();
            assert_eq!(kind.code(), code, "{kind:?}");
            assert_eq!(LineKind::from_code(code), Some(kind), "{kind:?}");
        }
        for out_of_range in u8::try_from(LineKind::ALL.len()).unwrap()..=u8::MAX {
            assert_eq!(LineKind::from_code(out_of_range), None, "{out_of_range}");
        }
    }

    #[test]
    fn body_content_excludes_only_blank_heading_and_setext_underline() {
        for kind in LineKind::ALL {
            let expected = !matches!(
                kind,
                LineKind::Blank | LineKind::Heading | LineKind::SetextUnderline
            );
            assert_eq!(kind.is_body_content(), expected, "{kind:?}");
        }
    }
}
