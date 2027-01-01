// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Checking sections by passing fingerprints to `read`.

use std::path::Path;

use fingerpost::{Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{
    DAILY_FINGERPRINT, assert_spec_example, fingerprint_on, first_fingerprint, fixture, handbook,
    join_lines, lines_of, open, strings, temp_copy, write_text,
};
use crate::snapshot::accept;

const ADDED_FOUR: [&str; 4] = [
    "- 学会使用通配符 `*`。",
    "- 新加的第二行。",
    "- 新加的第三行。",
    "- 新加的第四行。",
];

const CHANGED_LINE_119: &str = "- 要在多台设备之间同步配置文件（例如 `.bashrc` 与 `.bash_profile`），可以借助 Git 或者 `chezmoi` 这类工具。";

/// The first line of the piece of the Daily use section that holds line 119: line 109.
const LINE_109: &str = "- 用 `lsof` 检查正在占用的套接字与打开的文件句柄。";

/// The nearest line with text before that piece, which did not change: line 107.
const LINE_107: &str =
    "- 用 `ss -tulpn` 查看当前正在监听的 TCP 和 UDP 端口，以及背后对应的进程编号与程序名。";

/// The first sentence of the nearest line with text after that piece, which did not change:
/// line 135.
const LINE_135: &str = "- 需要临时进入另一个目录执行一条命令时，可以用子 shell `(cd build && make check)`，退出括号后当前目录会自动保持原状。";

const BASICS_FIRST: &str = "- 先掌握 Bash 的基本概念与常用语法，抽空浏览一遍 `man bash` 的目录结构，了解变量展开、引号规则、退出码和作业控制的工作方式，这样在各种服务器上都能稳定开展工作。";

#[test]
fn check_reports_same_for_unchanged_section() {
    let output = check_readme(&[DAILY_FINGERPRINT], RenderOptions::new());
    assert_eq!(output, "@section 73-210 state=same ## 日常使用\n");
    accept("check-same", &output);
}

/// A small section's fingerprint is 12 words. Unchanged is one `@section` line with
/// `state=same`, and the fingerprint is not repeated. Changed is that line with the new
/// fingerprint and `state=changed`, then the whole section, whose first line is the heading,
/// so the record does not name it again.
#[test]
fn check_returns_changed_short_section_with_fresh_fingerprint() {
    let name = "short-section.md";
    let path = fixture(name);
    let read = read_section(&path, "Part");
    let fingerprint = first_fingerprint(&read).to_owned();
    assert_eq!(
        fingerprint.chars().filter(char::is_ascii_uppercase).count(),
        12,
        "a section under 4096 bytes is 12 words: {fingerprint}"
    );

    let same = check_at(&path, &[&fingerprint], RenderOptions::new());
    assert_eq!(
        same, "@section 1-3 state=same # Part\n",
        "unchanged is one line and does not repeat the fingerprint"
    );
    accept("check-short-same", &same);

    let (_dir, edited) = temp_copy(&path, name);
    std::fs::write(&edited, "# Part\n\nalpha changed\n").unwrap();
    let changed = check_at(&edited, &[&fingerprint], RenderOptions::new());
    let fresh = first_fingerprint(&read_section(&edited, "Part")).to_owned();
    assert_eq!(
        changed,
        format!("@section 1-3 fp={fresh} state=changed\n@text\n# Part\n\nalpha changed\n"),
        "a changed small section is its record with the new fingerprint and the whole section"
    );
    accept("check-short-changed", &changed);
}

#[test]
fn check_reports_moved_in_one_line() {
    let (dir, path) = with_four_lines();
    let _keep = dir;
    let output = check_at(&path, &[DAILY_FINGERPRINT], RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@section 77-214 fp=AllocateNation…IdeRecently state=moved ## 日常使用
",
    );
    assert_eq!(output.lines().count(), 1);
    accept("check-moved", &output);
}

#[test]
fn check_shows_the_segment_containing_a_changed_line() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    let output = check_at(&path, &[DAILY_FINGERPRINT], RenderOptions::new());
    let spec = format!(
        "\
@section 73-210 fp=StartingMutation…IdeSections state=changed ## 日常使用
@block 109-133 state=changed
@text
107- {LINE_107}
{LINE_109}
{CHANGED_LINE_119}
135- {LINE_135}
"
    );
    assert_spec_example(&output, &spec);
    let mut from_the_end = output.lines().rev();
    assert!(
        from_the_end
            .next()
            .is_some_and(|line| line.starts_with(&format!("135- {LINE_135}")))
            && output.contains(&format!("\n{CHANGED_LINE_119}\n")),
        "the piece is whole paragraphs and list items, through the changed line, then the \
         next line with text that did not change:\n{output}"
    );
    accept("check-changed-line", &output);
}

#[test]
fn limited_check_truncates_the_changed_segment() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    let output = check_at(
        &path,
        &[DAILY_FINGERPRINT],
        RenderOptions::new().limit(Some(400)),
    );
    let spec = format!(
        "\
@section 73-210 fp=StartingMutation…IdeSections state=changed ## 日常使用
@block 109-133 state=changed
@text 109-110
{LINE_109}
@more text 111-133
"
    );
    assert_spec_example(&output, &spec);
    accept("check-changed-limit", &output);
}

#[test]
fn check_groups_adjacent_changed_segments_after_a_multiline_replacement() {
    let (dir, path) = readme_edited(|lines| {
        let replacement: Vec<String> = THIRTY.iter().copied().map(str::to_owned).collect();
        lines.splice(122..140, replacement);
    });
    let _keep = dir;
    let output = check_at(&path, &[DAILY_FINGERPRINT], RenderOptions::new());
    assert!(
        output.starts_with("@section 73-222 fp=")
            && output.contains(" state=changed ## 日常使用\n@block "),
        "{output}"
    );
    assert!(
        output.contains("- 脚本开头写 `set -euo pipefail`，错误立刻停。\n"),
        "{output}"
    );
    assert!(
        output.contains("- 路径含空格时，变量一律加引号。\n"),
        "{output}"
    );
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with(|c: char| c.is_ascii_digit()))
            .count(),
        2,
        "two segments next to each other that changed are one block:\n{output}"
    );
    accept("check-replaced-span", &output);
}

#[test]
fn check_reports_changed_when_every_body_line_changes() {
    let (dir, path) = readme_edited(|lines| {
        for number in [47, 49, 51, 53, 55, 57, 59, 61, 63, 65, 67, 69, 71] {
            lines[number - 1].push_str(" X");
        }
    });
    let _keep = dir;
    let basics = basics_fingerprint();
    let output = check_at(&path, &[&basics], RenderOptions::new());
    assert!(
        output.starts_with("@section 45-72 fp=")
            && output.contains(" state=changed\n@text\n## 基础\n\n")
            && output.contains(&format!("{BASICS_FIRST} X\n")),
        "{output}"
    );
    accept("check-basics-marked", &output);
}

#[test]
fn check_distinguishes_an_expanded_section_from_a_shifted_section() {
    let basics = basics_fingerprint();
    let (dir, path) = with_four_lines();
    let _keep = dir;
    let output = check_at(&path, &[&basics, DAILY_FINGERPRINT], RenderOptions::new());
    assert!(
        output.starts_with("@section 45-76 fp=")
            && output.contains(" state=changed\n@text\n## 基础\n")
            && output.contains(
                "- 学会使用通配符 `*`。\n- 新加的第二行。\n- 新加的第三行。\n- 新加的第四行。\n"
            )
            && output.contains(" state=moved ## 日常使用\n"),
        "{output}"
    );
    accept("check-basics-and-moved", &output);
}

#[test]
fn brief_check_omits_the_new_fingerprint_for_moved_sections() {
    let (dir, path) = with_four_lines();
    let _keep = dir;
    let output = check_at(
        &path,
        &[DAILY_FINGERPRINT],
        RenderOptions::new().brief(true),
    );
    assert_eq!(output, "@section 77-214 state=moved ## 日常使用\n");
    accept("check-moved-brief", &output);
}

#[test]
fn brief_check_reports_changed_line_numbers_without_text() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    let output = check_at(
        &path,
        &[DAILY_FINGERPRINT],
        RenderOptions::new().brief(true),
    );
    assert_spec_example(
        &output,
        "\
@section 73-210 fp=StartingMutation…IdeSections state=changed ## 日常使用
@block 109-133 state=changed
",
    );
    assert!(!output.contains("@text"));
    assert_eq!(output.lines().count(), 2);
    accept("check-changed-brief", &output);
}

#[test]
fn numbered_check_prefixes_changed_text_lines() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    let output = check_at(
        &path,
        &[DAILY_FINGERPRINT],
        RenderOptions::new().line_number(true),
    );
    let spec = format!(
        "\
@section 73-210 fp=StartingMutation…IdeSections state=changed ## 日常使用
@block 109-133 state=changed
@text
107- {LINE_107}
109: {LINE_109}
119: {CHANGED_LINE_119}
135- {LINE_135}
"
    );
    assert_spec_example(&output, &spec);
    accept("check-changed-numbered", &output);
}

fn malformed_fingerprint() -> String {
    DAILY_FINGERPRINT.replace("Skeleton", "Ubuntuy")
}

#[test]
fn malformed_fingerprint_requires_heading_marks_to_select_a_matching_title() {
    let dir = tempfile::tempdir().unwrap();
    let heading = malformed_fingerprint();
    let path = write_text(
        dir.path(),
        "doc.md",
        &format!("# {heading}\nWRONG_OBJECT_729\n"),
    );
    let doc = open(&path);
    let targets = [heading.clone()];
    let render = RenderOptions::new();
    let error = format!("@error fingerprint {heading} not valid: unknown word\n");
    for options in [
        ReadOptions::new().sections(&targets),
        ReadOptions::new().targets(&targets),
    ] {
        let result = doc.read(&options, render).unwrap();
        assert!(result.has_failures());
        assert_eq!(result.to_string(), error);
    }
    let marked = [format!("# {heading}")];
    let section = doc
        .read(&ReadOptions::new().sections(&marked), render)
        .unwrap();
    assert!(!section.has_failures());
    assert!(section.to_string().contains("\nWRONG_OBJECT_729\n"));
}

#[test]
fn malformed_bare_fingerprint_does_not_return_the_outline() {
    let doc = open(handbook());
    let bad = malformed_fingerprint();
    let targets = [bad.clone()];
    let render = RenderOptions::new();
    for options in [
        ReadOptions::new().targets(&targets),
        ReadOptions::new().sections(&targets),
    ] {
        let result = doc.read(&options, render).unwrap();
        assert!(result.has_failures());
        assert_eq!(
            result.to_string(),
            format!("@error fingerprint {bad} not valid: unknown word\n")
        );
    }
}

#[test]
fn invalid_fields_do_not_displace_valid_checks() {
    let doc = open(handbook());
    let bad = malformed_fingerprint();
    let sections = strings(&[DAILY_FINGERPRINT, &bad, "fp=Allocate"]);
    let lines = strings(&[DAILY_FINGERPRINT]);
    let result = doc
        .read(
            &ReadOptions::new().lines(&lines).targets(&sections),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let expected = format!(
        "@error lines {DAILY_FINGERPRINT} not valid\n\
         @section 73-210 state=same ## 日常使用\n\
         @error fingerprint {bad} not valid: unknown word\n\
         @error fingerprint fp=Allocate not valid: words missing or extra\n"
    );
    assert_eq!(result.to_string(), expected);
    assert_eq!(result.output_len(), expected.len());
}

#[test]
fn valid_fingerprint_never_selects_a_heading_spelled_like_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "doc.md",
        &format!("# {DAILY_FINGERPRINT}\nWRONG_OBJECT_729\n"),
    );
    let doc = open(&path);
    let targets = strings(&[DAILY_FINGERPRINT]);
    for options in [
        ReadOptions::new().sections(&targets),
        ReadOptions::new().targets(&targets),
    ] {
        let result = doc.read(&options, RenderOptions::new()).unwrap();
        assert!(result.has_failures());
        let text = result.to_string();
        assert!(text.starts_with("@error section 73-210 not found\n@file "));
        assert!(!text.contains("WRONG_OBJECT_729"));
    }
}

#[cfg(feature = "cli")]
#[test]
fn cli_validates_bare_and_prefixed_fingerprints_without_rejecting_titles() {
    use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

    let read = |path: &Path, targets: &[&str], code| {
        let result = output_of(
            command(fingerpost_program())
                .arg("read")
                .arg(path)
                .args(targets),
        );
        assert_eq!(result.status.code(), Some(code), "{}", utf8(&result.stderr));
        assert!(result.stderr.is_empty(), "{}", utf8(&result.stderr));
        String::from_utf8(result.stdout).unwrap()
    };
    let path = handbook();
    let bad = malformed_fingerprint();
    let good = format!("fp={DAILY_FINGERPRINT}");
    let prefixed = format!("fp={bad}");
    assert_eq!(
        read(path, &[&bad], 1),
        format!("@error fingerprint {bad} not valid: unknown word\n")
    );
    let same = read(path, &[DAILY_FINGERPRINT], 0);
    assert_eq!(same, "@section 73-210 state=same ## 日常使用\n");
    assert_eq!(read(path, &[&good], 0), same);
    let error = format!("@error fingerprint {prefixed} not valid: unknown word\n");
    assert_eq!(read(path, &[&prefixed], 1), error);
    assert_eq!(read(path, &[&prefixed, &good], 1), format!("{error}{same}"));
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "doc.md", "# CamelCaseTitle\nkept\n");
    assert!(read(&path, &["CamelCaseTitle"], 0).ends_with("\nkept\n"));
}

#[cfg(feature = "mcp")]
#[test]
fn doc_read_reports_invalid_targets_without_a_tool_error() {
    use crate::mcp_client;
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let bad = malformed_fingerprint();
    let other = write_text(
        dir.path(),
        "doc.md",
        &format!("# {bad}\nWRONG_OBJECT_729\n# 3-1\nWRONG_LINES\n# CamelCaseTitle\nkept\n"),
    );
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let mut read = |args| {
        let body = client.call("doc_read", &args);
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
        body.text
    };
    let path = handbook();
    let error = format!("@error fingerprint {bad} not valid: unknown word\n");
    for file in [path, other.as_path()] {
        assert_eq!(read(json!({"path": file, "sections": [bad]})), error);
    }
    assert_eq!(
        read(json!({"path": path, "sections": [bad, DAILY_FINGERPRINT]})),
        format!("{error}@section 73-210 state=same ## 日常使用\n")
    );
    assert_eq!(
        read(json!({"path": path, "sections": [format!("fp={bad}")]})),
        format!("@error fingerprint fp={bad} not valid: unknown word\n")
    );
    assert_eq!(
        read(json!({"path": other, "lines": [[3, 1]]})),
        "@error lines 3-1 not valid\n"
    );
    assert!(read(json!({"path": other, "sections": ["CamelCaseTitle"]})).ends_with("\nkept\n"));
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[test]
fn check_reports_not_found_for_a_rewritten_section() {
    let (dir, path) = readme_edited(|lines| {
        for (offset, line) in lines.iter_mut().enumerate().skip(72).take(138) {
            *line = format!("rewritten {offset}");
        }
    });
    let _keep = dir;
    let fingerprints = strings(&[DAILY_FINGERPRINT]);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(&path).unwrap();
    let result = doc
        .read(
            &ReadOptions::new().targets(&fingerprints),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.starts_with("@error section 73-210 not found\n@file 1-361 "),
        "a fingerprint not found brings the outline:\n{output}"
    );
    accept("check-not-found", &output);
}

/// Two alike `## Step` sections under one heading, with a third after them.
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
fn check_reports_both_candidates_when_a_fingerprint_is_not_unique() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "steps.md", TWIN_STEPS);
    let read_out = open(&path)
        .read(
            &ReadOptions::new().targets(&strings(&["Step"])),
            RenderOptions::new(),
        )
        .unwrap()
        .to_string();
    let second = fingerprint_on(&read_out, "@section 6-8 ").to_owned();
    let path = write_text(dir.path(), "steps.md", &format!("Intro.\n{TWIN_STEPS}"));
    let result = open(&path)
        .read(
            &ReadOptions::new().targets(&strings(&[&second])),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert_eq!(
        output,
        "\
@error section 6-8 not unique
@section 4-6 bytes=27 path=ambiguous # Setup > ## Step
@section 7-9 bytes=27 path=ambiguous # Setup > ## Step
",
        "neither is taken for being nearer, and no new fingerprint is given"
    );
}

/// Two releases, each with a `## Fixed` of its own.
const RELEASES: &str = "# 1.2.0\n## Fixed\nALPHA\n# 1.1.0\n## Fixed\nBETA\n";

#[test]
fn check_reports_same_with_parent_different_after_parent_rename() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "CHANGELOG.md", RELEASES);
    let read_out = open(&path)
        .read(
            &ReadOptions::new().targets(&strings(&["1.1.0 > Fixed"])),
            RenderOptions::new(),
        )
        .unwrap()
        .to_string();
    let fixed = first_fingerprint(&read_out).to_owned();
    assert_eq!(
        check_at(&path, &[&fixed], RenderOptions::new()),
        "@section 5-6 state=same # 1.1.0 > ## Fixed\n",
        "an unchanged parent is not marked"
    );
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        &RELEASES.replace("# 1.1.0", "# 1.1.1"),
    );
    for render in [RenderOptions::new(), RenderOptions::new().brief(true)] {
        assert_eq!(
            check_at(&path, &[&fixed], render),
            "@section 5-6 state=same parent=different # 1.1.1 > ## Fixed\n"
        );
    }
}

#[test]
fn check_includes_the_parent_path_only_for_repeated_changed_headings() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "CHANGELOG.md", RELEASES);
    let read_out = open(&path)
        .read(
            &ReadOptions::new().targets(&strings(&["1.1.0 > Fixed"])),
            RenderOptions::new(),
        )
        .unwrap()
        .to_string();
    let fixed = first_fingerprint(&read_out).to_owned();
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        &RELEASES.replace("BETA", "GAMMA"),
    );
    let changed =
        "@section 5-6 fp=MusEditRuneNordFineModuleQuantumFortExecTryingLayersFatal state=changed";
    let record = format!("{changed} # 1.1.0 > ## Fixed\n");
    assert_eq!(
        check_at(&path, &[&fixed], RenderOptions::new()),
        format!("{record}@text\n## Fixed\nGAMMA\n"),
        "the whole section is written under the record, its heading not leading back alone"
    );
    assert_eq!(
        check_at(&path, &[&fixed], RenderOptions::new().brief(true)),
        record
    );
    let path = write_text(
        dir.path(),
        "CHANGELOG.md",
        &RELEASES
            .replacen("## Fixed", "## Added", 1)
            .replace("BETA", "GAMMA"),
    );
    assert_eq!(
        check_at(&path, &[&fixed], RenderOptions::new()),
        format!("{changed}\n@text\n## Fixed\nGAMMA\n"),
        "the other Fixed renamed, the heading leads back alone"
    );
}

#[test]
fn check_prioritizes_changed_segments_over_unchanged_context() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    // The `@text` of the piece is charged with its lines, `@text 109-133`, before they are
    // read, and is written bare once they all are.
    let charged = |written: &str| written.len() + " 109-133".len();
    let check = |limit: usize| {
        check_at(
            &path,
            &[DAILY_FINGERPRINT],
            RenderOptions::new().limit(Some(u64::try_from(limit).unwrap())),
        )
    };
    let full = check_at(&path, &[DAILY_FINGERPRINT], RenderOptions::new());
    let is_unchanged = |line: &str| line.starts_with("107- ") || line.starts_with("135- ");
    let piece = lines_where(&full, |line| !is_unchanged(line));
    let piece_and_before = lines_where(&full, |line| !line.starts_with("135- "));
    assert_eq!(full.lines().count(), piece.lines().count() + 2);
    assert_eq!(check(charged(&full)), full);
    assert_eq!(check(charged(&piece_and_before)), piece_and_before);
    assert_eq!(
        check(charged(&piece)),
        piece,
        "the piece is whole, with no room left"
    );
    let cut = check(charged(&piece) - 1);
    assert!(cut.ends_with("@more text 133\n"), "{cut}");
    assert!(!cut.lines().any(is_unchanged), "{cut}");
}

#[test]
fn check_yields_context_space_to_other_read_targets() {
    let (dir, path) = with_line_119_changed();
    let _keep = dir;
    let targets = strings(&[DAILY_FINGERPRINT, "1"]);
    let read_with = |render: RenderOptions| {
        open(&path)
            .read(&ReadOptions::new().targets(&targets), render)
            .unwrap()
            .to_string()
    };
    let check = check_at(&path, &[DAILY_FINGERPRINT], RenderOptions::new());
    let full = read_with(RenderOptions::new());
    let line_one = full
        .strip_prefix(&check)
        .unwrap_or_else(|| panic!("the check comes first, as it is alone:\n{full}"));
    assert!(line_one.starts_with("@lines 1"), "{full}");
    let piece = lines_where(&check, |line| {
        !line.starts_with("107- ") && !line.starts_with("135- ")
    });
    // Each `@text` is charged with its lines, `@text 109-133` and `@text 1`, before they are
    // read, and is written bare once they all are.
    let charged = piece.len() + " 109-133".len() + line_one.len() + " 1".len();
    let limit = u64::try_from(charged).unwrap();
    assert_eq!(
        read_with(RenderOptions::new().limit(Some(limit))),
        format!("{piece}{line_one}"),
        "the unchanged lines give way to the target after them"
    );
}

const THIRTY: [&str; 30] = [
    "- 脚本开头写 `set -euo pipefail`，错误立刻停。",
    "- 用 `trap` 抓住 ERR，把失败的那条命令打出来。",
    "- 调试时打开 `set -x`，看实际展开后的命令。",
    "- `set -v` 打出原始输入，连注释也在里面。",
    "- 需要临时改目录就开一个子 shell：`(cd dir && cmd)`。",
    "- 括号里的工作路径出了子 shell 就还原。",
    "- 变量不存在时用 `${name:?message}` 直接报错退出。",
    "- 只要一个参数时写成 `input=${1:?usage: $0 file}`。",
    "- 空值用默认：`${name:-default}`。",
    "- 可选的第二个参数：`output=${2:-logfile}`。",
    "- 算术用 `$(( ... ))`，例如 `i=$(( (i + 1) % 5 ))`。",
    "- 序列写成 `{1..10}`，少打很多字。",
    "- 去掉后缀用 `${var%suffix}`，去掉前缀用 `${var#prefix}`。",
    "- `foo.pdf` 换成 txt：`${var%.pdf}.txt`。",
    "- 括号扩展一次写多个名字：`mv foo.{txt,pdf} dest/`。",
    "- 备份文件：`cp somefile{,.bak}`。",
    "- 建一棵目录：`mkdir -p test-{a,b,c}/sub-{1,2,3}`。",
    "- `<(cmd)` 把输出当成文件，给 `diff` 用。",
    "- 对比远程 hosts：`diff /etc/hosts <(ssh host cat /etc/hosts)`。",
    "- 整份脚本用大括号包起来，缺右括号就不执行。",
    "- 网上分享的脚本这样写，下不完整也不会跑起来。",
    "- 函数里的局部变量用 `local`，避免污染全局。",
    "- 数组用 `\"${arr[@]}\"` 展开，一项一项传。",
    "- `mapfile` 把文件读进数组，少自己拆行。",
    "- `read -r` 读一行，不加 `-r` 会吃掉反斜杠。",
    "- `printf` 代替 `echo`，格式自己定。",
    "- 退出码写在脚本末尾，0 是成功。",
    "- `[[ ]]` 做测试，不要用过时的 `[` 写法去比数字。",
    "- 通配没有匹配时，先 `shopt -s nullglob`。",
    "- 路径含空格时，变量一律加引号。",
];

fn basics_fingerprint() -> String {
    let output = read_section(handbook(), "基础");
    first_fingerprint(&output).to_owned()
}

fn read_section(path: &Path, heading: &str) -> String {
    let targets = strings(&[heading]);
    let doc = open(path);
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    result.to_string()
}

fn with_four_lines() -> (tempfile::TempDir, std::path::PathBuf) {
    readme_edited(|lines| {
        for (offset, line) in ADDED_FOUR.iter().enumerate() {
            lines.insert(57 + offset, (*line).to_owned());
        }
    })
}

fn with_line_119_changed() -> (tempfile::TempDir, std::path::PathBuf) {
    readme_edited(|lines| {
        CHANGED_LINE_119.clone_into(&mut lines[118]);
    })
}

fn readme_edited(edit: impl FnOnce(&mut Vec<String>)) -> (tempfile::TempDir, std::path::PathBuf) {
    let mut lines = lines_of(handbook());
    edit(&mut lines);
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "handbook.md", &join_lines(&lines));
    (dir, path)
}

/// The lines of `output` that `is_kept` holds for, each with its newline.
fn lines_where(output: &str, is_kept: impl Fn(&str) -> bool) -> String {
    let mut kept = String::with_capacity(output.len());
    for line in output.lines().filter(|line| is_kept(line)) {
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

fn check_readme(fingerprints: &[&str], render: RenderOptions) -> String {
    check_at(handbook(), fingerprints, render)
}

fn check_at(path: &Path, fingerprints: &[&str], render: RenderOptions) -> String {
    let fingerprints = strings(fingerprints);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let result = doc
        .read(&ReadOptions::new().targets(&fingerprints), render)
        .unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}
