// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Find: counts per pattern followed by a shared body in file order, with `N: ` for
//! hits and `N- ` for other lines of a short unit.

use std::fmt::Write as _;
use std::path::Path;

use fingerpost::{EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{
    assert_spec_example, body_lines, fixture, handbook, open, strings, write_text,
};
use crate::snapshot::accept;
use crate::spec_read::RELEASE_NOTES;

#[test]
fn find_writes_count_when_one_line_holds_two_places() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "twice.md", "sample and sample\nonce sample\n");
    let output = open(&path)
        .find(&FindOptions::new(&strings(&["sample"])), numbered())
        .unwrap()
        .to_string();
    assert!(
        output.starts_with("@pattern hits=2 count=3 sample match=inline\n"),
        "{output}"
    );
}

#[test]
fn find_scope_in_the_preface_matches_its_section_and_line() {
    let output = find(&["涵盖范围"], numbered());
    assert_eq!(
        output,
        "\
@pattern hits=1 涵盖范围 match=inline
@section 30-44 ## 前言
32: 涵盖范围：
"
    );
    accept("find-scope", &output);
}

#[test]
fn find_pipefail_writes_hits_with_context() {
    let output = find(&["pipefail"], numbered());
    assert_spec_example(
        &output,
        "\
@pattern hits=2 pipefail match=inline
@section 73-210 ## 日常使用
123: - 在 Bash 脚本中，使用 `set -x` 跟踪展开后的命令
124- ```bash
125:       set -euo pipefail
126-       trap
127- ```
",
    );
    assert_eq!(body_count(&output), 5);
    accept("find-pipefail", &output);
}

#[test]
fn find_pipe_groups_hits_across_three_sections() {
    let output = find(&["管道"], numbered());
    assert_spec_example(
        &output,
        "\
@pattern hits=3 管道 match=inline
@section 30-44 ## 前言
41: - 遇到不熟悉的开关或复杂组合时，建议先在小目录的副本上试跑，并用帮助文档确认参数和管道的实际作用，再用于正式环境。
@section 45-72 ## 基础
53: - 掌握标准输入、标准输出与标准错误的重定向写法，例如用 `>`、`>>`、`<` 控制数据流向，并用 `|` 将多条命令通过管道串起来按需加工。
@section 73-210 ## 日常使用
123: - 在 Bash 脚本中，使用 `set -x` 跟踪展开后的命令
124- ```bash
125-       set -euo pipefail
126-       trap
127- ```
",
    );
    assert_eq!(body_count(&output), 7);
    accept("find-pipe", &output);
}

#[test]
fn find_bash_writes_each_hit_line_once_and_no_neighbour() {
    let output = find(&["Bash"], numbered());
    assert!(
        output.starts_with("@pattern hits=16 count=19 Bash match=inline\n"),
        "{output}"
    );
    assert!(!output.contains("fingerprint="), "{output}");
    assert!(!output.contains("@lines"), "{output}");
    let numbers: Vec<&str> = body_lines(&output)
        .map(|line| line.split_once(": ").unwrap().0)
        .collect();
    assert_eq!(
        numbers,
        [
            "36", "47", "51", "57", "75", "77", "123", "131", "133", "145", "147", "191", "233",
            "305", "321", "353"
        ]
    );
    assert!(
        !output.contains("除了系统自带的基础命令"),
        "line 37 follows the hit on line 36 and is not written:\n{output}"
    );
    assert_eq!(output.matches("@section").count(), 7, "{output}");
}

#[test]
fn find_preface_hits_the_contents_and_the_heading() {
    let output = find(&["前言"], numbered());
    assert_eq!(
        output,
        "\
@pattern hits=2 count=3 前言 match=inline
@section 5-361 # 终端工作手册
9: - [前言](#前言)
@section 30-44 ## 前言
30: ## 前言
"
    );
    accept("find-preface", &output);
}

#[test]
fn find_pipe_brief_shows_the_hit_lines() {
    let output = find(&["管道"], numbered().brief(true));
    assert_spec_example(
        &output,
        "\
@pattern hits=3 管道 match=inline
41: - 遇到不熟悉的开关或复杂组合时，建议先在小目录的副本上试跑，并用帮助文档确认参数和管道的实际作用，再用于正式环境。
53: - 掌握标准输入、标准输出与标准错误的重定向写法，例如用 `>`、`>>`、`<` 控制数据流向，并用 `|` 将多条命令通过管道串起来按需加工。
123: - 在 Bash 脚本中，使用 `set -x` 跟踪展开后的命令
",
    );
    assert_eq!(body_count(&output), 3);
    assert!(!output.contains("@section"), "{output}");
    accept("find-pipe-brief", &output);
}

#[test]
fn find_bash_and_pipe_brief_deduplicates_shared_hit_lines() {
    let output = find(&["Bash", "管道"], numbered().brief(true));
    assert_spec_example(
        &output,
        "\
@pattern hits=16 count=19 Bash match=inline
@pattern hits=3 管道 match=inline seen=123
36: - 例子默认以交互式 Bash 为主，同时兼顾其他兼容 POSIX 的 shell 和常见的 Bash 运维脚本写法。
41: - 遇到不熟悉的开关或复杂组合时，建议先在小目录的副本上试跑，并用帮助文档确认参数和管道的实际作用，再用于正式环境。
47: - 先掌握 Bash 的基本概念与常用语法
53: - 掌握标准输入、标准输出与标准错误的重定向写法，例如用 `>`、`>>`、`<` 控制数据流向，并用 `|` 将多条命令通过管道串起来按需加工。
123: - 在 Bash 脚本中，使用 `set -x` 跟踪展开后的命令
",
    );
    accept("find-bash-pipe-brief", &output);
}

#[test]
fn find_pipe_brief_with_line_numbers_prefixes_hit_lines() {
    let output = find(&["管道"], numbered().brief(true));
    accept("find-pipe-brief-numbered", &output);
}

/// Without `-n`, `find` writes the lines `find -n` writes, each without its number.
#[test]
fn find_without_line_numbers_writes_the_lines_bare() {
    for brief in [false, true] {
        let with_numbers = find(&["管道", "Bash"], numbered().brief(brief));
        let bare = find(&["管道", "Bash"], RenderOptions::new().brief(brief));
        assert_ne!(bare, with_numbers, "brief {brief}");
        assert_eq!(bare, without_numbers(&with_numbers), "brief {brief}");
    }
    let output = find(&["pipefail"], RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@pattern hits=2 pipefail match=inline
@section 73-210 ## 日常使用
- 在 Bash 脚本中，使用 `set -x` 跟踪展开后的命令
```bash
      set -euo pipefail
      trap
```
",
    );
    assert_eq!(output, without_numbers(&find(&["pipefail"], numbered())));
}

/// `output` without the `N: ` or `N- ` that `find -n` writes before each line.
fn without_numbers(output: &str) -> String {
    output
        .split_inclusive('\n')
        .map(|line| {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            match line.as_bytes().get(digits..digits + 2) {
                Some(b": " | b"- ") if digits > 0 => &line[digits + 2..],
                _ => line,
            }
        })
        .collect()
}

#[test]
fn find_bash_stops_at_the_limit() {
    let output = find(&["Bash"], numbered().limit(Some(1500)));
    assert_spec_example(
        &output,
        "\
@pattern hits=16 count=19 Bash match=inline
@section 30-44 ## 前言
36: - 例子默认以交互式 Bash 为主，同时兼顾其他兼容 POSIX 的 shell 和常见的 Bash 运维脚本写法。
@section 45-72 ## 基础
47: - 先掌握 Bash 的基本概念与常用语法
51: - 学会如何使用 `man` 命令查阅手册
57: - 熟悉 Bash 里的作业控制
@section 73-210 ## 日常使用
75: - 在 Bash 交互会话里，善用 **Tab** 键自动补全命令
77: - 使用 `Ctrl-R` 反向搜索历史命令
@more text 123,131,133,145,147,191,233,305,321,353
",
    );
    assert!(output.len() <= 1500, "{}", output.len());
    accept("find-bash-limit", &output);
}

#[test]
fn find_reports_a_missing_word_without_a_similar_heading_and_a_missing_scope_with_one() {
    let patterns = strings(&["日常用法", "Bahs"]);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(handbook()).unwrap();
    let result = doc.find(&FindOptions::new(&patterns), numbered()).unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert_eq!(
        output,
        "\
@error pattern hits=0 日常用法 not found
@error pattern hits=0 Bahs not found
"
    );
    accept("find-missing", &output);

    let scoped = doc
        .find(&FindOptions::new(&patterns).section("日常用法"), numbered())
        .unwrap();
    assert!(scoped.has_failures());
    assert_eq!(
        scoped.to_string(),
        "@error section 日常用法 not found\n@similar section 73-210 ## 日常使用\n"
    );
}

#[test]
fn find_counts_a_pattern_found_nowhere_next_to_one_found() {
    let (output, failed) = find_result(&["zzqq", "涵盖范围"], numbered());
    assert!(failed);
    assert_eq!(
        output,
        "\
@error pattern hits=0 zzqq not found
@pattern hits=1 涵盖范围 match=inline
@section 30-44 ## 前言
32: 涵盖范围：
"
    );
}

#[test]
fn find_literal_backslash_names_the_unescaped_hits() {
    let output = find_result(&["Ctrl\\-"], numbered());
    assert!(output.1);
    assert_eq!(
        output.0,
        "\
@error pattern hits=0 Ctrl\\- not found: literal unless regex; without the \\ escapes: lines=57,77,79,83
"
    );
    accept("find-escaped", &output.0);
}

#[test]
fn find_escapes_a_missing_pattern_containing_a_newline() {
    let output = find_result(&["set -e\nset -u"], numbered());
    assert!(output.1);
    assert_eq!(
        output.0,
        "@error pattern hits=0 set -e\\nset -u not found\n"
    );
    accept("find-newline-pattern", &output.0);
}

/// A short table is one unit, including the header and the delimiter row.
#[test]
fn table_hit_includes_the_entire_short_table() {
    let output = find_fixture("window-table.md", "CarSpecs", false);
    assert_hit_lines(
        &output,
        "CarSpecs",
        1,
        "# Cars",
        "1-10",
        "5- | Name | Kind |\n6- | --- | --- |\n7: | CarSpecs | sedan |\n8- | CarVector | images |\n",
    );
    accept("find-window-table", &output);
}

/// A run of link definitions is one unit.
#[test]
fn link_definition_hit_includes_adjacent_definitions() {
    let output = find_fixture("window-link-definitions.md", "alpha", false);
    assert_eq!(
        output,
        "@pattern hits=1 count=2 alpha match=inline\n@section 1-8 # Refs\n5: [alpha]: https://example.com/alpha\n6- [beta]: https://example.com/beta\n"
    );
    accept("find-window-link-definitions", &output);
}

/// A folded paragraph stops before the next paragraph.
#[test]
fn wrapped_paragraph_hit_includes_the_rest_of_the_paragraph() {
    let output = find_fixture("window-paragraph.md", "token", false);
    assert_hit_lines(
        &output,
        "token",
        1,
        "# Note",
        "1-6",
        "3: The folded token sits\n4- on the second line of one paragraph.\n",
    );
    accept("find-window-paragraph", &output);
}

/// At the start of a long unit only the following neighbor is available.
#[test]
fn find_at_the_start_of_a_long_paragraph_includes_one_neighbor() {
    let output = find_fixture("window-long-paragraph.md", "token", false);
    assert_hit_lines(&output, "token", 1, "# Long", "1-35", "3: token\n4- line\n");
    accept("find-window-long-paragraph", &output);
}

/// `-r` changes how patterns match, not how hits are reported.
#[test]
fn find_regex_keeps_the_record_shape() {
    let name = "regex.md";
    let literal = find_fixture(name, "cat", false);
    let regex = find_fixture(name, "cat", true);
    assert_eq!(
        regex, literal,
        "literal and regex searches should report identical hits in the same format"
    );

    let output = find_fixture(name, "c.t", true);
    assert_hit_lines(
        &output,
        "c.t",
        2,
        "# Tools",
        "1-7",
        "3: use cat\n5: use cut\n",
    );
    accept("find-regex", &output);

    let (miss, failed) = find_result_at(&fixture(name), &["c.t"], false, numbered());
    assert!(failed, "a literal `c.t` is not in the file");
    assert_eq!(
        miss, "@error pattern hits=0 c.t not found\n",
        "a literal miss with no similar heading should produce one `@error` line with 0 hits"
    );
}

/// The find of one pattern in one section is the pattern with its count, the smallest
/// section, and `lines`. A colon marks a hit and a dash marks context.
fn assert_hit_lines(
    output: &str,
    pattern: &str,
    found_line_count: usize,
    heading: &str,
    section_lines: &str,
    lines: &str,
) {
    assert_eq!(
        output,
        format!(
            "@pattern hits={found_line_count} {pattern} match=inline\n@section {section_lines} {heading}\n{lines}"
        ),
        "the count, the smallest section and the lines found, each once:\n{output}"
    );
    assert!(!output.contains("fingerprint="), "{output}");
    let hits = body_lines(output)
        .filter(|line| {
            line.split_once(": ")
                .is_some_and(|(n, _)| n.parse::<u32>().is_ok())
        })
        .count();
    assert_eq!(hits, found_line_count, "{output}");
}

fn find_fixture(name: &str, pattern: &str, regex: bool) -> String {
    let (output, failed) = find_result_at(&fixture(name), &[pattern], regex, numbered());
    assert!(!failed, "{output}");
    output
}

fn find_in(text: &str, patterns: &[&str], render: RenderOptions) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "sample.md", text);
    let result = open(&path)
        .find(&FindOptions::new(&strings(patterns)), render)
        .unwrap();
    let output = result.to_string();
    assert!(!result.has_failures(), "{output}");
    assert_eq!(result.output_len(), output.len());
    output
}

#[test]
fn one_line_units_and_heading_hits_have_no_context() {
    let text = "other\n\nneedle\n\n# needle\nbefore\n- needle\n- another\n";
    assert_eq!(
        find_in(text, &["needle"], numbered()),
        "@pattern hits=3 needle match=inline\n3: needle\n\
         @section 5-8 # needle\n5: # needle\n7: - needle\n"
    );
}

#[test]
fn five_starts_get_an_eight_line_unit_but_six_do_not() {
    let five = "above\nhit\nhit\nhit\nhit\nhit\nbelow\nend\n";
    let six = "above\nhit\nhit\nhit\nhit\nhit\nhit\nend\n";
    assert_eq!(
        find_in(five, &["hit"], numbered()),
        "@pattern hits=5 hit match=inline\n1- above\n2: hit\n3: hit\n4: hit\n5: hit\n6: hit\n7- below\n8- end\n"
    );
    assert_eq!(
        find_in(six, &["hit"], numbered()),
        "@pattern hits=6 hit match=inline\n2: hit\n3: hit\n4: hit\n5: hit\n6: hit\n7: hit\n"
    );
}

#[test]
fn long_unit_shows_one_neighbor_on_each_side_of_a_wrapped_hit() {
    let text = "zero\none\ntwo\nbefore\nred\nblue\nafter\nseven\neight";
    assert_eq!(
        find_in(text, &["red blue"], numbered()),
        "@pattern hits=1 red blue match=wrapped\n4- before\n5: red\n6: blue\n7- after\n"
    );
}

#[test]
fn context_cannot_use_the_budget_of_a_hit_even_when_it_precedes_it() {
    let text = "# A\nfirst\r\nsecond\r\nneedle\r\nfourth\r\n# B\nother\n";
    let hit = "@pattern hits=1 needle match=inline\n@section 1-5 # A\n4: needle\n";
    for limit in [1, u64::try_from(hit.len()).unwrap()] {
        let render = numbered().limit(Some(limit));
        assert_eq!(find_in(text, &["needle"], render), hit);
    }
    assert_eq!(
        find_in(text, &["needle"], numbered()),
        "@pattern hits=1 needle match=inline\n@section 1-5 # A\n2- first\n3- second\n4: needle\n5- fourth\n"
    );
}

#[test]
fn copied_unit_can_be_edited_with_both_kinds_of_line_label() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "copy.md", "# A\nbefore\nneedle\nafter\n");
    let document = open(&path);
    let render = numbered();
    let found = document
        .find(&FindOptions::new(&strings(&["needle"])), render)
        .unwrap();
    let old = body_lines(&found.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(old, "2- before\n3: needle\n4- after");
    let new = old.replace("needle", "replacement");
    let result = document
        .edit(&EditOptions::new().edit(None, &old, &new), render)
        .unwrap();
    assert!(!result.has_failures(), "{result}");
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "# A\nbefore\nreplacement\nafter\n"
    );
}

#[test]
fn patterns_share_a_body_in_file_order_and_only_complete_lines_are_seen() {
    let text = "beta\nalpha beta\nalpha\n";
    for brief in [false, true] {
        let render = numbered().brief(brief);
        assert_eq!(
            find_in(text, &["alpha", "beta"], render),
            "@pattern hits=2 alpha match=inline\n@pattern hits=2 beta match=inline seen=2\n\
             1: beta\n2: alpha beta\n3: alpha\n"
        );
        let first = "@pattern hits=2 alpha match=inline\n@pattern hits=2 beta match=inline seen=1\n1: alpha beta\n";
        let limit = u64::try_from(first.len()).unwrap();
        assert_eq!(
            find_in(
                "alpha beta\nalpha beta\n",
                &["alpha", "beta"],
                render.limit(Some(limit))
            ),
            format!("{first}@more text 2\n@more text 2\n")
        );
    }
}

#[test]
fn tight_budget_gives_each_pattern_a_new_line_before_any_gets_a_second() {
    let shown =
        "@pattern hits=3 a match=inline\n@pattern hits=2 b match=inline seen=1\n1: a b\n4: b\n";
    let limit = u64::try_from(shown.len()).unwrap();
    let render = numbered().limit(Some(limit));
    assert_eq!(
        find_in("a b\na\na\nb\n", &["a", "b"], render),
        format!("{shown}@more text 2-3\n")
    );
}

#[test]
fn overflow_groups_unshown_starts_in_at_most_fifteen_sections() {
    let mut text = format!("# Lead\n{}", "hit\n".repeat(40));
    let mut more = String::new();
    for section in 0..17 {
        writeln!(text, "# S{section}\nhit\nhit").unwrap();
        if section < 15 {
            let first = 42 + 3 * section;
            writeln!(
                more,
                "@more section {first}-{} hits=2 # S{section}",
                first + 2
            )
            .unwrap();
        }
    }
    more.push_str("@more text 88-89,91-92\n");
    let output = find_in(&text, &["hit"], numbered());
    assert!(
        output.starts_with("@pattern hits=74 hit match=inline\n"),
        "{output}"
    );
    assert_eq!(body_count(&output), 40);
    assert_eq!(output.matches("@more section ").count(), 15);
    assert!(output.ends_with(&more), "{output}");
}

#[test]
fn section_overflow_counts_wrapped_starts_instead_of_their_physical_lines() {
    let text = format!(
        "# A\n{}# B\n{}",
        "red\nblue\n".repeat(20),
        "red\nblue\n".repeat(3)
    );
    let output = find_in(&text, &["red blue"], numbered());
    assert!(
        output.starts_with("@pattern hits=23 red blue match=wrapped\n"),
        "{output}"
    );
    assert_eq!(body_count(&output), 40);
    assert!(
        output.ends_with("@more section 42-48 hits=3 # B\n"),
        "{output}"
    );
}

#[test]
fn earlier_pattern_can_show_a_later_patterns_hit_beyond_its_cap() {
    let text = format!("{}hit shared\nhit\n", "hit\n".repeat(40));
    for brief in [false, true] {
        let output = find_in(&text, &["shared", "hit"], numbered().brief(brief));
        assert!(
            output.starts_with(
                "@pattern hits=1 shared match=inline\n@pattern hits=42 hit match=inline seen=41\n"
            ),
            "{output}"
        );
        assert!(
            output.ends_with("41: hit shared\n@more text 42\n"),
            "{output}"
        );
        assert_eq!(body_count(&output), 41);
    }
}

#[test]
fn long_multiline_match_does_not_restore_its_omitted_continuations_as_context() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("first\n{}last\n", "line\n".repeat(40));
    let path = write_text(dir.path(), "long.md", &text);
    let patterns = strings(&[r"(?s)first.*last"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns).regex(true), numbered())
        .unwrap();
    let output = result.to_string();
    assert_eq!(body_count(&output), 40, "{output}");
    assert!(output.ends_with("40: line\n@more text 41-42\n"), "{output}");
}

#[test]
fn missing_or_ambiguous_heading_prevents_the_search() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "headings.md",
        "# A first\nword\n# A second\nother\n",
    );
    let document = open(&path);
    let patterns = strings(&["word", "absent"]);
    for (heading, expected) in [
        ("ZZZZ", "@error section ZZZZ not found\n"),
        (
            "A",
            "@error section A not unique\n\
             @section 1-2 bytes=15 # A first\n\
             @section 3-4 bytes=17 # A second\n",
        ),
    ] {
        let result = document
            .find(
                &FindOptions::new(&patterns).section(heading),
                numbered().limit(Some(1)),
            )
            .unwrap();
        assert!(result.has_failures());
        assert_eq!(result.to_string(), expected);
        assert_eq!(result.output_len(), expected.len());
    }
}

#[test]
fn heading_in_plain_text_points_to_content_or_lines_and_searches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "guide.rst",
        "A Minimal Application\n---------------------\n\nword\n",
    );
    let document = open(&path);
    let patterns = strings(&["word"]);
    let expected = "@error section A Minimal Application not found: \
                    plain text has no headings; find by content or read lines\n";
    let result = document
        .find(
            &FindOptions::new(&patterns).section("A Minimal Application"),
            numbered(),
        )
        .unwrap();
    assert!(result.has_failures());
    assert_eq!(result.to_string(), expected);
    assert_eq!(result.output_len(), expected.len());
}

#[test]
fn ambiguous_paths_report_the_same_candidates_as_an_edit() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = strings(&["word"]);
    for (heading, text) in [
        ("Part", "# One\n## Part\nword\n# Two\n## Part\nother\n"),
        ("A > B", "# A > B\nword\n# A\n## B\nother\n"),
        ("Same", "# Same\nword\n# Same\nother\n"),
    ] {
        let path = write_text(dir.path(), "path.md", text);
        let document = open(&path);
        let render = numbered();
        let found = document
            .find(&FindOptions::new(&patterns).section(heading), render)
            .unwrap();
        let edited = document
            .edit(
                &EditOptions::new().edit(Some(heading), "word", "new"),
                render,
            )
            .unwrap();
        let output = found.to_string();
        assert!(found.has_failures() && edited.has_failures());
        assert_eq!(output, edited.to_string());
        assert!(output.starts_with(&format!("@error section {heading} not unique\n")));
        assert_eq!(output.matches("@section ").count(), 2);
        assert!(!output.contains("hits="));
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }
}

#[test]
fn heading_scopes_hits_and_misses_to_the_outer_match_and_its_children() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "nested.md",
        "# A\nword\n## A\nWord\n### Child\nword\n# B\nword\noutside\n",
    );
    let document = open(&path);
    let brief = numbered().brief(true);
    for (heading, expected) in [
        ("A", "@pattern hits=2 word match=inline\n2: word\n6: word\n"),
        ("## A", "@pattern hits=1 word match=inline\n6: word\n"),
        ("A > Child", "@pattern hits=1 word match=inline\n6: word\n"),
    ] {
        let patterns = strings(&["word"]);
        let result = document
            .find(&FindOptions::new(&patterns).section(heading), brief)
            .unwrap();
        assert!(!result.has_failures());
        assert_eq!(result.to_string(), expected);
    }
    let patterns = strings(&["outside", "WORD"]);
    let miss = document
        .find(&FindOptions::new(&patterns).section(Some("## A")), brief)
        .unwrap();
    assert!(miss.has_failures());
    assert_eq!(
        miss.to_string(),
        "@error pattern hits=0 outside not found in ## A\n\
         @error pattern hits=0 WORD not found in ## A\n\
         @similar pattern different case: lines=4,6\n"
    );
    let crossing = strings(&[r"word\n# B"]);
    let miss = document
        .find(&FindOptions::new(&crossing).regex(true).section("A"), brief)
        .unwrap();
    assert_eq!(
        miss.to_string(),
        "@error pattern hits=0 word\\n# B not found in A\n"
    );
}

#[test]
fn find_matches_a_phrase_across_one_line_break() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "wrapped.md",
        "# Notes\n\nThe quick brown fox jumps over\nthe lazy dog.\n",
    );
    let patterns = strings(&["jumps over the lazy"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns), numbered())
        .unwrap();
    let output = result.to_string();
    assert_eq!(
        output,
        "@pattern hits=1 jumps over the lazy match=wrapped\n\
         @section 1-4 # Notes\n\
         3: The quick brown fox jumps over\n\
         4: the lazy dog.\n"
    );
    assert!(!result.has_failures(), "{output}");
    assert_eq!(result.output_len(), output.len());
}

#[test]
fn wrapped_literals_stop_at_structural_boundaries_but_inline_hits_are_allowed() {
    let dir = tempfile::tempdir().unwrap();
    for (text, phrase) in [
        ("```sh\nleft\nright\n```\n", "left right"),
        ("~~~\nleft\nright\n~~~\n", "left right"),
        ("left\n```\nright\n```\n", "left ``` right"),
        ("| first | left\nright | second |\n", "left right"),
        (
            "first | left\n--- | ---\nright | last\n",
            "left --- | --- right",
        ),
        ("left\n\nright\n", "left right"),
        ("left \t\n\t \n  right\n", "left right"),
        ("# left\nright\n", "left right"),
        ("left\n# right\n", "left # right"),
        ("left\nright\n====\n", "left right"),
        ("left\n# middle\nright\n", "left # middle right"),
    ] {
        let path = write_text(dir.path(), "boundaries.md", text);
        let patterns = strings(&[phrase]);
        for brief in [false, true] {
            let result = open(&path)
                .find(&FindOptions::new(&patterns), numbered().brief(brief))
                .unwrap();
            let output = result.to_string();
            assert!(result.has_failures(), "{text:?}: {output}");
            assert!(
                output.starts_with("@error pattern hits=0 "),
                "{text:?}: {output}"
            );
            assert!(!output.contains("match="), "{text:?}: {output}");
        }
    }
    let path = write_text(
        dir.path(),
        "inline.md",
        "# left right\n```\nleft right\n```\n| left right |\n",
    );
    let result = open(&path)
        .find(
            &FindOptions::new(&strings(&["left right"])),
            numbered().brief(true),
        )
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@pattern hits=3 left right match=inline\n1: # left right\n3: left right\n5: | left right |\n"
    );
}

#[test]
fn phrases_take_tabs_indentation_crlf_and_one_break_per_gap() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "gaps.md",
        "a.b \t\r\n\tc+\n  [d]\naxB c+ [d]\na.b\t  c+ [d]\n",
    );
    let patterns = strings(&["a.b c+ [d]", "a.b\tc+"]);
    for brief in [false, true] {
        let result = open(&path)
            .find(&FindOptions::new(&patterns), numbered().brief(brief))
            .unwrap();
        let output = result.to_string();
        assert!(!result.has_failures(), "{output}");
        let context = if brief { "" } else { "4- axB c+ [d]\n" };
        assert_eq!(
            output,
            format!(
                "@pattern hits=2 a.b c+ [d] match=inline lines=5 match=wrapped lines=1\n\
             @pattern hits=2 a.b\tc+ match=inline lines=5 match=wrapped lines=1 seen=1-2,5\n\
             1: a.b \t\n2: \tc+\n3:   [d]\n{context}5: a.b\t  c+ [d]\n"
            )
        );
        assert_eq!(result.output_len(), output.len());
    }
}

#[test]
fn regex_counts_start_lines_and_writes_all_covered_lines_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "spans.md", "a\na\na\n# Middle\nend\n");
    let patterns = strings(&[r"a\na", r"a\n# Middle\nend", "^end$", r"^a$"]);
    let result = open(&path)
        .find(
            &FindOptions::new(&patterns).regex(true),
            numbered().brief(true),
        )
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@pattern hits=2 a\\na match=wrapped\n\
         @pattern hits=1 a\\n# Middle\\nend match=wrapped seen=3\n\
         @pattern hits=1 ^end$ match=inline seen=5\n\
         @pattern hits=3 ^a$ match=inline seen=1-3\n\
         1: a\n2: a\n3: a\n4: # Middle\n5: end\n"
    );
}

#[test]
fn different_case_suggests_bounded_lines_without_changing_hits() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "case.md",
        "Needle NEEDLE\nskip\nNEEDLE\nNeedle\nNeedle\nNeedle\nNeedle\nNeedle\nNeedle\nNeedle\n",
    );
    let patterns = strings(&["needle"]);
    let document = open(&path);
    for brief in [false, true] {
        let result = document
            .find(&FindOptions::new(&patterns), numbered().brief(brief))
            .unwrap();
        assert!(result.has_failures());
        let output = result.to_string();
        assert_eq!(
            output,
            "@error pattern hits=0 needle not found\n@similar pattern different case: lines=1,3-9\n"
        );
        assert_eq!(result.output_len(), output.len());
        let regex = document
            .find(
                &FindOptions::new(&patterns).regex(true),
                numbered().brief(brief),
            )
            .unwrap();
        assert_eq!(
            regex.to_string(),
            "@error pattern hits=0 needle not found\n"
        );
    }
}

#[test]
fn case_only_lines_stay_with_their_pattern() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "case.md", "Blue blue\nMoon\nBLUE\nMoon\n");
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = strings(&["blue", "moon", "Blue"]);
    for brief in [false, false, true] {
        let result = document
            .find(
                &FindOptions::new(&patterns),
                numbered().brief(brief).limit(Some(4096)),
            )
            .unwrap();
        let context = if brief {
            ""
        } else {
            "2- Moon\n3- BLUE\n4- Moon\n"
        };
        assert_eq!(
            result.to_string(),
            format!(
                "@pattern hits=1 blue match=inline\n\
             @error pattern hits=0 moon not found\n@similar pattern different case: lines=2,4\n\
             @pattern hits=1 Blue match=inline seen=1\n1: Blue blue\n{context}"
            )
        );
    }
}

#[test]
fn wrapped_case_suggestions_do_not_replace_exact_hits_or_cross_fences() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "case.md",
        "```\nBlue\nMoon\n```\nBlue\nMoon\nblue sky\nBLUE SKY\n",
    );
    let patterns = strings(&["blue moon", "blue sky"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns), numbered())
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@error pattern hits=0 blue moon not found\n\
         @similar pattern different case: lines=5\n\
         @pattern hits=1 blue sky match=inline\n\
         1- ```\n2- Blue\n3- Moon\n4- ```\n5- Blue\n6- Moon\n7: blue sky\n8- BLUE SKY\n"
    );
}

#[test]
fn wrapped_literals_honor_the_existing_case_and_word_flags() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "flags.md",
        "xALPHA\nBETA\nALPHA\nBETAx\nAlpha\nBETA\n",
    );
    let patterns = strings(&["alpha beta"]);
    let result = open(&path)
        .find(
            &FindOptions::new(&patterns)
                .ignore_case(true)
                .whole_word(true),
            numbered(),
        )
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@pattern hits=1 alpha beta match=wrapped\n1- xALPHA\n2- BETA\n3- ALPHA\n4- BETAx\n5: Alpha\n6: BETA\n"
    );
}

#[test]
fn overlapping_phrase_can_start_after_a_case_variant_on_the_same_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "overlap.md", "Ab ab ab\nab\n");
    let patterns = strings(&["ab ab"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns), numbered())
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@pattern hits=1 ab ab match=inline lines=1 match=wrapped lines=1\n\
         1: Ab ab ab\n2: ab\n"
    );
}

#[test]
fn wrapped_continuations_count_towards_the_text_limit_not_hits() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "many.md", &"red\nblue\n".repeat(21));
    let patterns = strings(&["red blue"]);
    for brief in [false, true] {
        let result = open(&path)
            .find(&FindOptions::new(&patterns), numbered().brief(brief))
            .unwrap();
        let output = result.to_string();
        assert!(
            output.starts_with("@pattern hits=21 red blue match=wrapped\n"),
            "{output}"
        );
        assert_eq!(body_count(&output), 40);
        assert!(
            output.ends_with("39: red\n40: blue\n@more text 41-42\n"),
            "{output}"
        );
    }
}

#[test]
fn omitted_wrapped_lines_are_summarized_only_when_two_runs_would_be_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let patterns = strings(&["red", "red blue"]);
    for (count, ending) in [
        (66, ",190-191,193-194,196-197\n"),
        (67, ",190-191,…,199-200 hits=66 next=193\n"),
    ] {
        let path = write_text(dir.path(), "many.md", &"red\nblue\n\n".repeat(count));
        let result = open(&path)
            .find(&FindOptions::new(&patterns), numbered().limit(Some(1)))
            .unwrap();
        let output = result.to_string();
        assert!(output.ends_with(ending), "{output}");
        assert_eq!(output.len(), result.output_len());
    }
}

#[test]
fn omitted_wrapped_lines_still_count_only_match_starts() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "many.md", &"red\nblue\n\n".repeat(100));
    let patterns = strings(&["red blue"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns), numbered().limit(Some(4096)))
        .unwrap();
    let output = result.to_string();
    assert!(
        output.starts_with("@pattern hits=100 red blue match=wrapped\n"),
        "{output}"
    );
    assert!(output.contains("@more text 61-62,64-65,"), "{output}");
    assert!(
        output.ends_with(",…,298-299 hits=80 next=253\n"),
        "{output}"
    );
    assert_eq!(output.len(), result.output_len());

    let patterns = strings(&["red", "red blue"]);
    let shared = open(&path)
        .find(&FindOptions::new(&patterns), numbered().limit(Some(1)))
        .unwrap();
    let output = shared.to_string();
    assert!(
        output.contains("@pattern hits=100 red blue match=wrapped seen=1\n1: red\n"),
        "{output}"
    );
    assert!(output.contains("@more text 2,4-5,"), "{output}");
    assert!(
        output.ends_with(",…,298-299 hits=99 next=193\n"),
        "{output}"
    );
    assert_eq!(output.len(), shared.output_len());

    let separate = write_text(
        dir.path(),
        "separate.md",
        &format!("first\n{}", "red\nblue\n\n".repeat(100)),
    );
    let patterns = strings(&["first", "red blue"]);
    let cut = open(&separate)
        .find(&FindOptions::new(&patterns), numbered().limit(Some(1)))
        .unwrap();
    let output = cut.to_string();
    assert!(output.contains("@more pattern 2-3,5-6,"), "{output}");
    assert!(
        output.ends_with(",…,299-300 hits=100 next=194 red blue match=wrapped\n"),
        "{output}"
    );
    assert_eq!(output.len(), cut.output_len());

    let path = write_text(dir.path(), "cut.md", "a\nred\nblue\n");
    let patterns = strings(&["a", "red blue"]);
    let result = open(&path)
        .find(&FindOptions::new(&patterns), numbered().limit(Some(35)))
        .unwrap();
    assert_eq!(
        result.to_string(),
        "@pattern hits=1 a match=inline\n1: a\n@more pattern 2-3 hits=1 red blue match=wrapped\n"
    );
}

#[test]
fn empty_pattern_is_still_invalid_in_either_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "empty.md", "line\n");
    let patterns = strings(&["", "with space"]);
    for regex in [false, true] {
        let error = open(&path)
            .find(&FindOptions::new(&patterns).regex(regex), numbered())
            .unwrap_err();
        assert_eq!(error.to_string(), "pattern cannot be empty");
    }
}

#[test]
fn find_with_whole_appends_matching_sections_after_hits() {
    let readme = handbook();
    let (with, plain) = find_both(readme, &["涵盖范围"], None, numbered());
    assert_eq!(
        with,
        format!("{plain}{}", read_headings(readme, &["前言"], None))
    );
    assert_spec_example(
        &with,
        "\
@pattern hits=1 涵盖范围 match=inline
@section 30-44 ## 前言
32: 涵盖范围：
@section 30-44 fp=SubsetWearRichardTriggerByeKnightMissingParShapesLamSteveJoel
@text
## 前言

涵盖范围：
",
    );
    accept("find-scope-sections", &with);

    let (with, plain) = find_both(readme, &["管道"], None, numbered());
    let three = read_headings(readme, &["前言", "基础", "日常使用"], None);
    assert_eq!(with, format!("{plain}{three}"));
    assert_eq!(with.matches(" fp=").count(), 3, "{with}");
}

#[test]
fn find_with_whole_prints_each_matching_section_once() {
    let readme = handbook();
    let (with, plain) = find_both(readme, &["pipefail"], None, numbered());
    assert_eq!(
        with,
        format!("{plain}{}", read_headings(readme, &["日常使用"], None))
    );
    assert_eq!(with.matches(" fp=").count(), 1, "{with}");
    // The heading of "前言" is a hit inside "终端工作手册", which holds it whole.
    let (with, plain) = find_both(readme, &["前言"], None, numbered());
    assert_eq!(
        with,
        format!("{plain}{}", read_headings(readme, &["终端工作手册"], None))
    );
    assert!(!with.contains("@section 30-44 fp="), "{with}");
}

#[test]
fn find_with_whole_shares_the_output_limit_between_hits_and_sections() {
    let readme = handbook();
    let limited = numbered().limit(Some(1500));
    let (with, plain) = find_both(readme, &["前言"], None, limited);
    let rest = u64::try_from(1500 - plain.len()).unwrap();
    let section = read_headings(readme, &["终端工作手册"], Some(rest));
    assert!(section.starts_with("@section 5-361\n@text 5-"), "{section}");
    assert!(!section.contains(" fp="), "{section}");
    // The heading of "前言" is a hit of its own: it leaves the list of the degraded parent
    // and, the output cut in the parent's own body, follows it as its own `@more section`.
    let preface = "@more section 30-44 bytes=942 ## 前言\n";
    assert_eq!(section.matches(preface).count(), 1, "{section}");
    assert_eq!(
        with,
        format!("{plain}{}{preface}", section.replace(preface, ""))
    );

    // With room for the parent's own body, "前言" follows it whole.
    let (with, plain) = find_both(readme, &["前言"], None, numbered().limit(Some(4000)));
    assert_spec_example(
        &with,
        "\
@pattern hits=2 count=3 前言 match=inline
@section 5-361 # 终端工作手册
9: - [前言](#前言)
@section 30-44 ## 前言
30: ## 前言
@section 5-361
@text 5-29
# 终端工作手册
@more section 45-72 bytes=2378 ## 基础
@more section 73-210 bytes=10838 ## 日常使用
@more section 357-361 bytes=201 ## 附录
@section 30-44 fp=SubsetWearRichardTriggerByeKnightMissingParShapesLamSteveJoel
@text
## 前言
",
    );
    let parent = read_headings(readme, &["终端工作手册"], Some(4000));
    let own = parent
        .split_once("@more section 30-44 bytes=942 ## 前言\n")
        .map(|(before, after)| format!("{before}{after}"))
        .unwrap();
    assert_eq!(
        with,
        format!("{plain}{own}{}", read_headings(readme, &["前言"], None))
    );
    assert!(!with.contains("@more section 30-44"), "{with}");

    let (with, plain) = find_both(readme, &["管道"], None, numbered().limit(Some(6000)));
    assert_spec_example(
        &with,
        "\
@pattern hits=3 管道 match=inline
@section 30-44 ## 前言
@section 45-72 ## 基础
@section 73-210 ## 日常使用
@section 30-44 fp=SubsetWearRichardTriggerByeKnightMissingParShapesLamSteveJoel
@text
## 前言
@section 45-72 fp=TorrentLiteralFanSonFactWisBalUrbanRaidHariEncodingWidth
@text
## 基础
@section 73-210
@text 73-92
## 日常使用
@more text 93-210
",
    );
    let records: Vec<&str> = with
        .strip_prefix(plain.as_str())
        .unwrap()
        .lines()
        .filter(|line| line.starts_with('@'))
        .collect();
    assert_eq!(
        records,
        [
            "@section 30-44 fp=SubsetWearRichardTriggerByeKnightMissingParShapesLamSteveJoel",
            "@text",
            "@section 45-72 fp=TorrentLiteralFanSonFactWisBalUrbanRaidHariEncodingWidth",
            "@text",
            "@section 73-210",
            "@text 73-92",
            "@more text 93-210",
        ]
    );
    assert!(with.len() <= 6000, "{}", with.len());
}

/// A guide, lines 1-37, whose own body holds `close` and `guide`, with three subsections:
/// "Open", lines 3-33, holds neither and is long enough that the guide does not fit whole
/// under the limits below; "Close", lines 34-35, and "Write", lines 36-37, hold `close`.
const CLOSE_GUIDE_HEAD: &str = "# Guide\nRead the guide, then close it.\n## Open\n";
const CLOSE_GUIDE_TAIL: &str = "## Close\nCall close once.\n## Write\nWrite, then close.\n";

/// The guide followed by `after`.
fn close_guide(dir: &Path, after: &str) -> std::path::PathBuf {
    let mut text = String::from(CLOSE_GUIDE_HEAD);
    for n in 1..=30 {
        writeln!(text, "open line {n}").unwrap();
    }
    text.push_str(CLOSE_GUIDE_TAIL);
    text.push_str(after);
    write_text(dir, "guide.md", &text)
}

/// What the guide degraded to its own body writes, with one `@more section` for each of
/// `listed`, its direct subsections not given on their own.
fn degraded_guide(listed: &[&str]) -> String {
    let mut text =
        String::from("@section 1-37\n@text 1-2\n# Guide\nRead the guide, then close it.\n");
    for heading in listed {
        let more = match *heading {
            "Open" => "@more section 3-33 bytes=389 ## Open\n",
            "Write" => "@more section 36-37 bytes=28 ## Write\n",
            _ => panic!("{heading}"),
        };
        text.push_str(more);
    }
    text
}

/// `read` of a section written whole as the limit is charged for it: the `@text` record is
/// planned with the lines of the section before they are read.
fn planned(section: &str) -> String {
    let (record, rest) = section.split_once('\n').unwrap();
    let lines = record
        .strip_prefix("@section ")
        .and_then(|record| record.split_once(' '))
        .map(|(lines, _)| lines)
        .unwrap();
    let rest = rest.strip_prefix("@text\n").unwrap();
    format!("{record}\n@text {lines}\n{rest}")
}

/// The bytes the limit is charged for `plain` followed by `parts`: a `@more` record written
/// after a cut is not charged.
fn charged(plain: &str, parts: &[&str]) -> u64 {
    let text = parts.concat();
    let more: usize = text
        .lines()
        .filter(|line| line.starts_with("@more "))
        .map(|line| line.len() + 1)
        .sum();
    u64::try_from(plain.len() + text.len() - more).unwrap()
}

#[test]
fn find_with_whole_omits_subsections_already_included_in_a_full_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = close_guide(dir.path(), "");
    let guide = read_headings(&path, &["Guide"], None);
    let (with, plain) = find_both(&path, &["close"], None, numbered());
    assert!(
        plain.contains("@section 34-35 ## Close\n35: Call close once.\n"),
        "{plain}"
    );
    assert_eq!(with, format!("{plain}{guide}"));
    let exact = charged(&plain, &[&planned(&guide)]);
    let (with, plain) = find_both(&path, &["close"], None, numbered().limit(Some(exact)));
    assert_eq!(with, format!("{plain}{guide}"));
    assert_eq!(with.matches(" fp=").count(), 1, "{with}");
    let over = find_sections(&path, &["close"], exact - 1);
    assert!(
        over.starts_with(&format!("{plain}{}", degraded_guide(&["Open"]))),
        "{over}"
    );
}

#[test]
fn find_with_whole_returns_matching_subsection_after_truncated_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = close_guide(dir.path(), "");
    let guide = read_headings(&path, &["Guide"], None);
    let close = read_headings(&path, &["Close"], None);
    let (_, plain) = find_both(&path, &["guide", "once"], None, numbered());
    assert!(plain.contains("@section 34-35 ## Close\n"), "{plain}");
    let degraded = degraded_guide(&["Open", "Write"]);
    let limit = charged(&plain, &[&degraded, &planned(&close)]);
    assert!(limit < charged(&plain, &[&planned(&guide)]), "{limit}");
    let (with, plain) = find_both(
        &path,
        &["guide", "once"],
        None,
        numbered().limit(Some(limit)),
    );
    assert_eq!(with, format!("{plain}{degraded}{close}"));
    assert!(close.starts_with("@section 34-35 fp="), "{close}");
}

#[test]
fn find_with_whole_fits_matching_subsections_into_the_remaining_budget() {
    let dir = tempfile::tempdir().unwrap();
    let path = close_guide(dir.path(), "");
    let close = read_headings(&path, &["Close"], None);
    let write = read_headings(&path, &["Write"], None);
    let (_, plain) = find_both(&path, &["close"], None, numbered());
    let degraded = degraded_guide(&["Open"]);
    let all = charged(&plain, &[&degraded, &planned(&close), &planned(&write)]);
    let cases = [
        (all, format!("{close}{write}")),
        (
            all - 1,
            format!("{close}@section 36-37\n@text 36\n## Write\n@more text 37\n"),
        ),
        (
            charged(&plain, &[&degraded, &planned(&close)]),
            format!("{close}@more section 36-37 bytes=28 ## Write\n"),
        ),
        (
            charged(&plain, &[&degraded]),
            "@more section 34-35 bytes=26 ## Close\n@more section 36-37 bytes=28 ## Write\n"
                .to_owned(),
        ),
    ];
    for (limit, rest) in cases {
        let with = find_sections(&path, &["close"], limit);
        assert_eq!(with, format!("{plain}{degraded}{rest}"), "{limit}");
        assert!(charged("", &[&with]) <= limit, "{limit}: {with}");
    }
}

#[test]
fn find_with_whole_summarizes_later_sections_after_a_truncated_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = close_guide(dir.path(), "# After\nclose after.\n");
    let close = read_headings(&path, &["Close"], None);
    let write = read_headings(&path, &["Write"], None);
    let after = read_headings(&path, &["After"], None);
    let guide = read_headings(&path, &["Guide"], None);
    let (with, plain) = find_both(&path, &["close"], None, numbered());
    assert!(
        plain.ends_with("@section 38-39 # After\n39: close after.\n"),
        "{plain}"
    );
    assert_eq!(with, format!("{plain}{guide}{after}"));
    let degraded = degraded_guide(&["Open"]);
    let room = charged(
        &plain,
        &[
            &degraded,
            &planned(&close),
            &planned(&write),
            &planned(&after),
        ],
    );
    let with = find_sections(&path, &["close"], room);
    assert_eq!(
        with,
        format!("{plain}{degraded}{close}{write}@more section 38-39 bytes=21 # After\n")
    );
}

#[test]
fn find_with_whole_summarizes_siblings_after_the_innermost_truncated_section() {
    let dir = tempfile::tempdir().unwrap();
    let big = "x".repeat(500);
    let path = write_text(
        dir.path(),
        "nested.md",
        &format!("# Root\nneedle\n## Inner\nneedle\n### Big\n{big}\n## Last\nneedle\n"),
    );
    let (with, plain) = find_both(&path, &["needle"], None, numbered().limit(Some(410)));
    assert_eq!(
        with,
        format!(
            "{plain}@section 1-8\n@text 1-2\n# Root\nneedle\n\
             @section 3-6\n@text 3-4\n## Inner\nneedle\n@more section 5-6 bytes=509 ### Big\n\
             @more section 7-8 bytes=15 ## Last\n"
        )
    );
}

#[test]
fn find_with_whole_summarizes_parent_and_matching_children_when_full() {
    let dir = tempfile::tempdir().unwrap();
    let path = close_guide(dir.path(), "");
    let bytes = std::fs::metadata(&path).unwrap().len();
    let (_, plain) = find_both(&path, &["close"], None, numbered());
    let with = find_sections(&path, &["close"], charged(&plain, &[]));
    assert_eq!(
        with,
        format!(
            "{plain}@more section 1-37 bytes={bytes} # Guide\n\
             @more section 34-35 bytes=26 ## Close\n@more section 36-37 bytes=28 ## Write\n"
        )
    );
}

/// The output of `find` of `patterns` with the sections of its hits under `limit`.
fn find_sections(path: &Path, patterns: &[&str], limit: u64) -> String {
    find_both(path, patterns, None, numbered().limit(Some(limit))).0
}

#[test]
fn find_with_whole_reports_each_omitted_section_at_the_limit() {
    let readme = handbook();
    let (plain, _) = find_result(&["pipefail", "管道"], numbered());
    for extra in [0, 10] {
        let limit = u64::try_from(plain.len() + extra).unwrap();
        let (with, plain) = find_both(
            readme,
            &["pipefail", "管道"],
            None,
            numbered().limit(Some(limit)),
        );
        assert_eq!(
            with,
            format!(
                "{plain}@more section 30-44 bytes=942 ## 前言\n\
                 @more section 45-72 bytes=2378 ## 基础\n\
                 @more section 73-210 bytes=10838 ## 日常使用\n"
            )
        );
    }
}

#[test]
fn find_with_whole_respects_scope_and_keeps_sections_for_partial_matches() {
    let readme = handbook();
    let (with, plain) = find_both(readme, &["pipefail", "管道"], Some("日常使用"), numbered());
    assert_eq!(
        with,
        format!("{plain}{}", read_headings(readme, &["日常使用"], None))
    );
    let (with, plain) = find_both(readme, &["pipefail", "zzz"], None, numbered());
    assert!(
        plain.contains("@error pattern hits=0 zzz not found\n"),
        "{plain}"
    );
    assert_eq!(
        with,
        format!("{plain}{}", read_headings(readme, &["日常使用"], None))
    );
    let (with, plain) = find_both(readme, &["zzz"], None, numbered());
    assert_eq!(with, plain);
}

#[test]
fn find_with_whole_skips_headingless_hits_and_brief_output() {
    let note = fixture("no-headings.txt");
    let (with, plain) = find_both(&note, &["paragraph"], None, numbered());
    assert_eq!(with, plain);
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "preamble.md",
        "word before\n\n# Part\nword inside\n",
    );
    let (with, plain) = find_both(&path, &["word"], None, numbered());
    let part = read_headings(&path, &["Part"], None);
    assert!(part.ends_with("\n@text\n# Part\nword inside\n"), "{part}");
    assert_eq!(with, format!("{plain}{part}"));
    let brief = numbered().brief(true);
    let (with, plain) = find_both(handbook(), &["管道"], None, brief);
    assert_eq!(with, plain);
    let (with, plain) = find_both(handbook(), &["管道"], Some("日常使用"), brief);
    assert_eq!(with, plain);
}

#[test]
fn find_with_whole_identifies_repeated_headings_by_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "releases.md", RELEASE_NOTES);
    let (with, plain) = find_both(&path, &["lib second"], None, numbered());
    let second = "\
@section 13-14 fp=SeeingVpnFeetLouisIanSorryStampedAdvancedUntilMillDiagonalNum path=ambiguous # Lib > ## Fixed
@text
## Fixed
- lib second fix
";
    assert_eq!(with, format!("{plain}{second}"));
    assert!(
        read_headings(&path, &["Fixed"], None).ends_with(second),
        "the section is given as reading its heading gives it"
    );
    let plain = find_both(&path, &["notes"], None, numbered()).1;
    let limit = u64::try_from(plain.len() + 60).unwrap();
    assert_eq!(
        find_sections(&path, &["notes"], limit),
        format!(
            "{plain}\
@section 4-7 # App > ## Notes
@text 4-5
## Notes
app notes
@more section 6-7 bytes=24 # App > ## Notes > ### Upgrade
@more section 15-18 bytes=43 # Lib > ## Notes
"
        ),
        "a degraded section keeps its path, charged under the limit"
    );
}

#[test]
fn find_with_whole_preserves_plain_output_for_files_without_headings() {
    let text = "Standup, Monday\n\nZhao: the release branch is cut.\n\
                Tests pass on Linux and macOS.\n\nOkafor: the installer still fails on\n\
                Windows when the path has spaces.\nThe fix needs a new quoting rule,\n\
                a test for paths with spaces,\na note in the changelog,\n\
                and a second look at the uninstaller,\nwhich may have the same bug.\n\
                Expect it by Thursday; until then\nthe release waits for this fix.\n";
    for name in ["standup.txt", "standup.rst", "standup.md"] {
        let dir = tempfile::tempdir().unwrap();
        let path = write_text(dir.path(), name, text);
        for limit in [None, Some(200)] {
            let render = numbered().limit(limit);
            let (with, plain) = find_both(&path, &["release"], None, render);
            assert!(
                plain.contains("14: the release waits for this fix.\n"),
                "{plain}"
            );
            assert_eq!(with, plain, "{name} {limit:?}");
        }
    }
}

/// What `find` of `patterns`, within `heading` if given, writes for the file at `path`, with the
/// sections of the hits and without, checked against `output_len` and each other's failures.
fn find_both(
    path: &Path,
    patterns: &[&str],
    heading: Option<&str>,
    render: RenderOptions,
) -> (String, String) {
    let patterns = strings(patterns);
    let document = open(path);
    let options = FindOptions::new(&patterns).section(heading);
    let plain = document.find(&options, render).unwrap();
    let with = document.find(&options.whole(true), render).unwrap();
    assert_eq!(with.has_failures(), plain.has_failures());
    let text = with.to_string();
    assert_eq!(with.output_len(), text.len());
    (text, plain.to_string())
}

/// What `read` of `headings` writes for the file at `path` under `limit`.
fn read_headings(path: &Path, headings: &[&str], limit: Option<u64>) -> String {
    let headings = strings(headings);
    open(path)
        .read(
            &ReadOptions::new().sections(&headings),
            RenderOptions::new().limit(limit),
        )
        .unwrap()
        .to_string()
}

/// The render options of `find -n`, which these examples show.
fn numbered() -> RenderOptions {
    RenderOptions::new().line_number(true)
}

fn find(patterns: &[&str], render: RenderOptions) -> String {
    let (output, failed) = find_result(patterns, render);
    assert!(!failed);
    output
}

fn find_result(patterns: &[&str], render: RenderOptions) -> (String, bool) {
    find_result_at(handbook(), patterns, false, render)
}

fn find_result_at(
    path: &Path,
    patterns: &[&str],
    regex: bool,
    render: RenderOptions,
) -> (String, bool) {
    let patterns = strings(patterns);
    let doc = open(path);
    let result = doc
        .find(&FindOptions::new(&patterns).regex(regex), render)
        .unwrap();
    (result.to_string(), result.has_failures())
}

fn body_count(output: &str) -> usize {
    body_lines(output).count()
}
