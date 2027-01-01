// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Output limits, `@more`, `-b`, and `-n` on a small fixture.
//! `edit` is not given line numbers.

use std::path::Path;

use fingerpost::{EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{body_lines, first_fingerprint, fixture, strings, temp_copy};
use crate::snapshot::{accept, assert_edited_file};

const FIXTURE_NAME: &str = "render-limit.md";

#[test]
fn limit_cuts_the_output_after_at_least_one_file_line() {
    let full = read_fixture(&["1-99999"], RenderOptions::new());
    let limit = u64::try_from(full.len() / 4).unwrap().max(1);
    let output = read_fixture(&["1-99999"], RenderOptions::new().limit(Some(limit)));
    assert!(
        output.contains("@more"),
        "what does not fit is @more: {output}"
    );
    assert!(
        body_lines(&output).next().is_some(),
        "at least one line of the file is written: {output}"
    );
    assert!(
        body_lines(&output).all(|line| !line.contains("beta only")),
        "lines past the cutoff are not written: {output}"
    );
    accept("render-limit-cut", &output);
}

#[test]
fn limit_that_holds_no_line_still_writes_one() {
    let output = read_fixture(&["1-99999"], RenderOptions::new().limit(Some(1)));
    let body: Vec<&str> = body_lines(&output).collect();
    assert!(
        body.contains(&"# Alpha"),
        "the first line of the file is written even though it is longer than the limit: {body:?}"
    );
    assert!(output.contains("@more"), "the rest is @more: {output}");
    assert!(
        !body.iter().any(|line| line.contains("beta only")),
        "only the line that had to be written is present: {output}"
    );
    accept("render-limit-one-line", &output);
}

#[test]
fn brief_read_is_only_the_file_lines() {
    let output = read_fixture(&["Alpha"], RenderOptions::new().brief(true));
    assert_eq!(
        output,
        "\
# Alpha

alpha one stays

alpha two goes

"
    );
    assert!(!output.contains('@'));
    accept("render-brief", &output);
}

#[test]
fn line_numbers_prefix_file_lines_and_not_records() {
    let output = read_fixture(&["3-5"], RenderOptions::new().line_number(true));
    assert!(
        output.lines().any(|line| line == "@lines 3-5 # Alpha"),
        "{output}"
    );
    assert!(output.contains("3: alpha one stays\n"), "{output}");
    assert!(output.contains("4: \n"), "{output}");
    assert!(output.contains("5: alpha two goes\n"), "{output}");
    assert!(
        output
            .lines()
            .any(|line| { line.starts_with("@lines") && !line.contains("3: ") })
    );
    accept("render-numbered", &output);
}

#[test]
fn brief_find_writes_the_pattern_and_the_hit_lines() {
    let output = find_fixture(&["alpha"], RenderOptions::new().brief(true));
    assert_eq!(
        output,
        "\
@pattern hits=2 alpha match=inline
alpha one stays
alpha two goes
"
    );
    accept("render-find-brief", &output);
}

/// With `-n`, each line a find writes is after its number.
#[test]
fn brief_find_with_line_numbers_prefixes_hit_lines() {
    let output = find_fixture(
        &["alpha"],
        RenderOptions::new().brief(true).line_number(true),
    );
    assert_eq!(
        output,
        "\
@pattern hits=2 alpha match=inline
3: alpha one stays
5: alpha two goes
"
    );
    accept("render-find-numbered", &output);
}

#[test]
fn brief_check_omits_section_text() {
    let fingerprint = section_fingerprint();
    let (_dir, path) = changed_copy();
    let output = check_at(&path, &fingerprint, RenderOptions::new().brief(true));
    assert!(output.contains("state=changed"), "{output}");
    assert!(
        !output.contains("@text"),
        "brief check writes no file lines: {output}"
    );
    assert!(
        body_lines(&output).next().is_none(),
        "brief check writes no file lines: {output}"
    );
    accept("render-check-brief", &output);
}

#[test]
fn numbered_check_prefixes_changed_and_neighboring_lines() {
    let fingerprint = section_fingerprint();
    let (_dir, path) = changed_copy();
    let output = check_at(&path, &fingerprint, RenderOptions::new().line_number(true));
    assert!(output.contains("1: # Alpha\n"), "{output}");
    assert!(output.contains("3: alpha one changed\n"), "{output}");
    assert!(
        output
            .lines()
            .filter(|line| line.trim_start().starts_with('@'))
            .all(|line| !line.trim_start()[1..].starts_with(|c: char| c.is_ascii_digit())),
        "records are not numbered: {output}"
    );
    assert!(body_lines(&output).all(|line| {
        line.split_once(':').is_some_and(|(number, _)| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
    }));
    accept("render-check-numbered", &output);
}

#[test]
fn edit_echo_omits_line_number_prefixes() {
    let (_dir, path) = temp_copy(&fixture(FIXTURE_NAME), FIXTURE_NAME);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(&path).unwrap();
    let result = doc
        .edit(
            &EditOptions::new().edit(None, "alpha one stays", "alpha uno"),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(!result.has_failures());
    let output = result.to_string();
    assert!(
        body_lines(&output).all(|line| !line.starts_with(|c: char| c.is_ascii_digit())),
        "edit does not write N: prefixes: {output}"
    );
    assert!(output.contains("alpha uno"), "{output}");
    assert_edited_file(&path, "render-edit.md");
    accept("render-edit", &output);
}

fn read_fixture(targets: &[&str], render: RenderOptions) -> String {
    let targets = strings(targets);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(fixture(FIXTURE_NAME)).unwrap();
    let options = ReadOptions::new().targets(&targets);
    let result = doc.read(&options, render).unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}

fn find_fixture(patterns: &[&str], render: RenderOptions) -> String {
    let patterns = strings(patterns);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(fixture(FIXTURE_NAME)).unwrap();
    let result = doc.find(&FindOptions::new(&patterns), render).unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}

fn section_fingerprint() -> String {
    let output = read_fixture(&["Alpha"], RenderOptions::new());
    first_fingerprint(&output).to_owned()
}

fn changed_copy() -> (tempfile::TempDir, std::path::PathBuf) {
    let (dir, path) = temp_copy(&fixture(FIXTURE_NAME), FIXTURE_NAME);
    let text = std::fs::read_to_string(&path)
        .unwrap()
        .replace("alpha one stays", "alpha one changed");
    std::fs::write(&path, text).unwrap();
    (dir, path)
}

fn check_at(path: &Path, fingerprint: &str, render: RenderOptions) -> String {
    let fingerprints = strings(&[fingerprint]);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let result = doc
        .read(&ReadOptions::new().targets(&fingerprints), render)
        .unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}
