// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Rendered library output for small documents, checked against exact text and snapshots.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use fingerpost::error::{EncodingError, Error};
use fingerpost::{
    DocumentOptions, EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions,
};

use crate::library_fixture::{first_fingerprint, join_lines, open, strings, write_text};
use crate::snapshot::accept;

const HEADING: &str = "# Kept section";

fn write_named(name: &str, text: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), name, text);
    (dir, path)
}

fn write_guide(lines: &[String]) -> (tempfile::TempDir, PathBuf) {
    write_named("guide.md", &join_lines(lines))
}

fn rewrite(dir: &Path, lines: &[String]) {
    let _path = write_text(dir, "guide.md", &join_lines(lines));
}

fn body_line(label: &str) -> String {
    let mut line = format!("{label} ");
    line.push_str(&"x".repeat(450usize.saturating_sub(line.len())));
    line
}

fn section_lines() -> Vec<String> {
    vec![
        HEADING.to_owned(),
        body_line("before-neighbour"),
        body_line("middle-original"),
        body_line("after-neighbour"),
        body_line("tail-one"),
        body_line("tail-two"),
    ]
}

fn two_sections(middle: &str) -> Vec<String> {
    vec![
        String::from("# Alpha"),
        body_line("before-neighbour"),
        middle.to_owned(),
        body_line("after-neighbour"),
        body_line("tail-pad"),
        String::from("# Beta"),
        body_line("beta-kept"),
    ]
}

fn find_output(path: &Path, pattern: &str, brief: bool) -> String {
    let patterns = strings(&[pattern]);
    open(path)
        .find(
            &FindOptions::new(&patterns),
            RenderOptions::new().brief(brief).line_number(true),
        )
        .unwrap()
        .to_string()
}

fn read_output(
    path: &Path,
    targets: &[&str],
    depth: Option<usize>,
    render: RenderOptions,
) -> String {
    let targets = strings(targets);
    open(path)
        .read(&ReadOptions::new().targets(&targets).depth(depth), render)
        .unwrap()
        .to_string()
}

/// The outline: a read with no target.
fn outline_output(path: &Path) -> String {
    read_output(path, &[], None, RenderOptions::new())
}

/// The check of `fingerprints`: a read whose targets are those fingerprints.
fn check_output(path: &Path, fingerprints: &[String], render: RenderOptions) -> String {
    open(path)
        .read(&ReadOptions::new().targets(fingerprints), render)
        .unwrap()
        .to_string()
}

/// The section fingerprint `read` prints for `heading`.
fn section_fingerprint(path: &Path, heading: &str) -> String {
    first_fingerprint(&read_output(path, &[heading], None, RenderOptions::new())).to_owned()
}

struct EditedSection {
    dir: tempfile::TempDir,
    path: PathBuf,
    handed: String,
}

fn edited_section() -> EditedSection {
    let (dir, path) = write_guide(&section_lines());
    let handed = section_fingerprint(&path, "Kept section");
    let mut lines = section_lines();
    lines[2] = body_line("middle-revised");
    rewrite(dir.path(), &lines);
    EditedSection { dir, path, handed }
}

/// One hit: the pattern and its section, then the hit and the rest of its unit.
#[test]
fn find_one_hit_is_a_pattern_then_the_section_and_the_line() {
    let (_dir, path) = write_named("intro.md", "# Intro\n\nalpha is here\nthe following line\n");
    let output = find_output(&path, "alpha", false);
    assert_eq!(
        output,
        "@pattern hits=1 alpha match=inline\n@section 1-4 # Intro\n3: alpha is here\n4- the following line\n"
    );
    accept("find-intro-alpha", &output);
}

/// Two hits on lines next to each other are those two lines, and not the line after them.
#[test]
fn find_hits_on_adjacent_lines_are_each_written_once() {
    let (_dir, path) = write_named(
        "chapter.md",
        "# Chapter\n\n- pearl-one\n- pearl-two\n- other-line\n",
    );
    let output = find_output(&path, "pearl", false);
    assert_eq!(
        output,
        "@pattern hits=2 pearl match=inline\n@section 1-5 # Chapter\n3: - pearl-one\n4: - pearl-two\n"
    );
    accept("find-adjacent-hits", &output);
}

/// Hits with a gap between them are the two lines, in one section.
#[test]
fn find_hits_apart_are_two_lines_of_one_section() {
    let (_dir, path) = write_named(
        "chapter.md",
        "# Chapter\n\n- hit-aaa\n- next-aaa\n- gap-one\n- gap-two\n- hit-bbb\n- next-bbb\n",
    );
    let output = find_output(&path, "hit-", false);
    assert_eq!(
        output,
        "@pattern hits=2 hit- match=inline\n@section 1-8 # Chapter\n3: - hit-aaa\n7: - hit-bbb\n"
    );
    accept("find-separated-hits", &output);
}

/// A pattern found nowhere is one `@error` with a count of 0, and no `@pattern`.
#[test]
fn find_pattern_with_no_hit_is_an_error() {
    let (_dir, path) = write_named("intro.md", "# Intro\n\nalpha is here\nthe following line\n");
    let output = find_output(&path, "zzznomatch", false);
    assert_eq!(output, "@error pattern hits=0 zzznomatch not found\n");
    accept("find-no-hit", &output);
}

/// A pattern found nowhere is written whatever the limit is, after what is written of the
/// patterns before it, with no `@similar` heading under it.
#[test]
fn find_failure_is_written_past_the_limit() {
    let (_dir, path) = write_named(
        "intro.md",
        "# Intro\n\nalpha is here\n## Install guide\nthe following line\n",
    );
    let patterns = strings(&["alpha", "zzznomatch", "Instal guide"]);
    let document = open(&path);
    for brief in [false, true] {
        for limit in [1, 30] {
            let found = document
                .find(
                    &FindOptions::new(&patterns),
                    RenderOptions::new().brief(brief).limit(Some(limit)),
                )
                .unwrap();
            let output = found.to_string();
            assert!(found.has_failures());
            assert!(
                output.starts_with("@pattern hits=1 alpha match=inline\n"),
                "{output}"
            );
            assert!(
                output.contains("@error pattern hits=0 zzznomatch not found\n"),
                "{output}"
            );
            assert!(
                output.contains("@error pattern hits=0 Instal guide not found\n"),
                "{output}"
            );
            assert!(!output.contains("@similar "), "{output}");
            assert_eq!(found.output_len(), output.len());
        }
    }
}

/// Lines not in the file are an `@error` whatever the limit is, and a late NUL is one for the
/// whole file, for the outline too.
#[test]
fn read_failure_is_written_past_the_limit() {
    let (_dir, path) = write_named("lines.txt", "first-line\nsecond-line\n");
    let output = read_output(&path, &["9"], None, RenderOptions::new().limit(Some(1)));
    assert_eq!(output, "@error lines 9 not found\n");
    let unlimited = read_output(&path, &["9"], None, RenderOptions::new());
    assert_eq!(unlimited, output);

    let mut bytes = vec![b'a'; 8192];
    bytes.push(b'\n');
    bytes.extend_from_slice(b"tail\0\n");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("late.md");
    std::fs::write(&path, bytes).unwrap();
    for targets in [&["1"][..], &[]] {
        let output = read_output(&path, targets, None, RenderOptions::new().limit(Some(1)));
        assert!(
            output.contains("@error text 2 not valid: binary from this line on\n"),
            "{output}"
        );
    }
}

#[test]
fn decoded_unterminated_line_reports_its_late_nul() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("late.md");
    let mut bytes = vec![b'a'; 8192];
    bytes.extend_from_slice(b"\ntail\0");
    std::fs::write(&path, &bytes)?;
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open_with(&path, DocumentOptions::new().encoding(Some("gbk")))?;
    let render = RenderOptions::new();
    let read_out = document
        .read(&ReadOptions::new().targets(&strings(&["2"])), render)?
        .to_string();
    let found = document
        .find(&FindOptions::new(&strings(&["tail"])), render)?
        .to_string();
    let edit_result = document.edit(&EditOptions::new().edit(None, "tail", "end"), render);
    let error = edit_result.expect_err("a file with a NUL is not edited");
    assert!(
        matches!(error, Error::Encoding(EncodingError::UnexpectedNul { .. })),
        "{error:?}"
    );
    let conclusion = ": binary data after the first 8192 bytes";
    assert!(error.to_string().ends_with(conclusion), "{error}");
    assert_eq!(std::fs::read(&path)?, bytes);
    let failure = "@error text 2 not valid: binary from this line on\n";
    for output in [&read_out, &found] {
        assert!(
            output.contains(failure),
            "read: {read_out:?}\nfind: {found:?}"
        );
        assert!(!output.contains('\0'), "{output:?}");
    }
    Ok(())
}

/// Brief find writes the hit lines after their numbers and leaves out the section.
#[test]
fn find_brief_omits_the_section() {
    let (_dir, path) = write_named("intro.md", "# Intro\n\nalpha is here\nthe following line\n");
    let output = find_output(&path, "alpha", true);
    assert_eq!(
        output,
        "@pattern hits=1 alpha match=inline\n3: alpha is here\n"
    );
    accept("find-brief-alpha", &output);
}

/// Outline lists each section with its lines and bytes.
#[test]
fn read_outline_of_a_markdown_file_lists_sections_by_level() {
    let (_dir, path) = write_named(
        "notes.md",
        "# Alpha\n\nalpha body\n\n## Beta\n\nbeta body\n\n# Gamma\n\ngamma body\n",
    );
    accept("outline-three-sections", &outline_output(&path));
}

const SECTION: &str = "\
# Own body
kept-line
## Nested part
nested-line
### Deeper part
deeper-line
# Later part
later-line
";

/// A line range writes those lines, under the section they are in.
#[test]
fn read_line_range_writes_those_lines() {
    let (_dir, path) = write_named("section.md", SECTION);
    accept(
        "read-lines-four-five",
        &read_output(&path, &["4-5"], None, RenderOptions::new()),
    );
}

/// A heading writes through the next heading of the same or higher level.
#[test]
fn read_heading_writes_through_the_next_same_or_higher_heading() {
    let (_dir, path) = write_named("section.md", SECTION);
    accept(
        "read-own-body",
        &read_output(&path, &["Own body"], None, RenderOptions::new()),
    );
}

/// Depth zero writes the section's own body and names the nested sections in `@more`.
#[test]
fn read_depth_zero_writes_only_the_sections_own_body() {
    let (_dir, path) = write_named("section.md", SECTION);
    accept(
        "read-own-body-depth-zero",
        &read_output(&path, &["Own body"], Some(0), RenderOptions::new()),
    );
}

/// A target inside another is not written again.
#[test]
fn read_target_inside_another_is_not_written_again() {
    let (_dir, path) = write_named("section.md", SECTION);
    accept(
        "read-own-body-covers-range",
        &read_output(&path, &["Own body", "4-5"], None, RenderOptions::new()),
    );
}

/// The byte limit stops before the line that does not fit, and that line is `@more`.
#[test]
fn read_byte_limit_stops_before_the_line_that_does_not_fit() {
    let (_dir, path) = write_named("lines.txt", "first-line\nsecond-line\n");
    let full = read_output(&path, &["1-2"], None, RenderOptions::new());
    let through_first = u64::try_from(full.len() - "second-line\n".len()).unwrap();
    accept(
        "read-two-lines-cut",
        &read_output(
            &path,
            &["1-2"],
            None,
            RenderOptions::new().limit(Some(through_first)),
        ),
    );
}

/// An unchanged section is `state=same`, with no text and no added line.
#[test]
fn check_reports_same_without_repeating_section_text() {
    let (dir, path) = write_guide(&section_lines());
    let _keep = dir;
    let handed = section_fingerprint(&path, "Kept section");
    accept(
        "check-kept-same",
        &check_output(&path, &[handed], RenderOptions::new()),
    );
}

/// A small section that changed is its record with the new fingerprint, then the whole
/// section, whose first line is its heading.
#[test]
fn check_returns_the_entire_changed_short_section() {
    let edited = edited_section();
    let _keep = edited.dir;
    let output = check_output(&edited.path, &[edited.handed], RenderOptions::new());
    let fresh = section_fingerprint(&edited.path, "Kept section");
    assert!(
        output.starts_with(&format!(
            "@section 1-6 fp={fresh} state=changed\n@text\n{HEADING}\n"
        )),
        "{output}"
    );
    assert!(output.contains("middle-revised"), "{output}");
    accept("check-kept-changed", &output);
}

/// Lines inserted above a section move it.
#[test]
fn check_reports_moved_after_lines_are_inserted_above_the_section() {
    let lines = section_lines();
    let (dir, path) = write_guide(&lines);
    let handed = section_fingerprint(&path, "Kept section");
    let mut moved = vec![String::from("preface alpha"), String::from("preface beta")];
    moved.extend(lines);
    rewrite(dir.path(), &moved);
    accept(
        "check-kept-moved",
        &check_output(&path, &[handed], RenderOptions::new()),
    );
}

/// A limit cuts a changed section after the last line that fits; the rest is `@more`.
#[test]
fn check_truncates_changed_sections_at_line_boundaries() {
    let edited = edited_section();
    let _keep = edited.dir;
    let fresh = section_fingerprint(&edited.path, "Kept section");
    let section = format!("@section 1-6 fp={fresh} state=changed\n");
    let two_lines = format!("@text 1-2\n{HEADING}\n{}\n", body_line("before-neighbour"));
    let limit = u64::try_from(section.len() + two_lines.len()).unwrap();
    let output = check_output(
        &edited.path,
        &[edited.handed],
        RenderOptions::new().limit(Some(limit)),
    );
    assert_eq!(output, format!("{section}{two_lines}@more text 3-6\n"));
    accept("check-kept-limit-two-lines", &output);
}

/// A limit of one byte still writes the record and the first line of a changed section.
#[test]
fn check_keeps_the_first_line_under_a_one_byte_limit() {
    let edited = edited_section();
    let _keep = edited.dir;
    accept(
        "check-kept-limit-one",
        &check_output(
            &edited.path,
            &[edited.handed],
            RenderOptions::new().limit(Some(1)),
        ),
    );
}

/// Two fingerprints handed back are concluded in the order they were given: the changed
/// section whole, the unchanged one in one line.
#[test]
fn check_reports_sections_in_request_order() {
    let lines = two_sections(&body_line("middle-original"));
    let (dir, path) = write_guide(&lines);
    let _keep = &dir;
    let alpha = section_fingerprint(&path, "Alpha");
    let beta = section_fingerprint(&path, "Beta");
    let mut edited = lines;
    edited[2] = body_line("middle-revised");
    rewrite(dir.path(), &edited);
    let output = check_output(&path, &[alpha, beta], RenderOptions::new());
    assert!(output.starts_with("@section 1-5 fp="), "{output}");
    assert!(
        output.ends_with("@section 6-7 state=same # Beta\n"),
        "{output}"
    );
    accept("check-guide-two-sections", &output);
}

/// A target that is no heading in the file reports `@error section` and attaches the outline.
#[test]
fn read_reports_missing_heading_and_returns_outline() {
    let (_dir, path) = write_named("section.md", SECTION);
    let document = open(&path);
    let missed = document
        .read(
            &ReadOptions::new().targets(&strings(&["no such heading"])),
            RenderOptions::new(),
        )
        .unwrap();
    let outline = document
        .read(&ReadOptions::new().depth(Some(16)), RenderOptions::new())
        .unwrap();
    assert!(missed.has_failures());
    assert_eq!(
        missed.to_string(),
        format!("@error section no such heading not found\n{outline}")
    );
    assert!(missed.to_string().contains("# Own body"));
}

/// A heading target matches whole words: `ash` does not read the `Bash` section.
#[test]
fn partial_word_match_suggests_the_heading_without_returning_its_body() {
    let (_dir, path) = write_named("bash.md", "# Tools\n## Bash\ncommands\n");
    let output = read_output(&path, &["ash"], None, RenderOptions::new());
    assert!(
        output.starts_with(
            "@error section ash not found\n@similar section 2-3 bytes=17 ## Bash\n@file "
        ),
        "{output}"
    );
    assert!(!output.contains("commands"), "{output}");
}

/// Several sections of one heading, too long to write, are listed as their heading lines.
#[test]
fn read_lists_headings_when_duplicate_sections_are_too_long() {
    let body = "a".repeat(5000);
    let (_dir, path) = write_named("parts.md", &format!("## Part\n{body}\n## Part\n{body}\n"));
    let output = read_output(&path, &["Part"], None, RenderOptions::new());
    assert!(!output.contains(&body), "{output}");
    assert!(!output.contains("@text"), "{output}");
    assert_eq!(output.matches("## Part").count(), 2, "{output}");
    assert!(output.starts_with("@section "), "{output}");
}

/// Several sections of one heading, short enough, are written in full.
#[test]
fn read_returns_short_duplicate_sections_in_full() {
    let (_dir, path) = write_named("parts.md", "## Part\none\n## Part\ntwo\n");
    let output = read_output(&path, &["Part"], None, RenderOptions::new());
    assert!(output.contains("@text"), "{output}");
    assert!(output.contains("one\n"), "{output}");
    assert!(output.contains("two\n"), "{output}");
}

/// A file with `needle {index}` on every other line, `count` of them, under one heading.
fn needles(count: usize) -> String {
    let mut text = String::from("# Needles\n");
    for index in 0..count {
        let _ = writeln!(text, "needle {index}");
        text.push_str("filler\n");
    }
    text
}

/// The output of `find -n` for `pattern`, after checking that `write_into` writes what `Display`
/// writes and `output_len` counts it.
fn find_with(path: &Path, pattern: &str, render: RenderOptions) -> String {
    let patterns = strings(&[pattern]);
    let found = open(path)
        .find(&FindOptions::new(&patterns), render.line_number(true))
        .unwrap();
    let mut direct = String::new();
    found.write_into(&mut direct).unwrap();
    let output = found.to_string();
    assert_eq!(direct, output);
    assert_eq!(found.output_len(), output.len());
    output
}

/// A pattern writes at most forty of its lines. Brief output has no section records.
#[test]
fn find_prints_forty_hit_lines_and_summarizes_the_rest() {
    let (_dir, path) = write_named("many.md", &needles(41));
    for brief in [false, true] {
        let output = find_with(&path, "needle", RenderOptions::new().brief(brief));
        let mut expected = String::from("@pattern hits=41 needle match=inline\n");
        if !brief {
            expected.push_str("@section 1-83 # Needles\n");
        }
        for index in 0..40 {
            let _ = writeln!(expected, "{}: needle {index}", index * 2 + 2);
        }
        expected.push_str(if brief {
            "@more text 82\n"
        } else {
            "@more section 1-83 hits=1 # Needles\n"
        });
        assert_eq!(output, expected, "brief {brief}");
        assert!(!output.contains("filler"), "{output}");
        assert!(!output.contains("fp="), "{output}");
    }
}

/// A line with several occurrences is one found line.
#[test]
fn find_prints_a_line_with_multiple_matches_once() {
    let (_dir, path) = write_named("twice.md", "# Twice\nhit and hit\nnext line\n");
    let output = find_with(&path, "hit", RenderOptions::new());
    assert_eq!(
        output,
        "@pattern hits=1 count=2 hit match=inline\n@section 1-3 # Twice\n2: hit and hit\n3- next line\n"
    );
}

/// Under a limit the list of line numbers is cut with a count of the rest; without one it
/// is written in full.
#[test]
fn find_with_a_limit_summarizes_long_line_tables_and_without_one_keeps_them_full() {
    let (_dir, path) = write_named("many.txt", &needles(150));
    let full = find_with(&path, "needle", RenderOptions::new());
    assert!(
        full.starts_with("@pattern hits=150 needle match=inline\n"),
        "{full}"
    );
    let more_line = full.lines().last().unwrap();
    assert!(more_line.starts_with("@more text 82,84,"), "{more_line}");
    assert!(more_line.ends_with(",300"), "{more_line}");
    assert!(!more_line.contains('…'), "{more_line}");

    let cut = find_with(&path, "needle", RenderOptions::new().limit(Some(400)));
    assert!(
        cut.starts_with("@pattern hits=150 needle match=inline\n"),
        "{cut}"
    );
    let more_line = cut
        .lines()
        .find(|line| line.starts_with("@more text"))
        .unwrap();
    assert!(more_line.contains(",…,300 hits="), "{more_line}");
}

/// An empty file's outline has no line number on `@file`, reading line 1 still reports not
/// found, and a non-empty file keeps its `@file` line range.
#[test]
fn empty_file_outline_has_no_line_number_and_line_one_is_not_found() {
    let (_dir, empty) = write_named("empty.md", "");
    let outline = open(&empty)
        .read(&ReadOptions::new(), RenderOptions::new())
        .unwrap();
    assert!(!outline.has_failures());
    assert_eq!(outline.to_string(), "@file bytes=0 empty.md\n");
    assert_eq!(outline.output_len(), outline.to_string().len());

    let line_one = open(&empty)
        .read(
            &ReadOptions::new().targets(&strings(&["1"])),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(line_one.has_failures());
    assert_eq!(line_one.to_string(), "@error lines 1 not found\n");

    let (_dir, non_empty) = write_named("one.md", "# Title\nbody\n");
    let non_empty_outline = read_output(&non_empty, &[], None, RenderOptions::new());
    assert!(
        non_empty_outline.starts_with("@file 1-2 bytes=13 one.md\n"),
        "{non_empty_outline}"
    );
}

/// Nested subsections omitted by `--depth 1` are written as `@more section` where they were
/// skipped, while `--depth 0` keeps its exact output.
#[test]
fn read_depth_one_writes_more_section_at_skipped_position() {
    let (_dir, path) = write_named(
        "nested.md",
        "\
# A
a-body
## B
b-body
### B1
b1-body
## C
c-body
",
    );
    let depth_one = read_output(&path, &["A"], Some(1), RenderOptions::new());
    assert_eq!(
        depth_one,
        "\
@section 1-8
@text 1-4
# A
a-body
## B
b-body
@more section 5-6 bytes=15 ### B1
@text 7-8
## C
c-body
"
    );
    let depth_zero = read_output(&path, &["A"], Some(0), RenderOptions::new());
    assert_eq!(
        depth_zero,
        "\
@section 1-8
@text 1-2
# A
a-body
@more section 3-6 bytes=27 ## B
@more section 7-8 bytes=12 ## C
"
    );
}
