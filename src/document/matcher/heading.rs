// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pointing at sections by heading: a requested heading, read in the document's format, and
//! the sections it lands on by the three levels of comparison, with on-demand closest-heading
//! suggestions when callers need them after a miss.

use std::cmp::Ordering;

use crate::document::format::FileFormat;
use crate::document::layout::{Heading, HeadingSteps, Layout, LineNumber, Section};
use crate::document::matcher::engine::{FuzzyIndex, FuzzyScratch};

/// A requested heading: as it was written, and as the document's format reads it, the steps
/// of a parent path (`A > B` means B is under A).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingTarget<'a> {
    text: &'a str,
    steps: HeadingSteps,
}

impl<'a> HeadingTarget<'a> {
    /// The heading `text` as `format`, the document's format, reads it, as
    /// [`HeadingSteps::new`] does.
    #[must_use]
    pub fn new(text: &'a str, format: FileFormat) -> Self {
        Self {
            text,
            steps: HeadingSteps::new(text, format),
        }
    }

    /// The heading as it was written.
    #[must_use]
    pub fn text(&self) -> &'a str {
        self.text
    }

    /// Pure heading resolution without running fuzzy similarity search: returns the sections
    /// of `layout` the heading lands on, in line order, at the first of three levels that has
    /// any: the query equals the heading text; the same after this format's heading
    /// normalization; every word of the query occurs in the heading, and a word does not cut
    /// into an ASCII word (`ash` does not land on `Bash`). A step `A > B` keeps only the
    /// headings under a heading the previous step landed on. With heading marks, only the
    /// headings of their level are kept of that first level, unless none of them is of it.
    /// Callers that need suggestions on [`HeadingMatch::NotFound`] invoke
    /// [`Self::closest_section`] or [`Self::closest_sections`] explicitly.
    #[must_use]
    pub fn resolve<'l>(&self, layout: &'l Layout) -> HeadingMatch<'l> {
        Self::from_sections(layout.resolve_heading_steps(&self.steps))
    }

    /// Candidates for a single search scope, including subsections, as the heading table
    /// gives them: a match inside another match adds no lines, and a parent path that also
    /// names a different literal heading is ambiguous even when one reading contains the other.
    /// Does not run fuzzy similarity search; callers invoke [`Self::closest_section`] if they
    /// want a suggestion on [`HeadingMatch::NotFound`].
    #[must_use]
    pub fn resolve_scope<'l>(&self, layout: &'l Layout) -> HeadingMatch<'l> {
        let matched = Self::from_sections(layout.resolve_heading_scope(&self.steps));
        match &matched {
            HeadingMatch::Found(sections) if sections.len() == 1 => {}
            HeadingMatch::Found(sections) => {
                tracing::info!(
                    requested = self.text,
                    candidates = sections.len(),
                    "heading scope rejected"
                );
            }
            HeadingMatch::NotFound => {
                tracing::info!(
                    requested = self.text,
                    candidates = 0,
                    "heading scope rejected"
                );
            }
        }
        matched
    }

    /// Whether this heading target resolves onto `section` (by its start line), without
    /// running any similarity search.
    #[must_use]
    pub fn matches_section(&self, section: &Section<'_>) -> bool {
        let start = section.line_range_or_first().start();
        section
            .layout()
            .resolve_heading_steps(&self.steps)
            .iter()
            .any(|found| found.line_range_or_first().start() == start)
    }

    /// The single section of `layout` whose heading is most like the last step of this
    /// target; `None` when none reaches the 0.5 similarity threshold.
    #[must_use]
    pub fn closest_section<'l>(&self, layout: &'l Layout) -> Option<Section<'l>> {
        self.closest_finder()
            .and_then(|finder| finder.closest_section(layout))
    }

    /// Up to `limit` sections of `layout` whose headings are most like the last step of this
    /// target, highest ratio first and earlier heading first on ties.
    #[must_use]
    pub fn closest_sections<'l>(&self, layout: &'l Layout, limit: usize) -> Vec<Section<'l>> {
        self.closest_finder()
            .map(|finder| finder.closest_sections(layout, limit))
            .unwrap_or_default()
    }

    /// Returns a closest-heading finder for the last step when the heading is non-blank.
    fn closest_finder(&self) -> Option<ClosestHeadingFinder<'_>> {
        if self.steps.is_blank() {
            return None;
        }
        self.steps.last_normalized().map(ClosestHeadingFinder::new)
    }

    fn from_sections(sections: Vec<Section<'_>>) -> HeadingMatch<'_> {
        if sections.is_empty() {
            HeadingMatch::NotFound
        } else {
            HeadingMatch::Found(sections)
        }
    }
}

/// Where a requested heading lands on the layout.
#[derive(Debug, Clone)]
pub enum HeadingMatch<'a> {
    /// The sections it lands on, in line order; the three levels of comparison can give
    /// several.
    Found(Vec<Section<'a>>),
    /// It lands on no section.
    NotFound,
}

/// Finds sections in a [`Layout`] whose normalized headings are most like a normalized
/// heading step, using `difflib` ratio >= 0.5 (higher ratio first, earlier heading first on
/// ties), with bounded top-k branch-and-bound pruning before any unexpected NUL line.
#[derive(Debug, Clone, Copy)]
struct ClosestHeadingFinder<'a> {
    normalized: &'a str,
}

impl<'a> ClosestHeadingFinder<'a> {
    /// Creates a finder for `normalized`, which must already have format marks stripped and
    /// text normalized.
    #[must_use]
    fn new(normalized: &'a str) -> Self {
        Self { normalized }
    }

    /// The single heading of `layout` before any unexpected NUL line most like the query,
    /// without allocating a candidate vector; `None` when no ratio reaches 0.5 or the query
    /// is empty.
    #[must_use]
    fn closest_section(self, layout: &Layout) -> Option<Section<'_>> {
        if self.normalized.is_empty() {
            return None;
        }
        let nul_line = layout.unexpected_nul_line();
        let fuzzy = FuzzyIndex::new(self.normalized);
        let mut scratch = fuzzy.scratch();
        let mut best: Option<ScoredHeading> = None;
        for (index, heading) in layout.headings().iter().enumerate() {
            if let Some(scored) =
                Self::score_candidate(index, heading, nul_line, &fuzzy, &mut scratch, best)
            {
                best = Some(scored);
            }
        }
        let best = best?;
        let line = layout.headings().get(best.index)?.line_number();
        layout.section_starting_at(line)
    }

    /// Up to `limit` headings of `layout` before any unexpected NUL line whose `difflib` ratio
    /// with the query reaches 0.5, highest ratio first and earlier heading first on ties.
    /// Maintains a bounded sorted buffer of size `<= limit` and prunes candidates whose
    /// multiset upper bound cannot strictly beat the current `limit`-th entry.
    #[must_use]
    fn closest_sections(self, layout: &Layout, limit: usize) -> Vec<Section<'_>> {
        if limit == 0 || self.normalized.is_empty() {
            return Vec::new();
        }
        if limit == 1 {
            return self.closest_section(layout).into_iter().collect();
        }
        let nul_line = layout.unexpected_nul_line();
        let fuzzy = FuzzyIndex::new(self.normalized);
        let mut scratch = fuzzy.scratch();
        let mut top: Vec<ScoredHeading> = Vec::with_capacity(limit);
        for (index, heading) in layout.headings().iter().enumerate() {
            let floor = (top.len() == limit).then(|| top[limit - 1]);
            let Some(scored) =
                Self::score_candidate(index, heading, nul_line, &fuzzy, &mut scratch, floor)
            else {
                continue;
            };
            let pos = top.partition_point(|existing| {
                Self::compare_ratios(existing.shared, existing.total, scored.shared, scored.total)
                    .is_ge()
            });
            if top.len() == limit {
                top.pop();
            }
            top.insert(pos, scored);
        }
        let headings = layout.headings();
        top.into_iter()
            .filter_map(|scored| {
                layout.section_starting_at(headings.get(scored.index)?.line_number())
            })
            .collect()
    }

    /// Shared prefilter and exact scorer for one heading candidate, given an optional lower
    /// bound (`floor`) that the candidate's ratio must strictly beat (since headings are
    /// visited in ascending index order, equal ratios lose tie-breaks to earlier headings).
    fn score_candidate(
        index: usize,
        heading: &Heading,
        nul_line: Option<LineNumber>,
        fuzzy: &FuzzyIndex,
        scratch: &mut FuzzyScratch,
        floor: Option<ScoredHeading>,
    ) -> Option<ScoredHeading> {
        if nul_line.is_some_and(|nul| heading.line_number() >= nul) {
            return None;
        }
        let query_chars = fuzzy.char_count();
        let candidate = heading.normalized();
        if !Self::passes_byte_length_bound(query_chars, candidate.len()) {
            return None;
        }
        let prepared = fuzzy.prepare(scratch, &candidate);
        let max_shared = prepared.max_shared_chars();
        let total = query_chars + prepared.candidate_char_count();
        if 4 * max_shared < total {
            return None;
        }
        if let Some(floor) = floor
            && !Self::compare_ratios(max_shared, total, floor.shared, floor.total).is_gt()
        {
            return None;
        }
        let shared = prepared.shared_chars();
        if 4 * shared < total {
            return None;
        }
        if let Some(floor) = floor
            && !Self::compare_ratios(shared, total, floor.shared, floor.total).is_gt()
        {
            return None;
        }
        Some(ScoredHeading {
            index,
            shared,
            total,
        })
    }

    /// Cheap UTF-8 byte-length pruning before decoding `candidate`: since each char is 1..=4
    /// bytes, `candidate.len() < q.div_ceil(3)` implies `c < q / 3` and
    /// `candidate.len() > 12 * q` implies `c > 3 * q`, neither of which can reach ratio 0.5.
    fn passes_byte_length_bound(query_chars: usize, candidate_bytes: usize) -> bool {
        candidate_bytes >= query_chars.div_ceil(3)
            && candidate_bytes <= query_chars.saturating_mul(12)
    }

    /// Compares two ratios `a_shared / a_total` and `b_shared / b_total` in `u128` without
    /// overflow or saturation.
    fn compare_ratios(
        a_shared: usize,
        a_total: usize,
        b_shared: usize,
        b_total: usize,
    ) -> Ordering {
        let lhs = (a_shared as u128) * (b_total as u128);
        let rhs = (b_shared as u128) * (a_total as u128);
        lhs.cmp(&rhs)
    }
}

/// One scored candidate heading: index in `layout.headings()`, shared ordered characters, and
/// total characters (`query_chars + candidate_chars`).
#[derive(Debug, Clone, Copy)]
struct ScoredHeading {
    index: usize,
    shared: usize,
    total: usize,
}

#[cfg(test)]
mod tests {
    use crate::document::format::FileFormat;
    use crate::document::layout::{Layout, ScanPlan, Section};
    use crate::document::matcher::heading::{HeadingMatch, HeadingTarget};

    const HEADINGS: &str = "\
# Tools
## Bash
## Notable Changes
# Other
## Notable
### Nested
";

    fn scan(_name: &str, text: &str, format: FileFormat) -> Layout {
        crate::document::fixture::scan_utf8(
            text.as_bytes(),
            format,
            ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::NORMALIZED_HEADINGS,
        )
    }

    #[track_caller]
    fn titles(layout: &Layout, query: &str, format: FileFormat) -> Vec<String> {
        let matched = HeadingTarget::new(query, format).resolve(layout);
        let HeadingMatch::Found(sections) = matched else {
            panic!("{query:?} was not found");
        };
        sections
            .iter()
            .map(|section| section.heading().unwrap().text().to_owned())
            .collect()
    }

    #[track_caller]
    fn assert_missing(layout: &Layout, query: &str) {
        let matched = HeadingTarget::new(query, FileFormat::Markdown).resolve(layout);
        assert!(
            matches!(matched, HeadingMatch::NotFound),
            "{query:?} matched"
        );
    }

    #[test]
    fn exact_text_matches_only_that_heading_line() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_eq!(
            titles(&layout, "## Notable Changes", FileFormat::Markdown),
            ["## Notable Changes"]
        );
        assert_eq!(
            titles(&layout, "## Bash", FileFormat::Markdown),
            ["## Bash"]
        );
    }

    #[test]
    fn normalized_text_matches_ignoring_case_and_marks() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_eq!(
            titles(&layout, "Notable Changes", FileFormat::Markdown),
            ["## Notable Changes"]
        );
        assert_eq!(
            titles(&layout, "notable changes", FileFormat::Markdown),
            ["## Notable Changes"]
        );
        assert_eq!(titles(&layout, "Bash", FileFormat::Markdown), ["## Bash"]);
    }

    #[test]
    fn word_matches_when_it_does_not_cut_into_an_ascii_word() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_eq!(
            titles(&layout, "Changes", FileFormat::Markdown),
            ["## Notable Changes"]
        );
        assert_missing(&layout, "日常");
        let daily = scan("daily.md", "## 日常使用\n正文\n", FileFormat::Markdown);
        assert_eq!(
            titles(&daily, "日常", FileFormat::Markdown),
            ["## 日常使用"]
        );
    }

    #[test]
    fn ash_does_not_match_bash() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_missing(&layout, "ash");
        assert_missing(&layout, "otable");
        assert_missing(&layout, "e");
    }

    #[test]
    fn leading_hash_count_prefers_that_level() {
        let layout = scan(
            "levels.md",
            "# Notable\n## Notable\n### Nested\n",
            FileFormat::Markdown,
        );
        assert_eq!(
            titles(&layout, "# Notable", FileFormat::Markdown),
            ["# Notable"]
        );
        assert_eq!(
            titles(&layout, "## Notable", FileFormat::Markdown),
            ["## Notable"]
        );
        assert_eq!(
            titles(&layout, "Notable", FileFormat::Markdown),
            ["# Notable", "## Notable"]
        );
        assert_eq!(
            titles(&layout, "### Nested", FileFormat::Markdown),
            ["### Nested"]
        );
        assert_eq!(
            titles(&layout, "## Nested", FileFormat::Markdown),
            ["### Nested"]
        );
    }

    #[test]
    fn parent_path_keeps_the_heading_under_that_parent() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_eq!(
            titles(&layout, "Tools > Bash", FileFormat::Markdown),
            ["## Bash"]
        );
        assert_eq!(
            titles(&layout, "Other > Nested", FileFormat::Markdown),
            ["### Nested"]
        );
        assert_eq!(
            titles(&layout, "Tools > ## Bash", FileFormat::Markdown),
            ["## Bash"]
        );
        assert_missing(&layout, "Tools > Nested");
        assert_missing(&layout, "Other > Bash");
    }

    #[test]
    fn only_a_parent_path_has_an_unsplit_alternative() {
        let layout = scan(
            "literal.md",
            "# A > B\nliteral\n# A\n## B\npath\n",
            FileFormat::Markdown,
        );
        let scoped = |layout: &Layout, query: &str| -> Vec<String> {
            let HeadingMatch::Found(sections) =
                HeadingTarget::new(query, FileFormat::Markdown).resolve_scope(layout)
            else {
                panic!("{query:?} was not found");
            };
            sections
                .iter()
                .map(|section| section.heading().unwrap().text().to_owned())
                .collect()
        };
        assert_eq!(titles(&layout, "# A > B", FileFormat::Markdown), ["## B"]);
        assert_eq!(scoped(&layout, "# A > B"), ["# A > B", "## B"]);
        assert_eq!(scoped(&layout, "# A"), ["# A"]);

        let headings = scan("headings.md", HEADINGS, FileFormat::Markdown);
        assert_eq!(scoped(&headings, "Tools > Bash"), ["## Bash"]);
        let split_misses = scan("split.md", "# A > B\nliteral\n", FileFormat::Markdown);
        assert!(matches!(
            HeadingTarget::new("# A > B", FileFormat::Markdown).resolve_scope(&split_misses),
            HeadingMatch::NotFound
        ));
    }

    #[test]
    fn notable_changez_is_not_found_and_closest_section_is_the_closest() {
        let layout = scan("headings.md", HEADINGS, FileFormat::Markdown);
        let target = HeadingTarget::new("Notable Changez", FileFormat::Markdown);
        assert!(matches!(target.resolve(&layout), HeadingMatch::NotFound));
        assert_eq!(
            target
                .closest_section(&layout)
                .unwrap()
                .heading()
                .unwrap()
                .text(),
            "## Notable Changes"
        );
    }

    #[test]
    fn heading_misses_suggest_the_first_of_equal_headings() {
        let layout = scan("ties.md", "# Alpha\n# Alpho\n", FileFormat::Markdown);
        let target = HeadingTarget::new("Absent > # ALPHX", FileFormat::Markdown);
        assert!(matches!(target.resolve(&layout), HeadingMatch::NotFound));
        let section = target.closest_section(&layout).unwrap();
        assert_eq!(section.heading().unwrap().text(), "# Alpha");
    }

    #[test]
    fn plain_format_does_not_treat_a_leading_hash_as_a_level() {
        let plain = scan("headings.txt", HEADINGS, FileFormat::Plain);
        assert_eq!(plain.headings(), []);
        let in_the_file = HeadingTarget::new("# Other", FileFormat::Plain);
        assert!(matches!(
            in_the_file.resolve(&plain),
            HeadingMatch::NotFound
        ));
        assert!(in_the_file.closest_section(&plain).is_none());

        let markdown = scan("headings.md", HEADINGS, FileFormat::Markdown);
        let request = HeadingTarget::new("## e", FileFormat::Plain);
        assert!(matches!(request.resolve(&markdown), HeadingMatch::NotFound));
        assert!(request.closest_section(&markdown).is_none());
    }

    /// Checks every heading of `doc`: a path not marked ambiguous, given back as written, lands
    /// on its section alone both as `read` and as a scope reads it; an ambiguous one with a
    /// label never lands on another section alone as a scope. Gives how many paths are
    /// unique, ambiguous with a label, and ambiguous without one.
    #[track_caller]
    fn check_paths(doc: &str) -> [usize; 3] {
        use crate::base::escape::Escape;
        use crate::document::layout::SectionSummary;

        let layout = scan("paths.md", doc, FileFormat::Markdown);
        let mut counts = [0; 3];
        for heading_entry in layout.headings() {
            let section = layout
                .section_starting_at(heading_entry.line_number())
                .unwrap();
            let lines = section.line_range_or_first();
            let outline = SectionSummary::for_outline(&section);
            match outline.label() {
                Some(label) => {
                    let printed = label.escape().to_string();
                    let scoped = match HeadingTarget::new(&printed, FileFormat::Markdown)
                        .resolve_scope(&layout)
                    {
                        HeadingMatch::Found(sections) => sections
                            .iter()
                            .map(Section::line_range_or_first)
                            .collect::<Vec<_>>(),
                        HeadingMatch::NotFound => Vec::new(),
                    };
                    assert!(
                        scoped.len() != 1 || scoped[0].contains_range(lines),
                        "outline {printed:?} scopes {scoped:?}, outside {lines:?}, in:\n{doc:?}"
                    );
                }
                None => assert!(
                    outline.is_path_ambiguous(),
                    "outline {lines:?} in:\n{doc:?}"
                ),
            }
            let heading = SectionSummary::with_minimal_path(&section);
            let Some(label) = heading.label() else {
                assert!(
                    heading.is_path_ambiguous(),
                    "no label for {lines:?} in:\n{doc:?}"
                );
                counts[2] += 1;
                continue;
            };
            let printed = label.escape().to_string();
            let target = HeadingTarget::new(&printed, FileFormat::Markdown);
            let landed = |matched: HeadingMatch<'_>| match matched {
                HeadingMatch::Found(sections) => sections
                    .iter()
                    .map(Section::line_range_or_first)
                    .collect::<Vec<_>>(),
                HeadingMatch::NotFound => Vec::new(),
            };
            let scoped = landed(target.resolve_scope(&layout));
            if heading.is_path_ambiguous() {
                assert!(
                    scoped.len() != 1 || scoped[0] == lines,
                    "ambiguous {printed:?} scopes {scoped:?}, not {lines:?}, in:\n{doc:?}"
                );
                counts[1] += 1;
            } else {
                assert_eq!(
                    landed(target.resolve(&layout)),
                    [lines],
                    "{printed:?} in:\n{doc:?}"
                );
                assert_eq!(scoped, [lines], "{printed:?} as a scope in:\n{doc:?}");
                counts[0] += 1;
            }
        }
        counts
    }

    #[test]
    fn minimal_path_invariant_holds_for_both_resolve_and_resolve_scope() {
        for doc in [
            "# Intro\n## Unique\nbody\n",
            "# V1\n## API\n### Errors\na\n## UniqueParent\n### Errors\nb\n# V2\n## API\n### Errors\nc\n",
            "# Release\n## Fixed\none\n## Fixed\ntwo\n",
            "# A > B\nliteral\n# A\n## B\npath\n",
            "# Config\n### Options\none\n## Config\n### Options\ntwo\n",
            "# Part\n## Sub\n### Item\na\n# Part\n## Sub\n### Item\nb\n",
            "Target\n======\nTarget\n------\nbody\n",
            "# A\n## A > B\nbody\n",
            "# \n## Sub\nbody\n# \n## Sub\nmore\n",
            "# A\n## A > B\nliteral\n## B\npath\n# C\n## B\nother\n",
            "# Doc\n## Note\u{1b}\nbody\n# V\\0331\n## Note\u{1b}\nbody\n",
            "# V\u{1b}1\n## Item\nalpha\n# V\\0331\n## Item\nbeta\n",
            "# Book\n## A > B\nsame\n## A\n### B\nsame\n",
            "# Chapter\n## V\u{1b}1\nsame\n## V\\0331\nsame\n",
            "# V\u{1b}1\nsame\n# V\\0331\nsame\n",
            "# V\u{1b}1\nsame\n# Elsewhere\n## V\\0331\nsame\n",
        ] {
            check_paths(doc);
        }
    }

    #[test]
    fn path_that_would_name_another_section_alone_is_not_written() {
        use crate::document::layout::SectionSummary;

        let label = |doc: &str, index: usize| {
            let layout = scan("printed.md", doc, FileFormat::Markdown);
            let line = layout.headings()[index].line_number();
            let section = layout.section_starting_at(line).unwrap();
            let heading = SectionSummary::with_minimal_path(&section);
            assert!(heading.is_path_ambiguous(), "{doc:?}");
            heading.label().map(str::to_owned)
        };
        let escaped_parents = "# V\u{1b}1\n## Item\nalpha\n# V\\0331\n## Item\nbeta\n";
        assert_eq!(
            label(escaped_parents, 1).as_deref(),
            Some("## Item"),
            "the longest path a scope takes for two"
        );
        assert_eq!(label(escaped_parents, 0), None, "no parent to add");
        assert_eq!(
            label("# Book\n## A > B\nsame\n## A\n### B\nsame\n", 1).as_deref(),
            Some("## A > B"),
            "read takes `### B` for it, a scope takes two"
        );
        assert_eq!(
            label("# Chapter\n## V\u{1b}1\nsame\n## V\\0331\nsame\n", 1),
            None,
            "every path names the literal heading alone"
        );
    }

    #[test]
    fn written_paths_never_name_another_section_alone_in_random_trees() {
        use std::fmt::Write as _;

        const WORDS: [&str; 20] = [
            "A", "B", "C", "A > B", "A > ## B", "B > C", "Z > A", "X\\033", "X\u{1b}", "V\\0331",
            "V\u{1b}1", "X\u{7}", "X\\007", "X\u{7f}", "\u{ff38}", "x", "X Y", "X\tY", "Z", "Item",
        ];
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = |bound: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            usize::try_from(state % u64::try_from(bound).unwrap()).unwrap()
        };
        let mut totals = [0; 3];
        for _ in 0..400 {
            let mut doc = String::new();
            for line in 0..2 + next(12) {
                let level = 1 + next(4);
                doc.push_str(&"#".repeat(level));
                doc.push(' ');
                doc.push_str(WORDS[next(WORDS.len())]);
                writeln!(doc, "\nbody{line}").unwrap();
            }
            for (total, count) in totals.iter_mut().zip(check_paths(&doc)) {
                *total += count;
            }
        }
        assert!(totals.iter().all(|&count| count > 0), "{totals:?}");
    }

    #[test]
    fn closest_sections_caps_at_limit_and_respects_threshold() {
        let doc = "# Config1\n# Config2\n# Config3\n# Config4\n# Config5\n# Unrelated\n";
        let layout = scan("similar.md", doc, FileFormat::Markdown);
        let target = HeadingTarget::new("Config0", FileFormat::Markdown);
        let similar: Vec<&str> = target
            .closest_sections(&layout, 3)
            .iter()
            .map(|section| section.heading().unwrap().text())
            .collect();
        assert_eq!(similar, ["# Config1", "# Config2", "# Config3"]);
        let none = HeadingTarget::new("ZZZZZZ", FileFormat::Markdown).closest_sections(&layout, 3);
        assert!(none.is_empty());
    }

    #[test]
    fn closest_section_ignores_headings_at_or_after_unexpected_nul() {
        use std::num::NonZeroUsize;
        use std::str::FromStr;

        use super::ClosestHeadingFinder;
        use crate::base::worker::WorkerPool;
        use crate::document::chunk::ChunkPool;
        use crate::document::encoding::FileEncoding;
        use crate::document::layout::{LayoutOptions, LayoutScanner, ScanScratchPool};

        let mut bytes = Vec::from("# Alpha\nbody\n");
        bytes.resize(9000, b'a');
        bytes.extend_from_slice(b"\n\0\n# ExactTarget\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("nul.md");
        std::fs::write(&path, &bytes).unwrap();
        let encoding = FileEncoding::from_str("utf-8").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(encoding)).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::NORMALIZED_HEADINGS,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        assert!(layout.unexpected_nul_line().is_some());
        assert!(
            ClosestHeadingFinder::new("exacttarget")
                .closest_section(&layout)
                .is_none()
        );
        assert!(
            ClosestHeadingFinder::new("exacttarget")
                .closest_sections(&layout, 3)
                .is_empty()
        );
    }

    #[test]
    fn closest_sections_top_k_preserves_order_ties_and_nul_cutoff_at_scale() {
        use std::fmt::Write as _;
        use std::num::NonZeroUsize;
        use std::str::FromStr;

        use super::ClosestHeadingFinder;
        use crate::base::worker::WorkerPool;
        use crate::document::chunk::ChunkPool;
        use crate::document::encoding::FileEncoding;
        use crate::document::layout::{LayoutOptions, LayoutScanner, ScanScratchPool};

        let mut bytes = String::with_capacity(64 * 1024);
        bytes.push_str("# Handbook\n\n");
        for i in 0..1000 {
            writeln!(bytes, "## Item {i:05} topic {}\nbody", (i * 7919) % 10007).unwrap();
        }
        // Append NUL past 8192 bytes followed by an exact match that must be excluded.
        bytes.push_str("\nbad\0line\n## Item 00000 topi\nbody\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("sim-scale.md");
        std::fs::write(&path, bytes.as_bytes()).unwrap();
        let encoding = FileEncoding::from_str("utf-8").unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(encoding)).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::NORMALIZED_HEADINGS,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        assert!(layout.unexpected_nul_line().is_some());
        let top3: Vec<String> = ClosestHeadingFinder::new("item 00000 topi")
            .closest_sections(&layout, 3)
            .iter()
            .map(|s| s.heading().unwrap().text().to_owned())
            .collect();
        assert_eq!(top3.len(), 3);
        assert_eq!(top3[0], "## Item 00000 topic 0");
        assert!(!top3.iter().any(|t| t == "## Item 00000 topi"));
        let top1 = ClosestHeadingFinder::new("item 00000 topi")
            .closest_section(&layout)
            .unwrap()
            .heading()
            .unwrap()
            .text()
            .to_owned();
        assert_eq!(top1, top3[0]);
    }
}
