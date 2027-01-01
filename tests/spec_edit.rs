// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Checking `edit` output and comparing each successful write byte for byte
//! with the expected file.

use std::path::Path;

use fingerpost::error::Error;
use fingerpost::{EditOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{
    DAILY_FINGERPRINT, assert_spec_example, first_fingerprint, fixture, handbook, join_lines,
    lines_of, open, strings, temp_copy, write_text,
};
use crate::snapshot::{accept, assert_edited_file};

const CHANGED_LINE_119: &str = "- 要在多台设备之间同步配置文件（例如 `.bashrc` 与 `.bash_profile`），可以借助 Git 或者 `chezmoi` 这类工具。";

const FIXED_TWO: &str = "ContractHarryLanJustinPercentFredFeedFloridaMeasuredGapJulyStopping";

/// The six items on processes, lines 99 to 109 of the Daily use section, as one.
const PROCESSES_IN_ONE: &str = "- 看进程用 `pstree -p`、`pgrep`、`lsof`，发信号用 `pkill`、`kill`，留在后台用 `nohup`，查端口用 `ss -tulpn`。";

/// The last of the six items on processes: line 109.
const PROCESSES_END: &str = "- 用 `lsof` 检查正在占用的套接字与打开的文件句柄。";

/// Editing the text of one line writes `@edited` and that line, and keeps the line ending.
#[test]
fn single_line_edit_replaces_the_matched_text() {
    let name = "single-line-edit.md";
    let (_dir, path) = temp_copy(&fixture(name), name);
    let output = edit_output(&path, "swap me", "swapped", RenderOptions::new());
    assert_eq!(
        output, "@edited 4 shift=0 # Note\n@saved\n@text\nswapped\n",
        "editing one line echoes it and does not return a fingerprint:\n{output}"
    );
    assert!(!output.contains("fp="), "{output}");
    assert_edited_file(&path, "edit-single-line.md");
    accept("edit-single-line", &output);
}

/// Old text that is no longer in the file is not written. The error shows the current
/// paragraph, which is what the next edit copies into `old`.
#[test]
fn edit_with_stale_text_leaves_the_file_unchanged() {
    let name = "stale-text.md";
    let (_dir, path) = temp_copy(&fixture(name), name);
    std::fs::write(&path, "# Intro\n\nrevised paragraph\n").unwrap();
    let (output, failed) = edit_result(&path, "original paragraph", "X", RenderOptions::new());
    assert!(failed, "{output}");
    assert!(
        output.contains("revised paragraph"),
        "a miss returns the current text:\n{output}"
    );
    assert!(!output.contains("fp="), "{output}");
    assert_edited_file(&path, "edit-stale.md");
    accept("edit-stale", &output);
}

#[test]
fn edit_replaces_one_phrase_and_echoes_its_line() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let original = std::fs::read_to_string(handbook()).unwrap();
    let output = edit_output(
        &path,
        "`set -x` 跟踪展开后的命令",
        "`set -x` 打印展开后的命令",
        RenderOptions::new(),
    );
    assert_spec_example(
        &output,
        "\
@edited 123 shift=0 ## 日常使用
@saved
@text
- 在 Bash 脚本中，使用 `set -x` 打印展开后的命令
",
    );
    assert!(!output.contains("fp="), "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original.replacen("`set -x` 跟踪展开后的命令", "`set -x` 打印展开后的命令", 1)
    );
    accept("edit-phrase", &output);
}

#[test]
fn edit_drops_a_newline_and_joins_the_next_line() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let original = std::fs::read_to_string(handbook()).unwrap();
    let output = edit_output(
        &path,
        "      set -euo pipefail\n",
        "      set -eu",
        RenderOptions::new(),
    );
    assert_eq!(
        output,
        "\
@edited 125 shift=-1 ## 日常使用
@saved
@text
      set -eu      trap \"echo 'error: script aborted, check the command above'\" ERR
"
    );
    assert!(!output.contains("fp="), "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original.replacen("      set -euo pipefail\n", "      set -eu", 1)
    );
    accept("edit-remove-newline", &output);
}

#[test]
fn edit_does_not_write_by_line_number() {
    let mut lines = lines_of(handbook());
    let original_119 = lines[118].clone();
    for (offset, line) in ADDED_FOUR.iter().enumerate() {
        lines.insert(57 + offset, (*line).to_owned());
    }
    assert_ne!(lines[118], original_119);
    assert_eq!(lines[122], original_119);
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "handbook.md", &join_lines(&lines));
    let before = std::fs::read(&path).unwrap();
    let (output, failed) = edit_result(&path, "119", CHANGED_LINE_119, RenderOptions::new());
    assert!(failed, "{output}");
    assert!(output.starts_with("@error old not found"), "{output}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn edit_with_line_number_prefixes_on_old_and_new_writes_new_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "notes.md", "# Notes\nalpha line\nbeta line\n");
    let before = std::fs::read(&path).unwrap();
    let (output, failed) = edit_result(
        &path,
        "2: alpha line\n3: beta lime",
        "2: ALPHA line\n3: BETA line",
        RenderOptions::new(),
    );
    assert!(failed, "{output}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let (output, failed) = edit_result(
        &path,
        "2: alpha line\n3: beta line",
        "2: ALPHA line\n3: BETA line",
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Notes\nALPHA line\nBETA line\n",
        "old and new both carry `N: ` prefixes, so new is written without them:\n{output}"
    );
}

#[test]
fn edit_does_not_take_a_fingerprint_as_old_text() {
    let words = read_fingerprint(&["前言"]);
    assert!(!words.is_empty(), "{words}");
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let before = std::fs::read(&path).unwrap();
    let (output, failed) = edit_result(
        &path,
        &words,
        "## 前言\n\n新写的一段。",
        RenderOptions::new(),
    );
    assert!(failed, "{output}");
    assert!(output.starts_with("@error"), "{output}");
    assert!(!output.contains("fp="), "{output}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[test]
fn edit_deletes_a_changelog_section() {
    let (_dir, path) = temp_copy(&fixture("CHANGELOG.md"), "CHANGELOG.md");
    let output = edit_output(
        &path,
        "### Fixed\n- empty headings crashed the outline\n\n",
        "",
        RenderOptions::new(),
    );
    assert_eq!(output, "@removed 16-18 shift=-3 ## 1.1.0\n");
    assert!(!output.contains("fp="), "{output}");
    assert_edited_file(&path, "edit-changelog-delete.md");
    accept("edit-changelog-delete", &output);
}

#[test]
fn edit_fixed_in_a_changelog_is_source_text_not_a_heading() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## 1.0.0\n\n### Fixed\n- a BOM at the start hid the first heading\n",
    );
    let (output, failed) = edit_result(&path, "Fixed", "Fixes", RenderOptions::new());
    assert!(!failed, "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Changelog\n\n## 1.0.0\n\n### Fixes\n- a BOM at the start hid the first heading\n"
    );
}

#[test]
fn edit_with_a_heading_on_two_sections_and_old_in_one_of_them_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## 1.1.0\n\n### Fixed\n- empty headings crashed the outline\n\n\
         ## 1.0.0\n\n### Fixed\n- a BOM at the start hid the first heading\n",
    );
    let before = std::fs::read(&path).unwrap();
    let fingerpost = Fingerpost::new();
    let result = fingerpost
        .open(&path)
        .unwrap()
        .edit(
            &EditOptions::new().edit(
                Some("Fixed"),
                "- a BOM at the start hid the first heading",
                "- a leading BOM hid the first heading",
            ),
            RenderOptions::new(),
        )
        .unwrap();
    let after = std::fs::read(&path).unwrap();
    assert!(
        after == before,
        "`Fixed` lands on two sections, so the edit is not written, not even into the one \
         that holds old:\n{}",
        String::from_utf8_lossy(&after)
    );
    assert!(result.has_failures(), "{result}");
}

#[test]
fn edit_with_a_heading_in_plain_text_is_not_written_even_where_old_is_unique() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "guide.rst",
        "A Minimal Application\n---------------------\n\n\
         .. code-block:: python\n\n    def hello_world():\n        return \"<p>Hello, World!</p>\"\n",
    );
    let before = std::fs::read(&path).unwrap();
    let edits = [
        (
            Some("A Minimal Application"),
            "        return \"<p>Hello, World!</p>\"",
            "        return \"<p>Hello, Flask!</p>\"",
        ),
        (None, "def hello_world", "def hello_flask"),
    ];
    let (output, failed) = edits_result(&path, &edits[..1], RenderOptions::new());
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error section A Minimal Application not found: \
         plain text has no headings; find by content or read lines\n"
    );
    let (output, failed) = edits_result(&path, &edits, RenderOptions::new());
    assert!(failed, "{output}");
    assert!(
        output.starts_with(
            "@write applied=0 of=2\n@error section edit=1 A Minimal Application not found: \
             plain text has no headings;"
        ),
        "{output}"
    );
    let every = [(
        Some("A Minimal Application"),
        true,
        "Hello, World!",
        "Hello, Flask!",
    )];
    let (output, failed) = all_result(&path, &every, RenderOptions::new()).unwrap();
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error section A Minimal Application not found: \
         plain text has no headings; find by content or read lines\n"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the heading is not dropped to edit the old text found elsewhere in the file"
    );
}

#[test]
fn edit_with_a_heading_on_two_sections_lists_both_and_on_a_section_and_one_inside_it_writes() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        "# Changelog\n\n## 1.1.0\n\n### Fixed\n- empty headings crashed the outline\n\n\
         ## 1.0.0\n\n### Fixed\n- a BOM at the start hid the first heading\n",
    );
    let before = std::fs::read(&path).unwrap();
    let (output, failed) = edits_result(
        &path,
        &[(
            Some("Fixed"),
            "- a BOM at the start hid the first heading",
            "- a leading BOM hid the first heading",
        )],
        RenderOptions::new(),
    );
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error section Fixed not unique\n\
         @section 5-7 bytes=48 ## 1.1.0 > ### Fixed\n\
         @section 10-11 bytes=53 ## 1.0.0 > ### Fixed\n"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let nested = "# Notable\nintro\n## Notable\ntarget line\n# Other\ntarget line\n";
    let path = write_text(dir.path(), "nested.md", nested);
    let (output, failed) = edits_result(
        &path,
        &[(Some("Notable"), "target lime", "TARGET")],
        RenderOptions::new(),
    );
    assert!(failed, "{output}");
    assert!(
        output.starts_with("@error old not found in Notable\n"),
        "{output}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), nested);
    let (output, failed) = edits_result(
        &path,
        &[(Some("Notable"), "target line", "TARGET")],
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@edited 4 shift=0 ## Notable\n@saved\n@text\nTARGET\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Notable\nintro\n## Notable\nTARGET\n# Other\ntarget line\n"
    );
}

#[test]
fn edit_with_one_whitespace_character_different_is_not_written_and_shows_the_exact_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "notes.md",
        "# Notes\n\nset -euo  pipefail\nalpha line\nbeta line\n",
    );
    let before = std::fs::read(&path).unwrap();
    for (old, expected) in [
        (
            "set -euo pipefail",
            "@error old 3 kind=whitespace not found\n@lines 3 # Notes\n@text\nset -euo  pipefail\n",
        ),
        (
            "alpha line beta line",
            "@error old 4-5 kind=whitespace not found\n@lines 4-5 # Notes\n@text\nalpha line\nbeta line\n",
        ),
    ] {
        let (output, failed) = edit_result(&path, old, "set -eu", RenderOptions::new());
        assert!(failed, "{output}");
        assert_eq!(output, expected, "{old:?}");
        assert_eq!(std::fs::read(&path).unwrap(), before, "{old:?}");
    }
    let (output, failed) =
        edit_result(&path, "set -euo  pipefail", "set -eu", RenderOptions::new());
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@edited 3 shift=0 # Notes\n@saved\n@text\nset -eu\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Notes\n\nset -eu\nalpha line\nbeta line\n"
    );
}

#[test]
fn batch_edit_reports_zero_writes_when_the_second_match_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "notes.md", "# Notes\nalpha line\n\nbeta line\n");
    let before = std::fs::read(&path).unwrap();
    let missed = [(None, "alpha line", "ALPHA"), (None, "beta lime", "BETA")];
    let (output, failed) = edits_result(&path, &missed, RenderOptions::new());
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@write applied=0 of=2\n@error old edit=2 not found\n\
         @lines 2-4 # Notes\n@text\nalpha line\n\nbeta line\n"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let (output, failed) = edits_result(&path, &missed, RenderOptions::new().limit(Some(1)));
    assert!(failed, "{output}");
    assert!(
        output.starts_with("@write applied=0 of=2\n@error old edit=2 not found\n"),
        "{output}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);

    let (output, failed) = edits_result(
        &path,
        &[(None, "alpha line", "ALPHA"), (None, "beta line", "BETA")],
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Notes\nALPHA\n\nBETA\n"
    );
}

#[test]
fn edit_of_several_echoes_the_numbers_of_the_edits_in_each_run_and_of_one_echoes_none() {
    let dir = tempfile::tempdir().unwrap();
    let original = "alpha\n\nbeta\ngamma\n";
    let path = write_text(dir.path(), "several.txt", original);
    let (output, failed) = edits_result(
        &path,
        &[
            (None, "gamma", "G"),
            (None, "alpha\n", ""),
            (None, "beta", "B"),
        ],
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@removed 1 edit=2 shift=-1\n@edited 2-3 edit=1,3 shift=0\n@saved\n@text\nB\nG\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "\nB\nG\n");

    let path = write_text(dir.path(), "one.txt", original);
    let (output, failed) = edits_result(&path, &[(None, "beta", "B")], RenderOptions::new());
    assert!(!failed, "{output}");
    assert_eq!(output, "@edited 3 shift=0\n@saved\n@text\nB\n");
    assert!(!output.contains("applied="), "{output}");
    assert!(!output.contains("edit="), "{output}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "alpha\n\nB\ngamma\n"
    );
}

/// `@saved` stands between `@edited` and the text echoed under it, and only there: a run that
/// deleted its lines, a run whose text is left to `@more text`, and a call that wrote nothing
/// have none.
#[test]
fn edit_writes_saved_above_echoed_text_only() {
    let dir = tempfile::tempdir().unwrap();
    let original = "alpha\n\nbeta\n\ngamma\n";

    let path = write_text(dir.path(), "mixed.txt", original);
    let (output, failed) = edits_result(
        &path,
        &[(None, "alpha\n", ""), (None, "gamma", "G")],
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@removed 1 edit=1 shift=-1\n@edited 4 edit=2 shift=0\n@saved\n@text\nG\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "\nbeta\n\nG\n");

    let path = write_text(dir.path(), "removed.txt", original);
    let (output, failed) = edits_result(&path, &[(None, "alpha\n", "")], RenderOptions::new());
    assert!(!failed, "{output}");
    assert_eq!(output, "@removed 1 shift=-1\n");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "\nbeta\n\ngamma\n");

    let long = format!("{}\n", "y".repeat(399)).repeat(6);
    let path = write_text(dir.path(), "cut.txt", original);
    let (output, failed) = edits_result(
        &path,
        &[(None, "alpha\n", &long), (None, "gamma", "G")],
        RenderOptions::new().limit(Some(32 * 1024)),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        format!(
            "@edited 1-6 edit=1 shift=5\n@saved\n@text\n{long}\
             @edited 10 edit=2 shift=0\n@more text 10\n"
        )
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{long}\nbeta\n\nG\n")
    );

    let path = write_text(dir.path(), "miss.txt", original);
    let (output, failed) = edits_result(
        &path,
        &[(None, "alpha\n", ""), (None, "gammx", "G")],
        RenderOptions::new(),
    );
    assert!(failed, "{output}");
    assert!(
        output.starts_with("@write applied=0 of=2\n@error old edit=2 not found\n"),
        "{output}"
    );
    assert!(!output.contains("@saved"), "{output}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
}

/// `@saved` is charged against the limit with the first line echoed under it: at 68 bytes
/// both runs are echoed, at 67 the second run's line, with its `@saved`, no longer fits.
#[test]
fn edit_charges_saved_with_the_first_echoed_line() {
    let dir = tempfile::tempdir().unwrap();
    let original = "alpha\n\nbeta\n";
    let edits = [(None, "alpha", "A"), (None, "beta", "B")];
    let first = "@edited 1 edit=1 shift=0\n@saved\n@text\nA\n@edited 3 edit=2 shift=0\n";
    for (limit, rest) in [(68, "@saved\n@text\nB\n"), (67, "@more text 3\n")] {
        let path = write_text(dir.path(), "limit.txt", original);
        let (output, failed) = edits_result(&path, &edits, RenderOptions::new().limit(Some(limit)));
        assert!(!failed, "{output}");
        assert_eq!(output, format!("{first}{rest}"), "limit={limit}");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "A\n\nB\n",
            "limit={limit}"
        );
    }
}

#[test]
fn edit_with_line_labels_on_some_lines_of_new_only_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "notes.md", "# Notes\nalpha line\nbeta line\n");
    let before = std::fs::read(&path).unwrap();
    for new_text in ["2: ALPHA line\nBETA line", "ALPHA line\n3- BETA line"] {
        let (output, failed) = edit_result(
            &path,
            "2: alpha line\n3: beta line",
            new_text,
            RenderOptions::new(),
        );
        assert!(failed, "{output}");
        assert_eq!(
            output,
            "@error new not valid: line labels on some lines only\n"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before, "{new_text:?}");
    }

    let (output, failed) = edit_result(
        &path,
        "2- alpha line\n3: beta line",
        "ALPHA line\nBETA line",
        RenderOptions::new(),
    );
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@edited 2-3 shift=0 loose # Notes\n@saved\n@text\nALPHA line\nBETA line\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Notes\nALPHA line\nBETA line\n"
    );
}

#[test]
fn edit_treats_an_incomplete_fingerprint_as_literal_old_text() {
    let (_dir, path) = temp_copy(&fixture("CHANGELOG.md"), "CHANGELOG.md");
    let missing_a_word = &FIXED_TWO["Compound".len()..];
    let (output, failed) = edit_result(&path, missing_a_word, "x", RenderOptions::new());
    assert!(failed);
    assert!(output.starts_with("@error old not found\n"), "{output}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(fixture("CHANGELOG.md")).unwrap()
    );
}

#[test]
fn edit_text_that_is_not_in_the_file_shows_the_closest_lines() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let (output, failed) = edit_result(
        &path,
        "- 学会用 `man` 命令查阅文档。",
        "- 学会用 `man` 读文档。",
        RenderOptions::new(),
    );
    assert!(failed);
    assert_spec_example(
        &output,
        "\
@error old not found
@lines 49-51 ## 基础
@text
- 熟悉至少一款终端文本编辑器
",
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(handbook()).unwrap()
    );
    accept("edit-not-found", &output);
}

#[test]
fn edit_reports_the_original_line_when_folded_text_does_not_match() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let (output, failed) = edit_result(
        &path,
        "- 学会如何使用 `man` 命令查阅手册。\n并用 `apropos` 按关键词搜索相关条目。",
        "X",
        RenderOptions::new(),
    );
    assert!(failed);
    assert_spec_example(
        &output,
        "\
@error old not found
@lines 49-51 ## 基础
@text
- 熟悉至少一款终端文本编辑器
",
    );
    accept("edit-not-found-folded", &output);
}

#[test]
fn edit_text_from_before_a_line_was_changed_shows_the_new_line() {
    let mut lines = lines_of(handbook());
    lines[118] = CHANGED_LINE_119.to_owned();
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "handbook.md", &join_lines(&lines));
    let (output, failed) = edit_result(
        &path,
        "- 要在多台设备之间同步配置文件（例如 `.bashrc` 与 `.bash_profile`），可以借助 Git。",
        "X",
        RenderOptions::new(),
    );
    assert!(failed);
    assert_spec_example(
        &output,
        "\
@error old not found
@lines 117-119 ## 日常使用
@text
- 要在多台设备之间同步配置文件（例如 `.bashrc` 与 `.bash_profile`），可以借助 Git 或者 `chezmoi` 这类工具。
",
    );
    accept("edit-not-found-changed", &output);
}

#[test]
fn passage_edit_replaces_inclusive_endpoints_for_unchanged_sections() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let (output, failed) = passage_result(&path, &format!("fp={DAILY_FINGERPRINT}"));
    assert!(!failed, "{output}");
    assert_spec_example(
        &output,
        &format!("@edited 99 shift=-10 ## 日常使用\n@saved\n@text\n{PROCESSES_IN_ONE}\n"),
    );
    let mut lines = lines_of(handbook());
    lines.splice(98..109, [PROCESSES_IN_ONE.to_owned()]);
    assert_eq!(lines_of(&path), lines);
    let after = format!(
        "fp={}",
        first_fingerprint(
            &open(&path)
                .read(
                    &ReadOptions::new().sections(&strings(&["日常使用"])),
                    RenderOptions::new(),
                )
                .unwrap()
                .to_string(),
        )
    );
    assert!(
        output.ends_with(&format!("\n@section 73-200 {after} ## 日常使用\n")),
        "{output}"
    );
    accept("edit-passage", &output);
}

#[test]
fn passage_edit_rejects_changed_sections_and_shows_current_text() {
    let mut lines = lines_of(handbook());
    lines[118] = CHANGED_LINE_119.to_owned();
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "handbook.md", &join_lines(&lines));
    let before = std::fs::read(&path).unwrap();
    let (output, failed) = passage_result(&path, &format!("fp={DAILY_FINGERPRINT}"));
    assert!(failed);
    assert_spec_example(
        &output,
        "\
@error section changed since its fingerprint; if the edit still fits, retry with the new fp in section
@section 73-210 fp=StartingMutation…IdeSections state=changed ## 日常使用
@block 109-133 state=changed
@text
107- - 用 `ss -tulpn` 查看当前正在监听的 TCP 和 UDP 端口，以及背后对应的进程编号与程序名。
",
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    accept("edit-passage-changed", &output);
    let current = format!("fp={}", first_fingerprint(&output));
    let (output, failed) = passage_result(&path, &current);
    assert!(!failed, "{output}");
    lines.splice(98..109, [PROCESSES_IN_ONE.to_owned()]);
    assert_eq!(lines_of(&path), lines);
}

#[test]
fn edit_rejects_a_word_that_occurs_more_than_once() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let (output, failed) = edit_result(&path, "Bash", "bash", RenderOptions::new());
    assert!(failed);
    assert!(
        output.starts_with(
            "@error old 36,47,51,57,75,77,123,131,133,145,147,191,233,305,321,353 not unique\n"
        ),
        "{output}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        std::fs::read(handbook()).unwrap()
    );
    accept("edit-not-unique", &output);
}

#[test]
fn edit_all_in_one_section_reports_how_many_places_and_their_lines() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let (output, failed) = all_result(
        &path,
        &[(Some("日常使用"), true, "Bash", "bash")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@replaced 75,77,123,131,133,145,147,191 count=10 remaining=0 shift=0\n"
    );
    let expected: Vec<String> = lines_of(handbook())
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            if (72..210).contains(&index) {
                line.replace("Bash", "bash")
            } else {
                line
            }
        })
        .collect();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        join_lines(&expected)
    );
}

#[test]
fn unscoped_edit_all_matches_literal_string_replacement() {
    let (_dir, path) = temp_copy(handbook(), "handbook.md");
    let original = std::fs::read_to_string(handbook()).unwrap();
    let (output, failed) =
        all_result(&path, &[(None, true, "例如", "比如")], RenderOptions::new()).unwrap();
    assert!(!failed, "{output}");
    let lines: Vec<String> = original
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains("例如"))
        .map(|(index, _)| (index + 1).to_string())
        .collect();
    assert_eq!(
        output,
        format!(
            "@replaced {} count={} remaining=0 shift=0\n",
            lines.join(","),
            original.matches("例如").count()
        )
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original.replace("例如", "比如")
    );
}

#[test]
fn edit_all_takes_several_places_on_one_line_without_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let original = "aaaaa\nb aa aa\n";
    let path = write_text(dir.path(), "a.txt", original);
    let (output, failed) =
        all_result(&path, &[(None, true, "aa", "X")], RenderOptions::new()).unwrap();
    assert!(!failed, "{output}");
    assert_eq!(output, "@replaced 1-2 count=4 remaining=0 shift=0\n");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        original.replace("aa", "X")
    );
}

#[test]
fn edit_all_counts_non_overlapping_places_created_at_joins_and_inside_new_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "a.txt", "aaa\naaaaa\necho\n");
    let (output, failed) = all_result(
        &path,
        &[
            (None, true, "aa", "a"),
            (None, true, "echo", "echoing echo"),
        ],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@replaced 1-2 edit=1 count=3 remaining=2 shift=0\n\
         @replaced 3 edit=2 count=1 remaining=2 shift=0\n"
    );
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "aa\naaa\nechoing echo\n"
    );
}

#[test]
fn edit_all_counts_other_edits_in_its_section_after_line_shifts() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "notes.md",
        "first\n# A\nold\ninside\n# B\nold\noutside\n",
    );
    let (output, failed) = all_result(
        &path,
        &[
            (Some("A"), true, "old", "new"),
            (Some("B"), true, "old", "old!"),
            (None, false, "first", "first\nsecond"),
            (None, false, "inside", "old\nold"),
            (None, true, "outside", "old old old"),
        ],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert!(
        output.starts_with(
            "@replaced 4 edit=1 count=1 remaining=2 shift=0\n\
         @replaced 8 edit=2 count=1 remaining=4 shift=0\n\
         @replaced 9 edit=5 count=1 remaining=0 shift=0\n"
        ),
        "{output}"
    );
}

#[test]
fn edit_all_found_nowhere_is_not_found_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let original = "# A\nalpha one\n# B\nalpha two\n";
    let path = write_text(dir.path(), "notes.md", original);
    let (output, failed) = all_result(
        &path,
        &[(None, true, "alpha  one", "X")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error old not found\n@lines 1-2\n@text\n# A\nalpha one\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let (output, failed) = all_result(
        &path,
        &[(Some("B"), true, "alpha one", "X")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@error old not found in B\n@lines 1-2\n@text\n# A\nalpha one\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let (output, failed) = all_result(
        &path,
        &[(Some("B"), true, "alpha", "X")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert_eq!(output, "@replaced 4 count=1 remaining=0 shift=0\n");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# A\nalpha one\n# B\nX two\n"
    );
}

#[test]
fn edit_all_with_a_line_break_in_old_or_new_is_an_argument_error() {
    let dir = tempfile::tempdir().unwrap();
    let original = "alpha\nbeta\n";
    let path = write_text(dir.path(), "notes.txt", original);
    for (old, new_text, message) in [
        (
            "alpha\nbeta",
            "X",
            "old text cannot contain line breaks when replacing all",
        ),
        (
            "alpha\r\n",
            "X",
            "old text cannot contain line breaks when replacing all",
        ),
        (
            "alpha",
            "X\nY",
            "new text cannot contain line breaks when replacing all",
        ),
    ] {
        let error = all_result(
            &path,
            &[(None, false, "beta", "B"), (None, true, old, new_text)],
            RenderOptions::new(),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), message, "{old:?} {new_text:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    }
    let (output, failed) = all_result(
        &path,
        &[(None, false, "alpha\nbeta", "X\nY")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
}

#[test]
fn edit_all_beside_edits_of_one_place_comes_first_and_numbers_its_lines_after_them() {
    let dir = tempfile::tempdir().unwrap();
    let original = "# Notes\nold word\nfirst\nold word here\n\nold word old word\n";
    let path = write_text(dir.path(), "notes.md", original);
    let (output, failed) = all_result(
        &path,
        &[
            (None, false, "first", "first\nsecond"),
            (None, true, "old word", "new word"),
            (None, false, "here", "there"),
        ],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@replaced 2,5,7 edit=2 count=4 remaining=0 shift=0\n\
         @edited 3-5 edit=1,2,3 shift=1 # Notes\n@saved\n@text\nfirst\nsecond\nnew word there\n"
    );
    let written = "# Notes\nnew word\nfirst\nsecond\nnew word there\n\nnew word new word\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
}

#[test]
fn edit_all_that_overlaps_another_edit_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let original = "alpha line\nbeta line\n";
    let path = write_text(dir.path(), "notes.txt", original);
    let (output, failed) = all_result(
        &path,
        &[
            (None, false, "beta line", "B"),
            (None, true, "line", "LINE"),
        ],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(failed, "{output}");
    assert_eq!(
        output,
        "@write applied=0 of=2\n@error old 2 edit=2 not valid: overlaps edit 1\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let (output, failed) = all_result(
        &path,
        &[(None, false, "beta", "B"), (None, true, "line", "LINE")],
        RenderOptions::new(),
    )
    .unwrap();
    assert!(!failed, "{output}");
    assert_eq!(
        output,
        "@replaced 1-2 edit=2 count=2 remaining=0 shift=0\n@edited 2 edit=1,2 shift=0\n@saved\n@text\nB LINE\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "alpha LINE\nB LINE\n"
    );
}

#[test]
fn edit_all_summarizes_its_lines_past_64_segments_only_with_a_limit() {
    let dir = tempfile::tempdir().unwrap();
    let original = "x\n\n".repeat(70);
    let path = write_text(dir.path(), "many.txt", &original);
    let (output, failed) = all_result(
        &path,
        &[(None, true, "x", "y")],
        RenderOptions::new().limit(Some(1)),
    )
    .unwrap();
    assert!(!failed, "{output}");
    let shown: Vec<String> = (0..64).map(|index| (index * 2 + 1).to_string()).collect();
    assert_eq!(
        output,
        format!(
            "@replaced {},…,139 hits=70 next=129 count=70 remaining=0 shift=0\n",
            shown.join(",")
        )
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "y\n\n".repeat(70));
    let (output, _) = all_result(&path, &[(None, true, "y", "x")], RenderOptions::new()).unwrap();
    let all: Vec<String> = (0..70).map(|index| (index * 2 + 1).to_string()).collect();
    assert_eq!(
        output,
        format!("@replaced {} count=70 remaining=0 shift=0\n", all.join(","))
    );
}

const ADDED_FOUR: [&str; 4] = [
    "- 学会使用通配符 `*`。",
    "- 新加的第二行。",
    "- 新加的第三行。",
    "- 新加的第四行。",
];

fn read_fingerprint(targets: &[&str]) -> String {
    let targets = strings(targets);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(handbook()).unwrap();
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    first_fingerprint(&result.to_string()).to_owned()
}

/// Replaces the six items on processes, lines 99 to 109 of the Daily use section, with one,
/// within `heading`.
fn passage_result(path: &Path, heading: &str) -> (String, bool) {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let options = EditOptions::new().edit_passage(
        Some(heading),
        "- 用 `pstree -p`",
        PROCESSES_END,
        PROCESSES_IN_ONE,
    );
    let result = doc.edit(&options, RenderOptions::new()).unwrap();
    (result.to_string(), result.has_failures())
}

fn edit_output(path: &Path, place: &str, new_text: &str, render: RenderOptions) -> String {
    let (output, failed) = edit_result(path, place, new_text, render);
    assert!(!failed, "{output}");
    output
}

fn edit_result(path: &Path, place: &str, new_text: &str, render: RenderOptions) -> (String, bool) {
    edits_result(path, &[(None, place, new_text)], render)
}

/// Makes `edits`, each a heading if any, an old text and a new text, in one call.
fn edits_result(
    path: &Path,
    edits: &[(Option<&str>, &str, &str)],
    render: RenderOptions,
) -> (String, bool) {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let options = edits
        .iter()
        .fold(EditOptions::new(), |options, &(heading, old, new_text)| {
            options.edit(heading, old, new_text)
        });
    let result = doc.edit(&options, render).unwrap();
    (result.to_string(), result.has_failures())
}

/// Makes `edits`, each a heading if any, whether it takes every place, an old text and a new
/// text, in one call; the call error when there is one.
fn all_result(
    path: &Path,
    edits: &[(Option<&str>, bool, &str, &str)],
    render: RenderOptions,
) -> Result<(String, bool), Error> {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let options = edits.iter().fold(
        EditOptions::new(),
        |options, &(heading, all, old, new_text)| {
            if all {
                options.edit_all(heading, old, new_text)
            } else {
                options.edit(heading, old, new_text)
            }
        },
    );
    let result = doc.edit(&options, render)?;
    Ok((result.to_string(), result.has_failures()))
}
