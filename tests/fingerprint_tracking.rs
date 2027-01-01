// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The edit scenario: one changelog edited step by step, in the order of `VERDICTS`. Before
//! each edit the fingerprints of four sections are read; after it each is checked, and what
//! `check` concludes is the row of `VERDICTS` for that edit. Then alike sections told apart by
//! their parents, or not unique under one parent, each case on a file of its own.
//!
//! Update `VERDICTS` only when the fingerprint algorithm changes.

use std::path::Path;

use fingerpost::{ReadOptions, RenderOptions};

use crate::library_fixture::{fingerprint_on, join_lines, open, strings, write_text};

use self::Verdict::{Changed, Moved, NotFound, NotUnique, Same};

/// The changelog before the first edit.
const CHANGELOG: &str = "\
# Changelog

All notable changes to the note tool.

## 1.2.0

### Added
- export notes as Markdown
- read a section by its fingerprint

### Fixed
- search also matched words inside code blocks
- the outline skipped a heading after a table

## 1.1.0

### Added
- jump to a section by title
- count sizes in tokens

### Fixed
- empty headings crashed the outline
- a long line broke the window

## 1.0.0

### Added
- first release of the note tool

### Fixed
- a BOM at the start hid the first heading
";

/// The parts checked after each edit, in the order of a row of `VERDICTS`.
const PARTS: [Part; 4] = [Part::Release, Part::Added, Part::Fixed, Part::Newer];

/// What `check` concludes after each edit for the fingerprints read before it, in the order
/// of `PARTS`.
const VERDICTS: [(Edit, [Verdict; 4]); 8] = [
    (Edit::Insert, [Moved, Moved, Moved, Changed]),
    (Edit::Delete, [Changed, Changed, Moved, Same]),
    (Edit::Move, [Changed, Changed, Same, Changed]),
    (Edit::Copy, [Same, Same, Same, Same]),
    (Edit::Rename, [NotFound, Same, Same, Same]),
    (Edit::SameNamedOnTop, [Moved, Moved, Moved, Moved]),
    (Edit::CopyAgain, [Same, Same, Same, Same]),
    (Edit::Reword, [Same, Same, Same, Changed]),
];

#[test]
fn fingerprints_track_section_states_across_successive_changelog_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut lines = strings(&CHANGELOG.lines().collect::<Vec<_>>());
    let mut concluded = Vec::new();
    for (edit, _) in VERDICTS {
        let path = write_text(dir.path(), "CHANGELOG.md", &join_lines(&lines));
        let fingerprints = PARTS.map(|part| part.fingerprint(&path, &lines));
        edit.apply(&mut lines);
        let path = write_text(dir.path(), "CHANGELOG.md", &join_lines(&lines));
        concluded.push((
            edit,
            fingerprints.map(|given| Conclusion::read(&path, &given).verdict),
        ));
    }
    assert_eq!(concluded, VERDICTS);
}

/// A changelog whose releases 1.2 and 1.1 fixed the same thing, so their `### Fixed`
/// sections are alike; a release added on top shifts them by fewer lines than lie between
/// them.
const TWIN_FIXED: &str = "\
# Changelog

## 1.2.0

### Fixed
- fix typos in the help

## 1.1.0

### Fixed
- fix typos in the help

## 1.0.0

### Fixed
- a BOM at the start hid the first heading
";

/// Two sections alike under one heading, with a third after them.
const TWIN_STEPS: &str = "\
# Setup

## Step
- check the cable

## Step
- check the cable

## Done
Wait.
";

#[test]
fn identical_sections_need_distinct_parents_to_resolve_after_a_move() {
    let dir = tempfile::tempdir().unwrap();

    let path = write_text(dir.path(), "CHANGELOG.md", TWIN_FIXED);
    let fixed = section_fingerprint(&path, "Fixed", " 10-");
    let edited = TWIN_FIXED.replacen(
        "## 1.2.0",
        "## 1.3.0\n### Fixed\n- a crash on start\n\n## 1.2.0",
        1,
    );
    let path = write_text(dir.path(), "CHANGELOG.md", &edited);
    assert_eq!(
        Conclusion::read(&path, &fixed),
        Conclusion::new(Moved, "14-16"),
        "the 1.1.0 `### Fixed` is the one under `## 1.1.0`"
    );

    let path = write_text(dir.path(), "steps.md", TWIN_STEPS);
    let second = section_fingerprint(&path, "Step", " 6-");
    let path = write_text(dir.path(), "steps.md", &format!("Intro.\n{TWIN_STEPS}"));
    assert_eq!(
        Conclusion::read(&path, &second),
        Conclusion {
            verdict: NotUnique,
            lines: None,
        },
        "of two alike sections under one heading, the one nearer to where it was is not taken"
    );
}

/// The fingerprint `read` hands back for the section that `heading` names in `path` and
/// whose record holds `marker`.
fn section_fingerprint(path: &Path, heading: &str, marker: &str) -> String {
    let targets = strings(&[heading]);
    let output = open(path)
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap()
        .to_string();
    let found = output
        .lines()
        .find(|line| line.starts_with("@section") && line.contains(marker))
        .unwrap_or_else(|| panic!("no section with {marker} in:\n{output}"));
    fingerprint_on(found, "@section").to_owned()
}

/// A section of the changelog whose fingerprint is read before an edit.
#[derive(Debug, Clone, Copy)]
enum Part {
    /// The section of release 1.1, whose heading one edit renames.
    Release,
    /// The `### Added` section under release 1.1.
    Added,
    /// The `### Fixed` section under release 1.1.
    Fixed,
    /// The `### Added` section under release 1.2, which two edits add a line to and one
    /// rewords a line of.
    Newer,
}

impl Part {
    /// The fingerprint `read` hands back for the part of `path`, whose text is `lines`.
    fn fingerprint(self, path: &Path, lines: &[String]) -> String {
        let release = number_of(lines, |line| line.starts_with("## 1.1."));
        let newer = number_of(lines, |line| line == "## 1.2.0");
        let (heading, line) = match self {
            Self::Release => {
                let heading = lines[release - 1].trim_start_matches("## ").to_owned();
                (heading, release)
            }
            Self::Added => (
                "Added".to_owned(),
                release + number_of(&lines[release..], |line| line == "### Added"),
            ),
            Self::Fixed => (
                "Fixed".to_owned(),
                release + number_of(&lines[release..], |line| line == "### Fixed"),
            ),
            Self::Newer => (
                "Added".to_owned(),
                newer + number_of(&lines[newer..], |line| line == "### Added"),
            ),
        };
        section_fingerprint(path, &heading, &format!("@section {line}-"))
    }
}

/// An edit of the changelog, each to the text the edit before left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edit {
    /// A line added to release 1.2's additions.
    Insert,
    /// The first of release 1.1's additions deleted.
    Delete,
    /// The line `- count sizes in tokens` moved to the end of release 1.2's additions.
    Move,
    /// Release 1.1's two fixes copied to the end of the file.
    Copy,
    /// The heading `## 1.1.0` renamed `## 1.1.1`.
    Rename,
    /// A release with its own `### Fixed` added above all the others.
    SameNamedOnTop,
    /// Release 1.1's two fixes, copied once already, copied to the end of the file again.
    CopyAgain,
    /// The line `- count sizes in tokens`, whose next line with text is a `### Fixed`,
    /// reworded.
    Reword,
}

impl Edit {
    fn apply(self, lines: &mut Vec<String>) {
        match self {
            Self::Insert => {
                let at = number_of(lines, |line| line == "- read a section by its fingerprint");
                lines.insert(at, "- print the outline as a tree".to_owned());
            }
            Self::Delete => {
                let at = number_of(lines, |line| line == "- jump to a section by title");
                lines.remove(at - 1);
            }
            Self::Move => {
                let from = number_of(lines, |line| line == "- count sizes in tokens");
                let moved = lines.remove(from - 1);
                let to = number_of(lines, |line| line == "- print the outline as a tree");
                lines.insert(to, moved);
            }
            Self::Copy | Self::CopyAgain => {
                let from = number_of(lines, |line| line == "- empty headings crashed the outline");
                let copied = lines[from - 1..=from].to_vec();
                lines.extend(copied);
            }
            Self::Rename => {
                let at = number_of(lines, |line| line == "## 1.1.0");
                "## 1.1.1".clone_into(&mut lines[at - 1]);
            }
            Self::SameNamedOnTop => {
                let at = number_of(lines, |line| line == "## 1.2.0");
                let added = ["## 1.3.0", "", "### Fixed", "- a crash on start", ""];
                lines.splice(at - 1..at - 1, strings(&added));
            }
            Self::Reword => {
                let at = number_of(lines, |line| line == "- count sizes in tokens");
                "- count sizes in tokens or bytes".clone_into(&mut lines[at - 1]);
            }
        }
    }
}

/// What `check` concludes for one fingerprint: the state of its record, or that it is not
/// found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// `state=same`.
    Same,
    /// `state=moved`.
    Moved,
    /// `state=changed`.
    Changed,
    /// `@error … not found`.
    NotFound,
    /// `@error … not unique`.
    NotUnique,
}

/// What `check` concludes for one fingerprint, with the lines of its record when it is found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Conclusion {
    verdict: Verdict,
    lines: Option<String>,
}

impl Conclusion {
    /// `verdict`, with the record at the lines `lines`.
    fn new(verdict: Verdict, lines: &str) -> Self {
        Self {
            verdict,
            lines: Some(lines.to_owned()),
        }
    }

    /// What `check` on `path` concludes for `fingerprint`, from the first record it writes.
    fn read(path: &Path, fingerprint: &str) -> Self {
        let fingerprints = strings(&[fingerprint]);
        let output = open(path)
            .read(
                &ReadOptions::new().targets(&fingerprints),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string();
        let first = output.lines().next().unwrap_or_default();
        if first.starts_with("@error") && first.ends_with(" not found") {
            return Self {
                verdict: NotFound,
                lines: None,
            };
        }
        if first.starts_with("@error") && first.ends_with(" not unique") {
            assert!(!output.contains(" fp="), "{output}");
            return Self {
                verdict: NotUnique,
                lines: None,
            };
        }
        let field = |name: &str| {
            first
                .split_whitespace()
                .find_map(|word| word.strip_prefix(name))
        };
        let state = field("state=").unwrap_or_else(|| panic!("no state in:\n{output}"));
        let verdict = match state {
            "same" => Same,
            "moved" => Moved,
            "changed" => Changed,
            _ => panic!("unknown state {state} in:\n{output}"),
        };
        Self {
            verdict,
            lines: first
                .split_whitespace()
                .nth(1)
                .filter(|word| word.starts_with(|c: char| c.is_ascii_digit()))
                .map(str::to_owned),
        }
    }
}

/// The 1-based number of the first of `lines` that `is_line` holds for.
fn number_of(lines: &[String], is_line: impl Fn(&str) -> bool) -> usize {
    lines
        .iter()
        .position(|line| is_line(line))
        .unwrap_or_else(|| panic!("no such line in:\n{}", lines.join("\n")))
        + 1
}
