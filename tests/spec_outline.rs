// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Outline output when `read` has no target.

use fingerpost::{Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{fixture, handbook, open};
use crate::snapshot::accept;

const WHOLE_FILE: &str = "\
@file 1-361 bytes=26128 handbook.md
@block 1-3 bytes=344 🧭 终端工作手册（自建测试语料：…
@section 5-361 bytes=25783 # 终端工作手册
@section 30-44 bytes=942 ## 前言
@section 45-72 bytes=2378 ## 基础
@section 73-210 bytes=10838 ## 日常使用
@section 211-242 bytes=2447 ## 文件与文本处理
@section 243-262 bytes=1531 ## 系统排错
@section 263-280 bytes=1090 ## 常用单行命令
@section 281-302 bytes=1632 ## 进阶技巧
@section 303-314 bytes=769 ## macOS 备忘
@section 315-340 bytes=1524 ## Windows 备忘
@section 341-350 bytes=473 ## 延伸阅读
@section 351-356 bytes=394 ## 使用说明
@section 357-361 bytes=201 ## 附录
@more sections=3 blocks=0
";

const LIMIT_300: &str = "\
@file 1-361 bytes=26128 handbook.md
@block 1-3 bytes=344 🧭 终端工作手册（自建测试语料：…
@section 5-361 bytes=25783 # 终端工作手册
@section 30-44 bytes=942 ## 前言
@section 45-72 bytes=2378 ## 基础
@section 73-210 bytes=10838 ## 日常使用
@more sections=12 blocks=0
";

#[test]
fn handbook_outline_lists_two_heading_levels_and_counts_omitted_sections() {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(handbook()).unwrap();
    let result = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    assert!(!result.has_failures());
    let output = result.to_string();
    assert_eq!(output, WHOLE_FILE, "default handbook outline");
    assert_eq!(section_count(&output), 13, "the title and its 12 chapters");
    assert!(output.contains("## 附录\n"), "{output}");
    assert!(
        !output.contains("### "),
        "third level stays in @more:\n{output}"
    );
    accept("outline-handbook", &output);
}

#[test]
fn limited_outline_reports_omitted_sections_after_the_last_visible_heading() {
    let doc = open(handbook());
    let result = doc
        .read(&ReadOptions::new(), RenderOptions::new().limit(Some(300)))
        .unwrap();
    assert!(!result.has_failures());
    let output = result.to_string();
    assert_eq!(output, LIMIT_300, "handbook outline with a 300-byte limit");
    accept("outline-handbook-limit", &output);
}

#[test]
fn file_with_no_headings_lists_blocks() {
    let path = fixture("no-headings.txt");
    let doc = open(&path);
    let result = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    assert!(!result.has_failures());
    let output = result.to_string();
    assert!(output.lines().any(|line| line.starts_with("@file")));
    assert!(output.lines().any(|line| line.starts_with("@block")));
    assert!(
        !output.lines().any(|line| line.starts_with("@section")),
        "a text file has no headings: {output}"
    );
    accept("file-no-headings", &output);
}

#[test]
fn outline_lists_each_repeated_changelog_heading() {
    let doc = open(&fixture("CHANGELOG.md"));
    let result = doc
        .read(&ReadOptions::new().depth(Some(3)), RenderOptions::new())
        .unwrap();
    let output = result.to_string();
    let fixed = output
        .lines()
        .filter(|line| line.ends_with(" ### Fixed"))
        .count();
    assert_eq!(fixed, 3, "three identical Fixed headings: {output}");
}

fn section_count(output: &str) -> usize {
    output
        .lines()
        .filter(|line| line.starts_with("@section"))
        .count()
}
