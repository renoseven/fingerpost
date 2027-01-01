// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading sections and line ranges with `read`.

use std::path::Path;

use fingerpost::{DocumentOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{
    DAILY_FINGERPRINT, assert_spec_example, body_lines, fingerprint_on, first_fingerprint, fixture,
    handbook, join_lines, lines_of, open, strings, write_text,
};
use crate::snapshot::accept;

const FIXED_ONE: &str = "IgnoringUberDnsLucChairBassFlatAttemptMuchBelowWarpKim";
const FIXED_TWO: &str = "ContractHarryLanJustinPercentFredFeedFloridaMeasuredGapJulyStopping";
const FIXED_THREE: &str =
    "IconVectorControlsSlugInviteTreesFormMetadataReallyAcceptedJulieRegister";

/// Heading marks distinguish `## Same` from its parent `# Same`.
#[test]
fn read_uses_heading_marks_to_disambiguate_levels() {
    let path = fixture("heading-levels.md");
    let marked = read_at(&path, &["## Same"], None, RenderOptions::new());
    assert!(!marked.contains("@error"), "{marked}");
    assert!(
        marked.starts_with("@section 5-7 fp="),
        "expected the level-2 section on lines 5-7:\n{marked}"
    );
    assert_eq!(
        marked.split_once("@text\n").unwrap().1,
        "## Same\n\nlevel two body\n"
    );
    assert!(
        !marked.contains("level one body"),
        "the level-2 section should exclude its parent's body:\n{marked}"
    );
    accept("read-heading-level", &marked);

    let outer = read_at(&path, &["# Same"], None, RenderOptions::new());
    assert!(!outer.contains("@error"), "{outer}");
    assert!(
        outer.starts_with("@section 1-7 fp="),
        "expected the level-1 section on lines 1-7:\n{outer}"
    );
    assert!(
        outer.contains("level one body") && outer.contains("level two body"),
        "the level-1 section includes the nested section:\n{outer}"
    );
}

#[test]
fn long_line_is_written_in_full() {
    let path = fixture("long-line.md");
    let output = read_at(&path, &["1-999999"], None, RenderOptions::new());
    let full = "This sentence is long enough that the outline shortens the block name and the read command still writes the entire sentence.";
    assert!(
        body_lines(&output).any(|line| line == full),
        "the read writes the whole line"
    );
    accept("file-long-line-read", &output);
}

#[test]
fn read_preface_returns_the_section_with_its_fingerprint() {
    let output = read_readme(&["前言"], None, RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@section 30-44 fp=SubsetWearRichard…LamSteveJoel
@text
## 前言

涵盖范围：
",
    );
    accept("read-preface", &output);
}

#[test]
fn read_changelog_version_matches_by_its_first_word() {
    let output = read_changelog(&["1.1.0"], None, RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@section 11-18 fp=HocPsalmKev…YearAccuracy
@text
## 1.1.0

### Added
- jump to a section by title

### Fixed
- empty headings crashed the outline

",
    );
    assert_eq!(output.lines().count(), 10);
    accept("read-changelog-version", &output);
}

#[test]
fn repeated_changelog_headings_get_distinct_fingerprints_and_parent_paths() {
    let output = read_changelog(&["Fixed"], None, RenderOptions::new());
    let expected = format!(
        "\
@section 8-10 fp={FIXED_ONE} ## 1.2.0 > ### Fixed
@text
### Fixed
- search also matched words inside code blocks

@section 16-18 fp={FIXED_TWO} ## 1.1.0 > ### Fixed
@text
### Fixed
- empty headings crashed the outline

@section 21-22 fp={FIXED_THREE} ## 1.0.0 > ### Fixed
@text
### Fixed
- a BOM at the start hid the first heading
"
    );
    assert_eq!(
        output, expected,
        "fingerprints and paths for all three Fixed sections"
    );
    accept("read-changelog-fixed", &output);

    let fingerprint = fingerprint_on(&output, "@section 16-18");
    assert_eq!(fingerprint, FIXED_TWO);
    let one = read_changelog(&[fingerprint], None, RenderOptions::new());
    assert_eq!(
        one, "@section 16-18 state=same ## 1.1.0 > ### Fixed\n",
        "a fingerprint of a section that is the same is one line, with minimal unique path"
    );
    accept("read-changelog-fixed-one", &one);
}

#[test]
fn read_without_a_target_is_the_outline() {
    let doc = open(handbook());
    let result = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    assert!(!result.has_failures());
    let output = result.to_string();
    assert_eq!(
        output,
        "\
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
",
        "{output}"
    );
    assert_eq!(body_lines(&output).count(), 0, "{output}");
    assert!(output.len() < 2000, "not the whole file:\n{output}");
    accept("read-no-target", &output);
}

#[test]
fn read_returns_the_requested_line_range_with_its_enclosing_heading() {
    let output = read_readme(&["145-159"], None, RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@lines 145-159 ## 日常使用
@text
- 了解 Bash 中的“here documents”，例如 `cat <<EOF ...`
",
    );
    accept("read-lines", &output);
}

#[test]
fn read_returns_the_daily_use_fingerprint_and_complete_section() {
    let output = read_readme(&["日常使用"], None, RenderOptions::new());
    assert!(output.starts_with(&format!(
        "@section 73-210 fp={DAILY_FINGERPRINT}\n@text\n## 日常使用\n"
    )));
    assert_eq!(body_lines(&output).count(), 138);
    accept("read-daily", &output);
}

#[test]
fn read_reports_moved_without_repeating_text_after_lines_are_inserted() {
    let fingerprint = daily_fingerprint();
    let (dir, path) = readme_with(|lines| {
        for (offset, line) in ADDED_FOUR.iter().enumerate() {
            lines.insert(57 + offset, (*line).to_owned());
        }
    });
    let _keep = dir;
    let output = read_at(&path, &[&fingerprint], None, RenderOptions::new());
    assert_spec_example(
        &output,
        "@section 77-214 fp=AllocateNation…IdeRecently state=moved ## 日常使用\n",
    );
    assert_eq!(
        output.lines().count(),
        1,
        "a moved section is one line, without its text"
    );
    accept("read-daily-moved", &output);
}

#[test]
fn brief_read_returns_only_the_requested_line() {
    let output = read_readme(&["125"], None, RenderOptions::new().brief(true));
    assert_eq!(output, "      set -euo pipefail\n");
    accept("read-brief-line", &output);
}

#[test]
fn read_returns_a_heading_and_its_stale_fingerprint_as_one_section() {
    let fingerprint = daily_fingerprint();
    let (dir, path) = readme_with(|lines| {
        let index = lines
            .iter()
            .position(|line| line.starts_with("- 在 Bash 交互会话里，善用 **Tab**"))
            .unwrap();
        lines[index] = "- 在 Bash 中，按 **Tab** 补全参数。".to_owned();
    });
    let _keep = dir;
    let doc = open(&path);
    let headings = strings(&["日常使用"]);
    let fingerprints = [fingerprint];
    let render = RenderOptions::new();
    let section = doc
        .read(&ReadOptions::new().sections(&headings), render)
        .unwrap()
        .to_string();
    let (range, new_fingerprint) = section
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("@section "))
        .and_then(|rest| rest.split_once(" fp="))
        .unwrap();
    let check = format!("@section {range} fp={new_fingerprint} state=changed ## 日常使用\n");
    let mixed = doc
        .read(
            &ReadOptions::new().sections(&[headings.as_slice(), &fingerprints].concat()),
            render,
        )
        .unwrap();
    assert!(!mixed.has_failures(), "{}", mixed.to_string());
    assert_eq!(mixed.to_string(), format!("{section}{check}"));
    // The same targets the other way round: the fingerprint first, so nothing has been
    // written when it is settled and it keeps its change; the heading after it writes the
    // section whole.
    let check_only = doc
        .read(&ReadOptions::new().sections(&fingerprints), render)
        .unwrap()
        .to_string();
    let reversed = doc
        .read(
            &ReadOptions::new()
                .sections(&fingerprints)
                .targets(&headings),
            render,
        )
        .unwrap();
    assert_eq!(reversed.to_string(), format!("{check_only}{section}"));
}

/// The lines of a document whose only heading is `# Root` on line 1, its body a paragraph
/// of one numbered line and a blank line for each number, so the section is large enough
/// for the fingerprint to tell its segments and a changed paragraph is one of them:
/// 162 lines in all.
fn root_lines(body: usize) -> Vec<String> {
    let mut lines = vec![String::from("# Root"), String::new()];
    for number in 2..=body {
        lines.push(format!(
            "line {number:02} of the root section with filler words to fill it out"
        ));
        lines.push(String::new());
    }
    lines
}

/// Writes `lines` as `root.md` in a new temporary directory the caller keeps, and the
/// fingerprint of its Root section.
fn root_file(lines: &[String]) -> (tempfile::TempDir, std::path::PathBuf, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "root.md", &join_lines(lines));
    let fingerprint =
        first_fingerprint(&read_at(&path, &["Root"], None, RenderOptions::new())).to_owned();
    (dir, path, fingerprint)
}

#[test]
fn fingerprint_before_a_heading_keeps_its_change_when_the_limit_cuts_the_heading() {
    let (dir, path, fingerprint) = root_file(&root_lines(81));
    let _keep = dir;
    // Rewrite the paragraph on line 129 in the same width, so the check tells the changed
    // block; the section keeps its heading and place, so the fingerprint is stale.
    let mut lines = root_lines(81);
    let changed = "line 65 of the ROOT section with filler words to fill it out";
    lines[128] = changed.to_owned();
    std::fs::write(&path, join_lines(&lines)).unwrap();
    let fingerprints = [fingerprint];
    let mixed = open(&path)
        .read(
            &ReadOptions::new()
                .sections(&fingerprints)
                .targets(&strings(&["Root"])),
            RenderOptions::new().limit(Some(1900)),
        )
        .unwrap();
    let text = mixed.to_string();
    assert!(text.contains("state=changed"), "{text}");
    assert!(
        text.contains(changed),
        "the change is written even though the heading read after it is cut:\n{text}"
    );
    assert!(
        text.contains("@more text"),
        "the heading read is cut:\n{text}"
    );
}

#[test]
fn lines_target_takes_a_change_away_only_when_it_gives_the_whole_section() {
    let (dir, path, fingerprint) = root_file(&root_lines(81));
    let _keep = dir;
    let mut lines = root_lines(81);
    let changed = "line 65 of the ROOT section with filler words to fill it out".to_owned();
    lines[128] = changed.clone();
    std::fs::write(&path, join_lines(&lines)).unwrap();
    let fingerprints = [fingerprint];
    let check_only = open(&path)
        .read(
            &ReadOptions::new().sections(&fingerprints),
            RenderOptions::new(),
        )
        .unwrap()
        .to_string();
    let block = check_only
        .lines()
        .find_map(|line| {
            line.strip_prefix("@block ")
                .and_then(|rest| rest.split_once(' ').map(|(range, _)| range))
        })
        .unwrap_or_else(|| panic!("the check tells the changed block:\n{check_only}"));
    let read_lines = |lines: &str| {
        open(&path)
            .read(
                &ReadOptions::new()
                    .lines(&strings(&[lines]))
                    .targets(&fingerprints),
                RenderOptions::new(),
            )
            .unwrap()
            .to_string()
    };
    let partial = read_lines(block);
    assert!(partial.contains("state=changed"), "{partial}");
    assert_eq!(
        partial.matches(&changed).count(),
        2,
        "a run of the changed block alone does not take the change away:\n{partial}"
    );
    let whole = read_lines("1-162");
    assert!(whole.contains("state=changed"), "{whole}");
    assert_eq!(
        whole.matches(&changed).count(),
        1,
        "the run of the whole section takes the change away, so it is written once:\n{whole}"
    );
}

#[test]
fn fingerprint_before_a_degraded_heading_keeps_its_change() {
    let mut lines = vec![String::from("# Root"), String::new()];
    for number in 2..=20 {
        lines.push(format!(
            "line {number:02} of the root body with filler words to fill it out"
        ));
        lines.push(String::new());
    }
    lines.push(String::from("## Sub"));
    lines.push(String::new());
    for number in 1..=60 {
        lines.push(format!(
            "line {number:02} of the sub body with filler words to fill it out"
        ));
        lines.push(String::new());
    }
    let (dir, path, fingerprint) = root_file(&lines);
    let _keep = dir;
    let changed = "line 20 of the ROOT body with filler words to fill it out";
    lines[38] = changed.to_owned();
    std::fs::write(&path, join_lines(&lines)).unwrap();
    let fingerprints = [fingerprint];
    let mixed = open(&path)
        .read(
            &ReadOptions::new()
                .sections(&fingerprints)
                .targets(&strings(&["Root"])),
            RenderOptions::new().limit(Some(3200)),
        )
        .unwrap();
    let text = mixed.to_string();
    assert!(
        text.contains("@more section 41-162"),
        "the whole section does not fit, so the heading read degrades:\n{text}"
    );
    assert!(text.contains("state=changed"), "{text}");
    assert_eq!(
        text.matches(changed).count(),
        2,
        "its own body is not the whole section, so the change stays written:\n{text}"
    );
}

#[test]
fn fingerprint_of_another_section_keeps_its_change_beside_a_heading_read() {
    let fingerprint = daily_fingerprint();
    let (dir, path) = readme_with(|lines| {
        let index = lines
            .iter()
            .position(|line| line.starts_with("- 在 Bash 交互会话里，善用 **Tab**"))
            .unwrap();
        lines[index] = "- 在 Bash 中，按 **Tab** 补全参数。".to_owned();
    });
    let _keep = dir;
    let doc = open(&path);
    let fingerprints = [fingerprint];
    let read_result = doc
        .read(
            &ReadOptions::new().sections(&[strings(&["前言"]).as_slice(), &fingerprints].concat()),
            RenderOptions::new(),
        )
        .unwrap();
    let output = read_result.to_string();
    assert!(
        output.contains("## 前言"),
        "the heading read is unaffected by the fingerprint:\n{output}"
    );
    assert!(
        output.contains("- 在 Bash 中，按 **Tab** 补全参数。"),
        "the change of the section no heading reads is written:\n{output}"
    );
}

#[test]
fn read_depth_zero_keeps_the_sections_own_body() {
    let output = read_readme(&["终端工作手册"], Some(0), RenderOptions::new());
    assert_spec_example(
        &output,
        "\
@section 5-361
@text 5-29
# 终端工作手册
@more section 30-44 bytes=942 ## 前言
@more section 45-72 bytes=2378 ## 基础
",
    );
    let more = output
        .lines()
        .filter(|line| line.starts_with("@more section"))
        .count();
    assert!(
        more > 2,
        "every subsection is a `@more section`, got {more}"
    );
    accept("read-depth-zero", &output);
}

#[test]
fn numbered_read_prefixes_each_requested_line() {
    let output = read_readme(&["145-159"], None, RenderOptions::new().line_number(true));
    assert_spec_example(
        &output,
        "\
@lines 145-159 ## 日常使用
@text
145: - 了解 Bash 中的“here documents”，例如 `cat <<EOF ...`
",
    );
    accept("read-lines-numbered", &output);
}

#[test]
fn limited_read_omits_the_fingerprint_of_a_truncated_section() {
    let output = read_readme(&["日常使用"], None, RenderOptions::new().limit(Some(6000)));
    assert!(
        !output.contains(" fp="),
        "a section cut at the limit is not given whole, so it has no fingerprint:\n{output}"
    );
    assert_spec_example(
        &output,
        "\
@section 73-210
@text 73-152
## 日常使用

- 在 Bash 交互会话里，善用 **Tab** 键自动补全命令
@more text 153-210
",
    );
    assert!(
        !body_lines(&output).any(|line| line.starts_with("## 文件与文本处理")),
        "lines past the cutoff are not written"
    );
    accept("read-daily-limit", &output);
}

#[test]
fn read_shares_the_byte_limit_across_two_sections() {
    let output = read_readme(
        &["基础", "日常使用"],
        None,
        RenderOptions::new().limit(Some(12000)),
    );
    assert_spec_example(
        &output,
        "\
@section 45-72 fp=TorrentLiteralFan…EncodingWidth
@text
## 基础

- 先掌握 Bash 的基本概念与常用语法
@section 73-210
@text 73-194
## 日常使用

- 在 Bash 交互会话里，善用 **Tab** 键自动补全命令
@more text 195-210
",
    );
    accept("read-two-sections-limit", &output);
}

#[test]
fn read_suggests_a_similar_heading_and_returns_the_outline_on_a_miss() {
    let targets = strings(&["日常用法"]);
    let doc = open(handbook());
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    let outline = doc
        .read(&ReadOptions::new().depth(Some(16)), RenderOptions::new())
        .unwrap();
    let expected = format!(
        "@error section 日常用法 not found\n\
         @similar section 73-210 bytes=10838 ## 日常使用\n\
         {outline}"
    );
    assert_eq!(output, expected);
    accept("read-missing-heading", &output);
}

#[test]
fn read_suggests_content_search_or_line_ranges_for_plain_text_headings() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "guide.rst",
        "A Minimal Application\n---------------------\n\nword\n",
    );
    let doc = open(&path);
    let result = doc
        .read(
            &ReadOptions::new().sections(&strings(&["A Minimal Application"])),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    let outline = doc
        .read(&ReadOptions::new().depth(Some(16)), RenderOptions::new())
        .unwrap();
    assert_eq!(
        output,
        format!(
            "@error section A Minimal Application not found: \
             plain text has no headings; find by content or read lines\n{outline}"
        )
    );
    assert_eq!(result.output_len(), output.len());
}

#[test]
fn read_keeps_found_sections_and_names_the_missing_heading() {
    let headings = strings(&["前言", "日常用法"]);
    let doc = open(handbook());
    let result = doc
        .read(
            &ReadOptions::new().sections(&headings),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.contains("\n涵盖范围：\n"),
        "the section of `前言` is read:\n{output}"
    );
    assert!(
        output.contains("@error section 日常用法 not found\n"),
        "the output names `日常用法` in @error section:\n{output}"
    );
    let similar: Vec<&str> = output
        .lines()
        .filter(|line| line.starts_with("@similar section "))
        .collect();
    assert!(!similar.is_empty() && similar.len() <= 3, "{similar:?}");
    assert_eq!(
        similar[0],
        "@similar section 73-210 bytes=10838 ## 日常使用"
    );
    assert_eq!(
        output.matches("\n@file ").count(),
        1,
        "fallback outline is attached once after all targets:\n{output}"
    );
}

#[test]
fn read_reports_a_rewritten_section_missing_by_fingerprint() {
    let fingerprint = daily_fingerprint();
    let (dir, path) = readme_with(|lines| {
        for (offset, line) in lines.iter_mut().enumerate().skip(72).take(138) {
            *line = format!("rewritten {offset}");
        }
    });
    let _keep = dir;
    let targets = strings(&[&fingerprint]);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(&path).unwrap();
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.starts_with("@error section 73-210 not found\n@file 1-361 "),
        "a fingerprint not found brings the outline:\n{output}"
    );
    accept("read-section-not-found", &output);
}

#[test]
fn unmatched_fingerprint_does_not_fall_back_to_heading_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "words.md",
        &format!("# Changelog\n\n## {FIXED_TWO}\n\nbody\n"),
    );
    let targets = strings(&[FIXED_TWO]);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(&path).unwrap();
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.starts_with("@error section 16-18 not found\n@file 1-5 "),
        "the words are a fingerprint, not found, and the outline follows:\n{output}"
    );
}

#[test]
fn read_treats_words_without_fingerprint_shape_as_a_heading() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "words.md",
        "# Changelog\n\n## KidsLitColShiftSemGrammarArchMake\n\nbody\n",
    );
    let output = read_at(
        &path,
        &["KidsLitColShiftSemGrammarArchMake"],
        None,
        RenderOptions::new(),
    );
    assert!(
        output.starts_with("@section 3-5 fp=")
            && output.contains("\n@text\n## KidsLitColShiftSemGrammarArchMake\n"),
        "{output}"
    );
}

#[test]
fn unique_nested_heading_output_does_not_add_parent_path() {
    use fingerpost::{EditOptions, FindOptions};

    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "unique.md",
        "# Outer Guide\nintro\n## Unique Inner\nneedle line\n### Leaf\nleaf body\n",
    );
    let doc = open(&path);
    let render = RenderOptions::new();

    // Read by line number
    let lines = doc
        .read(&ReadOptions::new().lines(&strings(&["4"])), render)
        .unwrap();
    assert!(!lines.has_failures());
    assert!(
        lines.to_string().starts_with("@lines 4 ## Unique Inner\n"),
        "{lines}"
    );
    assert!(!lines.to_string().contains("Outer Guide >"), "{lines}");

    // Similar heading on miss
    let missed = doc
        .read(
            &ReadOptions::new().sections(&strings(&["Unique Innez"])),
            render,
        )
        .unwrap();
    assert!(missed.has_failures());
    assert!(
        missed
            .to_string()
            .contains("@similar section 3-6 bytes=47 ## Unique Inner\n"),
        "{missed}"
    );
    assert!(!missed.to_string().contains("Outer Guide >"), "{missed}");

    // Degraded @more section
    let degraded = doc
        .read(
            &ReadOptions::new().sections(&strings(&["Outer Guide"])),
            RenderOptions::new().limit(Some(40)),
        )
        .unwrap();
    assert!(
        degraded
            .to_string()
            .contains("@more section 3-6 bytes=47 ## Unique Inner\n"),
        "{degraded}"
    );
    assert!(
        !degraded.to_string().contains("Outer Guide >"),
        "{degraded}"
    );

    // Verification state=same
    let full = read_at(&path, &["Unique Inner"], None, render);
    let fp = first_fingerprint(&full).to_owned();
    let checked = doc
        .read(&ReadOptions::new().sections(&[fp]), render)
        .unwrap();
    assert_eq!(
        checked.to_string(),
        "@section 3-6 state=same ## Unique Inner\n"
    );

    // Find section label (shared rendering)
    let found = doc
        .find(&FindOptions::new(&strings(&["needle"])), render)
        .unwrap();
    assert!(
        found.to_string().contains("@section 3-6 ## Unique Inner\n"),
        "{found}"
    );
    assert!(!found.to_string().contains("Outer Guide >"), "{found}");

    // Edit failure @lines label
    let edited = doc
        .edit(
            &EditOptions::new().edit(None, "needle lime", "fixed"),
            render,
        )
        .unwrap();
    assert!(edited.has_failures());
    assert!(
        edited.to_string().contains("## Unique Inner\n")
            || edited.to_string().contains("@lines 3-4\n"),
        "{edited}"
    );
    assert!(!edited.to_string().contains("Outer Guide >"), "{edited}");
}

#[test]
fn duplicate_subsections_use_minimal_unique_path_that_round_trips() {
    use fingerpost::{EditOptions, FindOptions};

    let dir = tempfile::tempdir().unwrap();
    let text = "\
# Service A
## API
### Errors
err-a1
## Dedicated
### Errors
err-a2
# Service B
## API
### Errors
err-b1
";
    let path = write_text(dir.path(), "dup.md", text);
    let doc = open(&path);
    let render = RenderOptions::new();

    // Minimal unique path: 2 ancestors for Service A > API > Errors, only 1 ancestor for
    // Dedicated > Errors (since Dedicated is unique).
    let line_a1 = doc
        .read(&ReadOptions::new().lines(&strings(&["4"])), render)
        .unwrap()
        .to_string();
    assert!(
        line_a1.starts_with("@lines 4 # Service A > ## API > ### Errors\n"),
        "{line_a1}"
    );
    assert!(!line_a1.contains("path=ambiguous"), "{line_a1}");

    let line_a2 = doc
        .read(&ReadOptions::new().lines(&strings(&["7"])), render)
        .unwrap()
        .to_string();
    assert!(
        line_a2.starts_with("@lines 7 ## Dedicated > ### Errors\n"),
        "{line_a2}"
    );
    assert!(!line_a2.contains("# Service A >"), "{line_a2}");

    // Round-trip: every emitted minimal unique path resolves back to that exact section in
    // both read (`sections`) and edit (`section`).
    for (emitted_path, expected_body, expected_line) in [
        ("# Service A > ## API > ### Errors", "err-a1", "3-4"),
        ("## Dedicated > ### Errors", "err-a2", "6-7"),
        ("# Service B > ## API > ### Errors", "err-b1", "10-11"),
    ] {
        let reread = doc
            .read(
                &ReadOptions::new().sections(&[emitted_path.to_owned()]),
                render,
            )
            .unwrap();
        assert!(!reread.has_failures(), "{emitted_path}: {reread}");
        let reread_text = reread.to_string();
        assert!(
            reread_text.starts_with(&format!("@section {expected_line} fp=")),
            "{emitted_path}: {reread_text}"
        );
        assert!(
            reread_text.contains(expected_body),
            "{emitted_path}: {reread_text}"
        );

        let fp = first_fingerprint(&reread_text).to_owned();
        let checked = doc
            .read(&ReadOptions::new().sections(&[fp]), render)
            .unwrap()
            .to_string();
        assert_eq!(
            checked,
            format!("@section {expected_line} state=same {emitted_path}\n")
        );

        let copy_path = write_text(dir.path(), "dup-edit.md", text);
        let edit_result = open(&copy_path)
            .edit(
                &EditOptions::new().edit(Some(emitted_path), expected_body, "REPLACED"),
                render,
            )
            .unwrap();
        assert!(!edit_result.has_failures(), "{emitted_path}: {edit_result}");
    }

    // Find section label goes through shared rendering and carries minimal unique path.
    let found_err = doc
        .find(&FindOptions::new(&strings(&["err-a2"])), render)
        .unwrap()
        .to_string();
    assert!(
        found_err.contains("@section 6-7 ## Dedicated > ### Errors\n"),
        "{found_err}"
    );
}

#[test]
fn same_parent_duplicate_subsections_mark_path_ambiguous_except_in_outline() {
    use fingerpost::FindOptions;

    let dir = tempfile::tempdir().unwrap();
    let text = "# Release\n## Fixed\nfix-one\n## Fixed\nfix-two\n";
    let path = write_text(dir.path(), "same-parent.md", text);
    let doc = open(&path);
    let render = RenderOptions::new();

    let line_fix1 = doc
        .read(&ReadOptions::new().lines(&strings(&["3"])), render)
        .unwrap()
        .to_string();
    assert!(
        line_fix1.starts_with("@lines 3 path=ambiguous # Release > ## Fixed\n"),
        "{line_fix1}"
    );

    let miss_fix = doc
        .read(&ReadOptions::new().sections(&strings(&["Fixez"])), render)
        .unwrap();
    assert!(miss_fix.has_failures());
    let miss_fix_text = miss_fix.to_string();
    assert!(
        miss_fix_text.contains(
            "@error section Fixez not found\n\
             @similar section 2-3 bytes=17 path=ambiguous # Release > ## Fixed\n\
             @similar section 4-5 bytes=17 path=ambiguous # Release > ## Fixed\n"
        ),
        "{miss_fix_text}"
    );

    let found_fix = doc
        .find(&FindOptions::new(&strings(&["fix-one"])), render)
        .unwrap()
        .to_string();
    assert!(
        found_fix.contains("@section 2-3 path=ambiguous # Release > ## Fixed\n"),
        "{found_fix}"
    );

    // Whole-document outline tree does NOT add parent prefixes or path=ambiguous.
    let outline = doc
        .read(&ReadOptions::new().depth(Some(2)), render)
        .unwrap()
        .to_string();
    assert!(!outline.contains(" > "), "{outline}");
    assert!(!outline.contains("path=ambiguous"), "{outline}");
    assert!(
        outline.contains("@section 2-3 bytes=17 ## Fixed\n"),
        "{outline}"
    );
    assert!(
        outline.contains("@section 4-5 bytes=17 ## Fixed\n"),
        "{outline}"
    );
}

/// Two releases: `# App` with `## Fixed`, `## Notes` (and `### Upgrade` under it) and the one
/// `## Usage`; `# Lib` on line 10 with two `## Fixed` and a `## Notes` of its own.
pub const RELEASE_NOTES: &str = "\
# App
## Fixed
- app fix
## Notes
app notes
### Upgrade
app upgrade
## Usage
run it
# Lib
## Fixed
- lib fix
## Fixed
- lib second fix
## Notes
lib notes
### Upgrade
lib upgrade
";

const APP_FIXED_WHOLE: &str = "\
@section 2-3 fp=UnableEquipProjectGestureDrinkSorryMethodsFlyMovedDodMerchantBall # App > ## Fixed
@text
## Fixed
- app fix
";

const LIB_FIXED_WHOLE: &str = "\
@section 11-12 fp=PayGameCodPrepAniFabStampedPerhapsWakeLamReverseCash path=ambiguous # Lib > ## Fixed
@text
## Fixed
- lib fix
";

const LIB_SECOND_FIXED_WHOLE: &str = "\
@section 13-14 fp=SeeingVpnFeetLouisIanSorryStampedAdvancedUntilMillDiagonalNum path=ambiguous # Lib > ## Fixed
@text
## Fixed
- lib second fix
";

/// App's `## Notes` degraded to its own body.
const APP_NOTES_DEGRADED: &str = "\
@section 4-7 # App > ## Notes
@text 4-5
## Notes
app notes
@more section 6-7 bytes=24 # App > ## Notes > ### Upgrade
";

fn release_notes() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "releases.md", RELEASE_NOTES);
    (dir, path)
}

#[test]
fn repeated_heading_read_whole_writes_the_path_that_leads_back_to_it() {
    let (_dir, path) = release_notes();
    assert_eq!(
        read_at(&path, &["Fixed"], None, RenderOptions::new()),
        format!("{APP_FIXED_WHOLE}{LIB_FIXED_WHOLE}{LIB_SECOND_FIXED_WHOLE}"),
        "two Fixed under one parent are still ambiguous"
    );
    assert_eq!(
        read_at(&path, &["Notes"], None, RenderOptions::new()),
        "\
@section 4-7 fp=NikeActivityNoneEpisodeBugSkipRgbRoyDistanceSlideValidateBern # App > ## Notes
@text
## Notes
app notes
### Upgrade
app upgrade
@section 15-18 fp=PaulPluginsSolvedBoltGoogleOpenedWisSchemeFontFullyBobTell # Lib > ## Notes
@text
## Notes
lib notes
### Upgrade
lib upgrade
"
    );
    assert_eq!(
        read_at(&path, &["Usage"], None, RenderOptions::new()),
        "\
@section 8-9 fp=PullLouisDatabaseMiningMartinJanuaryNestClaimBeiCollGithubPig
@text
## Usage
run it
",
        "a unique heading is the first line of the text and is not written again"
    );
    assert_eq!(
        read_at(&path, &["Fixed"], None, RenderOptions::new().brief(true)),
        "## Fixed\n- app fix\n## Fixed\n- lib fix\n## Fixed\n- lib second fix\n"
    );
}

#[test]
fn repeated_heading_degraded_or_cut_charges_its_path() {
    let (_dir, path) = release_notes();
    let read = |targets: &[&str], limit: u64| {
        read_at(
            &path,
            targets,
            None,
            RenderOptions::new().limit(Some(limit)),
        )
    };
    let whole = read_at(&path, &["App > Notes"], None, RenderOptions::new());
    // Planning reserves `@text 4-7` before the read; the whole run writes `@text`.
    let exact = u64::try_from(whole.len() + " 4-7".len()).unwrap();
    assert_eq!(read(&["App > Notes"], exact), whole);
    assert_eq!(
        read(&["App > Notes"], exact - 1),
        APP_NOTES_DEGRADED,
        "the label counts: one byte less degrades the section"
    );
    assert_eq!(
        read(&["Notes"], 60),
        format!("{APP_NOTES_DEGRADED}@more section 15-18 bytes=43 # Lib > ## Notes\n")
    );
    let all = u64::try_from(read_at(&path, &["Fixed"], None, RenderOptions::new()).len()).unwrap();
    assert_eq!(
        read(&["Fixed"], all - 1),
        format!(
            "{APP_FIXED_WHOLE}{LIB_FIXED_WHOLE}\
@section 13-14 path=ambiguous # Lib > ## Fixed
@text 13
## Fixed
@more text 14
"
        )
    );
    assert_eq!(
        read(&["Fixed"], 1),
        "\
@section 2-3 # App > ## Fixed
@text 2
## Fixed
@more text 3
@more section 11-12 bytes=19 path=ambiguous # Lib > ## Fixed
@more section 13-14 bytes=26 path=ambiguous # Lib > ## Fixed
"
    );
}

#[test]
fn repeated_headings_past_the_candidate_bytes_list_only_their_paths() {
    let dir = tempfile::tempdir().unwrap();
    let body = "x".repeat(5000);
    let path = write_text(
        dir.path(),
        "big.md",
        &format!("# App\n## Fixed\n{body}\n# Lib\n## Fixed\n{body}\n"),
    );
    assert_eq!(
        read_at(&path, &["Fixed"], None, RenderOptions::new()),
        "@section 2-3 # App > ## Fixed\n@section 5-6 # Lib > ## Fixed\n"
    );
}

#[test]
fn written_path_leads_read_find_and_edit_back_to_its_section() {
    use fingerpost::{EditOptions, FindOptions};

    let (dir, path) = release_notes();
    let render = RenderOptions::new();
    let written = [
        read_at(&path, &["Fixed"], None, render),
        read_at(&path, &["Notes"], None, render),
        read_at(&path, &["Notes"], None, render.limit(Some(60))),
    ]
    .concat();
    for (label, lines, pattern, hit) in [
        ("# App > ## Fixed", "2-3", "fix", 3),
        ("# App > ## Notes", "4-7", "notes", 5),
        ("# App > ## Notes > ### Upgrade", "6-7", "upgrade", 7),
        ("# Lib > ## Notes", "15-18", "notes", 16),
    ] {
        assert!(
            written.contains(&format!(" {label}\n")),
            "{label} is written: {written}"
        );
        let reread = read_at(&path, &[label], None, render);
        assert!(
            reread.starts_with(&format!("@section {lines} fp=")),
            "{label}: {reread}"
        );
        assert_eq!(reread.matches("@section").count(), 1, "{label}: {reread}");

        let hit_text = RELEASE_NOTES.lines().nth(hit - 1).unwrap();
        let patterns = strings(&[pattern]);
        let found = open(&path)
            .find(
                &FindOptions::new(&patterns).section(Some(label)),
                render.line_number(true),
            )
            .unwrap()
            .to_string();
        assert_eq!(
            found,
            format!(
                "@pattern hits=1 {pattern} match=inline\n@section {lines} {label}\n{hit}: {hit_text}\n"
            ),
            "{label}"
        );

        let copy = write_text(dir.path(), "copy.md", RELEASE_NOTES);
        let new = pattern.to_uppercase();
        let edited = open(&copy)
            .edit(&EditOptions::new().edit(Some(label), pattern, &new), render)
            .unwrap();
        assert!(!edited.has_failures(), "{label}: {edited}");
        let expected: String = RELEASE_NOTES
            .lines()
            .enumerate()
            .map(|(index, line)| {
                let line = if index + 1 == hit {
                    line.replace(pattern, &new)
                } else {
                    line.to_owned()
                };
                line + "\n"
            })
            .collect();
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), expected, "{label}");
    }

    let ambiguous = "# Lib > ## Fixed";
    assert_eq!(
        read_at(&path, &[ambiguous], None, render),
        format!("{LIB_FIXED_WHOLE}{LIB_SECOND_FIXED_WHOLE}"),
        "an ambiguous path reads every section it names"
    );
    let not_unique = "\
@error section # Lib > ## Fixed not unique
@section 11-12 bytes=19 path=ambiguous # Lib > ## Fixed
@section 13-14 bytes=26 path=ambiguous # Lib > ## Fixed
";
    let patterns = strings(&["fix"]);
    let found = open(&path)
        .find(
            &FindOptions::new(&patterns).section(Some(ambiguous)),
            render,
        )
        .unwrap();
    assert!(found.has_failures());
    assert_eq!(found.to_string(), not_unique);
    let copy = write_text(dir.path(), "copy.md", RELEASE_NOTES);
    let edited = open(&copy)
        .edit(
            &EditOptions::new().edit(Some(ambiguous), "- lib fix", "- lib FIX"),
            render,
        )
        .unwrap();
    assert!(edited.has_failures());
    assert_eq!(edited.to_string(), not_unique);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), RELEASE_NOTES);
}

/// Two `## Item` sections alike, the first under a heading with an ESC in it, which a label
/// writes as `\033`, the second under one with a backslash and `033` spelled out.
pub const ESCAPED_PARENTS: &str = "# V\u{1b}1\n## Item\nsame\n# V\\0331\n## Item\nsame\n";

/// What `edit` with its heading as `heading` writes when the first `## Item` is asked for:
/// it is not unique, and nothing is written.
pub const ESCAPED_ITEM_NOT_UNIQUE: &str = "\
@error section ## Item not unique
@section 2-3 bytes=13 path=ambiguous ## Item
@section 5-6 bytes=13 # V\\0331 > ## Item
";

#[test]
fn path_written_with_an_escape_never_names_another_section_alone() {
    use fingerpost::{EditOptions, FindOptions};

    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "escaped.md", ESCAPED_PARENTS);
    let render = RenderOptions::new();
    assert_eq!(
        read_at(&path, &["Item"], None, render),
        "\
@section 2-3 fp=LicensedPopularGpsSignedTermsEntClickCraigSymptomsContactsAngelBath path=ambiguous ## Item
@text
## Item
same
@section 5-6 fp=LicensedPopularGpsSignedTermsEntLarryCraigSymptomsBeautyAngelCuts # V\\0331 > ## Item
@text
## Item
same
",
        "the first path, written `# V\\0331 > ## Item`, would name the second: it is ambiguous"
    );
    assert_eq!(
        read_at(&path, &["3"], None, render),
        "@lines 3 path=ambiguous ## Item\n@text\nsame\n"
    );
    assert_eq!(
        read_at(&path, &["# V\\0331"], None, render.limit(Some(30))),
        "@section 4-6\n@text 4\n# V\\0331\n@more section 5-6 bytes=13 # V\\0331 > ## Item\n"
    );

    let first = "## Item";
    let found = open(&path)
        .find(
            &FindOptions::new(&strings(&["same"])).section(Some(first)),
            render,
        )
        .unwrap();
    assert!(found.has_failures());
    assert_eq!(found.to_string(), ESCAPED_ITEM_NOT_UNIQUE);
    let edited = open(&path)
        .edit(&EditOptions::new().edit(Some(first), "same", "NEW"), render)
        .unwrap();
    assert!(edited.has_failures());
    assert_eq!(edited.to_string(), ESCAPED_ITEM_NOT_UNIQUE);
    assert_eq!(std::fs::read(&path).unwrap(), ESCAPED_PARENTS.as_bytes());

    let second = "# V\\0331 > ## Item";
    let edited = open(&path)
        .edit(
            &EditOptions::new().edit(Some(second), "same", "NEW"),
            render,
        )
        .unwrap();
    assert!(!edited.has_failures(), "{edited}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "# V\u{1b}1\n## Item\nsame\n# V\\0331\n## Item\nNEW\n".as_bytes(),
        "a path that is not ambiguous edits its own section"
    );
}

/// A `## A > B` whose path `# Book > ## A > B` reads back as `### B` under `## A`.
pub const SEPARATOR_IN_A_HEADING: &str = "# Book\n## A > B\nsame\n## A\n### B\nsame\n";

/// What `edit` writes for the path of the `## A > B` of [`SEPARATOR_IN_A_HEADING`]: it lands
/// on two sections, and nothing is written.
pub const SEPARATOR_PATH_NOT_UNIQUE: &str = "\
@error section ## A > B not unique
@section 2-3 bytes=14 path=ambiguous ## A > B
@section 5-6 bytes=11 ### B
";

/// Two sibling headings under `# Chapter`, the first with an ESC that a label writes as
/// `\033`, the second spelling `\033` out.
pub const ESCAPED_SIBLINGS: &str = "# Chapter\n## V\u{1b}1\nsame\n## V\\0331\nsame\n";

#[test]
fn path_that_would_name_another_section_alone_is_left_out() {
    use fingerpost::EditOptions;

    let dir = tempfile::tempdir().unwrap();
    let render = RenderOptions::new();
    let book = write_text(dir.path(), "book.md", SEPARATOR_IN_A_HEADING);
    assert_eq!(
        read_at(&book, &["3"], None, render),
        "@lines 3 path=ambiguous ## A > B\n@text\nsame\n",
        "`# Book > ## A > B` would name `### B` alone; `## A > B` names two"
    );
    let edited = open(&book)
        .edit(
            &EditOptions::new().edit(Some("## A > B"), "same", "NEW"),
            render,
        )
        .unwrap();
    assert!(edited.has_failures());
    assert_eq!(edited.to_string(), SEPARATOR_PATH_NOT_UNIQUE);
    assert_eq!(
        std::fs::read(&book).unwrap(),
        SEPARATOR_IN_A_HEADING.as_bytes()
    );

    let chapter = write_text(dir.path(), "chapter.md", ESCAPED_SIBLINGS);
    assert_eq!(
        read_at(&chapter, &["3", "5"], None, render),
        "@lines 3 path=ambiguous\n@text\nsame\n@lines 5 ## V\\0331\n@text\nsame\n",
        "every path of the first names the second alone, so it has no label"
    );
    let top = write_text(dir.path(), "top.md", "# V\u{1b}1\nsame\n# V\\0331\nsame\n");
    assert_eq!(
        read_at(&top, &["2", "4"], None, render),
        "@lines 2 path=ambiguous\n@text\nsame\n@lines 4 # V\\0331\n@text\nsame\n",
        "with no parent to add, no label"
    );
}

/// `# V`, ESC, `1` before a `## V\0331` under another heading, which its outline line
/// written as a label would name alone.
pub const OUTLINE_HIDES_ANOTHER: &str = "# V\u{1b}1\nsame\n# Elsewhere\n## V\\0331\nsame\n";

/// The outline of [`OUTLINE_HIDES_ANOTHER`], two levels deep.
pub const OUTLINE_HIDES_ANOTHER_DEPTH_TWO: &str = "\
@section 1-2 bytes=11 path=ambiguous
@section 3-5 bytes=27 # Elsewhere
@section 4-5 bytes=15 ## V\\0331
";

#[test]
fn outline_line_that_would_name_another_section_has_no_label() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "hidden.md", OUTLINE_HIDES_ANOTHER);
    let outline = open(&path)
        .read(&ReadOptions::new().depth(Some(2)), RenderOptions::new())
        .unwrap()
        .to_string();
    assert_eq!(
        outline,
        format!("@file 1-5 bytes=38 hidden.md\n{OUTLINE_HIDES_ANOTHER_DEPTH_TWO}")
    );
    let collision = write_text(
        dir.path(),
        "collision.md",
        "# V\u{1b}1\nsame\n# V\\0331\nsame\n",
    );
    assert_eq!(
        open(&collision)
            .read(&ReadOptions::new(), RenderOptions::new())
            .unwrap()
            .to_string(),
        "@file 1-4 bytes=25 collision.md\n@section 1-2 bytes=11 path=ambiguous\n@section 3-4 bytes=14 # V\\0331\n"
    );
}

#[test]
fn label_that_would_read_as_a_field_is_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "fields.md",
        "path=ambiguous Other\n====================\nsame\n\nOther\n=====\nsame\n",
    );
    let render = RenderOptions::new();
    assert_eq!(
        read_at(&path, &["3", "7"], None, render),
        "@lines 3 path=ambiguous\n@text\nsame\n@lines 7 Other\n@text\nsame\n",
        "the heading `path=ambiguous Other` would read as a field and a label"
    );
    assert_eq!(
        open(&path)
            .read(&ReadOptions::new(), render)
            .unwrap()
            .to_string(),
        "@file 1-7 bytes=65 fields.md\n@section 1-4 bytes=48 path=ambiguous\n@section 5-7 bytes=17 Other\n"
    );
}

#[test]
fn path_through_a_heading_holding_its_separator_is_checked_as_it_is_read_back() {
    use fingerpost::EditOptions;

    let dir = tempfile::tempdir().unwrap();
    let text = "# A\n## A > B\nliteral\n## B\npath\n# C\n## B\nother\n";
    let path = write_text(dir.path(), "literal.md", text);
    let render = RenderOptions::new();
    assert_eq!(
        read_at(&path, &["3", "5", "8"], None, render),
        "\
@lines 3 path=ambiguous # A > ## A > B
@text
literal
@lines 5 # A > ## B
@text
path
@lines 8 # C > ## B
@text
other
",
        "`# A > ## A > B` reads as three steps and lands on nothing"
    );
    let edited = open(&path)
        .edit(
            &EditOptions::new().edit(Some("# A > ## A > B"), "literal", "X"),
            render,
        )
        .unwrap();
    assert!(edited.has_failures());
    assert_eq!(
        edited.to_string(),
        "@error section # A > ## A > B not found\n@similar section 4-5 # A > ## B\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_doc_read_writes_the_path_of_a_repeated_heading() {
    use crate::mcp_client;
    use serde_json::json;

    let (_dir, path) = release_notes();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let body = client.call(
        "doc_read",
        &json!({
            "path": path,
            "sections": ["Fixed", "Usage"]
        }),
    );
    assert!(!body.rpc_error, "{}", body.text);
    assert!(!body.is_error, "{}", body.text);
    assert_eq!(
        body.text,
        format!(
            "{APP_FIXED_WHOLE}{LIB_FIXED_WHOLE}{LIB_SECOND_FIXED_WHOLE}\
@section 8-9 fp=PullLouisDatabaseMiningMartinJanuaryNestClaimBeiCollGithubPig
@text
## Usage
run it
"
        )
    );
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[test]
fn missing_heading_caps_similar_at_three_and_attaches_outline_once() {
    use std::fmt::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let mut text = String::new();
    for i in 1..=5 {
        let _ = writeln!(text, "# Config{i}\nbody {i}");
    }
    let path = write_text(dir.path(), "configs.md", &text);
    let doc = open(&path);
    let headings = strings(&["Config0", "Config1", "NoSuchThing"]);
    let result = doc
        .read(
            &ReadOptions::new().sections(&headings),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.starts_with(
            "@error section Config0 not found\n\
             @similar section 1-2 bytes=17 # Config1\n\
             @similar section 3-4 bytes=17 # Config2\n\
             @similar section 5-6 bytes=17 # Config3\n"
        ),
        "{output}"
    );
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with("@similar section "))
            .count(),
        3,
        "at most 3 similar sections per missing heading:\n{output}"
    );
    assert!(output.contains("\nbody 1\n"), "{output}");
    assert!(
        output.contains("@error section NoSuchThing not found\n"),
        "{output}"
    );
    assert_eq!(
        output.matches("\n@file ").count(),
        1,
        "fallback outline is attached at most once:\n{output}"
    );
}

#[test]
fn outline_over_limit_keeps_deepest_complete_layer_including_late_headings() {
    use std::fmt::Write as _;

    // 1. handbook.md with `--depth 3` and a 700-byte limit fits Depth 1 + Depth 2
    //    (all 12 H2 sections, including the final `## 附录`) while omitting the 3 H3
    //    sections. A read that names no depth stops at Depth 1 even when 700 bytes would
    //    hold Depth 2.
    let doc = open(handbook());
    let siblings = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    let siblings_out = siblings.to_string();
    assert!(
        siblings_out.contains("## 附录\n") && !siblings_out.contains("### "),
        "{siblings_out}"
    );
    let limited_readme = doc
        .read(
            &ReadOptions::new().depth(Some(3)),
            RenderOptions::new().limit(Some(700)),
        )
        .unwrap();
    assert!(!limited_readme.has_failures());
    let readme_out = limited_readme.to_string();
    assert!(
        readme_out.contains("## 附录\n"),
        "depth-2 outline includes late heading:\n{readme_out}"
    );
    assert!(
        !readme_out.contains("### WSL 环境"),
        "depth-3 sections are omitted:\n{readme_out}"
    );
    assert!(
        readme_out.ends_with("@more sections=3 blocks=0\n"),
        "{readme_out}"
    );

    // 2. Multi-part document where Depth 3 overflows, Depth 2 fits completely, and a late
    //    Depth-2 heading near the end of the file is present.
    let dir = tempfile::tempdir().unwrap();
    let mut text = String::new();
    for part in 1..=5 {
        let _ = writeln!(text, "# Part {part}");
        let _ = writeln!(text, "part {part} body");
        for chapter in 1..=2 {
            let _ = writeln!(text, "## Chapter {part}.{chapter}");
            let _ = writeln!(text, "chapter body");
            for detail in 1..=8 {
                let _ = writeln!(
                    text,
                    "### Detail {part}.{chapter}.{detail} with a longer heading title"
                );
                let _ = writeln!(text, "detail text");
            }
        }
    }
    let path = write_text(dir.path(), "book.md", &text);
    let book = open(&path);
    let full = book
        .read(&ReadOptions::new().depth(Some(3)), RenderOptions::new())
        .unwrap();
    let full_len = full.to_string().len();
    // Limit large enough for all 5 `# Part` + 10 `## Chapter` (~700 bytes) but far below
    // the full outline (~5500 bytes).
    assert!(full_len > 3000, "{full_len}");
    let siblings = book
        .read(&ReadOptions::new(), RenderOptions::new().limit(Some(900)))
        .unwrap()
        .to_string();
    assert!(
        siblings.contains("# Part 5\n") && !siblings.contains("## Chapter"),
        "a no-depth outline lists every first-layer sibling:\n{siblings}"
    );
    let degraded = book
        .read(
            &ReadOptions::new().depth(Some(3)),
            RenderOptions::new().limit(Some(900)),
        )
        .unwrap();
    assert!(!degraded.has_failures());
    let output = degraded.to_string();
    assert!(
        output.contains("# Part 5\n") && output.contains("## Chapter 5.2\n"),
        "late headings at the fitting layer must be present:\n{output}"
    );
    assert!(
        !output.contains("### Detail"),
        "deeper layer must be omitted as a whole:\n{output}"
    );
    assert!(
        output.ends_with("@more sections=80 blocks=0\n"),
        "all 80 omitted depth-3 sections are counted:\n{output}"
    );
    assert_eq!(degraded.output_len(), output.len());
}

#[test]
fn candidate_bytes_use_decoded_lines_with_one_lf_but_outline_sizes_use_source_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("encoded.md");
    let fingerpost = Fingerpost::new();
    let open_options = DocumentOptions::new().encoding(Some("utf-16le"));
    let headings = strings(&["A"]);
    let options = ReadOptions::new().sections(&headings);
    let brief = RenderOptions::new().brief(true);
    // UTF-16 is larger than the output for ASCII and smaller for 3-byte UTF-8 characters.
    for body in ["x".repeat(8181), "€".repeat(2727)] {
        for last in ["z", "zz"] {
            let source = format!("# A\r\n{body}\r\n# A\r\n{last}");
            let encoded: Vec<_> = source.encode_utf16().flat_map(u16::to_le_bytes).collect();
            std::fs::write(&path, &encoded).unwrap();
            let doc = fingerpost.open_with(&path, open_options).unwrap();
            let outline = doc.read(&ReadOptions::new(), brief).unwrap().to_string();
            assert!(outline.starts_with(&format!("@file 1-4 bytes={} ", encoded.len())));
            let result = doc.read(&options, brief).unwrap();
            assert!(!result.has_failures());
            let expected = format!("# A\n{body}\n# A\n{last}\n");
            if last == "z" {
                assert_eq!(expected.len(), 8192);
                assert_eq!(result.to_string(), expected);
            } else {
                assert_eq!(expected.len(), 8193);
                assert_eq!(
                    result.to_string(),
                    "@section 1-2 path=ambiguous # A\n@section 3-4 path=ambiguous # A\n"
                );
            }
        }
    }
}

#[test]
fn fallback_outline_caps_rendered_bytes_after_all_targets() {
    let dir = tempfile::tempdir().unwrap();
    let brief = RenderOptions::new().brief(true);
    // The file and two section records use 77 bytes besides the second heading's title.
    for extra in ["", "x"] {
        let title = format!("{}{extra}", "€".repeat(2705));
        let text = format!("# A\n# {title}\n");
        let path = write_text(dir.path(), "book.md", &text);
        let doc = open(&path);
        let prefix = format!(
            "@file 1-2 bytes={} book.md\n@section 1 bytes=4 # A\n",
            text.len()
        );
        let full = format!("{prefix}@section 2 bytes={} # {title}\n", title.len() + 3);
        let cut = format!("{prefix}@more sections=1 blocks=0\n");
        assert_eq!(full.len(), 8192 + extra.len());
        let outline = doc.read(&ReadOptions::new(), brief).unwrap();
        assert!(!outline.has_failures());
        assert_eq!(outline.to_string(), full);
        for (targets, before) in [
            (strings(&["Absent"]), "@error section Absent not found\n"),
            (strings(&[FIXED_TWO]), "@error section 16-18 not found\n"),
            (
                strings(&["1", FIXED_TWO]),
                "# A\n@error section 16-18 not found\n",
            ),
        ] {
            let options = ReadOptions::new().targets(&targets);
            let limited = u64::try_from(before.len()).unwrap() + 8191;
            for limit in [None, Some(limited), Some(16384)] {
                let result = doc.read(&options, brief.limit(limit)).unwrap();
                assert!(result.has_failures());
                let expected = if extra.is_empty() && limit != Some(limited) {
                    &full
                } else {
                    &cut
                };
                assert_eq!(result.to_string(), format!("{before}{expected}"));
                assert_eq!(result.output_len(), before.len() + expected.len());
            }
        }
    }
}

#[test]
fn fallback_outline_stops_at_the_first_overflow_and_counts_every_later_item() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("intro\n# A\n# {}\n# B\n", "x".repeat(8192));
    let path = write_text(dir.path(), "book.md", &text);
    let doc = open(&path);
    let targets = strings(&["Absent", FIXED_TWO]);
    let options = ReadOptions::new().targets(&targets);
    let prefix = "@error section Absent not found\n\
                  @error section 16-18 not found\n\
                  @file 1-4 bytes=8209 book.md\n";
    for (depth, first) in [(None, "@section"), (Some(0), "@more section")] {
        let result = doc
            .read(&options.depth(depth), RenderOptions::new())
            .unwrap();
        assert!(result.has_failures());
        assert_eq!(
            result.to_string(),
            format!(
                "{prefix}@block 1 bytes=6 intro\n\
                 {first} 2 bytes=4 # A\n\
                 @more sections=2 blocks=0\n"
            )
        );
    }
    let limit = u64::try_from(prefix.len()).unwrap();
    let result = doc
        .read(&options, RenderOptions::new().limit(Some(limit)))
        .unwrap();
    assert!(result.has_failures());
    assert_eq!(
        result.to_string(),
        format!("{prefix}@more sections=3 blocks=1\n")
    );
}

#[test]
fn fallback_outline_keeps_file_failure_once_even_when_no_record_fits() {
    let dir = tempfile::tempdir().unwrap();
    let text = format!("# A\n{}\ntail\0\n", "x".repeat(8192));
    let path = write_text(dir.path(), "late.md", &text);
    let doc = open(&path);
    for (target, missing) in [("Absent", "Absent"), (FIXED_TWO, "16-18")] {
        let targets = strings(&[target]);
        let result = doc
            .read(
                &ReadOptions::new().targets(&targets),
                RenderOptions::new().limit(Some(1)),
            )
            .unwrap();
        assert!(result.has_failures());
        assert_eq!(
            result.to_string(),
            format!(
                "@error text 3 not valid: binary from this line on\n\
                 @error section {missing} not found\n\
                 @more sections=1 blocks=0\n"
            )
        );
    }
}

#[test]
fn fallback_outline_omits_a_whole_layer_before_truncating_the_first() {
    use std::fmt::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let mut text = String::new();
    for part in 1..=10 {
        let _ = writeln!(text, "# Part {part}");
        for sub in 1..=40 {
            let _ = writeln!(
                text,
                "## Subsection {part}.{sub} with descriptive heading text for budget testing"
            );
            let _ = writeln!(text, "body {part}.{sub}");
        }
    }
    let path = write_text(dir.path(), "huge.md", &text);
    let doc = open(&path);
    let result = doc
        .read(
            &ReadOptions::new().sections(&strings(&["AbsentHeading"])),
            RenderOptions::new(),
        )
        .unwrap();
    assert!(result.has_failures());
    let output = result.to_string();
    assert!(
        output.starts_with("@error section AbsentHeading not found\n@file "),
        "{output}"
    );
    // The second layer exceeds 8 KiB, so even its earliest records must be omitted.
    assert!(output.contains("# Part 10\n"), "{output}");
    assert!(!output.contains("## Subsection"), "{output}");
    assert!(
        output.ends_with("@more sections=400 blocks=0\n"),
        "{output}"
    );
}

#[test]
fn heading_read_over_limit_degrades_to_own_body_and_direct_subsections_with_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let body = "x".repeat(200);
    let text = format!(
        "\
# Book
own-intro-line
## Chapter One
{body}
### Grandchild One
{body}
## Chapter Two
{body}
"
    );
    let path = write_text(dir.path(), "nested.md", &text);
    let doc = open(&path);

    // 1. Heading read overflowing limit degrades to own body + direct subsections with bytes.
    let degraded = doc
        .read(
            &ReadOptions::new().sections(&strings(&["Book"])),
            RenderOptions::new().limit(Some(200)),
        )
        .unwrap();
    assert!(!degraded.has_failures());
    let out = degraded.to_string();
    assert!(!out.contains(" fp="), "{out}");
    assert!(
        out.starts_with("@section 1-8\n@text 1-2\n# Book\nown-intro-line\n"),
        "{out}"
    );
    assert!(
        out.contains("@more section 3-6 bytes=436 ## Chapter One\n"),
        "{out}"
    );
    assert!(
        out.contains("@more section 7-8 bytes=216 ## Chapter Two\n"),
        "{out}"
    );
    assert!(
        !out.contains("Grandchild One"),
        "only direct subsections are listed:\n{out}"
    );
    assert_eq!(degraded.output_len(), out.len());

    // 2. Leaf section overflowing limit still uses @more text (no @more section).
    let leaf = doc
        .read(
            &ReadOptions::new().sections(&strings(&["Chapter Two"])),
            RenderOptions::new().limit(Some(40)),
        )
        .unwrap();
    let leaf_out = leaf.to_string();
    assert!(leaf_out.contains("@more text 8\n"), "{leaf_out}");
    assert!(!leaf_out.contains("@more section"), "{leaf_out}");

    // 3. Reading the exact same lines by line number does NOT degrade to @more section;
    // all of Book but cut, they are lines without its fingerprint.
    let by_lines = doc
        .read(
            &ReadOptions::new().lines(&strings(&["1-8"])),
            RenderOptions::new().limit(Some(200)),
        )
        .unwrap();
    let lines_out = by_lines.to_string();
    assert!(lines_out.starts_with("@lines 1-8 # Book\n"), "{lines_out}");
    assert!(lines_out.contains("\n@text 1-3\n"), "{lines_out}");
    assert!(lines_out.contains("@more text 4-8\n"), "{lines_out}");
    assert!(!lines_out.contains("@more section"), "{lines_out}");
}

/// A book of 360 bytes when read whole: a line before the first heading, `# Book` on lines
/// 2-12 with `## One` (and `### One A` under it), `## Two` and `## Three`, then
/// `# Appendix` on lines 13-14. Under a limit of 250 bytes the book degrades and leaves room
/// for Three.
const BOOK: &str = "\
preface
# Book
book intro
## One
one oooooooooooooooooooooooooooooooooooooooooooooooooooooooooooo
### One A
one a aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
## Two
two tttttttttttttttttttttttttttttttttttttttttttttttttttttttttttt
## Three
three first
three second
# Appendix
appendix body
";

const BOOK_THREE_FINGERPRINT: &str =
    "ModulesRoadSecurityKernelFiniteAgeHullGlueEgyptScoresCoursesKos";

/// The book degraded to its own body, listing One and Two but not Three.
const BOOK_WITHOUT_THREE: &str = "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
";

const THREE_WHOLE: &str = "\
@section 10-12 fp=ModulesRoadSecurityKernelFiniteAgeHullGlueEgyptScoresCoursesKos
@text
## Three
three first
three second
";

/// Writes [`BOOK`], with `edit` applied, as `book.md` in a new temporary directory the
/// caller keeps.
fn book_file(edit: impl FnOnce(&str) -> String) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "book.md", &edit(BOOK));
    (dir, path)
}

fn read_book(path: &Path, targets: &[&str], depth: Option<usize>, limit: Option<u64>) -> String {
    read_at(path, targets, depth, RenderOptions::new().limit(limit))
}

#[test]
fn heading_inside_a_degraded_heading_is_written_whichever_comes_first() {
    let (_dir, path) = book_file(str::to_owned);
    let after = format!("{BOOK_WITHOUT_THREE}{THREE_WHOLE}");
    assert_eq!(read_book(&path, &["Book", "Three"], None, Some(250)), after);
    assert_eq!(
        read_book(&path, &["Three", "Book"], None, Some(250)),
        format!("{THREE_WHOLE}{BOOK_WITHOUT_THREE}"),
        "the book is settled first, so it degrades as it would alone and no longer lists Three"
    );
    assert_eq!(
        read_book(&path, &["Book", "Three", "Three", "Book"], None, Some(250)),
        after,
        "a repeated target is written once"
    );
}

#[test]
fn heading_inside_a_heading_written_whole_is_left_out() {
    let (_dir, path) = book_file(str::to_owned);
    let whole = read_book(&path, &["Book"], None, None);
    assert!(whole.starts_with("@section 2-12 fp="), "{whole}");
    for targets in [["Book", "Three"], ["Three", "Book"]] {
        assert_eq!(read_book(&path, &targets, None, None), whole);
        assert_eq!(read_book(&path, &targets, None, Some(400)), whole);
    }
}

#[test]
fn headings_inside_one_another_are_settled_from_the_outside_in() {
    let (_dir, path) = book_file(str::to_owned);
    let book_without_one = "\
@section 2-12
@text 2-3
# Book
book intro
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
";
    let one_whole = "\
@section 4-7 fp=HumMultiEdgesDangInformContactSparseOutdoorIgnoringFlowApprovalReason
@text
## One
one oooooooooooooooooooooooooooooooooooooooooooooooooooooooooooo
### One A
one a aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
";
    assert_eq!(
        read_book(&path, &["Book", "One", "One A"], None, Some(300)),
        format!("{book_without_one}{one_whole}"),
        "One is written whole, so One A inside it is left out"
    );
    assert_eq!(
        read_book(&path, &["One A", "One", "Book"], None, Some(300)),
        format!("{one_whole}{book_without_one}")
    );
    assert_eq!(
        read_book(&path, &["Book", "One", "One A"], None, Some(250)),
        "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
@section 4-7
@text 4-5
## One
one oooooooooooooooooooooooooooooooooooooooooooooooooooooooooooo
@more section 6-7 bytes=77 ### One A
@section 6-7
@text 6
### One A
@more text 7
",
        "One degrades too and One A gets what is left; neither is written whole, so both stay listed"
    );
}

/// Lines 10-12 are all of Three, so they are written with its record and fingerprint.
const THREE_BY_LINES: &str = "\
@section 10-12 fp=ModulesRoadSecurityKernelFiniteAgeHullGlueEgyptScoresCoursesKos
@text
## Three
three first
three second
";

#[test]
fn lines_inside_a_degraded_heading_are_written_as_asked() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["Book", "10-12", "9"], None, Some(320)),
        format!(
            "{BOOK_WITHOUT_THREE}{THREE_BY_LINES}\
@lines 9 ## Two
@text
two tttttttttttttttttttttttttttttttttttttttttttttttttttttttttttt
"
        ),
        "lines 10-12 hold all of Three, line 9 only part of Two, which stays listed"
    );
}

#[test]
fn lines_of_a_whole_section_cut_by_the_limit_are_lines_without_a_fingerprint() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["10-12"], None, Some(120)),
        "@lines 10-12 ## Three\n@text 10-11\n## Three\nthree first\n@more text 12\n"
    );
}

#[test]
fn target_outside_a_degraded_heading_is_cut_and_one_inside_it_is_written() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["Book", "Appendix", "Three"], None, Some(250)),
        format!("{BOOK_WITHOUT_THREE}@more section 13-14 bytes=25 # Appendix\n{THREE_WHOLE}")
    );
    assert_eq!(
        read_book(&path, &["Book", "11-14"], None, Some(250)),
        "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
@more text 11-14
",
        "lines only partly inside the book are cut, and Three stays listed"
    );
}

#[test]
fn check_inside_a_degraded_heading_is_settled_after_it() {
    let (_dir, path) = book_file(|text| text.replace("three second", "three changed"));
    let fingerprint = BOOK_THREE_FINGERPRINT;
    let three_changed = "\
@section 10-12 fp=SteamDallasStackMontFlushCardsHullSentMomentLocatorReachedPoints
@text
## Three
three first
three changed
";
    let check_record = "@section 10-12 fp=SteamDallasStackMontFlushCardsHullSentMomentLocatorReachedPoints state=changed ## Three\n";
    assert_eq!(
        read_book(&path, &["Book", fingerprint], None, Some(300)),
        "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=35 ## Three
@section 10-12 fp=SteamDallasStackMontFlushCardsHullSentMomentLocatorReachedPoints state=changed
@text
## Three
three first
three changed
",
        "a check takes no subsection out of the list, and keeps its change"
    );
    let book_without_three = BOOK_WITHOUT_THREE.replace("bytes=34", "bytes=35");
    assert_eq!(
        read_book(&path, &["Book", "Three", fingerprint], None, Some(300)),
        format!("{book_without_three}{three_changed}{check_record}"),
        "Three, before the check, is written whole, so the change is not written again"
    );
    assert_eq!(
        read_book(&path, &["Three", fingerprint, "Book"], None, Some(300)),
        format!("{three_changed}{check_record}{book_without_three}"),
        "the check waits for Three, which waits for the book"
    );
}

#[test]
fn depth_keeps_listing_the_subsections_it_leaves_out() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["Book", "Three"], Some(0), Some(250)),
        format!("{BOOK_WITHOUT_THREE}@more section 10-12 bytes=34 ## Three\n{THREE_WHOLE}")
    );
    assert_eq!(
        read_book(&path, &["Book", "One A"], Some(1), Some(150)),
        "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
@section 6-7
@text 6
### One A
@more text 7
",
        "One A is left out of the book by depth, but inside it, so the book does not cut it"
    );
}

#[test]
fn small_limit_leaves_a_heading_inside_a_degraded_heading_continuable() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["Book", "Three"], None, Some(150)),
        format!(
            "{BOOK_WITHOUT_THREE}@more section 10-12 bytes=34 ## Three\n\
             @section 10-12\n@text 10\n## Three\n@more text 11-12\n"
        ),
        "Three is written in part, so the book still lists it"
    );
    let book_first_line = "\
@section 2-12
@text 2
# Book
@more text 3
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
";
    for targets in [["Book", "Three"], ["Three", "Book"]] {
        assert_eq!(
            read_book(&path, &targets, None, Some(1)),
            book_first_line,
            "Three, not written at all, is the book's `@more section` alone"
        );
    }
}

#[test]
fn target_inside_a_degraded_heading_is_settled_before_lines_crossing_its_end() {
    let (_dir, path) = book_file(str::to_owned);
    assert_eq!(
        read_book(&path, &["Book", "Three", "9-14"], None, Some(250)),
        format!("{BOOK_WITHOUT_THREE}{THREE_WHOLE}@more text 9-14\n"),
        "Three is inside the book and lines 9-14, and settled right after the book, which ends first"
    );
    assert_eq!(
        read_book(&path, &["9-14", "Book", "Three"], None, Some(250)),
        format!(
            "\
@lines 9-14 ## Two
@text
two tttttttttttttttttttttttttttttttttttttttttttttttttttttttttttt
## Three
three first
three second
# Appendix
appendix body
{BOOK_WITHOUT_THREE}"
        ),
        "lines 9-14, written first, hold all of Three: it is left out and not listed"
    );
}

#[test]
fn depth_does_not_change_which_targets_are_inside_a_degraded_heading() {
    let (_dir, path) = book_file(str::to_owned);
    let one_a = "@section 6-7\n@text 6\n### One A\n@more text 7\n";
    let book = "\
@section 2-12
@text 2-3
# Book
book intro
@more section 4-7 bytes=149 ## One
@more section 8-9 bytes=72 ## Two
@more section 10-12 bytes=34 ## Three
";
    assert_eq!(
        read_book(&path, &["Book", "One A"], Some(1), Some(150)),
        format!("{book}{one_a}")
    );
    assert_eq!(
        read_book(&path, &["Book", "Appendix", "One A"], Some(1), Some(150)),
        format!("{book}@more section 13-14 bytes=25 # Appendix\n{one_a}"),
        "One A, left out of the book by depth but inside it, is settled before Appendix"
    );
}

/// A root section that degrades under a limit of 300 bytes, with two alike steps and an end
/// inside, a line before it so the steps have moved since [`TWIN_ROOT`] was read.
const TWIN_ROOT: &str = "\
# Root
start
## Step
- check the cable

## Step
- check the cable

## Filler
xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx
## End
end
";

/// The file of [`TWIN_ROOT`] after a line was put before it, with the fingerprint of the
/// second step as it was, which now lands on two steps, and of the end as it is now.
fn twin_root_file() -> (tempfile::TempDir, std::path::PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "root.md", TWIN_ROOT);
    let stale = fingerprint_on(
        &read_at(&path, &["Step"], None, RenderOptions::new()),
        "@section 6-8 ",
    )
    .to_owned();
    let path = write_text(dir.path(), "root.md", &format!("Intro.\n{TWIN_ROOT}"));
    let end = first_fingerprint(&read_at(&path, &["End"], None, RenderOptions::new())).to_owned();
    (dir, path, stale, end)
}

const TWIN_ROOT_DEGRADED: &str = "\
@section 2-13
@text 2-3
# Root
start
@more section 4-6 bytes=27 path=ambiguous # Root > ## Step
@more section 7-9 bytes=27 path=ambiguous # Root > ## Step
@more section 10-11 bytes=212 ## Filler
@more section 12-13 bytes=11 ## End
";

const TWIN_NOT_UNIQUE: &str = "\
@error section 6-8 not unique
@section 4-6 bytes=27 path=ambiguous # Root > ## Step
@section 7-9 bytes=27 path=ambiguous # Root > ## Step
";

const TWIN_END_SAME: &str = "@section 12-13 state=same ## End\n";

/// The output of reading `targets` on `path` under a limit of 300 bytes, which has failures.
fn read_with_failures(path: &Path, targets: &[&str]) -> String {
    let result = open(path)
        .read(
            &ReadOptions::new().targets(&strings(targets)),
            RenderOptions::new().limit(Some(300)),
        )
        .unwrap();
    assert!(result.has_failures());
    result.to_string()
}

#[test]
fn failed_check_does_not_cut_a_check_inside_a_degraded_heading() {
    let (_dir, path, stale, end) = twin_root_file();
    assert_eq!(
        read_with_failures(&path, &["Root", &stale, &end]),
        format!("{TWIN_ROOT_DEGRADED}{TWIN_NOT_UNIQUE}{TWIN_END_SAME}"),
        "a fingerprint that lands on two sections is a failure, inside no section"
    );
    assert_eq!(
        read_with_failures(&path, &["Root", &end, &stale]),
        format!("{TWIN_ROOT_DEGRADED}{TWIN_END_SAME}{TWIN_NOT_UNIQUE}")
    );
    let other = tempfile::tempdir().unwrap();
    let elsewhere = write_text(
        other.path(),
        "other.md",
        "# Elsewhere\nnothing alike at all here\n",
    );
    let missing = first_fingerprint(&read_at(
        &elsewhere,
        &["Elsewhere"],
        None,
        RenderOptions::new(),
    ))
    .to_owned();
    let not_found = "@error section 1-2 not found\n";
    let outline = "\
@file 1-13 bytes=297 root.md
@block 1 bytes=7 Intro.
@section 2-13 bytes=290 # Root
@more sections=4 blocks=0
";
    assert_eq!(
        read_with_failures(&path, &["Root", &missing, &end]),
        format!("{TWIN_ROOT_DEGRADED}{not_found}{TWIN_END_SAME}{outline}"),
        "a fingerprint that lands on nothing is a failure too"
    );
    assert_eq!(
        read_with_failures(&path, &["Root", &end, &missing]),
        format!("{TWIN_ROOT_DEGRADED}{TWIN_END_SAME}{not_found}{outline}")
    );
}

#[test]
fn check_inside_a_degraded_heading_that_does_not_fit_keeps_its_own_more() {
    let (_dir, path, stale, end) = twin_root_file();
    let result = open(&path)
        .read(
            &ReadOptions::new().targets(&strings(&["Root", &stale, &end])),
            RenderOptions::new().limit(Some(200)),
        )
        .unwrap();
    assert_eq!(
        result.to_string(),
        format!("{TWIN_ROOT_DEGRADED}{TWIN_NOT_UNIQUE}@more section 12-13 bytes=11 ## End\n"),
        "the check of End does not fit and keeps its own `@more`: the root's does not give its state"
    );
}

#[test]
fn long_chain_of_targets_inside_one_another_reads_as_the_outermost() {
    let dir = tempfile::tempdir().unwrap();
    let lines: Vec<String> = (1..=2048).map(|number| format!("line {number}")).collect();
    let path = write_text(dir.path(), "chain.txt", &join_lines(&lines));
    let chain: Vec<String> = (1..=1600).rev().map(|end| format!("1-{end}")).collect();
    let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
    for limit in [None, Some(100)] {
        assert_eq!(
            read_book(&path, &chain, None, limit),
            read_book(&path, &["1-1600"], None, limit),
            "each range inside the first is written by it or left to its `@more text`"
        );
    }
}

#[cfg(feature = "cli")]
#[test]
fn cli_reads_a_heading_inside_a_degraded_heading_at_any_depth() {
    use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

    let (_dir, path) = book_file(str::to_owned);
    let read = |depth: &str| {
        let output = output_of(
            command(fingerpost_program())
                .arg("read")
                .arg(&path)
                .args(["Book", "Three", "--limit", "250"])
                .args(["--depth", depth]),
        );
        assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
        utf8(&output.stdout).to_owned()
    };
    assert_eq!(read("16"), format!("{BOOK_WITHOUT_THREE}{THREE_WHOLE}"));
    assert_eq!(
        read("0"),
        format!("{BOOK_WITHOUT_THREE}@more section 10-12 bytes=34 ## Three\n{THREE_WHOLE}")
    );
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_doc_read_writes_a_heading_and_lines_inside_a_degraded_heading() {
    use crate::mcp_client;
    use serde_json::json;

    let (_dir, path) = book_file(str::to_owned);
    let mut client = mcp_client::serve(&["--limit", "250"], &[]);
    client.handshake();
    let body = client.call(
        "doc_read",
        &json!({
            "path": path,
            "sections": ["Book"],
            "lines": [[10, 12]]
        }),
    );
    assert!(!body.rpc_error, "{}", body.text);
    assert!(!body.is_error, "{}", body.text);
    assert_eq!(body.text, format!("{BOOK_WITHOUT_THREE}{THREE_BY_LINES}"));
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[cfg(feature = "cli")]
#[test]
fn cli_reads_a_check_after_a_failed_check_inside_a_degraded_heading() {
    use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

    let (_dir, path, stale, end) = twin_root_file();
    let output = output_of(
        command(fingerpost_program())
            .arg("read")
            .arg(&path)
            .args(["Root", &stale, &end, "--limit", "300"]),
    );
    assert_eq!(output.status.code(), Some(1), "{}", utf8(&output.stderr));
    assert_eq!(
        utf8(&output.stdout),
        format!("{TWIN_ROOT_DEGRADED}{TWIN_NOT_UNIQUE}{TWIN_END_SAME}")
    );
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_doc_read_checks_after_a_failed_check_inside_a_degraded_heading() {
    use crate::mcp_client;
    use serde_json::json;

    let (_dir, path, stale, end) = twin_root_file();
    let mut client = mcp_client::serve(&["--limit", "300"], &[]);
    client.handshake();
    let body = client.call(
        "doc_read",
        &json!({
            "path": path,
            "sections": ["Root", stale, end]
        }),
    );
    assert!(!body.rpc_error, "{}", body.text);
    assert!(!body.is_error, "{}", body.text);
    assert_eq!(
        body.text,
        format!("{TWIN_ROOT_DEGRADED}{TWIN_NOT_UNIQUE}{TWIN_END_SAME}")
    );
    assert_eq!(client.close(), [] as [u8; 0]);
}

/// `root.md` of `# Root`, `## Leaf` and `now` in a new temporary directory the caller keeps,
/// with the fingerprint of Leaf as it was when its line was `prior`, and as it is.
fn leaf_file() -> (tempfile::TempDir, std::path::PathBuf, String, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "root.md", "# Root\n## Leaf\nprior\n");
    let stale =
        first_fingerprint(&read_at(&path, &["Leaf"], None, RenderOptions::new())).to_owned();
    let path = write_text(dir.path(), "root.md", "# Root\n## Leaf\nnow\n");
    let fresh =
        first_fingerprint(&read_at(&path, &["Leaf"], None, RenderOptions::new())).to_owned();
    (dir, path, stale, fresh)
}

const ROOT_WHOLE: &str = "\
@section 1-3 fp=UbuntuVolumesOverallStatItoAmongTableSchoolsMexicoVectorsProdSpa
@text
# Root
## Leaf
now
";

/// Lines 1-3 are all of Root, so they are written with its record and fingerprint.
const LINES_WHOLE: &str = ROOT_WHOLE;

const LEAF_MORE: &str = "@more section 2-3 bytes=12 ## Leaf\n";

const LEAF_CHANGED: &str = "@section 2-3 fp=StatStephenMenAttachedLegendJimmyRussianSmoothFilmRatPathEarn state=changed ## Leaf\n";

const LEAF_SAME: &str = "@section 2-3 state=same ## Leaf\n";

#[test]
fn check_after_a_target_that_writes_its_section_keeps_its_state_or_its_own_more() {
    let (_dir, path, stale, fresh) = leaf_file();
    let root_first_line =
        "@section 1-3\n@text 1\n# Root\n@more section 2-3 bytes=12 ## Leaf\n".to_owned();
    for (outer, fingerprint, limit, expected) in [
        ("Root", &stale, 100, format!("{root_first_line}{LEAF_MORE}")),
        ("Root", &stale, 110, format!("{ROOT_WHOLE}{LEAF_MORE}")),
        ("Root", &stale, 250, format!("{ROOT_WHOLE}{LEAF_CHANGED}")),
        (
            "1-3",
            &stale,
            100,
            format!("@lines 1-3 # Root\n@text 1\n# Root\n@more text 2-3\n{LEAF_MORE}"),
        ),
        ("1-3", &stale, 110, format!("{LINES_WHOLE}{LEAF_MORE}")),
        ("1-3", &stale, 250, format!("{LINES_WHOLE}{LEAF_CHANGED}")),
        ("Root", &fresh, 100, format!("{root_first_line}{LEAF_SAME}")),
        ("Root", &fresh, 110, format!("{ROOT_WHOLE}{LEAF_MORE}")),
        ("Root", &fresh, 250, format!("{ROOT_WHOLE}{LEAF_SAME}")),
        ("1-3", &fresh, 110, format!("{LINES_WHOLE}{LEAF_MORE}")),
        ("1-3", &fresh, 250, format!("{LINES_WHOLE}{LEAF_SAME}")),
    ] {
        assert_eq!(
            read_book(&path, &[outer, fingerprint], None, Some(limit)),
            expected,
            "{outer} and a check under a limit of {limit} bytes: the check's state or its own `@more`"
        );
    }
}

#[cfg(feature = "cli")]
#[test]
fn cli_keeps_the_more_of_a_check_that_does_not_fit_after_its_section_written_whole() {
    use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

    let (_dir, path, stale, fresh) = leaf_file();
    let read = |targets: &[&str], limit: &str| {
        let output = output_of(
            command(fingerpost_program())
                .arg("read")
                .arg(&path)
                .args(targets)
                .args(["--limit", limit]),
        );
        assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
        utf8(&output.stdout).to_owned()
    };
    assert_eq!(
        read(&["Root", &stale], "110"),
        format!("{ROOT_WHOLE}{LEAF_MORE}")
    );
    assert_eq!(
        read(&["1-3", &stale], "110"),
        format!("{LINES_WHOLE}{LEAF_MORE}")
    );
    assert_eq!(
        read(&["Root", &fresh], "110"),
        format!("{ROOT_WHOLE}{LEAF_MORE}")
    );
    assert_eq!(
        read(&["Root", &stale], "250"),
        format!("{ROOT_WHOLE}{LEAF_CHANGED}")
    );
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_doc_read_keeps_the_more_of_a_check_that_does_not_fit_after_its_section_written_whole() {
    use crate::mcp_client;
    use serde_json::json;

    let (_dir, path, stale, fresh) = leaf_file();
    let mut client = mcp_client::serve(&["--limit", "110"], &[]);
    client.handshake();
    for (arguments, expected) in [
        (
            json!({"path": path, "sections": ["Root", format!("fp={stale}")]}),
            format!("{ROOT_WHOLE}{LEAF_MORE}"),
        ),
        (
            json!({"path": path, "sections": ["Root", fresh]}),
            format!("{ROOT_WHOLE}{LEAF_MORE}"),
        ),
        (
            json!({"path": path, "sections": ["Root", stale]}),
            format!("{ROOT_WHOLE}{LEAF_MORE}"),
        ),
    ] {
        let body = client.call("doc_read", &arguments);
        assert!(!body.rpc_error, "{}", body.text);
        assert!(!body.is_error, "{}", body.text);
        assert_eq!(body.text, expected, "{arguments}");
    }
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[cfg(feature = "cli")]
#[test]
fn cli_exits_one_when_a_heading_misses_while_keeping_found_targets() {
    use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

    let output = output_of(
        command(fingerpost_program())
            .arg("read")
            .arg(handbook())
            .arg("前言")
            .arg("日常用法"),
    );
    assert_eq!(output.status.code(), Some(1), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stderr), "");
    let stdout = utf8(&output.stdout);
    assert!(stdout.contains("\n涵盖范围：\n"), "{stdout}");
    assert!(
        stdout.contains(
            "@error section 日常用法 not found\n\
             @similar section 73-210 bytes=10838 ## 日常使用\n"
        ),
        "{stdout}"
    );
    assert_eq!(stdout.matches("\n@file ").count(), 1, "{stdout}");
}

#[cfg(feature = "mcp")]
#[test]
fn mcp_doc_read_missing_heading_keeps_found_targets_and_is_not_a_protocol_error() {
    use crate::mcp_client;
    use serde_json::json;

    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let body = client.call(
        "doc_read",
        &json!({
            "path": handbook(),
            "sections": ["前言", "日常用法"]
        }),
    );
    assert!(!body.rpc_error, "{}", body.text);
    assert!(!body.is_error, "{}", body.text);
    assert!(body.text.contains("\n涵盖范围：\n"), "{}", body.text);
    assert!(
        body.text.contains(
            "@error section 日常用法 not found\n\
             @similar section 73-210 bytes=10838 ## 日常使用\n"
        ),
        "{}",
        body.text
    );
    assert_eq!(body.text.matches("\n@file ").count(), 1, "{}", body.text);
    assert_eq!(client.close(), [] as [u8; 0]);
}

const ADDED_FOUR: [&str; 4] = [
    "- 学会使用通配符 `*`。",
    "- 新加的第二行。",
    "- 新加的第三行。",
    "- 新加的第四行。",
];

fn daily_fingerprint() -> String {
    let output = read_readme(&["日常使用"], None, RenderOptions::new());
    let fingerprint = first_fingerprint(&output);
    assert_eq!(fingerprint, DAILY_FINGERPRINT);
    fingerprint.to_owned()
}

fn readme_with(edit: impl FnOnce(&mut Vec<String>)) -> (tempfile::TempDir, std::path::PathBuf) {
    let mut lines = lines_of(handbook());
    edit(&mut lines);
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(dir.path(), "handbook.md", &join_lines(&lines));
    (dir, path)
}

fn read_readme(targets: &[&str], depth: Option<usize>, render: RenderOptions) -> String {
    read_at(handbook(), targets, depth, render)
}

fn read_changelog(targets: &[&str], depth: Option<usize>, render: RenderOptions) -> String {
    read_at(&fixture("CHANGELOG.md"), targets, depth, render)
}

fn read_at(path: &Path, targets: &[&str], depth: Option<usize>, render: RenderOptions) -> String {
    let targets = strings(targets);
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let options = ReadOptions::new().targets(&targets).depth(depth);
    let result = doc.read(&options, render).unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}
