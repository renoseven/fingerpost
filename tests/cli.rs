// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Command-line process tests: exit codes, stdout, and stderr.
//!
//! A child is started with every `FINGERPOST_` variable removed. The test process does not
//! change its own environment or current directory.

use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use crate::library_fixture::{first_fingerprint, handbook};
use crate::process_fixture::{
    assert_unexpected_argument, command, core_fixture, fingerpost_program, open_fixture, output_of,
    stderr_reader, utf8, wait_child,
};
use crate::snapshot::expected_output;

#[test]
fn numbered_find_prints_hits_and_surrounding_code() {
    let readme = handbook();
    let output = run(["find", "-n", path_str(readme), "pipefail"]);
    assert_success(&output, &expected_output("find-pipefail"));
}

#[test]
fn find_with_whole_appends_matching_sections_and_rejects_brief() {
    let readme = handbook();
    let path = path_str(readme);
    let plain = run(["find", path, "涵盖范围"]);
    let read = run(["read", path, "前言"]);
    let with = run(["find", "--whole", path, "涵盖范围"]);
    assert_success(
        &with,
        &format!("{}{}", utf8(&plain.stdout), utf8(&read.stdout)),
    );
    assert_success(
        &run(["find", path, "涵盖范围", "--whole"]),
        utf8(&with.stdout),
    );
    let numbered = run(["find", "-n", path, "涵盖范围"]);
    assert_success(
        &run(["find", "-n", "--whole", path, "涵盖范围"]),
        &format!("{}{}", utf8(&numbered.stdout), utf8(&read.stdout)),
    );
    let brief = run(["find", "--whole", "-b", path, "涵盖范围"]);
    assert_eq!(brief.status.code(), Some(2));
    assert_eq!(utf8(&brief.stdout), "");
    assert!(
        utf8(&brief.stderr)
            .starts_with("error: the argument '--whole' cannot be used with '--brief'\n"),
        "{}",
        utf8(&brief.stderr)
    );
}

#[test]
fn find_numbers_hits_only_when_line_numbers_are_requested() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "first\nsecond\n").unwrap();
    assert_success(
        &run_in(dir.path(), ["find", "-b", "note.txt", "second"]),
        "@pattern hits=1 second match=inline\nsecond\n",
    );
    for output in [
        run_in(dir.path(), ["find", "-bn", "note.txt", "second"]),
        run_in(
            dir.path(),
            ["find", "-b", "--line-number", "note.txt", "second"],
        ),
    ] {
        assert_success(&output, "@pattern hits=1 second match=inline\n2: second\n");
    }
    assert_success(
        &run_in(dir.path(), ["find", "note.txt", "second"]),
        "@pattern hits=1 second match=inline\nfirst\nsecond\n",
    );
}

#[test]
fn find_skipped_case_probe_is_only_a_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("case.txt"), "Needle\n").unwrap();
    let expected = "@error pattern hits=0 needle not found\n";
    assert_business_failure(
        &run_in(dir.path(), ["find", "-w", "case.txt", "needle"]),
        expected,
    );
    let verbose = run_in(dir.path(), ["-vv", "find", "-w", "case.txt", "needle"]);
    assert_eq!(verbose.status.code(), Some(1));
    assert_eq!(utf8(&verbose.stdout), expected);
    assert!(utf8(&verbose.stderr).contains("case hint skipped"));
}

/// Repeat the command on identical bytes, including for a successful edit.
#[track_caller]
fn compare_verbose(input: &str, args: &[&str], status: i32, after: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let [quiet, verbose] = [false, true].map(|verbose| {
        std::fs::write(&path, input).unwrap();
        let mut cmd = base();
        if verbose {
            cmd.arg("-v");
        }
        let output = output_of(cmd.current_dir(dir.path()).args(args));
        assert_eq!(output.status.code(), Some(status), "{args:?}: {output:?}");
        assert_eq!(std::fs::read(&path).unwrap(), after.as_bytes(), "{args:?}");
        output
    });
    assert_eq!(quiet.stderr, b"", "{args:?}");
    assert_eq!(verbose.stdout, quiet.stdout, "{args:?}");
    verbose
}

#[test]
fn verbose_find_counts_only_the_extra_lines_that_fit() {
    let input = "# A\nbefore\nred\nblue\nafter\n# B\nred blue\n";
    for (limit, added) in [("0", 2), ("1", 0)] {
        let args = ["find", "note.md", "red blue", "red", "--limit", limit];
        let output = compare_verbose(input, &args, 0, input);
        let stderr = utf8(&output.stderr);
        assert!(stderr.contains("match=inline"), "{stderr}");
        assert!(stderr.contains("match=wrapped"), "{stderr}");
        assert!(stderr.contains(&format!("added_lines={added}")), "{stderr}");
    }
    let read = compare_verbose(input, &["read", "note.md", "A"], 0, input);
    assert!(utf8(&read.stdout).contains(" fp="));
}

#[test]
fn verbose_edit_reports_the_match_level_and_whitespace_refusal() {
    let input = "# A\nred  blue\n";
    for (old, level, status) in [
        ("red  blue", "Exact", 0),
        ("red blue", "Loose", 1),
        ("2: red  blue", "Unprefixed", 0),
        ("2- red blue", "UnprefixedLoose", 1),
    ] {
        let args = ["edit", "note.md", "--old", old, "--new", "green"];
        let after = if status == 0 { "# A\ngreen\n" } else { input };
        let output = compare_verbose(input, &args, status, after);
        let stderr = utf8(&output.stderr);
        assert!(stderr.contains(&format!("match_level={level}")), "{stderr}");
        assert_eq!(stderr.contains("whitespace"), status == 1, "{stderr}");
        assert_eq!(
            utf8(&output.stdout).contains("kind=whitespace"),
            status == 1
        );
    }
}

#[test]
fn verbose_find_and_edit_report_rejected_heading_scopes() {
    let input = "# A\nred\n# A\nblue\n";
    for (heading, candidates) in [("Absent", 0), ("A", 2)] {
        let find = ["find", "note.md", "--section", heading, "red"];
        let edit = [
            "edit",
            "note.md",
            "--section",
            heading,
            "--old",
            "red",
            "--new",
            "green",
        ];
        for args in [find.as_slice(), edit.as_slice()] {
            let output = compare_verbose(input, args, 1, input);
            let stderr = utf8(&output.stderr);
            assert!(stderr.contains("heading scope rejected"), "{stderr}");
            assert!(
                stderr.contains(&format!("candidates={candidates}")),
                "{stderr}"
            );
            assert!(utf8(&output.stdout).starts_with("@error section "));
        }
    }
}

#[test]
fn more_without_a_business_failure_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("note.txt"), "first\nsecond\n").unwrap();
    let output = run_in(dir.path(), ["read", "--limit", "1", "note.txt", "1-2"]);
    assert_success(&output, "@lines 1-2\n@text 1\nfirst\n@more text 2\n");
}

#[test]
fn find_pattern_cutoff_controls_exit_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("words.txt");
    std::fs::write(&path, b"a\nb\n").unwrap();
    let cut = "@pattern hits=1 a match=inline\n1: a\n@more pattern 2 hits=1 b match=inline\n";
    let whole = "@pattern hits=1 a match=inline\n@pattern hits=1 b match=inline\n1: a\n2: b\n";
    for limit in [0, 65, 66, 67, 68, 69, 70, 71, 72, 73] {
        let expected = if (65..=71).contains(&limit) {
            cut
        } else {
            whole
        };
        let bytes = limit.to_string();
        let args = ["find", "-n", path_str(&path), "a", "b", "--limit", &bytes];
        assert_success(&run(args), expected);
        assert_success(&output_of(base().args(args).arg("--brief")), expected);
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"a\nb\n");
}

#[test]
fn help_and_version_go_to_stdout() {
    let help = run(["-h"]);
    assert_eq!(help.status.code(), Some(0), "{}", utf8(&help.stderr));
    assert_eq!(utf8(&help.stderr), "");
    let help_text = utf8(&help.stdout);
    assert!(help_text.contains("Usage"), "{help_text}");
    assert!(help_text.contains("fingerpost"), "{help_text}");
    assert!(help_text.contains("edit"), "{help_text}");

    for command in ["find", "read", "edit"] {
        let help = run([command, "--help"]);
        assert!(help.status.success(), "{}", utf8(&help.stderr));
        let text = utf8(&help.stdout);
        assert!(
            text.contains("Leading # marks prefer that level; 'A > B' selects B under A"),
            "{text}"
        );
        assert!(text.contains("Limit in bytes on one output"), "{text}");
    }

    let version = run(["-V"]);
    assert_eq!(version.status.code(), Some(0));
    assert_eq!(utf8(&version.stderr), "");
    assert_eq!(
        utf8(&version.stdout),
        format!("fingerpost {}\n", env!("FINGERPOST_VERSION"))
    );
}

#[test]
fn closed_stdout_exits_zero_with_empty_stderr() {
    let fixture = core_fixture("no-headings.txt");
    let mut child = command(fingerpost_program())
        .arg("read")
        .arg(&fixture)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let stderr = stderr_reader(&mut child);
    let status = wait_child(&mut child, Duration::from_secs(15));
    let stderr = stderr.join().unwrap();
    assert_eq!(status.code(), Some(0), "{}", utf8(&stderr));
    assert_eq!(utf8(&stderr), "");
}

/// The error of standard output full from the first byte, under `conclusion`.
#[cfg(target_os = "linux")]
fn disk_full(conclusion: &str) -> String {
    let cause = std::io::Error::from_raw_os_error(28);
    format!("error: {conclusion}\n\nCaused by:\n    {cause}\n")
}

/// `/dev/full` takes no byte. Only the edit that was written says that the file was edited:
/// whoever reads the error must not make that edit again.
#[cfg(target_os = "linux")]
#[test]
fn full_standard_output_exits_two_and_says_whether_the_file_was_edited() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let incomplete = disk_full("output may be incomplete");
    let edited = disk_full("file './note.md' was edited, but output may be incomplete");
    for (args, stderr, after) in [
        (
            &["edit", "./note.md", "--old", "old", "--new", "new"][..],
            &edited,
            "new\n",
        ),
        (
            &["edit", "./note.md", "--old", "none", "--new", "new"],
            &incomplete,
            "old\n",
        ),
        (&["read", "note.md", "1"], &incomplete, "old\n"),
        (&["find", "note.md", "old"], &incomplete, "old\n"),
        (&["--help"], &incomplete, "old\n"),
        (&["--version"], &incomplete, "old\n"),
    ] {
        std::fs::write(&path, "old\n").unwrap();
        let full = std::fs::File::options()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let output = base()
            .current_dir(dir.path())
            .args(args)
            .stdout(full)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(utf8(&output.stderr), stderr, "{args:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), after, "{args:?}");
    }
}

/// A reader that closed the pipe wants no more: the edit is made, and nothing is reported.
#[test]
fn edit_whose_output_nobody_reads_is_made_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "old\n").unwrap();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = base()
        .args(["edit", path_str(&path), "--old", "old", "--new", "new"])
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stderr), "");
    assert_eq!(std::fs::read(&path).unwrap(), b"new\n");
}

/// A section deleted is not found, though a heading like its own is left under another
/// parent: the error names its old lines, exit 1, and that other section is not written.
#[test]
fn check_reports_deleted_section_missing_despite_match_under_another_parent() {
    let dir = tempfile::tempdir().unwrap();
    let releases =
        "# 1.2.0\n## Fixed\nALPHA\n# 1.1.0\n## Fixed\nBETA\n# 1.0.0\n## Fixed\nGAMMA_ONLY\n";
    std::fs::write(dir.path().join("releases.md"), releases).unwrap();
    let read = run_in(dir.path(), ["read", "releases.md", "1.1.0 > Fixed"]);
    assert_eq!(read.status.code(), Some(0), "{}", utf8(&read.stderr));
    let fingerprint = first_fingerprint(utf8(&read.stdout));

    for edited in [
        releases.replace("# 1.1.0\n## Fixed\nBETA\n", ""),
        releases.replace(
            "# 1.1.0\n## Fixed\nBETA",
            "# 1.1.1\n## Repaired\nBETA edited",
        ),
    ] {
        std::fs::write(dir.path().join("releases.md"), &edited).unwrap();
        let check = run_in(dir.path(), ["read", "releases.md", fingerprint]);
        assert_eq!(check.status.code(), Some(1), "{}", utf8(&check.stderr));
        assert_eq!(check.stderr, b"");
        let stdout = utf8(&check.stdout);
        assert!(
            stdout.starts_with("@error section 5-6 not found\n"),
            "{stdout}"
        );
        assert!(!stdout.contains("GAMMA_ONLY"), "{stdout}");
    }
}

/// A missing file argument produces clap's usage error on stderr, no stdout, and exit code 2.
#[test]
fn read_without_a_file_is_a_usage_error() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), ["read"]);
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(output.stdout, b"");
    let stderr = utf8(&output.stderr);
    assert!(
        stderr.contains("<FILE>"),
        "the error should identify the missing file argument:\n{stderr}"
    );
    assert!(
        stderr.contains("required arguments were not provided"),
        "expected clap's missing-argument diagnostic:\n{stderr}"
    );
}

#[test]
fn outline_excludes_headings_in_comments_html_blocks_and_quotes() {
    let dir = tempfile::tempdir().unwrap();
    // The first `---` is never closed, so it is no front matter and `# Notes` is a heading;
    // the comment, the HTML block and the underline under the quote hold none.
    let text = "---\n# Notes\n\n<!--\n## draft\n-->\n\n## Real\n\n<details>\n## summary\n\n> quote\n===\n\n## Tail\n";
    std::fs::write(dir.path().join("rules.md"), text).unwrap();
    let output = run_in(dir.path(), ["read", "--depth", "3", "rules.md"]);
    assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
    assert_eq!(output.stderr, b"");
    let stdout = utf8(&output.stdout);
    let sections: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("@section "))
        .map(|line| {
            line.split_once(" bytes=")
                .unwrap()
                .1
                .split_once(' ')
                .unwrap()
                .1
        })
        .collect();
    assert_eq!(sections, ["# Notes", "## Real", "## Tail"], "{stdout}");
}

#[test]
fn read_outline_leaves_closed_front_matter_out_of_the_headings() {
    let dir = tempfile::tempdir().unwrap();
    let text = "---\ntitle: x\n# not a heading\n---\n# Notes\n";
    std::fs::write(dir.path().join("closed.md"), text).unwrap();
    let output = run_in(dir.path(), ["read", "closed.md"]);
    assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
    let stdout = utf8(&output.stdout);
    assert!(stdout.contains("@section 5 bytes=8 # Notes"), "{stdout}");
    assert!(!stdout.contains("not a heading"), "{stdout}");
}

#[test]
fn missing_heading_returns_the_outline() {
    let readme = handbook();
    let output = run(["read", path_str(readme), "日常用法"]);
    assert_business_failure(&output, &expected_output("read-missing-heading"));
}

#[test]
fn find_with_no_hits_reports_each_missing_pattern_and_exits_one() {
    let readme = handbook();
    let output = run(["find", path_str(readme), "日常用法", "Bahs"]);
    assert_business_failure(&output, &expected_output("find-missing"));
}

#[test]
fn edit_with_missing_text_suggests_nearby_lines_and_exits_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("handbook.md");
    std::fs::copy(handbook(), &path).unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--old",
        "- 学会用 `man` 命令查阅文档。",
        "--new",
        "- 学会用 `man` 读文档。",
    ]);
    assert_business_failure(&output, &expected_output("edit-not-found"));
}

#[test]
fn loose_edit_counts_both_sides_of_the_old_whitespace_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spaces.txt");
    for count in [68, 69] {
        let original = format!("a\tb\na{}b\n", " ".repeat(count));
        std::fs::write(&path, &original).unwrap();
        let output = run(["edit", path_str(&path), "--old", "a b", "--new", "X"]);
        let site = format!("@lines 1-2\n@text\n{original}");
        assert_business_failure(&output, &format!("@error old 1-2 not unique\n{site}{site}"));
        assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
    }
}

#[test]
fn loose_edit_of_one_long_match_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("spaces.txt");
    let original = format!("a{}b\n", " ".repeat(69));
    std::fs::write(&path, &original).unwrap();
    let output = run(["edit", path_str(&path), "--old", "a b", "--new", "X"]);
    assert_business_failure(
        &output,
        &format!("@error old 1 kind=whitespace not found\n@lines 1\n@text\n{original}"),
    );
    assert_eq!(std::fs::read(&path).unwrap(), original.as_bytes());
}

#[test]
fn loose_edit_requires_a_line_break_before_more_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("line.txt");
    let delete = || run(["edit", path_str(&path), "--old", "foo\n", "--new", ""]);
    std::fs::write(&path, "foobar\n").unwrap();
    assert_business_failure(&delete(), "@error old not found\n@lines 1\n@text\nfoobar\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"foobar\n");
    std::fs::write(&path, "foo\n").unwrap();
    assert_success(&delete(), "@removed 1 shift=-1\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"");
}

#[test]
fn missing_file_exits_two() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), ["read", "missing.md"]);
    assert_call_error(&output, &cannot_open("missing.md"));
}

#[test]
fn empty_path_is_a_usage_error() {
    let output = run(["read", ""]);
    assert_call_error(
        &output,
        "error: a value is required for '<FILE>' but none was supplied\n\nFor more information, try '--help'.\n",
    );
}

#[test]
fn directory_is_not_a_regular_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = run(["read", path_str(dir.path())]);
    assert_call_error(
        &output,
        &format!(
            "error: path '{}' is not a regular file\n",
            slash_path(dir.path())
        ),
    );
}

#[test]
fn known_binary_is_rejected() {
    let path = core_fixture("binary.pdf");
    let output = run(["read", path_str(&path)]);
    assert_call_error(
        &output,
        &format!(
            "error: file '{}' is binary (PDF); convert it to text first\n",
            slash_path(&path)
        ),
    );
}

/// A file with more than 16,777,215 lines produces a call error, not an output record.
#[test]
fn read_rejects_files_exceeding_the_24_bit_line_limit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("lines.txt");
    std::fs::write(&path, vec![b'\n'; 1 << 24]).unwrap();
    let output = run(["read", path_str(&path)]);
    assert_call_error(
        &output,
        &format!(
            "error: file '{}' has more than 16777215 lines\n",
            slash_path(&path)
        ),
    );
}

#[test]
fn find_reports_invalid_regex_after_opening_the_file() {
    let path = core_fixture("no-headings.txt");
    let _doc = open_fixture(&path);
    let output = run(["find", path_str(&path), "-r", "a("]);
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stdout), "");
    let stderr = utf8(&output.stderr);
    assert_eq!(
        stderr,
        "error: invalid regex pattern 'a('\n\nCaused by:\n    regex parse error:\n        a(\n         ^\n    error: unclosed group\n",
        "{stderr}"
    );
}

#[test]
fn fingerprint_switch_is_a_usage_error_on_read_and_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("no-headings.txt");
    std::fs::copy(core_fixture("no-headings.txt"), &path).unwrap();
    let before = std::fs::read(&path).unwrap();
    for switch in ["-f", "--fingerprint"] {
        let read = run(["read", path_str(&path), "1", switch, "alpha"]);
        assert_unexpected_argument(&read, switch);
        let replace = run([
            "edit",
            path_str(&path),
            "--old",
            "1",
            "--new",
            "rewritten",
            switch,
            "alpha",
        ]);
        assert_unexpected_argument(&replace, switch);
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn find_without_patterns_reports_missing_pattern_after_opening_the_file() {
    let path = core_fixture("no-headings.txt");
    let _doc = open_fixture(&path);
    let output = run(["find", path_str(&path)]);
    assert_call_error(&output, "error: no pattern provided\n");
}

#[test]
fn find_reports_missing_file_before_missing_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), ["find", "missing.md"]);
    assert_call_error(&output, &cannot_open("missing.md"));
}

#[test]
fn edit_usage_error_comes_before_the_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(
        dir.path(),
        ["edit", "--encoding", "nope", "missing.md", "--old", "a"],
    );
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert!(
        utf8(&output.stderr).starts_with("error: edit: an edit needs --old and --new"),
        "{}",
        utf8(&output.stderr)
    );
}

#[test]
fn edit_heading_usage_error_comes_before_the_encoding() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(
        dir.path(),
        [
            "edit",
            "--encoding",
            "nope",
            "missing.md",
            "--old",
            "a",
            "--new",
            "b",
            "--old",
            "c",
            "--new",
            "d",
            "--section",
            "H",
        ],
    );
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert!(
        utf8(&output.stderr).starts_with("error: edit:"),
        "{}",
        utf8(&output.stderr)
    );
}

#[test]
fn heading_after_the_first_edit_is_a_usage_error_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.md");
    std::fs::write(&path, "# A\ntarget\n# B\nonly_b\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--old",
        "only_b",
        "--new",
        "B1",
        "--section",
        "B",
        "--old",
        "target",
        "--new",
        "WRONG_WRITE",
    ]);
    assert_call_error(
        &output,
        "error: edit: the Nth --section belongs before the Nth --old\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn scoped_edit_all_reports_replaced_lines_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("handbook.md");
    std::fs::copy(handbook(), &path).unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--section",
        "日常使用",
        "--all",
        "--old",
        "Bash",
        "--new",
        "bash",
    ]);
    assert_success(
        &output,
        "@replaced 75,77,123,131,133,145,147,191 count=10 remaining=0 shift=0\n",
    );
    let original = std::fs::read_to_string(handbook()).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        written.matches("Bash").count(),
        original.matches("Bash").count() - 10
    );
    assert_success(
        &run(["read", path_str(&path), "75"]),
        &format!(
            "@lines 75 ## 日常使用\n@text\n{}\n",
            original.lines().nth(74).unwrap().replace("Bash", "bash")
        ),
    );
}

#[test]
fn passage_edit_needs_its_heading_fp_and_writes_only_while_the_section_is_as_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let file = path_str(&path);
    let text =
        "# Guide\nintro\n## Steps\nfirst step\n- a\n- b\nend of steps\n## After\nend of steps\n";
    std::fs::write(&path, text).unwrap();
    let fingerprint = |output: &Output| {
        let stdout = utf8(&output.stdout);
        let words = stdout.split_once(" fp=").unwrap().1;
        format!("fp={}", words.split_whitespace().next().unwrap())
    };
    let taken = fingerprint(&run(["read", file, "Steps"]));
    std::fs::write(&path, text.replace("- b", "- B")).unwrap();
    let passage = |heading: &str| {
        run([
            "edit",
            file,
            "--section",
            heading,
            "--end",
            "end of steps",
            "--old",
            "first step",
            "--new",
            "one step",
        ])
    };
    let stale = passage(&taken);
    let current = fingerprint(&stale);
    assert_business_failure(
        &stale,
        &format!(
            "@error section changed since its fingerprint; if the edit still fits, retry with the new fp in section\n\
             @section 3-7 {current} state=changed\n@text\n## Steps\nfirst step\n- a\n- B\nend of steps\n"
        ),
    );
    assert_business_failure(
        &passage("Steps"),
        &format!(
            "@error end 4-7 not valid: section is not an fp; nothing written; \
             to replace the lines below, retry with the fp below in section\n\
             @section 3-7 {current} ## Steps\n@lines 4-7 ## Steps\n@text\nfirst step\n- a\n- B\nend of steps\n"
        ),
    );
    let edited = passage(&current);
    let after = fingerprint(&run(["read", file, "Steps"]));
    assert_success(
        &edited,
        &format!(
            "@edited 4 shift=-3 ## Steps\n@saved\n@text\n3- ## Steps\none step\n5- ## After\n\
             @section 3-4 {after} ## Steps\n"
        ),
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Guide\nintro\n## Steps\none step\n## After\nend of steps\n"
    );
}

#[test]
fn edit_all_distinguishes_invalid_line_breaks_from_missing_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("words.txt");
    let file = path_str(&path);
    std::fs::write(&path, b"alpha beta\nalpha\n").unwrap();
    assert_call_error(
        &run(["edit", file, "--all", "--old", "alpha\nbeta", "--new", "X"]),
        "error: old text cannot contain line breaks when replacing all\n",
    );
    assert_call_error(
        &run(["edit", file, "--all", "--old", "alpha", "--new", "X\n"]),
        "error: new text cannot contain line breaks when replacing all\n",
    );
    assert_call_error(
        &run([
            "edit", file, "--old", "alpha", "--new", "A", "--old", "beta", "--new", "B", "--all",
        ]),
        "error: edit: --all belongs before --old\n",
    );
    assert_business_failure(
        &run(["edit", file, "--all", "--old", "alpha  beta", "--new", "X"]),
        "@error old not found\n@lines 1-2\n@text\nalpha beta\nalpha\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"alpha beta\nalpha\n");
    assert_success(
        &run(["edit", file, "--old", "alpha", "--new", "A", "--all"]),
        "@replaced 1-2 count=2 remaining=0 shift=0\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"A beta\nA\n");
}

#[test]
fn adjacent_edits_commit_together_or_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("words.txt");
    let file = path_str(&path);
    std::fs::write(&path, b"alpha\nbeta\n").unwrap();
    let edit = |second| {
        run([
            "edit", file, "--old", "alpha", "--new", "ALPHA", "--old", second, "--new", "BETA",
        ])
    };
    let miss = edit("betx");
    assert_business_failure(
        &miss,
        "@write applied=0 of=2\n@error old edit=2 not found\n@lines 1-2\n@text\nalpha\nbeta\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"alpha\nbeta\n");

    let applied = edit("beta");
    assert_eq!(applied.status.code(), Some(0), "{}", utf8(&applied.stderr));
    assert_eq!(utf8(&applied.stderr), "");
    assert_eq!(std::fs::read(&path).unwrap(), b"ALPHA\nBETA\n");
    assert_success(
        &run(["read", file, "1-2"]),
        "@lines 1-2\n@text\nALPHA\nBETA\n",
    );
}

#[test]
fn two_edits_write_the_echoed_lines_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("words.txt");
    for (before, first, after, echo) in [
        (
            "alpha beta\n",
            "alpha",
            "ALPHA BETA\n",
            "@edited 1 edit=1,2 shift=0\n@saved\n@text\nALPHA BETA\n",
        ),
        (
            "alpha\nbeta\n",
            "alpha\n",
            "ALPHABETA\n",
            "@edited 1 edit=1,2 shift=-1\n@saved\n@text\nALPHABETA\n",
        ),
        (
            "alpha\n\nbeta\n",
            "alpha",
            "ALPHA\n\nBETA\n",
            "@edited 1 edit=1 shift=0\n@saved\n@text\nALPHA\n@edited 3 edit=2 shift=0\n@saved\n@text\nBETA\n",
        ),
    ] {
        std::fs::write(&path, before).unwrap();
        let output = run([
            "edit",
            path_str(&path),
            "--old",
            first,
            "--new",
            "ALPHA",
            "--old",
            "beta",
            "--new",
            "BETA",
        ]);
        assert_success(&output, echo);
        assert_eq!(std::fs::read(&path).unwrap(), after.as_bytes());
        let range = if after.lines().count() == 1 {
            "1"
        } else {
            "1-3"
        };
        assert_success(
            &run(["read", path_str(&path), range]),
            &format!("@lines {range}\n@text\n{after}"),
        );
    }
}

#[test]
fn scoped_miss_suggests_only_alpha_with_its_previous_line() {
    // Line 2 wins inside A; its previous line, the heading of A, joins it.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sections.md");
    let original = b"# A\nalpha\n# B\n";
    std::fs::write(&path, original).unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--section",
        "A",
        "--old",
        "alpha\n# C",
        "--new",
        "X",
    ]);
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_success(
        &run(["read", path_str(&path), "1-3"]),
        "@lines 1-3 # A\n@text\n# A\nalpha\n# B\n",
    );
    assert_business_failure(
        &output,
        "@error old not found in A\n@lines 1-2\n@text\n# A\nalpha\n",
    );
}

#[test]
fn unscoped_similarity_and_exact_hits_elsewhere_keep_their_locations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sections.md");
    let original = b"# A\nalpha\n# B\n";
    std::fs::write(&path, original).unwrap();
    let file = path_str(&path);
    assert_business_failure(
        &run(["edit", file, "--old", "alpha\n# C", "--new", "X"]),
        "@error old not found\n@lines 1-3\n@text\n# A\nalpha\n# B\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    assert_business_failure(
        &run(["edit", file, "--section", "A", "--old", "# B", "--new", "X"]),
        "@error old not found in A\n@lines 2-3 # B\n@text\nalpha\n# B\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
}

#[test]
fn heading_of_two_sections_is_not_unique_and_seeks_no_similar_lines() {
    // Two sections A, with B between them. Unscoped, lines 2-5 win; A lands on two
    // sections, so no line is sought in either.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sections.md");
    let original = b"# A\nalpha beta gamma delta\n# B\n# A\nx\n";
    std::fs::write(&path, original).unwrap();
    let file = path_str(&path);
    let old = "alpha beta gamma delta\n# Q\nx";
    assert_business_failure(
        &run(["edit", file, "--old", old, "--new", "X"]),
        "@error old not found\n@lines 1-5 path=ambiguous # A\n@text\n# A\nalpha beta gamma delta\n# B\n# A\nx\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let not_unique = "@error section A not unique\n\
         @section 1-2 bytes=27 path=ambiguous # A\n\
         @section 4-5 bytes=6 path=ambiguous # A\n";
    for (heading, old, stdout) in [
        ("A", old, not_unique),
        ("B", old, "@error old not found in B\n"),
        ("A", "# B\n# A", not_unique),
    ] {
        let output = run([
            "edit",
            file,
            "--section",
            heading,
            "--old",
            old,
            "--new",
            "X",
        ]);
        assert_business_failure(&output, stdout);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }
}

#[test]
fn ambiguous_path_written_with_an_escape_edits_nothing() {
    use crate::spec_read::{ESCAPED_ITEM_NOT_UNIQUE, ESCAPED_PARENTS};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("escaped.md");
    std::fs::write(&path, ESCAPED_PARENTS).unwrap();
    let file = path_str(&path);
    let read = run(["read", file, "Item"]);
    assert_eq!(read.status.code(), Some(0), "{}", utf8(&read.stderr));
    let label = utf8(&read.stdout)
        .lines()
        .next()
        .and_then(|line| line.split_once(" path=ambiguous "))
        .map(|(_, label)| label.to_owned())
        .unwrap();
    assert_eq!(label, "## Item");
    let edit = run([
        "edit",
        file,
        "--section",
        &label,
        "--old",
        "same",
        "--new",
        "NEW",
    ]);
    assert_business_failure(&edit, ESCAPED_ITEM_NOT_UNIQUE);
    assert_eq!(std::fs::read(&path).unwrap(), ESCAPED_PARENTS.as_bytes());
}

#[test]
fn written_label_never_edits_another_section() {
    use crate::spec_read::{ESCAPED_SIBLINGS, SEPARATOR_IN_A_HEADING, SEPARATOR_PATH_NOT_UNIQUE};

    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.md");
    std::fs::write(&book, SEPARATOR_IN_A_HEADING).unwrap();
    let file = path_str(&book);
    let read = run(["read", file, "3"]);
    assert_eq!(read.status.code(), Some(0), "{}", utf8(&read.stderr));
    assert_eq!(
        utf8(&read.stdout),
        "@lines 3 path=ambiguous ## A > B\n@text\nsame\n"
    );
    let edit = run([
        "edit",
        file,
        "--section",
        "## A > B",
        "--old",
        "same",
        "--new",
        "NEW",
    ]);
    assert_business_failure(&edit, SEPARATOR_PATH_NOT_UNIQUE);
    assert_eq!(
        std::fs::read(&book).unwrap(),
        SEPARATOR_IN_A_HEADING.as_bytes()
    );

    let chapter = dir.path().join("chapter.md");
    std::fs::write(&chapter, ESCAPED_SIBLINGS).unwrap();
    let read = run(["read", path_str(&chapter), "3"]);
    assert_eq!(read.status.code(), Some(0), "{}", utf8(&read.stderr));
    assert_eq!(utf8(&read.stdout), "@lines 3 path=ambiguous\n@text\nsame\n");
    assert_eq!(
        std::fs::read(&chapter).unwrap(),
        ESCAPED_SIBLINGS.as_bytes()
    );
}

#[test]
fn every_outline_label_edits_its_own_section() {
    use crate::spec_read::{OUTLINE_HIDES_ANOTHER, OUTLINE_HIDES_ANOTHER_DEPTH_TWO};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hidden.md");
    std::fs::write(&path, OUTLINE_HIDES_ANOTHER).unwrap();
    let file = path_str(&path);
    let outline = run(["read", file, "--depth", "2"]);
    assert_eq!(outline.status.code(), Some(0), "{}", utf8(&outline.stderr));
    let outline = utf8(&outline.stdout).to_owned();
    assert_eq!(
        outline,
        format!("@file 1-5 bytes=38 hidden.md\n{OUTLINE_HIDES_ANOTHER_DEPTH_TWO}")
    );
    for (label, edited) in [
        (
            "# Elsewhere",
            "# V\u{1b}1\nsame\n# Elsewhere\n## V\\0331\nNEW\n",
        ),
        (
            "## V\\0331",
            "# V\u{1b}1\nsame\n# Elsewhere\n## V\\0331\nNEW\n",
        ),
    ] {
        assert!(outline.contains(&format!(" {label}\n")), "{label}");
        let edit = run([
            "edit",
            file,
            "--section",
            label,
            "--old",
            "same",
            "--new",
            "NEW",
        ]);
        assert_eq!(edit.status.code(), Some(0), "{}", utf8(&edit.stderr));
        assert_eq!(std::fs::read(&path).unwrap(), edited.as_bytes(), "{label}");
        std::fs::write(&path, OUTLINE_HIDES_ANOTHER).unwrap();
    }
}

#[test]
fn heading_before_each_old_limits_that_edit() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("two.md");
    std::fs::write(&path, "# A\nsame\n# B\nsame\n").unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--section",
        "A",
        "--old",
        "same",
        "--new",
        "A1",
        "--section",
        "B",
        "--old",
        "same",
        "--new",
        "B1",
    ]);
    assert_success(
        &output,
        "@edited 2 edit=1 shift=0 # A\n@saved\n@text\nA1\n@edited 4 edit=2 shift=0 # B\n@saved\n@text\nB1\n",
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"# A\nA1\n# B\nB1\n");
}

#[test]
fn heading_that_reads_as_a_path_and_as_a_title_is_not_unique() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("both.md");
    std::fs::write(&path, "# A > B\nliteral\n# A\n## B\npath\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    for old in ["path", "literal"] {
        let output = run([
            "edit",
            path_str(&path),
            "--section",
            "# A > B",
            "--old",
            old,
            "--new",
            "x",
        ]);
        assert_business_failure(
            &output,
            "@error section # A > B not unique\n\
             @section 1-2 bytes=16 path=ambiguous # A > B\n@section 4-5 bytes=10 ## B\n",
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn single_section_argument_scopes_both_edits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("CHANGELOG.md");
    std::fs::copy(core_fixture("CHANGELOG.md"), &path).unwrap();
    let output = run([
        "edit",
        path_str(&path),
        "--section",
        "1.1.0",
        "--old",
        "### Fixed",
        "--new",
        "### Fixes",
        "--old",
        "jump to a section by title",
        "--new",
        "jump to a section by heading",
    ]);
    assert_success(
        &output,
        "@edited 14 edit=2 shift=0 ## 1.1.0 > ### Added\n@saved\n@text\n- jump to a section by heading\n\
         @edited 16 edit=1 shift=0 ## 1.1.0\n@saved\n@text\n### Fixes\n",
    );
}

#[test]
fn limit_12k_is_a_usage_error() {
    let output = run(["find", "--limit", "12k", "missing.md", "x"]);
    assert_usage_names_limit(&output);
}

#[test]
fn limit_from_the_environment_rejects_12k() {
    let output = run_env(&[("FINGERPOST_LIMIT", "12k")], ["find", "missing.md", "x"]);
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stdout), "");
    let stderr = utf8(&output.stderr);
    assert!(stderr.contains("invalid digit found in string"), "{stderr}");
}

#[test]
fn unknown_flag_is_a_usage_error() {
    for flag in ["--no-such-flag", "--tokenizer", "-k"] {
        assert_unexpected_argument(&run([flag]), flag);
        assert_unexpected_argument(&run(["read", flag, "missing.json", "note.md"]), flag);
    }
}

#[test]
fn empty_numeric_environment_values_are_usage_errors() {
    for (name, flag) in [
        ("FINGERPOST_LIMIT", "--limit <LIMIT>"),
        ("FINGERPOST_THREADS", "--threads <THREADS>"),
    ] {
        let output = run_env(&[(name, "")], ["read", "missing.md"]);
        assert_call_error(
            &output,
            &format!(
                "error: invalid value '' for '{flag}': cannot parse integer from empty string\n\nFor more information, try '--help'.\n"
            ),
        );
    }
}

#[test]
fn find_ignores_the_former_encoding_environment_variable() {
    let readme = handbook();
    let expected = expected_output("find-pipefail");
    let output = run_env(
        &[("FINGERPOST_ENCODING", "nope")],
        ["find", "-n", path_str(readme), "pipefail"],
    );
    assert_success(&output, &expected);
}

#[test]
fn limit_12k_wins_over_a_bad_regex() {
    let output = run(["find", "--limit", "12k", "missing.md", "-r", "a("]);
    assert_usage_names_limit(&output);
    let stderr = utf8(&output.stderr);
    assert!(!stderr.contains("pattern"), "{stderr}");
}

#[test]
fn bad_encoding_wins_over_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(
        dir.path(),
        ["find", "--encoding", "nope", "missing.md", "x"],
    );
    assert_call_error(&output, "error: unknown encoding 'nope'\n");
}

#[test]
fn missing_file_wins_over_a_bad_regex() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), ["find", "missing.md", "-r", "a("]);
    assert_call_error(&output, &cannot_open("missing.md"));
    assert!(
        !utf8(&output.stderr).contains("pattern"),
        "{}",
        utf8(&output.stderr)
    );
}

#[test]
fn bad_encoding_wins_over_a_bad_format_and_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(
        dir.path(),
        [
            "find",
            "--encoding",
            "nope",
            "--format",
            "nope",
            "missing.md",
            "x",
        ],
    );
    assert_call_error(&output, "error: unknown encoding 'nope'\n");
}

#[test]
fn bad_format_wins_over_a_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let output = run_in(dir.path(), ["find", "--format", "nope", "missing.md", "x"]);
    assert_call_error(&output, "error: unknown format 'nope'\n");
}

/// Two edits of one file. Unix only: the test holds `File::lock`, the same advisory
/// lock `replace` waits for, then lets the two children go once both have a temp file.
#[cfg(unix)]
#[test]
fn concurrent_edits_commit_once_and_report_the_conflicting_write() {
    use std::fs::File;

    use crate::process_fixture::{
        assert_no_fingerpost_temps, stdout_reader, wait_for_fingerpost_temps,
    };

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "unique-original-token\n").unwrap();
    let file = File::options().read(true).write(true).open(&path).unwrap();
    file.lock().unwrap();

    let mut first = spawn_edit(&path, "alpha-wins");
    let mut second = spawn_edit(&path, "beta-wins");
    let first_out = stdout_reader(first.child.as_mut().unwrap());
    let first_err = stderr_reader(first.child.as_mut().unwrap());
    let second_out = stdout_reader(second.child.as_mut().unwrap());
    let second_err = stderr_reader(second.child.as_mut().unwrap());
    wait_for_fingerpost_temps(dir.path(), 2);
    file.unlock().unwrap();

    let first_status = wait_child(first.child.as_mut().unwrap(), Duration::from_secs(15));
    let second_status = wait_child(second.child.as_mut().unwrap(), Duration::from_secs(15));
    first.child.take();
    second.child.take();
    let results = [
        FinishedEdit {
            status: first_status,
            stdout: first_out.join().unwrap(),
            stderr: first_err.join().unwrap(),
            new_text: "alpha-wins\n",
        },
        FinishedEdit {
            status: second_status,
            stdout: second_out.join().unwrap(),
            stderr: second_err.join().unwrap(),
            new_text: "beta-wins\n",
        },
    ];
    let file_text = std::fs::read(&path).unwrap();
    let winner = results
        .iter()
        .find(|result| file_text == result.new_text.as_bytes())
        .unwrap_or_else(|| panic!("file is neither new text: {}", utf8(&file_text)));
    assert_eq!(winner.status.code(), Some(0), "{}", utf8(&winner.stderr));
    assert_eq!(utf8(&winner.stderr), "");
    let loser = results
        .iter()
        .find(|result| result.new_text != winner.new_text)
        .unwrap();
    assert_eq!(loser.status.code(), Some(2), "{}", utf8(&loser.stderr));
    assert_eq!(utf8(&loser.stdout), "");
    assert_eq!(
        utf8(&loser.stderr),
        format!(
            "error: file '{}' changed while reading; run again\n",
            slash_path(&path)
        )
    );
    assert_no_fingerpost_temps(dir.path());
}

#[cfg(unix)]
struct FinishedEdit {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    new_text: &'static str,
}

#[cfg(unix)]
struct Spawned {
    child: Option<std::process::Child>,
}

#[cfg(unix)]
impl Drop for Spawned {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(unix)]
fn spawn_edit(path: &Path, new_text: &str) -> Spawned {
    let child = command(fingerpost_program())
        .arg("edit")
        .arg(path)
        .arg("--old")
        .arg("unique-original-token")
        .arg("--new")
        .arg(new_text)
        .spawn()
        .unwrap();
    Spawned { child: Some(child) }
}

#[track_caller]
fn assert_success(output: &Output, stdout: &str) {
    assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stderr), "");
    assert_eq!(utf8(&output.stdout), stdout);
}

#[track_caller]
fn assert_business_failure(output: &Output, stdout: &str) {
    assert_eq!(output.status.code(), Some(1), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stderr), "");
    assert_eq!(utf8(&output.stdout), stdout);
}

#[track_caller]
fn assert_call_error(output: &Output, stderr: &str) {
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stdout), "");
    assert_eq!(utf8(&output.stderr), stderr);
}

#[track_caller]
fn assert_usage_names_limit(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stdout), "");
    let stderr = utf8(&output.stderr);
    assert!(stderr.contains("invalid digit found in string"), "{stderr}");
    assert!(stderr.contains("--limit"), "{stderr}");
    assert!(!stderr.contains("FINGERPOST_LIMIT"), "{stderr}");
}

/// The system text of a missing file, the cause under `Caused by:`.
fn not_found_cause() -> String {
    io::Error::from_raw_os_error(2).to_string()
}

fn cannot_open(path: &str) -> String {
    format!(
        "error: cannot open file '{path}'\n\nCaused by:\n    {}\n",
        not_found_cause()
    )
}

#[test]
fn prompt_prints_markdown_and_skill_to_stdout_without_touching_files() {
    let dir = tempfile::tempdir().unwrap();
    let plain = run_in(dir.path(), ["prompt"]);
    assert_eq!(plain.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&plain.stderr), "");
    let plain_stdout = String::from_utf8(plain.stdout).unwrap();
    assert!(plain_stdout.starts_with("## fingerpost\n\n"));
    assert!(plain_stdout.contains("fingerpost read"));
    assert!(plain_stdout.contains("fingerpost find"));
    assert!(plain_stdout.contains("fingerpost edit"));

    let skill = run_env(
        &[("FINGERPOST_LIMIT", "bad"), ("FINGERPOST_THREADS", "bad")],
        ["prompt", "--skill"],
    );
    assert_eq!(skill.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&skill.stderr), "");
    let skill_stdout = String::from_utf8(skill.stdout).unwrap();
    assert!(skill_stdout.starts_with("---\nname: fingerpost\ndescription:"));
    assert!(skill_stdout.contains("\n---\n\n# fingerpost\n\n"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn path_str(path: &Path) -> &str {
    path.to_str()
        .unwrap_or_else(|| panic!("path is not utf-8: {}", path.display()))
}

/// The path as an error quotes it: `/` separators, including on Windows.
fn slash_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn run<const N: usize>(args: [&str; N]) -> Output {
    let mut command = base();
    command.args(args);
    output_of(&mut command)
}

fn run_in<const N: usize>(dir: &Path, args: [&str; N]) -> Output {
    let mut command = base();
    command.args(args).current_dir(dir);
    output_of(&mut command)
}

fn run_env<const N: usize>(env: &[(&str, &str)], args: [&str; N]) -> Output {
    let mut command = base();
    command.args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    output_of(&mut command)
}

fn base() -> Command {
    let mut command = command(fingerpost_program());
    command.stdin(Stdio::null());
    command
}
