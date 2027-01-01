// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sections: a heading with the lines up to the next heading of its level or a higher one, or
//! the whole file as one section; the sections one level down; and a section's summary copied
//! out of the layout.

mod heading;
mod heading_table;

pub use heading::{ChunkHeading, Heading, HeadingLine};
pub use heading_table::{HeadingSteps, HeadingTable, HeadingTableBuilder};

use crate::base::byte::ByteRange;

use super::Layout;
use super::lines::{LineNumber, LineRange};

/// A section, a view borrowing the layout and worked out from its heading table when it is
/// asked for: a heading and its lines through the line before the next heading whose level
/// is the same or higher, or the end of the file; or the whole file, without a heading.
#[derive(Debug, Clone, Copy)]
pub struct Section<'a> {
    layout: &'a Layout,
    /// The index of its heading in the heading table; `None` for the whole file.
    heading_index: Option<usize>,
    /// Its lines, its heading line included; `None` for a file without lines.
    line_range: Option<LineRange>,
    /// The index in the heading table of the first heading inside it.
    inner_start: usize,
    /// The index in the heading table of the first heading after it.
    inner_end: usize,
}

impl<'a> Section<'a> {
    /// The whole file of `layout` as one section, without a heading. A file without lines has
    /// no lines in its range.
    #[must_use]
    pub fn whole_file(layout: &'a Layout) -> Self {
        Self {
            layout,
            heading_index: None,
            line_range: LineNumber::new(layout.line_count()).map(LineRange::first_lines),
            inner_start: 0,
            inner_end: layout.heading_table().len(),
        }
    }

    /// The section of the heading at `heading_index` of `layout`'s heading table; `None` past
    /// the table.
    #[must_use]
    pub fn at_heading(layout: &'a Layout, heading_index: usize) -> Option<Self> {
        let table = layout.heading_table();
        let headings = table.as_slice();
        let heading = headings.get(heading_index)?;
        let inner_start = heading_index + 1;
        let inner_end = table.section_heading_end(heading_index);
        let last = match headings.get(inner_end) {
            Some(next) => next.line_number().as_u32().checked_sub(1)?,
            None => layout.line_count(),
        };
        let line_range = LineRange::new(heading.line_number(), LineNumber::new(last)?)?;
        Some(Self {
            layout,
            heading_index: Some(heading_index),
            line_range: Some(line_range),
            inner_start,
            inner_end,
        })
    }

    /// The layout the section is a view of.
    #[must_use]
    pub fn layout(&self) -> &'a Layout {
        self.layout
    }

    /// The entry of the heading table that starts the section, a `layout::Heading`; `None`
    /// for the whole file taken as one section.
    #[must_use]
    pub fn heading(&self) -> Option<&'a Heading> {
        self.heading_index
            .and_then(|index| self.layout.heading_table().as_slice().get(index))
    }

    /// The lines of the section, its heading line included; `None` for a file without lines.
    #[must_use]
    pub fn line_range(&self) -> Option<LineRange> {
        self.line_range
    }

    /// The lines of the section, its heading line included. For a file without lines, falls
    /// back to line 1; callers that distinguish an empty file use [`Self::line_range`].
    #[must_use]
    pub fn line_range_or_first(&self) -> LineRange {
        self.line_range
            .unwrap_or_else(|| LineRange::first_lines(LineNumber::FIRST))
    }

    /// The size of the section in raw file bytes, as `bytes=` counts them: `Some(0)` for an
    /// empty file, and `None` when the layout has not indexed this section's lines.
    #[must_use]
    pub fn byte_size(&self) -> Option<u64> {
        let Some(range) = self.line_range else {
            return Some(0);
        };
        self.layout
            .line_index()
            .byte_range(range)
            .map(ByteRange::len)
    }

    /// The sections one level down, in order: each heading inside this section that no
    /// heading between them nests it in.
    #[must_use]
    pub fn subsections(&self) -> Subsections<'a> {
        Subsections {
            layout: self.layout,
            next: self.inner_start,
            end: self.inner_end,
        }
    }

    /// The section's own lines: its heading line and its own body, through the line before
    /// its first subsection or through its end; for the whole file, the lines before the
    /// first heading. `None` when there are none, as for a file that starts with a heading.
    #[must_use]
    pub fn own_lines(&self) -> Option<LineRange> {
        let first = self
            .heading()
            .map_or(1, |heading| heading.line_number().as_u32());
        let last = self.own_last_line();
        LineRange::new(LineNumber::new(first)?, LineNumber::new(last)?)
    }

    /// The section's own body: its own lines after its heading line. `None` when it has none.
    #[must_use]
    pub fn body_lines(&self) -> Option<LineRange> {
        let first = match self.heading() {
            Some(heading) => heading.line_number().as_u32().checked_add(1)?,
            None => 1,
        };
        LineRange::new(
            LineNumber::new(first)?,
            LineNumber::new(self.own_last_line())?,
        )
    }

    /// The last of the section's own lines: the line before its first subsection, or its last
    /// line; 0 for a file without lines.
    fn own_last_line(&self) -> u32 {
        let last = self.line_range.map_or(0, |range| range.end().as_u32());
        self.layout
            .heading_table()
            .as_slice()
            .get(self.inner_start)
            .filter(|_| self.inner_start < self.inner_end)
            .map_or(last, |inner| inner.line_number().as_u32().saturating_sub(1))
    }
}

/// The sections one level down from a section, given by [`Section::subsections`] in order.
/// They follow the rule of a stack of the sections still open: a heading closes every open
/// section whose level is the same as its own or lower down, and each closed one ends on the
/// line before it. A heading is one level down when it closes every section opened inside
/// this one, so the stack needs only its bottom here: the next one down starts at the first
/// heading after the previous one's end.
#[derive(Debug, Clone)]
pub struct Subsections<'a> {
    layout: &'a Layout,
    /// The index in the heading table of the next section's heading.
    next: usize,
    /// The index in the heading table of the first heading after the section.
    end: usize,
}

impl<'a> Iterator for Subsections<'a> {
    type Item = Section<'a>;

    fn next(&mut self) -> Option<Section<'a>> {
        if self.next >= self.end {
            return None;
        }
        let section = Section::at_heading(self.layout, self.next)?;
        self.next = section.inner_end;
        Some(section)
    }
}

/// A section's lines and record label, plain data that does not borrow the layout.
///
/// Results carry it for the section a line is in, a similar heading, a candidate, or a
/// subsection left out ([`SectionSummary::with_minimal_path`]); the whole-document outline
/// uses [`SectionSummary::for_outline`] without ancestor prefixes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SectionSummary {
    line_range: Option<LineRange>,
    label: SectionLabel,
}

impl SectionSummary {
    /// Builds a summary with the minimal round-trippable path label (`Parent > Child` when
    /// needed) for query results, candidates, and failures.
    #[must_use]
    pub fn with_minimal_path(section: &Section<'_>) -> Self {
        let label = match (section.heading_index, section.heading()) {
            (Some(index), Some(heading)) => {
                let path = section
                    .layout
                    .heading_table()
                    .minimal_path(index, section.layout.format());
                if path.is_ambiguous {
                    SectionLabel::Ambiguous(path.text)
                } else if let Some(text) = path.text {
                    if text.as_ref() == heading.text() {
                        SectionLabel::UniqueHeading(text)
                    } else {
                        SectionLabel::UniquePath(text)
                    }
                } else {
                    SectionLabel::Ambiguous(None)
                }
            }
            _ => SectionLabel::WholeFile,
        };
        Self {
            line_range: section.line_range(),
            label,
        }
    }

    /// Builds a summary with the section's own heading line without ancestor path prefixes,
    /// for the tree-shaped whole-document outline, as [`HeadingTable::outline_path`] gives it.
    #[must_use]
    pub fn for_outline(section: &Section<'_>) -> Self {
        let label = section
            .heading_index
            .map_or(SectionLabel::WholeFile, |index| {
                let path = section
                    .layout
                    .heading_table()
                    .outline_path(index, section.layout.format());
                if path.is_ambiguous {
                    SectionLabel::Ambiguous(path.text)
                } else if let Some(text) = path.text {
                    SectionLabel::OutlineHeading(text)
                } else {
                    SectionLabel::Ambiguous(None)
                }
            });
        Self {
            line_range: section.line_range(),
            label,
        }
    }

    /// The lines of the section, its heading line included; `None` for an empty whole file.
    #[must_use]
    pub fn line_range(&self) -> Option<LineRange> {
        self.line_range
    }

    /// The lines of the section as a slice of zero or one range, borrowed from the summary.
    #[must_use]
    pub fn as_line_range_slice(&self) -> &[LineRange] {
        self.line_range.as_slice()
    }

    /// The heading line or minimal unique path (`Parent > Child`), marks included, such as
    /// `## Daily use` or `## 1.1.0 > ### Fixed`; `None` for the whole file, and for an
    /// ambiguous path a single-section scope would take as another section alone or that would
    /// read as a field.
    #[must_use]
    pub fn label(&self) -> Option<&str> {
        match &self.label {
            SectionLabel::WholeFile => None,
            SectionLabel::UniqueHeading(text)
            | SectionLabel::UniquePath(text)
            | SectionLabel::OutlineHeading(text) => Some(text),
            SectionLabel::Ambiguous(text) => text.as_deref(),
        }
    }

    /// Whether even the full ancestor path (or checked outline line) cannot resolve cleanly
    /// back to this section.
    #[must_use]
    pub fn is_path_ambiguous(&self) -> bool {
        matches!(self.label, SectionLabel::Ambiguous(_))
    }

    /// Whether the heading line alone is verified to lead back to this section (or the summary
    /// is the whole file without a heading). False for multi-step paths, ambiguous labels, and
    /// outline summaries (which do not verify uniqueness across duplicates).
    #[must_use]
    pub fn is_heading_unique(&self) -> bool {
        matches!(
            self.label,
            SectionLabel::WholeFile | SectionLabel::UniqueHeading(_)
        )
    }
}

/// Explicit label state of a [`SectionSummary`], preventing illegal combinations such as a
/// heading being both path-ambiguous and uniquely addressable by its heading line alone.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SectionLabel {
    /// The whole file taken as one section, with no heading line.
    WholeFile,
    /// A heading line that alone uniquely resolves back to this section.
    UniqueHeading(Box<str>),
    /// An ancestor path (`Parent > Child`) that uniquely resolves back to this section.
    UniquePath(Box<str>),
    /// A heading line without ancestor prefixes in the whole-document outline.
    /// The line need not identify a unique section.
    OutlineHeading(Box<str>),
    /// A heading whose full ancestor path (or checked outline line) cannot cleanly resolve
    /// back to this section alone; `None` omits the label when every candidate would name
    /// another section alone or read as a field.
    Ambiguous(Option<Box<str>>),
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::ChunkPool;
    use crate::document::fixture::{ChunkFile, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        ChunkSelection, Layout, LayoutOptions, LayoutScanner, LineCounter, LineNumber, LineRange,
        ScanPlan, ScanScratchPool, Section, SectionSummary,
    };

    use super::{ChunkHeading, Heading};

    fn scan(bytes: &[u8]) -> Layout {
        let file = ChunkFile::write(bytes, utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS,
        };
        LayoutScanner::new(file.reader(), &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    #[test]
    fn empty_file_section_has_no_lines_and_non_empty_file_keeps_its_range() {
        let empty = scan(b"");
        let root = Section::whole_file(&empty);
        assert_eq!(root.line_range(), None);
        assert_eq!(
            root.line_range_or_first(),
            LineRange::from(LineNumber::FIRST)
        );
        assert_eq!(root.own_lines(), None);
        assert_eq!(root.body_lines(), None);
        assert_eq!(root.byte_size(), Some(0));

        let empty_summary = SectionSummary::with_minimal_path(&root);
        assert_eq!(empty_summary.line_range(), None);
        assert_eq!(empty_summary.as_line_range_slice(), &[]);
        assert_eq!(empty_summary.label(), None);
        assert!(!empty_summary.is_path_ambiguous());
        assert!(empty_summary.is_heading_unique());

        let one_line = scan(b"hello\n");
        let root = Section::whole_file(&one_line);
        assert_eq!(
            root.line_range(),
            Some(LineRange::first_lines(LineNumber::FIRST))
        );
        assert_eq!(root.byte_size(), Some(6));

        let two_lines = scan(b"# Title\nbody\n");
        let root = Section::whole_file(&two_lines);
        assert_eq!(
            root.line_range(),
            Some(LineRange::first_lines(LineNumber::new(2).unwrap()))
        );
        assert_eq!(root.byte_size(), Some(13));
    }

    #[test]
    fn selected_sections_layout_reports_the_indexed_section_bytes() {
        let bytes = b"# First\nbody one\n# Second\nbody two\n";
        let file = ChunkFile::write(bytes, utf8());
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let scratch_pool = ScanScratchPool::new();
        let count_report = LineCounter::new(file.reader(), &pool, &worker_pool)
            .count(
                Some(0),
                false,
                |_| ChunkSelection {
                    finding: (),
                    file_offsets: Vec::new(),
                },
                |(), _| {},
            )
            .unwrap();
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        let found = [LineNumber::new(2).unwrap()];
        let layout = LayoutScanner::new(file.reader(), &pool, &worker_pool, &scratch_pool)
            .scan_sections(options, &found, &count_report.summary)
            .unwrap();
        assert!(!layout.covers_whole_file());
        assert_eq!(
            layout
                .section_starting_at(LineNumber::FIRST)
                .unwrap()
                .byte_size(),
            Some(17)
        );
        assert_eq!(
            layout
                .section_starting_at(LineNumber::new(3).unwrap())
                .and_then(|section| section.byte_size()),
            None
        );
    }

    #[test]
    fn outline_summary_does_not_claim_duplicate_heading_is_unique() {
        let layout = scan(b"# A\n## Fixed\none\n# B\n## Fixed\ntwo\n");
        let fixed = layout
            .section_starting_at(LineNumber::new(2).unwrap())
            .unwrap();
        let outline = SectionSummary::for_outline(&fixed);
        assert_eq!(outline.label(), Some("## Fixed"));
        assert!(!outline.is_path_ambiguous());
        assert!(!outline.is_heading_unique());

        let minimal = SectionSummary::with_minimal_path(&fixed);
        assert_eq!(minimal.label(), Some("# A > ## Fixed"));
        assert!(!minimal.is_path_ambiguous());
        assert!(!minimal.is_heading_unique());

        let unique_section = layout.section_starting_at(LineNumber::FIRST).unwrap();
        let unique = SectionSummary::with_minimal_path(&unique_section);
        assert_eq!(unique.label(), Some("# A"));
        assert!(!unique.is_path_ambiguous());
        assert!(unique.is_heading_unique());
    }

    #[test]
    fn heading_size_stays_within_a_cache_line_on_64bit() {
        assert_eq!(size_of::<Heading>(), 56);
        assert_eq!(size_of::<ChunkHeading>(), 48);
    }

    #[test]
    fn enclosing_heading_and_minimal_path_agree_on_flat_and_nested_duplicates() {
        use std::fmt::Write as _;
        let mut doc = String::from("# Handbook\n\nIntro.\n");
        for chapter in 1..=3 {
            writeln!(doc, "\n## Chapter {chapter:03}\n\nText.").unwrap();
            for part in 0..3 {
                writeln!(doc, "\n### Part {part}\n\nPart.").unwrap();
                for leaf in 0..4 {
                    let name = if leaf % 2 == 1 { "Usage" } else { "Notes" };
                    writeln!(doc, "\n#### {name}\n\nLeaf {chapter}.{part}.{leaf}.").unwrap();
                }
            }
        }
        let layout = scan(doc.as_bytes());
        let headings = layout.headings();
        for (idx, h) in headings.iter().enumerate() {
            let expected = headings[..idx]
                .iter()
                .rev()
                .find(|p| p.level() < h.level())
                .map(Heading::line_number);
            let actual = layout
                .enclosing_heading(LineRange::from(h.line_number()))
                .map(Heading::line_number);
            assert_eq!(actual, expected, "enclosing mismatch at idx={idx}");
        }
        let usage_idx = headings
            .iter()
            .position(|h| h.text() == "#### Usage")
            .unwrap();
        let path = layout
            .heading_table()
            .minimal_path(usage_idx, FileFormat::Markdown);
        assert!(path.is_ambiguous);
        assert_eq!(
            path.text.as_deref(),
            Some("# Handbook > ## Chapter 001 > ### Part 0 > #### Usage")
        );
        let ch_idx = headings
            .iter()
            .position(|h| h.text() == "## Chapter 002")
            .unwrap();
        let ch_path = layout
            .heading_table()
            .minimal_path(ch_idx, FileFormat::Markdown);
        assert!(!ch_path.is_ambiguous);
        assert_eq!(ch_path.text.as_deref(), Some("## Chapter 002"));
    }

    #[test]
    fn enclosing_heading_past_eof_is_none() {
        let layout = scan(b"# Title\nbody\n");
        let past_eof = LineRange::from(LineNumber::new(10).unwrap());
        assert!(layout.enclosing_heading(past_eof).is_none());
        let straddling = LineRange::new(LineNumber::FIRST, LineNumber::new(10).unwrap()).unwrap();
        assert!(layout.enclosing_heading(straddling).is_none());
        let empty = scan(b"");
        assert!(
            empty
                .enclosing_heading(LineRange::from(LineNumber::FIRST))
                .is_none()
        );
    }
}
