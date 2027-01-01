// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Markdown: the line classifier with its front matter, fenced code, HTML blocks and
//! body-only previous-line context, the `#` marks of a heading, and the list markers taken
//! off a block's name.

mod html_block;

use super::{ClassifiedLine, Format, HeadingLevel, LineClassification, LineKind};

use html_block::HtmlBlock;

/// The most columns of indentation a heading, fence, table row, delimiter row, setext
/// underline, thematic break or link definition can have; one more makes indented code.
const MAX_INDENT: usize = 3;

/// The deepest heading level `CommonMark` recognizes: 1 through 6 `#`.
const MAX_HEADING_LEVEL: usize = 6;

/// The line that opens and closes the front matter.
const FRONT_MATTER_DELIMITER: &str = "---";

/// Markdown. As a line classifier it models its mode explicitly: file start, front matter,
/// fenced code, an HTML block, or body. Only the body mode carries the minimal previous-line
/// context that affects the next line; the other modes carry none.
///
/// Headings are `#` through `######` followed by a space, a tab or the end of the line, with
/// at most three columns of indentation, or a line of paragraph text underlined by a line
/// entirely of `=` (level 1) or `-` (level 2). There are none in the front matter, in fenced
/// or indented code, in an HTML comment or HTML block, or in a line that is only bold; the
/// underline does not go with a list item, a block quote, their lazy continuations, an
/// indented continuation of a link definition, or a table row. HTML heading tags are ordinary
/// text.
///
/// The front matter is a first line `---` through the next `---`: the provisional block of
/// [`Format::is_in_provisional_block`]. The classifier cannot know at the opening line whether
/// a closing one will come, so it reads on as in the front matter; `is_in_provisional_block`
/// tells that the file ended without a close, and then its lines are classified again from
/// [`Format::state_after_blank`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownFormat {
    state: State,
}

impl MarkdownFormat {
    /// Full classification without the fast-path shortcuts; [`Format::classify`] calls this
    /// whenever the fast path does not apply, and property tests check both match on every
    /// line and state.
    fn classify_full(&mut self, line_text: &str) -> ClassifiedLine {
        match self.state {
            State::FileStart if Self::is_provisional_block_delimiter(line_text) => {
                self.state = State::FrontMatter;
                ClassifiedLine::FRONT_MATTER
            }
            State::FileStart => {
                let (columns, rest) = Self::indentation(line_text);
                self.classify_body_or_html(PreviousLine::Neutral, columns, rest)
            }
            State::Body(previous) => {
                let (columns, rest) = Self::indentation(line_text);
                self.classify_body_or_html(previous, columns, rest)
            }
            State::FrontMatter => {
                if Self::is_provisional_block_delimiter(line_text) {
                    self.state = State::Body(PreviousLine::Neutral);
                }
                ClassifiedLine::FRONT_MATTER
            }
            State::Fence(fence) => {
                if fence.is_closed_by(line_text) {
                    self.state = State::Body(PreviousLine::Neutral);
                    ClassifiedLine::FENCE_MARKER
                } else {
                    ClassifiedLine::CODE
                }
            }
            State::Html(block) => self.classify_html(block, line_text),
        }
    }

    /// Classifies a line outside the front matter, fenced code and HTML blocks, first trying
    /// to open an HTML block. `columns` and `rest` are its indentation, computed once for the
    /// line.
    fn classify_body_or_html(
        &mut self,
        previous: PreviousLine,
        columns: usize,
        rest: &str,
    ) -> ClassifiedLine {
        if let Some(opened) = self.open_html(previous, columns, rest) {
            return opened;
        }
        self.classify_body(previous, columns, rest)
    }

    /// Classifies a body line that did not open an HTML block and updates `self.state`.
    fn classify_body(
        &mut self,
        previous: PreviousLine,
        columns: usize,
        rest: &str,
    ) -> ClassifiedLine {
        if rest.is_empty() {
            self.state = State::Body(PreviousLine::Neutral);
            return ClassifiedLine::BLANK;
        }
        if columns > MAX_INDENT {
            return if !previous.allows_indented_continuation() {
                self.state = State::Body(PreviousLine::Neutral);
                ClassifiedLine::CODE
            } else if Self::strip_list_marker(rest).is_some() {
                self.state = State::Body(PreviousLine::ListItem);
                ClassifiedLine::LIST_ITEM
            } else if previous.continues_as_container(true) {
                self.state = State::Body(PreviousLine::ContainerParagraph);
                ClassifiedLine::TEXT
            } else if Self::has_pipe(rest.as_bytes()) {
                self.state = State::Body(PreviousLine::ParagraphWithPipe);
                ClassifiedLine::TEXT
            } else {
                self.state = State::Body(PreviousLine::Paragraph);
                ClassifiedLine::TEXT
            };
        }
        if rest.starts_with('>') {
            self.state = State::Body(PreviousLine::ContainerParagraph);
            return ClassifiedLine::TEXT;
        }
        if let Some(fence) = Fence::open(rest) {
            self.state = State::Fence(fence);
            return ClassifiedLine::FENCE_MARKER;
        }
        if let Some(level) = Self::atx_level(rest) {
            self.state = State::Body(PreviousLine::Neutral);
            return ClassifiedLine::new(LineClassification::heading(level));
        }
        if previous.accepts_setext_underline()
            && let Some(level) = Self::setext_level(rest)
        {
            self.state = State::Body(PreviousLine::Neutral);
            return ClassifiedLine::revising_previous(
                LineClassification::SETEXT_UNDERLINE,
                LineClassification::heading(level),
            );
        }
        let has_pipe = rest.starts_with('|') || Self::has_pipe(rest.as_bytes());
        if Self::is_delimiter_row(rest, has_pipe) {
            self.state = State::Body(PreviousLine::Table);
            return if previous.accepts_table_header() {
                ClassifiedLine::revising_previous(
                    LineClassification::TABLE,
                    LineClassification::TABLE,
                )
            } else {
                ClassifiedLine::TABLE
            };
        }
        if Self::is_thematic_break(rest) {
            self.state = State::Body(PreviousLine::Neutral);
            return ClassifiedLine::THEMATIC_BREAK;
        }
        if rest.starts_with('|') || (previous == PreviousLine::Table && has_pipe) {
            self.state = State::Body(PreviousLine::Table);
            return ClassifiedLine::TABLE;
        }
        if Self::is_link_definition(rest) {
            self.state = State::Body(PreviousLine::LinkDefinition);
            return ClassifiedLine::LINK_DEFINITION;
        }
        if Self::strip_list_marker(rest).is_some() {
            self.state = State::Body(PreviousLine::ListItem);
            return ClassifiedLine::LIST_ITEM;
        }
        let next_previous = if previous.continues_as_container(false) {
            PreviousLine::ContainerParagraph
        } else if has_pipe {
            PreviousLine::ParagraphWithPipe
        } else {
            PreviousLine::Paragraph
        };
        self.state = State::Body(next_previous);
        if Self::is_bold(rest) {
            ClassifiedLine::BOLD
        } else {
            ClassifiedLine::TEXT
        }
    }

    /// Opens an HTML block with `rest`, a line outside the front matter, fenced code and
    /// HTML blocks, when it starts one; the line is text, and the classifier reads on inside
    /// the block unless this line already ends it.
    fn open_html(
        &mut self,
        previous: PreviousLine,
        columns: usize,
        rest: &str,
    ) -> Option<ClassifiedLine> {
        if columns > MAX_INDENT {
            return None;
        }
        let block = HtmlBlock::open(rest, previous.allows_complete_tag_opener())?;
        self.state = if block.has_explicit_closer_in(rest) {
            State::Body(PreviousLine::Neutral)
        } else {
            State::Html(block)
        };
        Some(ClassifiedLine::TEXT)
    }

    /// Classifies a line inside the HTML block `block`: text, up to the line that ends the
    /// block, or up to the blank line that ends one of the kinds that a blank line ends,
    /// which is not part of it.
    fn classify_html(&mut self, block: HtmlBlock, line_text: &str) -> ClassifiedLine {
        if block == HtmlBlock::UntilBlank && Self::is_blank_line(line_text) {
            self.state = State::Body(PreviousLine::Neutral);
            return ClassifiedLine::BLANK;
        }
        if block.has_explicit_closer_in(line_text) {
            self.state = State::Body(PreviousLine::Neutral);
        }
        ClassifiedLine::TEXT
    }

    /// The columns of leading spaces and tabs in `line_text`, a tab reaching the next multiple of
    /// four, and the line after them.
    fn indentation(line_text: &str) -> (usize, &str) {
        let rest = line_text.trim_start_matches([' ', '\t']);
        let columns =
            line_text
                .bytes()
                .take(line_text.len() - rest.len())
                .fold(0, |columns, byte| {
                    if byte == b'\t' {
                        columns + 4 - columns % 4
                    } else {
                        columns + 1
                    }
                });
        (columns, rest)
    }

    /// Whether `line_text` is blank in Markdown: empty or only spaces and tabs.
    fn is_blank_line(line_text: &str) -> bool {
        line_text.bytes().all(|byte| matches!(byte, b' ' | b'\t'))
    }

    /// Whether `bytes` holds a `|`. Most lines are short, and a call to `memchr` for each
    /// costs more than looking eight bytes at a time.
    fn has_pipe(bytes: &[u8]) -> bool {
        const ONES: u64 = u64::from_ne_bytes([0x01; 8]);
        const HIGHS: u64 = u64::from_ne_bytes([0x80; 8]);
        const PIPES: u64 = u64::from_ne_bytes([b'|'; 8]);
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            let word = u64::from_ne_bytes(word) ^ PIPES;
            if word.wrapping_sub(ONES) & !word & HIGHS != 0 {
                return true;
            }
        }
        rest.contains(&b'|')
    }

    /// The level of an ATX heading, `rest` being a line after its indentation: 1 to 6 `#`,
    /// then a space, a tab, or the end of the line. More than six `#` is not a heading.
    fn atx_level(rest: &str) -> Option<HeadingLevel> {
        Self::parse_atx_opening(rest).map(|(level, _)| level)
    }

    /// Parses an ATX heading opening at the start of `rest` (after indentation): 1 to 6 `#`
    /// followed by a space, a tab, or the end of the line. Shared by ATX classification,
    /// heading mark stripping, and requested heading level parsing.
    fn parse_atx_opening(rest: &str) -> Option<(HeadingLevel, &str)> {
        let after = rest.trim_start_matches('#');
        let count = rest.len() - after.len();
        if !(1..=MAX_HEADING_LEVEL).contains(&count) {
            return None;
        }
        if !after.is_empty() && !after.starts_with([' ', '\t']) {
            return None;
        }
        let level = HeadingLevel::new(u8::try_from(count).ok()?)?;
        Some((level, after))
    }

    /// The heading level a setext underline gives the line above, `rest` being a line after
    /// its indentation: entirely `=` for level 1, entirely `-` for level 2, trailing spaces
    /// and tabs aside.
    fn setext_level(rest: &str) -> Option<HeadingLevel> {
        let first = *rest.as_bytes().first()?;
        if !matches!(first, b'=' | b'-') {
            return None;
        }
        let underline = rest.trim_end_matches([' ', '\t']);
        if underline.bytes().all(|byte| byte == first) {
            HeadingLevel::new(if first == b'=' { 1 } else { 2 })
        } else {
            None
        }
    }

    /// Whether `rest`, a line after its indentation, is a table's delimiter row: it has a
    /// `|`, and once one `|` at either end is taken off, every cell between the `|` is one or
    /// more `-` with an optional `:` at either end.
    fn is_delimiter_row(rest: &str, has_pipe: bool) -> bool {
        if !has_pipe {
            return false;
        }
        if !matches!(rest.as_bytes().first(), Some(b'|' | b':' | b'-')) {
            return false;
        }
        let row = rest.trim_matches([' ', '\t']);
        let row = row.strip_prefix('|').unwrap_or(row);
        let row = row.strip_suffix('|').unwrap_or(row);
        row.split('|').all(|cell| {
            let cell = cell.trim_matches([' ', '\t']);
            let dashes = cell.strip_prefix(':').unwrap_or(cell);
            let dashes = dashes.strip_suffix(':').unwrap_or(dashes);
            !dashes.is_empty() && dashes.bytes().all(|byte| byte == b'-')
        })
    }

    /// Whether `rest`, a line after its indentation, is a thematic break: three or more of
    /// the same `*`, `-` or `_`, with only spaces and tabs between and after them.
    fn is_thematic_break(rest: &str) -> bool {
        let mut bytes = rest.bytes();
        let Some(marker) = bytes.next().filter(|&b| matches!(b, b'*' | b'-' | b'_')) else {
            return false;
        };
        let mut count = 1usize;
        for byte in bytes {
            if byte == marker {
                count += 1;
            } else if !matches!(byte, b' ' | b'\t') {
                return false;
            }
        }
        count >= 3
    }

    /// Whether `rest`, a line after its indentation, is a link reference definition:
    /// `[name]:` followed by space or tab, the name not empty and without brackets.
    fn is_link_definition(rest: &str) -> bool {
        let Some((name, after)) = rest
            .strip_prefix('[')
            .and_then(|label| label.split_once("]:"))
        else {
            return false;
        };
        !name.trim().is_empty() && !name.contains(['[', ']']) && after.starts_with([' ', '\t'])
    }

    /// The text after the list marker that `rest`, a line after its indentation, starts with:
    /// `-`, `+` or `*`, or one to nine digits and `.` or `)`, followed by a space, a tab or
    /// the end of the line. `None` if it starts with no list marker.
    fn strip_list_marker(rest: &str) -> Option<&str> {
        let after = if let Some(after) = rest.strip_prefix(['-', '+', '*']) {
            after
        } else {
            let after_digits = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            if !(1..=9).contains(&(rest.len() - after_digits.len())) {
                return None;
            }
            after_digits.strip_prefix(['.', ')'])?
        };
        (after.is_empty() || after.starts_with([' ', '\t']))
            .then(|| after.trim_start_matches([' ', '\t']))
    }

    /// Whether `rest`, a line after its indentation, is only bold text: `**…**` or `__…__`
    /// around text that does not start or end with whitespace and has no other pair of the
    /// marks.
    fn is_bold(rest: &str) -> bool {
        let marks = if rest.starts_with("**") {
            "**"
        } else if rest.starts_with("__") {
            "__"
        } else {
            return false;
        };
        let line = rest.trim_end();
        line.strip_prefix(marks)
            .and_then(|inner| inner.strip_suffix(marks))
            .is_some_and(|inner| {
                !inner.is_empty()
                    && !inner.starts_with(char::is_whitespace)
                    && !inner.ends_with(char::is_whitespace)
                    && !inner.contains(marks)
            })
    }
}

impl Default for MarkdownFormat {
    /// The classifier at the beginning of a file, before its first line.
    fn default() -> Self {
        Self {
            state: State::FileStart,
        }
    }
}

impl Format for MarkdownFormat {
    /// Classifies the next line. The front matter is the first line of the file when it is
    /// `---`, through the next `---`; with no next one, it is not front matter (see
    /// [`Format::is_in_provisional_block`]). A fence follows `CommonMark`: at most three columns of
    /// indentation, then at least three backticks or tildes, an info string after backticks
    /// without a backtick; it closes on the same marker, at least as many, then only spaces
    /// and tabs, or runs to the end of the file. An HTML block follows `CommonMark` too: a
    /// comment and the other blocks that end at a closer through the line with it, a block
    /// of a block-level tag or of a complete tag alone on a line (which does not interrupt a
    /// paragraph) up to the blank line; its lines are text. Indented code is four columns or
    /// more after a line that a paragraph does not go on from. A line entirely of `=` or `-`
    /// after a line of paragraph text makes that line a heading; a delimiter row after a line
    /// of paragraph text with a `|` makes that line a table header.
    fn classify(&mut self, line_text: &str) -> ClassifiedLine {
        let bytes = line_text.as_bytes();
        match self.state {
            State::FileStart | State::Body(_) | State::Html(HtmlBlock::UntilBlank)
                if bytes.is_empty() =>
            {
                self.state = State::Body(PreviousLine::Neutral);
                return ClassifiedLine::BLANK;
            }
            State::Body(previous) => {
                if let Some(&first) = bytes.first()
                    && (first.is_ascii_alphabetic() || first >= 0x80)
                {
                    if previous.continues_as_container(false) {
                        self.state = State::Body(PreviousLine::ContainerParagraph);
                        return ClassifiedLine::TEXT;
                    }
                    if previous != PreviousLine::Table && !Self::has_pipe(bytes) {
                        self.state = State::Body(PreviousLine::Paragraph);
                        return ClassifiedLine::TEXT;
                    }
                }
            }
            State::Fence(fence) => {
                let mut indent = 0;
                while indent <= MAX_INDENT && bytes.get(indent) == Some(&b' ') {
                    indent += 1;
                }
                if indent > MAX_INDENT || bytes.get(indent) != Some(&fence.marker_byte()) {
                    return ClassifiedLine::CODE;
                }
            }
            State::FileStart | State::FrontMatter | State::Html(_) => {}
        }
        self.classify_full(line_text)
    }

    fn is_in_fence(&self) -> bool {
        matches!(self.state, State::Fence(_))
    }

    /// In the front matter, after its opening `---`.
    fn is_in_provisional_block(&self) -> bool {
        self.state == State::FrontMatter
    }

    /// `---`, trailing spaces and tabs aside: the line that opens the front matter as the
    /// first line and closes it.
    fn is_provisional_block_delimiter(line_text: &str) -> bool {
        line_text.trim_end_matches([' ', '\t']) == FRONT_MATTER_DELIMITER
    }

    /// A first line `---` that is a thematic break: had a closing `---` come, it would be
    /// front matter.
    fn is_unclosed_provisional_opener(kind: LineKind, line_text: &str) -> bool {
        kind == LineKind::ThematicBreak && Self::is_provisional_block_delimiter(line_text)
    }

    /// A blank line alone: outside fenced code and the front matter, it leaves the classifier
    /// in the body after a neutral line, which is all its state then.
    fn is_reset_by(kind: LineKind) -> bool {
        kind == LineKind::Blank
    }

    /// An ATX heading starts with `#` and a setext underline with `=` or `-`, after the
    /// indentation, wherever the line is classified.
    fn can_produce_heading(text: &str) -> bool {
        matches!(
            text.trim_start_matches([' ', '\t']).as_bytes().first(),
            Some(b'#' | b'=' | b'-')
        )
    }

    /// Strips the `#` of an ATX heading: leading whitespace, a run of 1 to 6 `#` followed by
    /// a space, a tab or the end of the line, the whitespace after it, and a closing run of
    /// `#` that is the whole text left or follows a space or tab. Text without such a run,
    /// such as a setext heading (including `#include`), is only trimmed.
    fn strip_heading_marks(text: &str) -> &str {
        let text = text.trim();
        let Some((_, after)) = Self::parse_atx_opening(text) else {
            return text;
        };
        let content = after.trim();
        let open = content.trim_end_matches('#');
        if open.is_empty() || open.ends_with([' ', '\t']) {
            open.trim_end()
        } else {
            content
        }
    }

    /// The number of `#` in the run of 1 to 6 that the text starts with, leading whitespace
    /// aside, when followed by a space, a tab, or the end of the line.
    fn heading_mark_level(text: &str) -> Option<HeadingLevel> {
        Self::parse_atx_opening(text.trim_start()).map(|(level, _)| level)
    }

    /// `None` for a fence marker line; for a list item, the line with its indentation and
    /// list marker taken off; otherwise the line as it is.
    fn block_name_source(kind: LineKind, line_text: &str) -> Option<&str> {
        match kind {
            LineKind::FenceMarker => None,
            LineKind::ListItem => {
                let (_, rest) = Self::indentation(line_text);
                Some(Self::strip_list_marker(rest).unwrap_or(line_text))
            }
            LineKind::Blank
            | LineKind::Text
            | LineKind::Heading
            | LineKind::SetextUnderline
            | LineKind::Code
            | LineKind::FrontMatter
            | LineKind::Table
            | LineKind::LinkDefinition
            | LineKind::ThematicBreak
            | LineKind::Bold => Some(line_text),
        }
    }
}

/// Where the classifier is in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// No line has come yet; a first line of `---` opens the front matter.
    FileStart,
    /// In the front matter, after its opening `---`, which no closing `---` has ended yet.
    FrontMatter,
    /// Outside the front matter, fenced code and HTML blocks, with the minimal context from
    /// the previous line.
    Body(PreviousLine),
    /// In a fenced code block, opened by this fence.
    Fence(Fence),
    /// In an HTML block, opened by a line of this kind.
    Html(HtmlBlock),
}

/// The equivalence class of the previous line in [`State::Body`], carrying only the context
/// that can change how the next line is classified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviousLine {
    /// Blank line, heading, setext underline, fence marker, code, front matter, thematic
    /// break, or the closing line of an HTML block.
    Neutral,
    /// A link reference definition: an indented line continues it without becoming
    /// underlinable, and a complete tag alone on the next line still opens an HTML block.
    LinkDefinition,
    /// A list item: a following text or bold line continues it without accepting a setext
    /// underline or table delimiter row.
    ListItem,
    /// A table row: another line containing `|` continues the table without a leading `|`.
    Table,
    /// A paragraph line (text or bold) outside a block quote, list item, or indented link
    /// definition continuation, without a `|`.
    Paragraph,
    /// Like [`PreviousLine::Paragraph`], and containing a `|` so a delimiter row revises it
    /// to a table header.
    ParagraphWithPipe,
    /// A block quote line, a lazy text continuation of a block quote or list item, or an
    /// indented continuation of a link definition.
    ContainerParagraph,
}

impl PreviousLine {
    /// Whether the line before lets a line indented four columns or more continue from it as
    /// text or a list item instead of starting indented code.
    const fn allows_indented_continuation(self) -> bool {
        match self {
            Self::Neutral => false,
            Self::LinkDefinition
            | Self::ListItem
            | Self::Table
            | Self::Paragraph
            | Self::ParagraphWithPipe
            | Self::ContainerParagraph => true,
        }
    }

    /// Whether the line before lets a complete tag alone on the next line open an HTML block
    /// of the seventh kind, which cannot interrupt a paragraph.
    const fn allows_complete_tag_opener(self) -> bool {
        match self {
            Self::Neutral | Self::LinkDefinition => true,
            Self::ListItem
            | Self::Table
            | Self::Paragraph
            | Self::ParagraphWithPipe
            | Self::ContainerParagraph => false,
        }
    }

    /// Whether a setext underline on the next line turns the line before into a heading.
    const fn accepts_setext_underline(self) -> bool {
        match self {
            Self::Paragraph | Self::ParagraphWithPipe => true,
            Self::Neutral
            | Self::LinkDefinition
            | Self::ListItem
            | Self::Table
            | Self::ContainerParagraph => false,
        }
    }

    /// Whether a table delimiter row on the next line turns the line before into a table
    /// header.
    const fn accepts_table_header(self) -> bool {
        match self {
            Self::ParagraphWithPipe => true,
            Self::Neutral
            | Self::LinkDefinition
            | Self::ListItem
            | Self::Table
            | Self::Paragraph
            | Self::ContainerParagraph => false,
        }
    }

    /// Whether a following paragraph line (text or bold) continues a container or link
    /// definition and therefore cannot take a setext underline or table delimiter row.
    const fn continues_as_container(self, is_indented_continuation: bool) -> bool {
        match self {
            Self::ListItem | Self::ContainerParagraph => true,
            Self::LinkDefinition => is_indented_continuation,
            Self::Neutral | Self::Table | Self::Paragraph | Self::ParagraphWithPipe => false,
        }
    }
}

/// The marker character of a fenced code block: backtick or tilde.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum FenceMarker {
    Backtick = b'`',
    Tilde = b'~',
}

impl FenceMarker {
    /// Parses a leading fence marker byte.
    const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            b'`' => Some(Self::Backtick),
            b'~' => Some(Self::Tilde),
            _ => None,
        }
    }

    /// The ASCII byte of this marker.
    const fn as_byte(self) -> u8 {
        self as u8
    }

    /// The character of this marker.
    const fn as_char(self) -> char {
        self as u8 as char
    }
}

/// The opening line of a fenced code block, as far as closing it goes: `marker` is backtick
/// or tilde, repeated `len` times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fence {
    marker: FenceMarker,
    len: usize,
}

impl Fence {
    /// The fence `rest` opens, `rest` being a line after its indentation: at least three
    /// backticks or tildes, and for backticks an info string without a backtick.
    fn open(rest: &str) -> Option<Self> {
        let marker = FenceMarker::from_byte(*rest.as_bytes().first()?)?;
        let info = rest.trim_start_matches(marker.as_char());
        let len = rest.len() - info.len();
        let valid_info = match marker {
            FenceMarker::Backtick => !info.contains('`'),
            FenceMarker::Tilde => true,
        };
        (len >= 3 && valid_info).then_some(Self { marker, len })
    }

    /// Whether `line_text` closes this fence: at most three columns of indentation, then at least
    /// as many of the same marker, then only spaces and tabs.
    fn is_closed_by(self, line_text: &str) -> bool {
        let (columns, rest) = MarkdownFormat::indentation(line_text);
        let after = rest.trim_start_matches(self.marker.as_char());
        columns <= MAX_INDENT
            && rest.len() - after.len() >= self.len
            && MarkdownFormat::is_blank_line(after)
    }

    /// The ASCII byte of this fence's marker.
    const fn marker_byte(self) -> u8 {
        self.marker.as_byte()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use proptest::strategy::Strategy;
    use proptest::test_runner;
    use proptest::{prop_assert_eq, prop_oneof, proptest};
    use pulldown_cmark::{Event, Options, Parser, Tag};

    use crate::document::format::{
        ClassifiedLine, Format, HeadingLevel, LineClassification, LineKind,
    };

    use super::MarkdownFormat;

    fn classify_from(
        mut format: MarkdownFormat,
        lines: &[&str],
    ) -> (MarkdownFormat, Vec<ClassifiedLine>) {
        let classified = lines.iter().map(|line| format.classify(line)).collect();
        (format, classified)
    }

    /// The classification of a whole file: from its start, and again from after a blank line
    /// when it ends in front matter that no `---` closed, as the scan does.
    fn classify(lines: &[&str]) -> Vec<ClassifiedLine> {
        let (format, classified) = classify_from(MarkdownFormat::default(), lines);
        if format.is_in_provisional_block() {
            classify_from(MarkdownFormat::state_after_blank(), lines).1
        } else {
            classified
        }
    }

    fn kinds(lines: &[&str]) -> Vec<LineKind> {
        classify(lines)
            .iter()
            .map(|line| line.current().kind())
            .collect()
    }

    #[test]
    fn classify_keeps_these_line_kinds() {
        assert_eq!(
            kinds(&["", "   ", "\t"]),
            vec![LineKind::Blank, LineKind::Blank, LineKind::Blank]
        );
        assert_eq!(kinds(&["    code"]), vec![LineKind::Code]);
        assert_eq!(
            kinds(&["```", "inside", "```"]),
            vec![LineKind::FenceMarker, LineKind::Code, LineKind::FenceMarker]
        );
        assert_eq!(kinds(&["# Title"]), vec![LineKind::Heading]);
        assert_eq!(
            classify(&["# Title"])[0].current().heading_level(),
            HeadingLevel::new(1)
        );
        let table = classify(&["a | b", "| --- |"]);
        assert_eq!(table[0].current().kind(), LineKind::Text);
        assert_eq!(table[1].current().kind(), LineKind::Table);
        assert_eq!(
            table[1].previous_revision().map(LineClassification::kind),
            Some(LineKind::Table)
        );
        assert_eq!(kinds(&["- item"]), vec![LineKind::ListItem]);
        assert_eq!(kinds(&["---"]), vec![LineKind::ThematicBreak]);
        assert_eq!(kinds(&["* * *"]), vec![LineKind::ThematicBreak]);
        assert_eq!(kinds(&["€—"]), vec![LineKind::Text]);
    }

    #[test]
    fn unicode_whitespace_lines_are_not_markdown_blanks_or_thematic_breaks() {
        for (line, expected) in [
            ("\u{00a0}", LineKind::Text),
            ("\u{3000}", LineKind::Text),
            ("   \u{00a0}", LineKind::Text),
            (" \t\u{00a0}", LineKind::Code),
        ] {
            assert_eq!(kinds(&[line]), [expected], "{line:?}");
            assert_eq!(
                kinds(&["<div>", line, "# still html"]),
                [LineKind::Text, LineKind::Text, LineKind::Text],
                "{line:?}"
            );
        }
        assert_eq!(kinds(&["*\u{00a0}*\u{00a0}*"]), [LineKind::Text]);
        assert_eq!(kinds(&["* * *"]), [LineKind::ThematicBreak]);
        assert_eq!(kinds(&["*\t*\t*\t"]), [LineKind::ThematicBreak]);
        assert_eq!(
            kinds(&["```", "```\u{00a0}", "# still code"]),
            [LineKind::FenceMarker, LineKind::Code, LineKind::Code]
        );
    }

    #[test]
    fn bare_hashes_are_atx_headings_and_attached_hashes_stay_literal() {
        for count in 1..=6u8 {
            let hashes = "#".repeat(usize::from(count));
            let classified = classify(&[&hashes]);
            assert_eq!(
                classified[0].current().kind(),
                LineKind::Heading,
                "{hashes}"
            );
            assert_eq!(
                classified[0].current().heading_level(),
                HeadingLevel::new(count),
                "{hashes}"
            );
            assert_eq!(
                MarkdownFormat::heading_mark_level(&hashes),
                HeadingLevel::new(count),
                "{hashes}"
            );
            assert_eq!(MarkdownFormat::strip_heading_marks(&hashes), "", "{hashes}");
        }
        assert_eq!(kinds(&["#######"]), [LineKind::Text]);
        assert_eq!(MarkdownFormat::heading_mark_level("#######"), None);

        for literal in ["#include", "#1 priority", "###C++", "#tag ##"] {
            assert_eq!(kinds(&[literal]), [LineKind::Text], "{literal}");
            assert_eq!(
                MarkdownFormat::heading_mark_level(literal),
                None,
                "{literal}"
            );
            assert_eq!(
                MarkdownFormat::strip_heading_marks(literal),
                literal,
                "{literal}"
            );
            let setext = classify(&[literal, "==="]);
            assert_eq!(setext[1].current().kind(), LineKind::SetextUnderline);
            assert_eq!(
                setext[1].previous_revision(),
                Some(LineClassification::heading(HeadingLevel::new(1).unwrap()))
            );
        }

        assert_eq!(MarkdownFormat::strip_heading_marks("## C#"), "C#");
        assert_eq!(
            MarkdownFormat::strip_heading_marks("  ## Foo   BAR ##  "),
            "Foo   BAR"
        );
        assert_eq!(MarkdownFormat::strip_heading_marks("# ###"), "");
        assert_eq!(
            MarkdownFormat::heading_mark_level("  ##\tTitle"),
            HeadingLevel::new(2)
        );
    }

    #[test]
    fn bold_table_header_is_revised_by_a_delimiter_row() {
        let classified = classify(&["**a | b**", "--- | ---"]);
        assert_eq!(classified[0].current().kind(), LineKind::Bold);
        assert_eq!(classified[1].current().kind(), LineKind::Table);
        assert_eq!(
            classified[1]
                .previous_revision()
                .map(LineClassification::kind),
            Some(LineKind::Table)
        );
    }

    #[test]
    fn list_lazy_and_link_definition_indented_continuations_do_not_take_setext_underlines() {
        for lines in [
            ["- item", "lazy", "---"],
            ["- item", "lazy", "==="],
            ["[foo]: /url", "    \"title\"", "==="],
            ["[foo]: /url", "    \"title\"", "---"],
        ] {
            let classified = classify(&lines);
            assert_eq!(classified[1].current().kind(), LineKind::Text, "{lines:?}");
            assert_eq!(classified[2].previous_revision(), None, "{lines:?}");
            assert_ne!(
                classified[2].current().kind(),
                LineKind::SetextUnderline,
                "{lines:?}"
            );
        }
        let non_indented_after_link_def = classify(&["[foo]: /url", "Title", "==="]);
        assert_eq!(
            non_indented_after_link_def[2].current().kind(),
            LineKind::SetextUnderline
        );
        assert_eq!(
            non_indented_after_link_def[2]
                .previous_revision()
                .and_then(LineClassification::heading_level),
            HeadingLevel::new(1)
        );
    }

    #[test]
    fn standalone_raw_text_closing_tag_opens_an_html_block_when_allowed() {
        assert_eq!(
            kinds(&["</pre>", "# inside", "", "# after"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Blank,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["text", "</pre>", "# after"]),
            [LineKind::Text, LineKind::Text, LineKind::Heading]
        );
        assert_eq!(
            kinds(&["<script>", "# inside", "</script >", "# after"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["<script>", "# inside", "</script\t>", "# after"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading
            ]
        );
    }

    #[test]
    fn non_body_and_neutral_states_have_minimal_equality() {
        let after_blank = MarkdownFormat::state_after_blank();
        for sequence in [
            &["# heading"][..],
            &["---", "key: val", "---"][..],
            &["***"][..],
            &["<!-- note -->"][..],
            &["<div>", "body", ""][..],
            &["```", "code", "```"][..],
            &["<pre>", "code", "</pre>"][..],
        ] {
            let (after, _) = classify_from(MarkdownFormat::default(), sequence);
            assert_eq!(after, after_blank, "{sequence:?}");
        }

        let (after_open, _) = classify_from(MarkdownFormat::default(), &["```"]);
        let (after_line, _) = classify_from(MarkdownFormat::default(), &["```", "first"]);
        let (after_two, _) = classify_from(MarkdownFormat::default(), &["```", "first", "second"]);
        assert_eq!(after_open, after_line);
        assert_eq!(after_line, after_two);
    }

    fn join_lines(lines: &[&str]) -> String {
        lines.join("\n")
    }

    fn document_lines(document: &str) -> Vec<&str> {
        document.split('\n').collect()
    }

    fn line_number(document: &str, offset: usize) -> usize {
        document
            .get(..offset)
            .unwrap()
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count()
            + 1
    }

    fn level_number(level: pulldown_cmark::HeadingLevel) -> u8 {
        match level {
            pulldown_cmark::HeadingLevel::H1 => 1,
            pulldown_cmark::HeadingLevel::H2 => 2,
            pulldown_cmark::HeadingLevel::H3 => 3,
            pulldown_cmark::HeadingLevel::H4 => 4,
            pulldown_cmark::HeadingLevel::H5 => 5,
            pulldown_cmark::HeadingLevel::H6 => 6,
        }
    }

    // `Parser::new_ext` with empty options is CommonMark: a leading `---` is not front matter,
    // so a `#` line inside it is a heading on that side.
    fn pulldown_headings(document: &str) -> BTreeMap<usize, u8> {
        let mut headings = BTreeMap::new();
        let events = Parser::new_ext(document, Options::empty()).into_offset_iter();
        for (event, range) in events {
            let Event::Start(Tag::Heading { level, .. }) = event else {
                continue;
            };
            let line = line_number(document, range.start);
            let number = level_number(level);
            if let Some(previous) = headings.insert(line, number) {
                assert_eq!(previous, number, "line {line}");
            }
        }
        headings
    }

    fn classified_headings(document: &str) -> BTreeMap<usize, u8> {
        let mut levels = Vec::new();
        for classified in classify(&document_lines(document)) {
            if let Some(previous) = classified.previous_revision()
                && let Some(level) = levels.last_mut()
            {
                *level = previous.heading_level();
            }
            levels.push(classified.current().heading_level());
        }
        levels
            .into_iter()
            .enumerate()
            .filter_map(|(index, level)| level.map(|level| (index + 1, level.as_u8())))
            .collect()
    }

    /// A line of the front-matter block opened by a first line `---` and closed by the next
    /// `---`, delimiters included. 1-based.
    fn is_front_matter_line(lines: &[&str], line_number: usize) -> bool {
        if lines
            .first()
            .is_none_or(|line| !MarkdownFormat::is_provisional_block_delimiter(line))
        {
            return false;
        }
        let Some(closing) = lines.iter().enumerate().skip(1).find_map(|(index, line)| {
            MarkdownFormat::is_provisional_block_delimiter(line).then_some(index)
        }) else {
            return false;
        };
        (1..=closing + 1).contains(&line_number)
    }

    /// An HTML heading tag, such as `<h2>...</h2>`.
    fn is_html_heading(line_text: &str) -> bool {
        let trimmed = line_text.trim();
        let mut chars = trimmed.chars();
        if chars.next() != Some('<') {
            return false;
        }
        if !matches!(chars.next(), Some('h' | 'H')) {
            return false;
        }
        let Some(level) = chars.next().filter(|level| matches!(level, '1'..='6')) else {
            return false;
        };
        let Some(after_name) = chars.next() else {
            return false;
        };
        if after_name != '>' && !after_name.is_whitespace() {
            return false;
        }
        let close = format!("</h{level}>");
        trimmed.to_ascii_lowercase().ends_with(&close)
    }

    enum HeadingExpectation {
        Levels(&'static [u8]),
        NonEmpty,
        FrontMatter,
        HtmlHeading,
        Lines(&'static [usize]),
    }

    struct HeadingCase {
        name: &'static str,
        document: String,
        expected: HeadingExpectation,
    }

    impl HeadingCase {
        fn new(name: &'static str, lines: &[&str], expected: HeadingExpectation) -> Self {
            Self {
                name,
                document: join_lines(lines),
                expected,
            }
        }
    }

    #[track_caller]
    fn assert_levels(
        name: &str,
        pulldown: &BTreeMap<usize, u8>,
        classified: &BTreeMap<usize, u8>,
        levels: &[u8],
    ) {
        for &level in levels {
            assert!(
                pulldown.values().any(|found| *found == level),
                "document {name}: pulldown misses level {level}"
            );
            assert!(
                classified.values().any(|found| *found == level),
                "document {name}: classified misses level {level}"
            );
        }
    }

    #[track_caller]
    fn assert_same_headings(case: &HeadingCase) {
        let name = case.name;
        let document = &case.document;
        let lines = document_lines(document);
        let pulldown = pulldown_headings(document);
        let classified = classified_headings(document);
        let mut line_numbers = BTreeSet::new();
        line_numbers.extend(pulldown.keys().copied());
        line_numbers.extend(classified.keys().copied());
        let mut saw_front_matter = false;
        for line_number in line_numbers {
            let pulldown_level = pulldown.get(&line_number).copied();
            let classified_level = classified.get(&line_number).copied();
            let line = lines[line_number - 1];
            if let (Some(pulldown_found), Some(classified_found)) =
                (pulldown_level, classified_level)
            {
                assert_eq!(
                    classified_found, pulldown_found,
                    "document {name}, line {line_number} ({line}): pulldown's level {pulldown_found}, classified {classified_found}"
                );
            } else {
                let in_front_matter = is_front_matter_line(&lines, line_number);
                let html_heading = is_html_heading(line);
                let exception = if in_front_matter {
                    "front matter"
                } else if html_heading {
                    "HTML heading tag"
                } else {
                    "none"
                };
                if exception == "front matter" {
                    saw_front_matter = true;
                }
                assert!(
                    exception == "front matter" || exception == "HTML heading tag",
                    "document {name}, line {line_number} ({line}): pulldown's level {pulldown_level:?}, classified {classified_level:?}, exception {exception}"
                );
            }
        }
        match case.expected {
            HeadingExpectation::Levels(levels) => {
                assert_levels(name, &pulldown, &classified, levels);
            }
            HeadingExpectation::NonEmpty => assert!(
                !pulldown.is_empty(),
                "document {name}: pulldown reports no heading"
            ),
            HeadingExpectation::FrontMatter => assert!(
                saw_front_matter,
                "front matter: expected pulldown to report a heading inside the front-matter block"
            ),
            HeadingExpectation::HtmlHeading => assert!(
                document_lines(document)
                    .iter()
                    .any(|line| is_html_heading(line)),
                "HTML heading tag: the document should contain one, such as <h2>...</h2>"
            ),
            HeadingExpectation::Lines(expected) => assert_eq!(
                pulldown.keys().copied().collect::<Vec<_>>(),
                expected,
                "document {name}: the lines pulldown reports as headings"
            ),
        }
    }

    fn heading_cases() -> Vec<HeadingCase> {
        let mut cases = core_heading_cases();
        cases.extend(html_heading_cases());
        cases.extend(setext_and_front_matter_cases());
        cases
    }

    fn core_heading_cases() -> Vec<HeadingCase> {
        vec![
            HeadingCase::new(
                "atx",
                &[
                    "# one",
                    "## two",
                    "### three",
                    "#### four",
                    "##### five",
                    "###### six",
                    "####### word",
                    "#",
                ],
                HeadingExpectation::Levels(&[1, 2, 3, 4, 5, 6]),
            ),
            HeadingCase::new(
                "setext",
                &["Preface", "====", "", "Chapter", "----"],
                HeadingExpectation::Levels(&[1, 2]),
            ),
            HeadingCase::new(
                "thematic break",
                &["paragraph", "", "* * *"],
                HeadingExpectation::Lines(&[]),
            ),
            HeadingCase::new(
                "fenced code",
                &["```", "# comment", "```"],
                HeadingExpectation::Lines(&[]),
            ),
            HeadingCase::new("block quote", &["> quoted"], HeadingExpectation::Lines(&[])),
            HeadingCase::new(
                "heading in a list",
                &["- item", "", "  # heading in the list"],
                HeadingExpectation::NonEmpty,
            ),
            HeadingCase::new(
                "front matter",
                &["---", "# title", "---", "# after"],
                HeadingExpectation::FrontMatter,
            ),
            HeadingCase::new(
                "html heading",
                &["<h2>Basics</h2>", "", "# after"],
                HeadingExpectation::HtmlHeading,
            ),
        ]
    }

    fn html_heading_cases() -> Vec<HeadingCase> {
        vec![
            HeadingCase::new(
                "html comment",
                &["<!--", "## draft", "-->", "## after"],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html comment over a blank line",
                &["<!--", "", "## draft", "", "-->", "", "## after"],
                HeadingExpectation::Lines(&[7]),
            ),
            HeadingCase::new(
                "html comment that is never closed",
                &["# before", "", "<!--", "## draft", "", "# still draft"],
                HeadingExpectation::Lines(&[1]),
            ),
            HeadingCase::new(
                "html comment on one line",
                &["<!-- note -->", "## after", "<!-- note --> text", "# more"],
                HeadingExpectation::Lines(&[2, 4]),
            ),
            HeadingCase::new(
                "html comment before a dash line",
                &["<!-- note -->", "---", "# after"],
                HeadingExpectation::Lines(&[3]),
            ),
            HeadingCase::new(
                "html comment interrupts a paragraph",
                &["text", "<!--", "## draft", "-->", "---"],
                HeadingExpectation::Lines(&[]),
            ),
            HeadingCase::new(
                "html block",
                &["<details>", "## summary", "", "## after"],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html block of a closing tag",
                &["</div>", "## inside", "", "## after"],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html block of a raw-text closing tag",
                &["</pre>", "## inside", "", "## after"],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html block with a nbsp line",
                &["<div>", "\u{00a0}", "## inside", "", "## after"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "html block with a dash line",
                &["<div>", "text", "---", "", "para", "---"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "html block interrupts a paragraph",
                &["text", "<table>", "# inside", "", "# after"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "html block of a complete tag",
                &[
                    "<span class=\"x\" data-a='b' hidden>",
                    "## inside",
                    "",
                    "## after",
                ],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html block of a tag that cannot interrupt a paragraph",
                &["text", "<span>", "## after"],
                HeadingExpectation::Lines(&[3]),
            ),
            HeadingCase::new(
                "html block of raw text",
                &["<pre>", "", "# inside", "</pre>", "# after"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "html block of a processing instruction",
                &["<?php", "# inside", "?>", "# after"],
                HeadingExpectation::Lines(&[4]),
            ),
            HeadingCase::new(
                "html block of a declaration",
                &["<!DOCTYPE html", "# inside", ">", "# after"],
                HeadingExpectation::Lines(&[4]),
            ),
        ]
    }

    fn setext_and_front_matter_cases() -> Vec<HeadingCase> {
        vec![
            HeadingCase::new(
                "setext under a block quote",
                &["> quote", "---", "", "> quote", "===", "# after"],
                HeadingExpectation::Lines(&[6]),
            ),
            HeadingCase::new(
                "setext under the lazy line of a block quote",
                &["> quote", "lazy", "---", "", "para", "---"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "setext under a list item",
                &["- item", "---", "", "1. item", "===", "", "para", "---"],
                HeadingExpectation::Lines(&[7]),
            ),
            HeadingCase::new(
                "setext under the lazy line of a list item",
                &["- item", "lazy", "---", "", "para", "---"],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "setext under an indented link definition continuation",
                &["[foo]: /url", "    \"title\"", "===", "", "para", "==="],
                HeadingExpectation::Lines(&[5]),
            ),
            HeadingCase::new(
                "unclosed front matter",
                &["---", "# title", "text", "## later"],
                HeadingExpectation::Lines(&[2, 4]),
            ),
            HeadingCase::new(
                "unclosed front matter with a setext heading",
                &["---", "title", "===", "", "## later"],
                HeadingExpectation::Lines(&[2, 5]),
            ),
            HeadingCase::new(
                "dashes that open nothing",
                &["---", "", "para", "***", "# after"],
                HeadingExpectation::Lines(&[5]),
            ),
        ]
    }

    #[test]
    fn atx_heading_classifies_at_level_two() {
        let classified = classify(&["## Daily usage"]);
        assert_eq!(classified[0].current().kind(), LineKind::Heading);
        assert_eq!(
            classified[0].current().heading_level(),
            HeadingLevel::new(2)
        );
        assert_eq!(classified[0].previous_revision(), None);
    }

    #[test]
    fn setext_underline_marks_the_previous_line() {
        let classified = classify(&["Preface", "===="]);
        assert_eq!(classified[0].current().kind(), LineKind::Text);
        assert_eq!(classified[0].previous_revision(), None);
        assert_eq!(classified[1].current().kind(), LineKind::SetextUnderline);
        assert_eq!(
            classified[1]
                .previous_revision()
                .map(LineClassification::kind),
            Some(LineKind::Heading)
        );
        assert_eq!(
            classified[1]
                .previous_revision()
                .and_then(LineClassification::heading_level),
            HeadingLevel::new(1)
        );
        assert_eq!(classified[1].current().heading_level(), None);
    }

    #[test]
    fn seven_hashes_are_not_a_heading() {
        let classified = classify(&["####### word"]);
        assert_eq!(classified[0].current().heading_level(), None);
        assert_eq!(classified[0].current().kind(), LineKind::Text);
    }

    #[test]
    fn front_matter_is_not_a_heading() {
        let lines = ["---", "# title", "---", "# after"];
        let classified = classify(&lines);
        for (line, classified) in lines[..3].iter().zip(&classified) {
            assert_eq!(classified.current().kind(), LineKind::FrontMatter, "{line}");
            assert_eq!(classified.current().heading_level(), None, "{line}");
        }
        assert_eq!(classified[3].current().kind(), LineKind::Heading);
        assert_eq!(
            classified[3].current().heading_level(),
            HeadingLevel::new(1)
        );
    }

    #[test]
    fn fenced_code_is_not_a_heading() {
        let lines = ["```", "# comment", "```"];
        let classified = classify(&lines);
        assert_eq!(classified[0].current().kind(), LineKind::FenceMarker);
        assert_eq!(classified[1].current().kind(), LineKind::Code);
        assert_eq!(classified[2].current().kind(), LineKind::FenceMarker);
        for (line, classified) in lines.iter().zip(&classified) {
            assert_eq!(classified.current().heading_level(), None, "{line}");
        }
    }

    #[test]
    fn bold_line_is_not_a_heading() {
        let classified = classify(&["**Subheading**"]);
        assert_eq!(classified[0].current().kind(), LineKind::Bold);
        assert_eq!(classified[0].current().heading_level(), None);
    }

    #[test]
    fn html_heading_is_not_a_heading() {
        let classified = classify(&["<h2>Basics</h2>"]);
        assert_eq!(classified[0].current().kind(), LineKind::Text);
        assert_eq!(classified[0].current().heading_level(), None);
    }

    #[test]
    fn html_comment_holds_no_heading() {
        let lines = ["<!--", "## draft", "", "# draft too", "-->", "## real"];
        let found = kinds(&lines);
        assert_eq!(found[..5], [LineKind::Text; 5]);
        assert_eq!(found[5], LineKind::Heading);
        assert_eq!(
            kinds(&["<!-- draft -->", "## real"]),
            [LineKind::Text, LineKind::Heading]
        );
        assert_eq!(
            kinds(&["<!--", "## never closed"]),
            [LineKind::Text, LineKind::Text]
        );
    }

    #[test]
    fn blank_line_in_an_html_comment_is_not_blank() {
        let lines = ["<!--", "", "-->"];
        let classified = classify(&lines);
        assert_eq!(classified[1].current().kind(), LineKind::Text);
        assert!(!MarkdownFormat::is_reset_by(classified[1].current().kind()));
    }

    #[test]
    fn html_block_holds_no_heading_up_to_the_blank_line() {
        assert_eq!(
            kinds(&["<details>", "## summary", "", "## after"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Blank,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["<DIV class=a>", "# one", "</div>", "", "# two"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Blank,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["text", "<h2>title</h2>", "# inside"]),
            [LineKind::Text; 3]
        );
    }

    #[test]
    fn dash_line_in_an_html_block_is_not_an_underline() {
        assert_eq!(kinds(&["<div>", "text", "---"]), [LineKind::Text; 3]);
        assert_eq!(
            kinds(&["<!-- note -->", "---"]),
            [LineKind::Text, LineKind::ThematicBreak]
        );
        let classified = classify(&["<!-- note -->", "---"]);
        assert_eq!(classified[1].previous_revision(), None);
    }

    #[test]
    fn tag_alone_on_a_line_does_not_interrupt_a_paragraph() {
        assert_eq!(
            kinds(&["text", "<span>", "## heading"]),
            [LineKind::Text, LineKind::Text, LineKind::Heading]
        );
        assert_eq!(
            kinds(&["<span>", "## inside"]),
            [LineKind::Text, LineKind::Text]
        );
        assert_eq!(
            kinds(&["<span>text</span>", "## heading"]),
            [LineKind::Text, LineKind::Heading]
        );
        assert_eq!(
            kinds(&["<https://example.com>", "## heading"]),
            [LineKind::Text, LineKind::Heading]
        );
    }

    #[test]
    fn html_block_ends_where_commonmark_ends_it() {
        assert_eq!(
            kinds(&["<pre>", "", "# a", "</PRE>", "# b"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["<?php", "# a", "?>", "# b"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading
            ]
        );
        assert_eq!(
            kinds(&["<![CDATA[", "# a", "]]>", "# b"]),
            [
                LineKind::Text,
                LineKind::Text,
                LineKind::Text,
                LineKind::Heading
            ]
        );
    }

    #[test]
    fn underline_goes_with_a_paragraph_line_only() {
        let classified = classify(&["text", "---"]);
        assert_eq!(classified[1].current().kind(), LineKind::SetextUnderline);
        assert_eq!(
            classified[1]
                .previous_revision()
                .map(LineClassification::kind),
            Some(LineKind::Heading)
        );
        assert_eq!(
            classified[1]
                .previous_revision()
                .and_then(LineClassification::heading_level),
            HeadingLevel::new(2)
        );
        for lines in [
            ["- item", "---"],
            ["1. item", "==="],
            ["> quote", "---"],
            ["  > quote", "==="],
            ["| a | b |", "---"],
            ["# title", "---"],
        ] {
            let classified = classify(&lines);
            assert_eq!(classified[1].previous_revision(), None, "{lines:?}");
            assert_ne!(
                classified[1].current().kind(),
                LineKind::SetextUnderline,
                "{lines:?}"
            );
            assert_eq!(classified[1].current().heading_level(), None, "{lines:?}");
        }
    }

    #[test]
    fn underline_does_not_go_with_the_lazy_line_of_a_quote() {
        let classified = classify(&["> quote", "lazy", "---"]);
        assert_eq!(classified[1].current().kind(), LineKind::Text);
        assert_eq!(classified[2].current().kind(), LineKind::ThematicBreak);
        assert_eq!(classified[2].previous_revision(), None);
        let classified = classify(&["> quote", "", "text", "---"]);
        assert_eq!(classified[3].current().kind(), LineKind::SetextUnderline);
    }

    #[test]
    fn dashes_that_nothing_closes_are_not_front_matter() {
        let lines = ["---", "# title", "text", "## later", "***"];
        let (format, raw) = classify_from(MarkdownFormat::default(), &lines);
        assert!(format.is_in_provisional_block());
        assert!(
            raw.iter()
                .all(|line| line.current().kind() == LineKind::FrontMatter)
        );
        assert_eq!(
            kinds(&lines),
            [
                LineKind::ThematicBreak,
                LineKind::Heading,
                LineKind::Text,
                LineKind::Heading,
                LineKind::ThematicBreak
            ]
        );
        assert_eq!(kinds(&["---"]), [LineKind::ThematicBreak]);
    }

    #[test]
    fn dashes_that_a_later_dashes_close_are_front_matter() {
        let lines = ["---", "# title", "text", "---", "## after"];
        let (format, _) = classify_from(MarkdownFormat::default(), &lines);
        assert!(!format.is_in_provisional_block());
        assert_eq!(
            kinds(&lines),
            [
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::FrontMatter,
                LineKind::Heading
            ]
        );
        let (format, _) = classify_from(MarkdownFormat::default(), &lines[..3]);
        assert!(format.is_in_provisional_block());
    }

    #[test]
    fn dashes_that_are_not_the_first_line_open_nothing() {
        let (format, _) = classify_from(MarkdownFormat::default(), &["text", "", "---", "# a"]);
        assert!(!format.is_in_provisional_block());
        let (format, _) = classify_from(MarkdownFormat::state_after_blank(), &["---", "# a"]);
        assert!(!format.is_in_provisional_block());
    }

    #[test]
    fn only_dashes_read_as_a_thematic_break_are_an_unclosed_provisional_opener() {
        let unclosed = kinds(&["---", "text"]);
        assert!(MarkdownFormat::is_unclosed_provisional_opener(
            unclosed[0],
            "---"
        ));
        assert!(MarkdownFormat::is_unclosed_provisional_opener(
            unclosed[0],
            "--- "
        ));
        let closed = kinds(&["---", "text", "---"]);
        assert!(!MarkdownFormat::is_unclosed_provisional_opener(
            closed[0], "---"
        ));
        for rule in ["***", "___", "- - -"] {
            let kind = kinds(&[rule, "text"])[0];
            assert_eq!(kind, LineKind::ThematicBreak, "{rule}");
            assert!(
                !MarkdownFormat::is_unclosed_provisional_opener(kind, rule),
                "{rule}"
            );
        }
    }

    /// The classifier opens the provisional block on exactly the first lines the delimiter
    /// predicate accepts and closes it on exactly the lines it accepts, and only such a line
    /// can be an unclosed provisional opener.
    #[test]
    fn delimiter_predicate_is_the_line_that_opens_and_closes_the_provisional_block() {
        let mut lines: Vec<String> = Vec::new();
        for indent in 0..2 {
            for head in LINE_HEADS {
                for tail in LINE_TAILS {
                    lines.push(format!("{}{head}{tail}", " ".repeat(indent)));
                }
            }
        }
        lines.extend(["---\t", "---\u{00a0}", "----", "-- -", " ---"].map(str::to_owned));
        for line in &lines {
            let is_delimiter = MarkdownFormat::is_provisional_block_delimiter(line);
            let mut opening = MarkdownFormat::default();
            let _ = opening.classify(line);
            assert_eq!(opening.is_in_provisional_block(), is_delimiter, "{line:?}");
            let mut closing = MarkdownFormat::default();
            let _ = closing.classify("---");
            let _ = closing.classify(line);
            assert_eq!(closing.is_in_provisional_block(), !is_delimiter, "{line:?}");
            for kind in [
                LineKind::ThematicBreak,
                LineKind::FrontMatter,
                LineKind::Text,
            ] {
                if MarkdownFormat::is_unclosed_provisional_opener(kind, line) {
                    assert!(is_delimiter, "{line:?} {kind:?}");
                }
            }
        }
    }

    /// A fence that no line closes runs to the end of the file and keeps its lines as code;
    /// nothing is classified again from the start, as an unclosed front matter is.
    #[test]
    fn unclosed_fence_is_not_a_provisional_block() {
        let lines = ["```", "# inside", "more"];
        let (format, classified) = classify_from(MarkdownFormat::default(), &lines);
        assert!(format.is_in_fence());
        assert!(!format.is_in_provisional_block());
        assert_eq!(
            kinds(&lines),
            [LineKind::FenceMarker, LineKind::Code, LineKind::Code]
        );
        assert_eq!(classified, classify(&lines));
        assert!(!MarkdownFormat::is_unclosed_provisional_opener(
            LineKind::FenceMarker,
            "```"
        ));
    }

    /// An indented line goes on from a link definition, but a complete tag alone after one
    /// still opens an HTML block; after text the indented line goes on and the tag opens
    /// nothing; after a blank line or a comment that ended on its line, the indented line is
    /// code and the tag opens a block.
    #[test]
    fn indented_continuation_and_the_complete_tag_opener_are_decided_apart() {
        let cases: [(&str, LineKind, bool); 4] = [
            ("[name]: https://example.com", LineKind::Text, true),
            ("text", LineKind::Text, false),
            ("", LineKind::Code, true),
            ("<!-- note -->", LineKind::Code, true),
        ];
        for (before, indented, opens_block) in cases {
            let (_, classified) =
                classify_from(MarkdownFormat::state_after_blank(), &[before, "    more"]);
            assert_eq!(classified[1].current().kind(), indented, "{before:?}");
            let (_, classified) = classify_from(
                MarkdownFormat::state_after_blank(),
                &[before, "<span class=\"x\">", "## inside"],
            );
            assert_eq!(classified[1].current().kind(), LineKind::Text, "{before:?}");
            let inside = classified[2].current().kind();
            let expected = if opens_block {
                LineKind::Text
            } else {
                LineKind::Heading
            };
            assert_eq!(inside, expected, "{before:?}");
        }
    }

    #[test]
    fn headings_match_pulldown_cmark() {
        for case in heading_cases() {
            assert_same_headings(&case);
        }
    }

    /// Starts of a line that steer the classifier: indentation, every opener and closer, a
    /// table and a delimiter row, and text that starts with a letter or a non-ASCII character.
    const LINE_HEADS: [&str; 42] = [
        "",
        "#",
        "# ",
        "## ",
        "####### ",
        "```",
        "````",
        "``` rust",
        "~~~",
        "---",
        "***",
        "===",
        "- ",
        "* ",
        "1. ",
        "> ",
        "|",
        "| a | b |",
        "--- | ---",
        "a | b",
        "<div>",
        "</div>",
        "</pre>",
        "<!--",
        "-->",
        "<?php",
        "?>",
        "<![CDATA[",
        "]]>",
        "<!DOCTYPE html>",
        "<script>",
        "</script>",
        "</script >",
        "<span class=\"x\">",
        "[x]: /url",
        "**bold**",
        "text",
        "Title",
        "Heading",
        "Body |",
        "é",
        "\t",
    ];

    /// Ends of a line after its start.
    const LINE_TAILS: [&str; 10] = [
        "", " ", " text", " |", "#", " ```", " -->", ">", "---", "**",
    ];

    /// A line made of up to five spaces, a start and an end, or a few printable characters.
    fn line() -> impl Strategy<Value = String> {
        prop_oneof![
            4 => (
                0usize..6,
                proptest::sample::select(LINE_HEADS.as_slice()),
                proptest::sample::select(LINE_TAILS.as_slice()),
            )
                .prop_map(|(indent, head, tail)| format!("{}{head}{tail}", " ".repeat(indent))),
            1 => "[ -~]{0,12}",
        ]
    }

    #[test]
    fn classify_matches_classify_full_on_unicode_whitespace_and_fences() {
        let sequences: &[&[&str]] = &[
            &[
                "",
                "\u{00a0}",
                "\u{3000}",
                "Body",
                "é",
                "a | b",
                "--- | ---",
                "row | one",
                "after table",
            ],
            &["- item", "lazy | pipe", "--- | ---", "after"],
            &["```", "", "a | b", "    ```", "\t```", "   ```", "after"],
            &["<!--", "", "-->", ""],
            &["<div>", "\u{00a0}", "", "after"],
            &["---", "", "---", ""],
        ];
        for &sequence in sequences {
            for is_file_start in [true, false] {
                let mut full = if is_file_start {
                    MarkdownFormat::default()
                } else {
                    MarkdownFormat::state_after_blank()
                };
                let mut fast = full.clone();
                for &line in sequence {
                    assert_eq!(fast.classify(line), full.classify_full(line), "{line:?}");
                    assert_eq!(fast, full, "state after {line:?}");
                }
            }
        }
    }

    proptest! {
        #![proptest_config(test_runner::Config::with_cases(256))]
        /// From the start of a file or after a blank line, and then a random prefix, the scan's
        /// classification gives every line the kind the full classifier gives it and leaves the
        /// same state.
        #[test]
        fn scan_classifies_like_the_full_classifier(
            is_file_start in proptest::arbitrary::any::<bool>(),
            prefix in proptest::collection::vec(line(), 0..12usize),
            lines in proptest::collection::vec(line(), 1..48usize),
        ) {
            let mut full = if is_file_start {
                MarkdownFormat::default()
            } else {
                MarkdownFormat::state_after_blank()
            };
            for line in &prefix {
                let _ = full.classify_full(line);
            }
            let mut scan = full.clone();
            for (index, line) in lines.iter().enumerate() {
                let expected = full.classify_full(line);
                let classified = scan.classify(line);
                prop_assert_eq!(classified, expected, "line {} {:?}", index, line);
                prop_assert_eq!(&scan, &full, "state after line {} {:?}", index, line);
            }
        }
    }
}
