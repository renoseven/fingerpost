// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI output and edited files checked against the same snapshots as the library.
//!
//! Each case gets a new temporary directory that holds only that fixture. The child's
//! current directory is that directory. The test process does not change its own
//! environment or current directory.

use std::path::Path;
use std::process::Output;

use crate::library_fixture::{first_fingerprint, temp_copy};
use crate::process_fixture::{command, core_fixture, fingerpost_program, output_of, utf8};
use crate::snapshot::{assert_edited_file, expected_output};

#[test]
fn table_hit_includes_the_same_header_and_rows_as_the_library() {
    assert_fixture(
        "window-table.md",
        &["find", "-n", "window-table.md", "CarSpecs"],
        0,
        "find-window-table",
    );
}

#[test]
fn link_hit_includes_the_same_definitions_as_the_library() {
    assert_fixture(
        "window-link-definitions.md",
        &["find", "-n", "window-link-definitions.md", "alpha"],
        0,
        "find-window-link-definitions",
    );
}

#[test]
fn paragraph_hit_includes_the_same_continuation_as_the_library() {
    assert_fixture(
        "window-paragraph.md",
        &["find", "-n", "window-paragraph.md", "token"],
        0,
        "find-window-paragraph",
    );
}

#[test]
fn long_paragraph_hit_includes_the_same_neighbor_as_the_library() {
    assert_fixture(
        "window-long-paragraph.md",
        &["find", "-n", "window-long-paragraph.md", "token"],
        0,
        "find-window-long-paragraph",
    );
}

#[test]
fn regex_search_returns_the_same_hits_as_the_library() {
    assert_fixture(
        "regex.md",
        &["find", "-n", "regex.md", "-r", "c.t"],
        0,
        "find-regex",
    );
}

#[test]
fn heading_level_selects_the_same_section_as_the_library() {
    assert_fixture(
        "heading-levels.md",
        &["read", "heading-levels.md", "## Same"],
        0,
        "read-heading-level",
    );
}

#[test]
fn short_section_check_matches_library_output_before_and_after_an_edit() {
    let name = "short-section.md";
    let (dir, path) = temp_copy(&core_fixture(name), name);
    let read = run(dir.path(), &["read", name, "Part"]);
    assert_eq!(read.status.code(), Some(0), "{}", utf8(&read.stderr));
    assert_eq!(read.stderr, b"");
    let fingerprint = first_fingerprint(utf8(&read.stdout));

    let same = run(dir.path(), &["read", name, fingerprint]);
    assert_run(&same, 0, &expected_output("check-short-same"));

    std::fs::write(path, "# Part\n\nalpha changed\n").unwrap();
    let changed = run(dir.path(), &["read", name, fingerprint]);
    assert_run(&changed, 0, &expected_output("check-short-changed"));
}

#[test]
fn single_line_edit_matches_library_echo_and_file_bytes() {
    let name = "single-line-edit.md";
    let (dir, path) = temp_copy(&core_fixture(name), name);
    let output = run(
        dir.path(),
        &["edit", name, "--old", "swap me", "--new", "swapped"],
    );
    assert_run(&output, 0, &expected_output("edit-single-line"));
    assert_edited_file(&path, "edit-single-line.md");
}

#[test]
fn stale_edit_matches_library_error_and_preserves_file_bytes() {
    let name = "stale-text.md";
    let (dir, path) = temp_copy(&core_fixture(name), name);
    std::fs::write(&path, "# Intro\n\nrevised paragraph\n").unwrap();
    let output = run(
        dir.path(),
        &["edit", name, "--old", "original paragraph", "--new", "X"],
    );
    assert_run(&output, 1, &expected_output("edit-stale"));
    assert_edited_file(&path, "edit-stale.md");
}

fn assert_fixture(name: &str, args: &[&str], code: i32, snapshot: &str) {
    let (dir, _) = temp_copy(&core_fixture(name), name);
    let output = run(dir.path(), args);
    assert_run(&output, code, &expected_output(snapshot));
}

fn assert_run(output: &Output, code: i32, stdout: &str) {
    assert_eq!(output.status.code(), Some(code), "{}", utf8(&output.stderr));
    assert_eq!(output.stderr, b"");
    assert_eq!(output.stdout, stdout.as_bytes());
}

fn run(dir: &Path, args: &[&str]) -> Output {
    let mut command = command(fingerpost_program());
    command.args(args).current_dir(dir);
    output_of(&mut command)
}
