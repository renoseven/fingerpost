// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pointing at lines by number: how line numbers are written, as `lines=` writes them or as
//! `rg -n` prefixes them with the file, and where they land. Line numbers are not checked:
//! they land on the lines they name now.

use std::path::Path;

use crate::document::layout::{Layout, LineNumber, LineRange};

/// A run of lines pointed at by number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinesTarget {
    lines: LineRange,
}

impl LinesTarget {
    /// The runs of lines `text` writes, as `lines=` writes them: a line such as `77`, a run
    /// such as `77-205`, or several of them joined by commas, such as `52,56,62-70`, one
    /// target each, in order. Surrounding ASCII whitespace does not count. A prefix that is
    /// `path` or its file name followed by a colon, as in `README-zh.md:77`, is dropped
    /// first. `None` when `text` is not line numbers: a number that is 0 or does not fit, a
    /// run that ends before it starts, or anything else; the caller then reads it another
    /// way.
    #[must_use]
    pub fn parse_all(text: &str, path: &Path) -> Option<Vec<Self>> {
        let text = text.trim_ascii();
        let numbers = match text.rsplit_once(':') {
            Some((prefix, numbers)) => {
                let prefix = Path::new(prefix);
                let is_this_file = prefix == path || path.file_name() == Some(prefix.as_os_str());
                if !is_this_file {
                    return None;
                }
                numbers
            }
            None => text,
        };
        numbers
            .split(',')
            .map(|run| {
                let (start, end) = run.split_once('-').unwrap_or((run, run));
                let lines = LineRange::new(Self::number(start)?, Self::number(end)?)?;
                Some(Self { lines })
            })
            .collect()
    }

    /// The lines as they were written.
    #[must_use]
    pub fn line_range(&self) -> LineRange {
        self.lines
    }

    /// Where the lines land on `layout`: the lines as written, not checked against anything.
    /// They are not found when their first line is past the end of the file; a last line
    /// past the end is cut to the end.
    #[must_use]
    pub fn resolve(&self, layout: &Layout) -> LinesMatch {
        let past_end = layout.line_count().checked_add(1).and_then(LineNumber::new);
        match self.lines.clip_before(past_end) {
            Some(lines) => LinesMatch::Found { lines },
            None => LinesMatch::NotFound,
        }
    }

    /// The line number `digits` writes: ASCII digits only, not 0, within `u32`.
    fn number(digits: &str) -> Option<LineNumber> {
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        LineNumber::new(digits.parse().ok()?)
    }
}

/// Where lines pointed at by number land on the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinesMatch {
    /// The lines as written, the last cut to the end of the file.
    Found {
        /// The lines in the file now.
        lines: LineRange,
    },
    /// The first line is not in the file.
    NotFound,
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::document::format::FileFormat;
    use crate::document::layout::{Layout, ScanPlan};
    use crate::document::matcher::lines::{LinesMatch, LinesTarget};

    const README: &str = "docs/README-zh.md";

    const ORIGINAL: &str = "\
# Intro\n\
\n\
preface stays\n\
\n\
## Topic\n\
body line alpha\n\
body line beta\n\
";

    const MOVED: &str = "\
inserted one\n\
inserted two\n\
\n\
# Intro\n\
\n\
preface stays\n\
\n\
## Topic\n\
body line alpha\n\
body line beta\n\
";

    fn scan(_name: &str, text: &str) -> Layout {
        crate::document::fixture::scan_utf8(
            text.as_bytes(),
            FileFormat::Markdown,
            ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        )
    }

    fn readme() -> &'static Path {
        Path::new(README)
    }

    fn ends(target: &LinesTarget) -> (u32, u32) {
        let lines = target.line_range();
        (lines.start().as_u32(), lines.end().as_u32())
    }

    #[track_caller]
    fn line_number(text: &str, line_text: &str) -> u32 {
        let index = text
            .lines()
            .position(|text_line| text_line == line_text)
            .unwrap();
        u32::try_from(index).unwrap() + 1
    }

    #[track_caller]
    fn one_target(text: &str) -> LinesTarget {
        let mut parsed = LinesTarget::parse_all(text, readme()).unwrap();
        assert_eq!(parsed.len(), 1);
        parsed.pop().unwrap()
    }

    #[track_caller]
    fn found_ends(matched: LinesMatch) -> (u32, u32) {
        let LinesMatch::Found { lines } = matched else {
            panic!("expected the lines, got {matched:?}");
        };
        (lines.start().as_u32(), lines.end().as_u32())
    }

    #[test]
    fn readme_line_prefix_is_that_line() {
        let path = readme();
        let parsed = LinesTarget::parse_all("README-zh.md:77", path).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(ends(&parsed[0]), (77, 77));
    }

    #[test]
    fn other_file_prefix_is_not_a_line_number() {
        assert!(LinesTarget::parse_all("other.md:77", readme()).is_none());
    }

    #[test]
    fn hyphen_is_that_line_range() {
        let parsed = LinesTarget::parse_all("77-205", readme()).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(ends(&parsed[0]), (77, 205));
    }

    #[test]
    fn commas_yield_each_range() {
        let parsed = LinesTarget::parse_all("10,22-33,40", readme()).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(ends(&parsed[0]), (10, 10));
        assert_eq!(ends(&parsed[1]), (22, 33));
        assert_eq!(ends(&parsed[2]), (40, 40));
    }

    #[test]
    fn lines_land_as_written_after_lines_are_inserted_above() {
        let alpha = line_number(ORIGINAL, "body line alpha");
        let beta = line_number(ORIGINAL, "body line beta");
        let target = one_target(&format!("{alpha}-{beta}"));
        let moved = scan("topic-moved.md", MOVED);
        assert_eq!(found_ends(target.resolve(&moved)), (alpha, beta));
        assert_ne!(line_number(MOVED, "body line alpha"), alpha);
    }

    #[test]
    fn last_line_past_the_end_is_cut_and_first_past_the_end_is_not_found() {
        let layout = scan("topic.md", ORIGINAL);
        let last = layout.line_count();
        assert_eq!(found_ends(one_target("6-99").resolve(&layout)), (6, last));
        assert_eq!(one_target("99").resolve(&layout), LinesMatch::NotFound);
    }

    #[test]
    fn parse_all_handles_boundaries_full_path_whitespace_and_empty_files() {
        let path = readme();
        // Full path prefix and surrounding ASCII whitespace.
        let parsed = LinesTarget::parse_all("  docs/README-zh.md:12-20  ", path).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(ends(&parsed[0]), (12, 20));

        // Zero, reversed range, malformed/empty input, u32 overflow, extra hyphen.
        for invalid in [
            "",
            "   ",
            "0",
            "0-5",
            "5-3",
            "1-",
            "-5",
            "1-2-3",
            "1,,2",
            "4294967296",
            "12a",
            "docs/README-zh.md:",
        ] {
            assert!(
                LinesTarget::parse_all(invalid, path).is_none(),
                "expected None for {invalid:?}"
            );
        }

        // Empty file has 0 lines, so line 1 is not found.
        let empty = scan("empty.md", "");
        assert_eq!(empty.line_count(), 0);
        assert_eq!(one_target("1").resolve(&empty), LinesMatch::NotFound);
    }
}
