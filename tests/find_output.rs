// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Find command output: limits, shared lines, NUL, and `Display` matching `write_into`.

use std::fmt::Write;

use fingerpost::{DocumentOccurrences, DocumentOptions, FindOptions, Fingerpost, RenderOptions};

const WRITTEN_GUIDE: &str = "\
preface before any heading\n\
version 1.2 of the pipe\n\
\n\
# Intro\n\
intro mentions the pipe\r\n\
second intro line\r\n\
\n\
## It's nested\n\
nested pipe line\n\
\n\
# Odd\u{1b}heading\n\
the pipe at the end of a line that runs on and on, and on and on, and on and on, and on\n\
last line without a newline";

fn each_render_options() -> Vec<RenderOptions> {
    let mut each = Vec::new();
    for limit in [None, Some(1), Some(120), Some(400)] {
        for (brief, line_number) in [(false, false), (true, false), (false, true), (true, true)] {
            each.push(
                RenderOptions::new()
                    .limit(limit)
                    .brief(brief)
                    .line_number(line_number),
            );
        }
    }
    each
}

/// Checks that `write_into` writes what `Display` writes, and `output_len` counts it.
#[track_caller]
fn assert_written(occurrences: &DocumentOccurrences) {
    let display = occurrences.to_string();
    let mut direct = String::new();
    occurrences.write_into(&mut direct).unwrap();
    assert_eq!(direct, display);
    assert_eq!(occurrences.output_len(), display.len());
}

/// What `find -n` of `patterns` writes for a file holding `text`, the brief form or not, in
/// bytes under `limit`, checked against `write_into` and `output_len`.
fn find_text(text: &str, patterns: &[&str], brief: bool, limit: Option<u64>) -> String {
    let render_options = RenderOptions::new()
        .brief(brief)
        .limit(limit)
        .line_number(true);
    find_rendered(text, patterns, render_options)
}

/// What `find` of `patterns` writes for a file holding `text` under `render_options`,
/// checked against `write_into` and `output_len`.
fn find_rendered(text: &str, patterns: &[&str], render_options: RenderOptions) -> String {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("find.md");
    std::fs::write(&path, text).unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns: Vec<String> = patterns.iter().map(|&pattern| pattern.to_owned()).collect();
    let occurrences = document
        .find(&FindOptions::new(&patterns), render_options)
        .unwrap();
    assert_written(&occurrences);
    occurrences.to_string()
}

/// Without `-n`, each form writes the lines `find -n` writes without their numbers, and
/// counts them that way under any limit.
#[test]
fn find_without_line_numbers_omits_numeric_prefixes() {
    let text = "# Top\n\nintro a\n\n## Sub\n\n- item a\n  more of the item\n\nb a\n";
    let patterns = ["a", "b"];
    for brief in [false, true] {
        let numbered = find_text(text, &patterns, brief, None);
        let bare: String = numbered
            .split_inclusive('\n')
            .map(|line| {
                line.split_once(": ")
                    .or_else(|| line.split_once("- "))
                    .filter(|(number, _)| number.bytes().all(|byte| byte.is_ascii_digit()))
                    .map_or(line, |(_, rest)| rest)
            })
            .collect();
        assert_ne!(bare, numbered, "brief {brief}");
        let render_options = RenderOptions::new().brief(brief);
        assert_eq!(
            find_rendered(text, &patterns, render_options),
            bare,
            "brief {brief}"
        );
        for limit in 0..=u64::try_from(bare.len()).unwrap() + 1 {
            find_rendered(text, &patterns, render_options.limit(Some(limit)));
        }
    }
}

/// Lines enough to put what follows them past the first 8192 bytes.
fn padding() -> String {
    let mut text = String::new();
    for number in 0..400 {
        writeln!(text, "filler line {number} of the padding text").unwrap();
    }
    text
}

/// The output of `a` and `b` on `a\nb\n` at each limit: at 67 to 71 bytes the pattern of
/// `b` fits and its line does not, and both forms write one `@more pattern` for it, as
/// they do at 65 and 66 where the pattern does not fit either.
#[test]
fn pattern_that_fits_without_its_line_writes_one_more_pattern_in_each_form() {
    let cut = "@pattern hits=1 a match=inline\n1: a\n@more pattern 2 hits=1 b match=inline\n";
    let whole = "@pattern hits=1 a match=inline\n@pattern hits=1 b match=inline\n1: a\n2: b\n";
    for limit in [None, Some(0), Some(65), Some(66), Some(72), Some(73)]
        .into_iter()
        .chain((67..=71).map(Some))
    {
        let expected = match limit {
            Some(65..=71) => cut,
            _ => whole,
        };
        for is_brief in [false, true] {
            assert_eq!(
                find_text("a\nb\n", &["a", "b"], is_brief, limit),
                expected,
                "{limit:?} brief {is_brief}"
            );
        }
    }
}

#[test]
fn brief_find_omits_a_pattern_when_none_of_its_lines_fit() {
    // If no hit fits, report the entire pattern in `@more pattern`, not `@more text`.
    let expected = "@pattern hits=1 a match=inline\n1: a\n@more pattern 2 hits=1 b match=inline\n";
    let outputs =
        [65, 66, 67, 68, 69].map(|limit| find_text("a\nb\n", &["a", "b"], true, Some(limit)));
    assert_eq!(outputs, [expected; 5]);
}

/// A required failure is reported before the body, even when other patterns cannot fit.
#[test]
fn patterns_after_a_cut_pattern_are_each_one_more_pattern() {
    let text = "a\nb\nc\nb c\n";
    let patterns = ["a", "b", "zzz", "c"];
    let expected = "@pattern hits=1 a match=inline\n\
        @error pattern hits=0 zzz not found\n\
        1: a\n@more pattern 2,4 hits=2 b match=inline\n\
        @more pattern 3-4 hits=2 c match=inline\n";
    for limit in 65..=69 {
        for is_brief in [false, true] {
            assert_eq!(
                find_text(text, &patterns, is_brief, Some(limit)),
                expected,
                "{limit} brief {is_brief}"
            );
        }
    }
}

/// A pattern some of whose lines are written keeps its pattern, and the lines left go in
/// `@more text`; the pattern after it has no line to write.
#[test]
fn pattern_with_some_lines_written_keeps_its_pattern_and_the_next_one_is_cut() {
    let text = "x1\nx2\nx3\ny\n";
    let expected = "@pattern hits=3 x match=inline\n1: x1\n2: x2\n@more text 3\n\
        @more pattern 4 hits=1 y match=inline\n";
    for limit in 43..=48 {
        for is_brief in [false, true] {
            assert_eq!(
                find_text(text, &["x", "y"], is_brief, Some(limit)),
                expected,
                "{limit} brief {is_brief}"
            );
        }
    }
}

/// A pattern found on more than 40 lines, its pattern fitting and its first line not, is
/// one `@more pattern` with every line found and the count of them.
#[test]
fn pattern_over_40_lines_is_one_more_pattern_with_all_its_lines() {
    let mut text = String::from("a\n");
    text.push_str(&"b\n".repeat(45));
    let cut = "@pattern hits=1 a match=inline\n1: a\n@more pattern 2-46 hits=45 b match=inline\n";
    // 35 for `a`, 31 for the record of `b`, 5 for its first line.
    for limit in 66..=70 {
        for is_brief in [false, true] {
            assert_eq!(
                find_text(&text, &["a", "b"], is_brief, Some(limit)),
                cut,
                "{limit} brief {is_brief}"
            );
        }
    }
    let mut written =
        String::from("@pattern hits=1 a match=inline\n@pattern hits=45 b match=inline\n1: a\n");
    for line in 2..=41 {
        writeln!(written, "{line}: b").unwrap();
    }
    written.push_str("@more text 42-46\n");
    for is_brief in [false, true] {
        assert_eq!(find_text(&text, &["a", "b"], is_brief, None), written);
    }
}

/// A pattern not found is charged and written whether it fits or not, and a failure of
/// the whole file comes first and is charged first.
#[test]
fn failures_are_charged_and_a_cut_pattern_after_them_is_still_one_more_pattern() {
    let after_miss = "@pattern hits=1 a match=inline\n\
        @error pattern hits=0 zzz not found\n\
        1: a\n@more pattern 2 hits=1 b match=inline\n";
    // 35 for `a`, 36 for the failure, 30 for the record of `b`, 5 for its line.
    for limit in 101..=105 {
        for is_brief in [false, true] {
            assert_eq!(
                find_text("a\nb\n", &["a", "zzz", "b"], is_brief, Some(limit)),
                after_miss,
                "{limit} brief {is_brief}"
            );
        }
    }
    let nul = "@error text 403 not valid: binary from this line on\n";
    let text = format!("alpha one\nbeta two\n{}\0\n", padding());
    let cut = format!(
        "{nul}@pattern hits=1 alpha match=inline\n1: alpha one\n@more pattern 2 hits=1 beta match=inline\n"
    );
    let whole = format!(
        "{nul}@pattern hits=1 alpha match=inline\n@pattern hits=1 beta match=inline\n1: alpha one\n2: beta two\n"
    );
    let size = u64::try_from(nul.len()).unwrap();
    // 35 and 13 for `alpha` and its line, 34 and 12 for `beta` and its line.
    for is_brief in [false, true] {
        for (limit, expected) in [(82, &cut), (93, &cut), (94, &whole)] {
            assert_eq!(
                find_text(&text, &["alpha", "beta"], is_brief, Some(size + limit)),
                *expected,
                "{limit} brief {is_brief}"
            );
        }
    }
}

/// Every line in these files is a hit. Both forms agree at every limit, including
/// cases where a pattern refers only to a line shared with an earlier one.
#[test]
fn both_forms_agree_at_every_limit_and_no_pattern_is_left_without_a_line() {
    let texts = ["a\nb\n", "a\nb\nb\nc\n", "ab\nb b\nxb\n"];
    for text in texts {
        for limit in 0..=100 {
            let limit = Some(limit);
            let normal = find_text(text, &["a", "b", "c"], false, limit);
            let brief = find_text(text, &["a", "b", "c"], true, limit);
            assert_eq!(normal, brief, "{text:?} {limit:?}");
            let mut last = 0;
            for line in brief.lines() {
                if line.starts_with("@pattern ") {
                    assert_eq!(last, 0, "{brief}");
                    let pattern = line
                        .split_whitespace()
                        .find(|word| !word.contains('=') && !word.starts_with('@'))
                        .unwrap();
                    assert!(
                        brief.lines().any(|body| body
                            .split_once(": ")
                            .is_some_and(|(_, text)| text.contains(pattern))),
                        "{text:?} {limit:?}\n{brief}"
                    );
                } else if let Some((number, _)) = line.split_once(": ") {
                    let number = number.parse::<usize>().unwrap();
                    assert!(number > last, "{brief}");
                    last = number;
                }
            }
        }
    }
}

#[test]
fn find_counts_two_ascii_places_on_one_line() {
    assert_eq!(
        find_text("aa aa\nbb bb\n", &["aa", "bb"], false, None),
        "@pattern hits=1 count=2 aa match=inline\n\
         @pattern hits=1 count=2 bb match=inline\n\
         1: aa aa\n\
         2: bb bb\n"
    );
}

#[test]
fn find_ignores_matches_after_the_nul_line() {
    let text = format!(
        "# Zeta notes\nalpha one\n{}nul \0 here\nzeta two\na.b after\nalpha after\n",
        padding()
    );
    let patterns = ["zeta", "alpha", "Zeta notez", r"a\.b"];
    let head = "@error text 403 not valid: binary from this line on\n\
        @error pattern hits=0 zeta not found\n\
        @similar pattern different case: lines=1\n\
        @pattern hits=1 alpha match=inline\n";
    let tail = "@error pattern hits=0 Zeta notez not found\n\
        @error pattern hits=0 a\\.b not found\n";
    assert_eq!(
        find_text(&text, &patterns, false, None),
        format!(
            "{head}{tail}@section 1-406 # Zeta notes\n2: alpha one\n3- filler line 0 of the padding text\n"
        )
    );
    assert_eq!(
        find_text(&text, &patterns, true, None),
        format!("{head}{tail}2: alpha one\n")
    );
    let missing =
        "@error pattern hits=0 zeta not found\n@similar pattern different case: lines=1\n";
    for brief in [false, true] {
        assert_eq!(
            find_text("# Zeta notes\nalpha one\n", &["zeta"], brief, None),
            missing
        );
    }

    let unescaped = format!("# T\na.b before\n{}x\0y\na.b after\n", padding());
    for brief in [false, true] {
        assert_eq!(
            find_text(&unescaped, &[r"a\.b"], brief, None),
            "@error text 403 not valid: binary from this line on\n\
            @error pattern hits=0 a\\.b not found: literal unless regex; \
            without the \\ escapes: lines=2\n"
        );
    }
}

#[test]
fn patterns_share_lines_and_only_written_lines_are_seen() {
    let text = "# H\na b\nb only\na b a\n\n# K\nb a\n";
    let patterns = ["a", "a b", "b"];
    let expected = "@pattern hits=3 count=4 a match=inline\n\
        @pattern hits=2 a b match=inline seen=2,4\n\
        @pattern hits=4 b match=inline seen=2,4,7\n";
    assert_eq!(
        find_text(text, &patterns, false, None),
        format!(
            "{expected}@section 1-5 # H\n2: a b\n3: b only\n4: a b a\n@section 6-7 # K\n7: b a\n"
        )
    );
    assert_eq!(
        find_text(text, &patterns, true, None),
        format!("{expected}2: a b\n3: b only\n4: a b a\n7: b a\n")
    );
    let cut = "@pattern hits=3 count=4 a match=inline\n\
        @pattern hits=2 a b match=inline seen=2\n\
        @pattern hits=4 b match=inline seen=2\n";
    let more = "@more text 4,7\n@more text 4\n@more text 3-4,7\n";
    assert_eq!(
        find_text(text, &patterns, false, Some(72)),
        format!("{cut}@section 1-5 # H\n2: a b\n{more}")
    );
    assert_eq!(
        find_text(text, &patterns, true, Some(72)),
        format!("{cut}2: a b\n{more}")
    );
}

#[test]
fn past_its_first_40_lines_a_pattern_counts_and_numbers_the_lines_before_the_nul_line() {
    let mut text = String::from("# M\n");
    let mut shown = String::new();
    for number in 0..60 {
        writeln!(text, "hit {number}").unwrap();
        if number < 40 {
            writeln!(shown, "{}: hit {number}", number + 2).unwrap();
        }
    }
    text.push_str(&padding());
    text.push_str("\0\nhit late\n");
    let nul = "@error text 462 not valid: binary from this line on\n";
    let head =
        format!("{nul}@pattern hits=60 hit match=inline\n@error pattern hits=0 late not found\n");
    assert_eq!(
        find_text(&text, &["hit", "late"], false, None),
        format!("{head}@section 1-463 # M\n{shown}@more section 1-463 hits=20 # M\n")
    );
    assert_eq!(
        find_text(&text, &["hit", "late"], true, None),
        format!("{head}{shown}@more text 42-61\n")
    );
    assert_eq!(
        find_text(&text, &["hit", "late"], false, Some(132)),
        format!("{head}@section 1-463 # M\n2: hit 0\n@more section 1-463 hits=59 # M\n")
    );
    assert_eq!(
        find_text(&text, &["hit", "late"], true, Some(132)),
        format!("{head}2: hit 0\n@more text 3-61\n")
    );
}

#[test]
fn write_into_matches_display_for_all_render_options() {
    let late_nul = format!("{WRITTEN_GUIDE}\n{}\nnul\0 here\n", "x".repeat(8200));
    let dir = tempfile::TempDir::new().unwrap();
    for (name, text) in [("guide.md", WRITTEN_GUIDE), ("late.md", late_nul.as_str())] {
        let path = dir.path().join(name);
        std::fs::write(&path, text).unwrap();
        let fingerpost = Fingerpost::new();
        let document = fingerpost.open(&path).unwrap();
        let patterns = [
            vec!["pipe".to_owned()],
            vec!["Intro".to_owned(), "heading".to_owned()],
            vec!["nowhere at all".to_owned(), r"1\.2".to_owned()],
        ];
        for patterns in &patterns {
            for render_options in each_render_options() {
                let options = FindOptions::new(patterns);
                assert_written(&document.find(&options, render_options).unwrap());
            }
        }
    }
}

/// A wrapped regex hit starting inside a grouped section and crossing into the next
/// section (which has no starts of its own) is accounted for by the grouped `@more section`
/// and must not emit a stray `@more text` with zero ungrouped starts.
#[test]
fn wrapped_regex_crossing_grouped_section_boundary_emits_no_zero_start_more_text() {
    let mut text = String::from("# A\n");
    for i in 0..42 {
        writeln!(text, "hit {i}").unwrap();
    }
    text.push_str("tail-a\n# B\ntail-b\n");
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("cross.md");
    std::fs::write(&path, &text).unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = [r"hit \d+|tail-a\n# B\ntail-b".to_owned()];
    let output = document
        .find(
            &FindOptions::new(&patterns).regex(true),
            RenderOptions::new().limit(Some(4096)),
        )
        .unwrap()
        .to_string();
    assert!(
        output.contains("@more section 1-44 hits=3 # A\n"),
        "{output}"
    );
    assert!(!output.contains("@more text"), "{output}");
}

/// An omitted hit in a grouped section must not swallow a later written hit's
/// continuation that another pattern brought into the body.
#[test]
fn grouped_section_keeps_a_written_hit_continuation_past_the_section_end() {
    let mut text = String::from("# A\n");
    for i in 0..42 {
        writeln!(text, "omit {i}").unwrap();
    }
    text.push_str("keep\nwrap\n# B\ntail\n");
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("group.md");
    std::fs::write(&path, &text).unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = ["omit".to_owned(), "keep\nwrap".to_owned()];
    let output = document
        .find(
            &FindOptions::new(&patterns),
            RenderOptions::new().limit(Some(180)),
        )
        .unwrap()
        .to_string();
    assert!(
        output.contains("wrap"),
        "written continuation vanished: {output}"
    );
}

/// Merged coverage of an omitted start and a later written wrapped hit must not drop the
/// written hit's continuation past the grouped section.
#[test]
fn merged_runs_do_not_drop_a_written_wrapped_continuation() {
    let mut text = String::from("# A\n");
    for i in 0..41 {
        writeln!(text, "omit {i}").unwrap();
    }
    text.push_str("keep\nwrap\n# B\ntail\n");
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("merged.md");
    std::fs::write(&path, &text).unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = ["omit".to_owned(), r"keep\nwrap".to_owned()];
    let output = document
        .find(
            &FindOptions::new(&patterns).regex(true),
            RenderOptions::new().limit(Some(220)),
        )
        .unwrap()
        .to_string();
    assert!(
        output.contains("wrap") || output.contains("@more"),
        "merged continuation vanished: {output}"
    );
}

#[test]
fn find_aa_on_aaa_counts_two_overlapping_places_on_one_line() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("aaa.txt");
    std::fs::write(&path, b"aaa\n").unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = ["aa".to_owned()];
    let output = document
        .find(
            &FindOptions::new(&patterns),
            RenderOptions::new().line_number(true),
        )
        .unwrap()
        .to_string();
    assert!(
        output.contains("@pattern hits=1 count=2 aa match=inline"),
        "{output}"
    );
}

#[test]
fn brief_limit_on_gbk_charges_the_written_utf8_bytes() {
    let dir = tempfile::TempDir::new().unwrap();
    let utf8_path = dir.path().join("jia-utf8.txt");
    let gbk_path = dir.path().join("jia-gbk.txt");
    std::fs::write(&utf8_path, "甲\n".repeat(30)).unwrap();
    std::fs::write(&gbk_path, [0xbc, 0xd7, b'\n'].repeat(30)).unwrap();
    let fingerpost = Fingerpost::new();
    let utf8 = fingerpost.open(&utf8_path).unwrap();
    let gbk = fingerpost
        .open_with(&gbk_path, DocumentOptions::new().encoding(Some("gbk")))
        .unwrap();
    let patterns = ["甲".to_owned()];
    let render = RenderOptions::new().brief(true).limit(Some(40));
    let utf8_out = utf8
        .find(&FindOptions::new(&patterns), render)
        .unwrap()
        .to_string();
    let gbk_out = gbk
        .find(&FindOptions::new(&patterns), render)
        .unwrap()
        .to_string();
    let billed = |output: &str| {
        output
            .lines()
            .filter(|line| !line.starts_with("@more"))
            .map(|line| line.len() + 1)
            .sum::<usize>()
    };
    let hit_lines = |output: &str| output.lines().filter(|line| *line == "甲").count();
    assert!(billed(&utf8_out) <= 40, "{utf8_out}");
    assert_eq!(hit_lines(&utf8_out), 1, "{utf8_out}");
    assert!(
        billed(&gbk_out) <= 40,
        "GBK brief billed file bytes: billed={} output={gbk_out}",
        billed(&gbk_out)
    );
    assert_eq!(
        hit_lines(&gbk_out),
        hit_lines(&utf8_out),
        "GBK wrote more hit lines under the same UTF-8 limit\nutf8:\n{utf8_out}\ngbk:\n{gbk_out}"
    );
}

#[test]
fn late_nul_keeps_overlapping_find_count_of_aa_on_aaa() {
    let mut bytes = b"aaa\n".to_vec();
    bytes.extend(std::iter::repeat_n(b'x', 8200));
    bytes.push(b'\n');
    bytes.push(0);
    bytes.extend_from_slice(b"tail\n");
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("nul.txt");
    std::fs::write(&path, &bytes).unwrap();
    let fingerpost = Fingerpost::new();
    let document = fingerpost.open(&path).unwrap();
    let patterns = ["aa".to_owned()];
    let output = document
        .find(
            &FindOptions::new(&patterns),
            RenderOptions::new().line_number(true),
        )
        .unwrap()
        .to_string();
    assert!(
        output.contains("count=2"),
        "late NUL recount dropped overlapping places: {output}"
    );
}

#[test]
fn literal_find_matches_u3000_and_nbsp_literally_without_wrapping() {
    for brief in [false, true] {
        // 1. Pattern and file both contain U+3000 (no -r): must hit literally.
        assert_eq!(
            find_text(
                "chapter\u{3000}intro\n",
                &["chapter\u{3000}intro"],
                brief,
                None
            ),
            "@pattern hits=1 chapter\u{3000}intro match=inline\n1: chapter\u{3000}intro\n",
            "u3000 brief={brief}"
        );

        // 2. Pattern and file both contain NBSP (no -r): must hit literally, and
        // case-only differences still produce a suggestion.
        assert_eq!(
            find_text("foo\u{00a0}bar\n", &["foo\u{00a0}bar"], brief, None),
            "@pattern hits=1 foo\u{00a0}bar match=inline\n1: foo\u{00a0}bar\n",
            "nbsp brief={brief}"
        );
        assert_eq!(
            find_text("FOO\u{00a0}BAR\n", &["foo\u{00a0}bar"], brief, None),
            "@error pattern hits=0 foo\u{00a0}bar not found\n\
             @similar pattern different case: lines=1\n",
            "nbsp case hint brief={brief}"
        );

        // 3. Pattern has ASCII space, file has U+3000 or NBSP: must not hit.
        assert_eq!(
            find_text("chapter\u{3000}intro\n", &["chapter intro"], brief, None),
            "@error pattern hits=0 chapter intro not found\n",
            "space vs u3000 brief={brief}"
        );
        assert_eq!(
            find_text("foo\u{00a0}bar\n", &["foo bar"], brief, None),
            "@error pattern hits=0 foo bar not found\n",
            "space vs nbsp brief={brief}"
        );

        // 4. An ASCII space matches both a tab and a line break with indentation.
        assert_eq!(
            find_text(
                "chapter\tintro\nchapter\n  intro\n",
                &["chapter intro"],
                brief,
                None
            ),
            "@pattern hits=2 chapter intro match=inline lines=1 match=wrapped lines=2\n\
             1: chapter\tintro\n2: chapter\n3:   intro\n",
            "space wraps brief={brief}"
        );

        // 5. Pattern has U+3000 without ASCII space/tab: stays single-line, never wraps.
        assert_eq!(
            find_text(
                "chapter\nintro\nchapter\u{3000}\nintro\nchapter intro\n",
                &["chapter\u{3000}intro"],
                brief,
                None
            ),
            "@error pattern hits=0 chapter\u{3000}intro not found\n",
            "u3000 no wrap brief={brief}"
        );

        // 6. Mixed U+3000 + ASCII space wraps only on the ASCII space, and a multi-pattern
        // call combining a U+3000 literal with a wrappable phrase finds both.
        assert_eq!(
            find_text(
                "chapter\u{3000}intro\nnext\nchapter intro\nnext\n",
                &["chapter\u{3000}intro next"],
                brief,
                None
            ),
            if brief {
                "@pattern hits=1 chapter\u{3000}intro next match=wrapped\n\
                 1: chapter\u{3000}intro\n2: next\n"
            } else {
                "@pattern hits=1 chapter\u{3000}intro next match=wrapped\n\
                 1: chapter\u{3000}intro\n2: next\n3- chapter intro\n4- next\n"
            },
            "mixed u3000 and space brief={brief}"
        );
        assert_eq!(
            find_text(
                "chapter\u{3000}intro\na\nb\n",
                &["chapter\u{3000}intro", "a b"],
                brief,
                None
            ),
            "@pattern hits=1 chapter\u{3000}intro match=inline\n\
             @pattern hits=1 a b match=wrapped\n\
             1: chapter\u{3000}intro\n2: a\n3: b\n",
            "mixed patterns brief={brief}"
        );
    }
}
