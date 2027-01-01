// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The three tools: rejected arguments, paths, and `doc_edit` on one path and on two.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::mcp_client::{self, edit_input, path_str};
use crate::process_fixture::{self, utf8};

#[test]
fn bad_arguments_do_not_run_the_tool() {
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("note.txt");
    std::fs::write(&fixture, "First\n").unwrap();
    let path = path_str(&fixture);
    let unknown = client.call("doc_read", &json!({"path": path, "extra": 1}));
    mcp_client::assert_parameter_rejected(&unknown);
    let missing = client.call("doc_find", &json!({"path": path}));
    mcp_client::assert_parameter_rejected(&missing);
    let multiple = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["First"], "section": ["Notes"]}),
    );
    mcp_client::assert_parameter_rejected(&multiple);
    let check = client.call(
        "doc_read",
        &json!({"path": path, "sections": ["alpha"], "line_number": true}),
    );
    mcp_client::assert_parameter_rejected(&check);
    let mut edit = edit_input(&fixture, "First", "Second");
    edit["line_number"] = json!(true);
    let replace = client.call("doc_edit", &edit);
    mcp_client::assert_parameter_rejected(&replace);
    let _ = client.close();
    assert_eq!(std::fs::read(&fixture).unwrap(), b"First\n");
}

#[test]
fn doc_read_lines_take_pairs_and_invalid_ones_report_in_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "alpha\nbeta\ngamma\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let pairs = client.call(
        "doc_read",
        &json!({"path": path, "lines": [[1, 2], [3, 3]]}),
    );
    assert!(!pairs.rpc_error && !pairs.is_error, "{}", pairs.text);
    assert_eq!(
        pairs.text,
        "@lines 1-2\n@text\nalpha\nbeta\n@lines 3\n@text\ngamma\n"
    );
    let flat = client.call("doc_read", &json!({"path": path, "lines": [1, 2]}));
    let nested = client.call("doc_read", &json!({"path": path, "lines": [[1, 2]]}));
    assert!(!flat.rpc_error && !flat.is_error, "{}", flat.text);
    assert_eq!(flat.text, nested.text, "two numbers are one pair");
    for (pair, as_text) in [
        (json!([0, 0]), "0"),
        (json!([-2, -2]), "-2"),
        (json!([1.5, 2]), "1.5-2"),
        (json!([2.0, 2.0]), "2.0"),
        (json!([-100, -1]), "-100--1"),
        (json!([3, 1]), "3-1"),
    ] {
        let invalid = client.call("doc_read", &json!({"path": path, "lines": [pair]}));
        assert!(!invalid.rpc_error && !invalid.is_error, "{}", invalid.text);
        assert_eq!(
            invalid.text,
            format!("@error lines {as_text} not valid\n"),
            "an invalid line target reports its text"
        );
    }
    for lines in [json!(["1-2"]), json!("1-2")] {
        let read = client.call("doc_read", &json!({"path": path, "lines": lines}));
        assert!(!read.rpc_error && !read.is_error, "{}", read.text);
        assert!(read.text.starts_with("@lines 1-2\n"), "{}", read.text);
    }
    for lines in [
        json!([3]),
        json!([1, 2, 3]),
        json!([[true, 1]]),
        json!(true),
    ] {
        let refused = client.call("doc_read", &json!({"path": path, "lines": lines}));
        mcp_client::assert_parameter_rejected(&refused);
    }
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn fingerprint_field_on_read_or_edit_is_an_unknown_field() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("no-headings.txt");
    std::fs::copy(process_fixture::core_fixture("no-headings.txt"), &copy).unwrap();
    let before = std::fs::read(&copy).unwrap();
    let path = path_str(&copy);
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = client.call(
        "doc_read",
        &json!({"path": path, "sections": ["1"], "fingerprint": "alpha"}),
    );
    let mut edit = edit_input(&copy, "1", "rewritten");
    edit["fingerprint"] = json!("alpha");
    let replace = client.call("doc_edit", &edit);
    let _ = client.close();
    for body in [&read, &replace] {
        mcp_client::assert_parameter_rejected(body);
        assert!(
            body.text.contains("unknown field `fingerprint`"),
            "{}",
            body.text
        );
    }
    assert_eq!(std::fs::read(&copy).unwrap(), before);
}

#[test]
fn singular_or_wrong_field_names_stay_unknown_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "alpha\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = client.call("doc_read", &json!({"path": path, "line": "1"}));
    let find = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["a"], "lines": ["1"]}),
    );
    let mut edit = edit_input(&path, "alpha", "beta");
    edit["edits"][0]["fp"] = json!("alpha");
    let replace = client.call("doc_edit", &edit);
    let _ = client.close();
    for (body, field, known) in [
        (&read, "line", "lines"),
        (&find, "lines", "patterns"),
        (&replace, "fp", "old"),
    ] {
        mcp_client::assert_parameter_rejected(body);
        assert!(
            body.text.contains(&format!("unknown field `{field}`")),
            "{}",
            body.text
        );
        assert!(
            body.text.contains(known),
            "the error names the fields there are:\n{}",
            body.text
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), b"alpha\n");
}

#[test]
fn argument_shapes_models_send_outside_the_schema_run_or_name_the_fix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# Root\n## One\nword\n## Two\nword\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let host = json!({"description": "Read section One", "mcpDetails": {"description": "x"}});
    let headings = client.call(
        "doc_read",
        &json!({"path": path, "sections": ["One", "Two"]}),
    );
    let heading = client.call(
        "doc_read",
        &json!({"path": path, "sections": ["One"], "section": "Two", "description": host["description"]}),
    );
    let regex = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["^## "], "regex": true}),
    );
    let in_regex = client.call(
        "doc_find",
        &json!({"path": path, "regex": "^## ", "mcpDetails": host["mcpDetails"]}),
    );
    let mut edit = edit_input(&path, "## Two\nword", "## Two\nWORD");
    edit["description"] = host["description"].clone();
    edit["mcpDetails"] = host["mcpDetails"].clone();
    let edited = client.call("doc_edit", &edit);
    let both = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "regex": "wo.d"}),
    );
    assert_eq!(utf8(&client.close()), "");
    for body in [&headings, &heading, &regex, &in_regex, &edited] {
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
    }
    assert_eq!(heading.text, headings.text);
    assert_eq!(in_regex.text, regex.text);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"# Root\n## One\nword\n## Two\nWORD\n"
    );
    mcp_client::assert_tool_error(
        &both,
        "failed to deserialize parameters: regex takes true or false; put the expression in patterns",
    );
}

#[test]
fn verbose_tools_keep_scoped_hits_and_mixed_checks_in_the_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# Root\n## One\nbefore\nword\nafter\n## Two\nword\n").unwrap();
    let mut client = mcp_client::serve(&["-v"], &[]);
    client.handshake();
    let heading = "Root > ## One";
    let found = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "section": heading}),
    );
    assert!(!found.rpc_error && !found.is_error, "{}", found.text);
    assert_eq!(
        found.text,
        "@pattern hits=1 word match=inline\n@section 2-5 ## One\n3- before\n4: word\n5- after\n"
    );
    let section = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
    let fp = section
        .text
        .split_whitespace()
        .find_map(|field| field.strip_prefix("fp="))
        .unwrap();
    let mixed = client.call(
        "doc_read",
        &json!({"path": path, "sections": [heading, format!("fp={fp}")], "lines": [[7, 7]]}),
    );
    assert!(!mixed.rpc_error && !mixed.is_error, "{}", mixed.text);
    assert_eq!(
        mixed.text,
        format!(
            "{}@section 2-5 state=same ## One\n@lines 7 ## Two\n@text\nword\n",
            section.text
        )
    );
    let stderr = client.close();
    assert!(utf8(&stderr).contains("added_lines=2"), "{}", utf8(&stderr));
}

#[test]
fn find_takes_an_fp_for_its_section_with_or_without_the_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# Root\n## One\nbefore\nword\nafter\n## Two\nword\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let section = client.call("doc_read", &json!({"path": path, "sections": ["One"]}));
    let fp = section
        .text
        .split_whitespace()
        .find_map(|field| field.strip_prefix("fp="))
        .unwrap()
        .to_owned();
    let mut find = |heading: &str| {
        let found = client.call(
            "doc_find",
            &json!({"path": path, "patterns": ["word"], "section": heading}),
        );
        assert!(!found.rpc_error && !found.is_error, "{}", found.text);
        found.text
    };
    let by_heading = find("One");
    assert!(
        by_heading.contains("4: word\n") && !by_heading.contains("7:"),
        "{by_heading}"
    );
    assert_eq!(find(&format!("fp={fp}")), by_heading);
    assert_eq!(find(&fp), by_heading);
    std::fs::write(
        &path,
        "# Root\n## Zero\n## One\nbefore\nword\nafter\n## Two\nword\n",
    )
    .unwrap();
    assert_eq!(find(&fp), find("One"));
    let second = fp
        .char_indices()
        .skip(1)
        .find(|&(_, c)| c.is_uppercase())
        .unwrap()
        .0;
    let bad = format!("Ubuntuy{}", &fp[second..]);
    assert_eq!(
        find(&bad),
        format!("@error fingerprint {bad} not valid: unknown word\n")
    );
    std::fs::write(&path, "# Other\ntext\n").unwrap();
    assert_eq!(find(&fp), "@error section 2-5 not found\n");
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[test]
fn fp_copied_with_the_rest_of_its_record_takes_the_section_its_heading_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# Root\n## One\nbefore\nword\nafter\n## Two\nword\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = |client: &mut mcp_client::Client, heading: &str| {
        let read = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
        assert!(!read.rpc_error && !read.is_error, "{}", read.text);
        read.text
    };
    let fp = fingerprint_of(&read(&mut client, "One"));
    let section = read(&mut client, &format!("fp={fp}"));
    assert_eq!(section, "@section 2-5 state=same ## One\n");
    for heading in [
        format!("fp={fp} ## One"),
        format!("fp={fp} state=same ## One"),
        format!("{fp} One"),
        format!("fp={fp} state=moved"),
    ] {
        assert_eq!(read(&mut client, &heading), section, "{heading}");
    }
    assert_eq!(
        read(&mut client, &format!("fp={fp} ## Two")),
        "@error section 2-5 not found\n@file 1-7 bytes=44 note.md\n@section 1-7 bytes=44 # Root\n\
         @section 2-5 bytes=25 ## One\n@section 6-7 bytes=12 ## Two\n"
    );
    let mut find = |heading: String| {
        client
            .call(
                "doc_find",
                &json!({"path": path, "patterns": ["word"], "section": heading}),
            )
            .text
    };
    let by_heading = find("One".to_owned());
    assert!(by_heading.contains("4: word\n"), "{by_heading}");
    assert_eq!(find(format!("fp={fp} ## One")), by_heading);
    let edit = |heading: String| json!({"path": path, "edits": [{"section": heading, "old": "before", "new": "BEFORE"}]});
    let rejected = client.call("doc_edit", &edit(format!("fp={fp} ## Two")));
    assert!(
        rejected.text.starts_with("@error section 2-5 not found\n"),
        "{}",
        rejected.text
    );
    let saved = client.call("doc_edit", &edit(format!("fp={fp} ## One")));
    assert!(saved.text.contains("@saved\n"), "{}", saved.text);

    std::fs::write(&path, crate::spec_read::ESCAPED_PARENTS).unwrap();
    let items = read(&mut client, "Item");
    let fps: Vec<String> = items
        .lines()
        .filter(|line| line.starts_with("@section "))
        .map(fingerprint_of)
        .collect();
    let [escaped, literal] = fps.as_slice() else {
        panic!("{items}");
    };
    let one = |client: &mut mcp_client::Client, heading: String| {
        read(client, &heading).lines().next().unwrap().to_owned()
    };
    assert!(
        one(&mut client, format!("fp={escaped} path=ambiguous ## Item"))
            .starts_with("@section 2-3 "),
        "{items}"
    );
    assert!(
        one(&mut client, format!("fp={literal} # V\\0331 > ## Item")).starts_with("@section 5-6 "),
        "{items}"
    );
    assert_eq!(
        one(&mut client, format!("fp={escaped} # V\\0331 > ## Item")),
        "@error section 2-3 not found"
    );
    assert_eq!(client.close(), [] as [u8; 0]);
}

#[test]
fn stale_fingerprint_of_a_read_section_gives_the_section_once_with_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# Root\n## One\nbefore\nword\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let heading = "Root > ## One";
    let section = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
    assert!(!section.rpc_error && !section.is_error, "{}", section.text);
    let fp = section
        .text
        .split_whitespace()
        .find_map(|field| field.strip_prefix("fp="))
        .unwrap();
    std::fs::write(&path, "# Root\n## One\nbefore\nword\nadded\n").unwrap();
    let changed = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
    assert!(!changed.rpc_error && !changed.is_error, "{}", changed.text);
    let (range, new_fp) = changed
        .text
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("@section "))
        .and_then(|rest| rest.split_once(" fp="))
        .unwrap();
    let both = client.call(
        "doc_read",
        &json!({"path": path, "sections": [heading, fp]}),
    );
    assert!(!both.rpc_error && !both.is_error, "{}", both.text);
    assert_eq!(
        both.text,
        format!(
            "{changed}@section {range} fp={new_fp} state=changed ## One\n",
            changed = changed.text
        )
    );
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn doc_find_with_whole_appends_sections_as_returned_by_doc_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(
        &path,
        "# Root\n## One\nbefore\nword\nafter\n## Two\nword\nword again\n",
    )
    .unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let plain = client.call("doc_find", &json!({"path": path, "patterns": ["word"]}));
    let with = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "whole": true}),
    );
    let read = client.call(
        "doc_read",
        &json!({"path": path, "sections": ["One", "Two"]}),
    );
    let off = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "whole": false}),
    );
    for body in [&plain, &with, &read, &off] {
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
    }
    assert_eq!(off.text, plain.text);
    assert_eq!(with.text, format!("{}{}", plain.text, read.text));
    assert_eq!(with.text.matches(" fp=").count(), 2, "{}", with.text);
    let wrong_type = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "whole": "yes"}),
    );
    mcp_client::assert_parameter_rejected(&wrong_type);
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn doc_find_with_whole_returns_matching_subsection_after_truncated_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let mut big = String::new();
    for n in 1..=40 {
        writeln!(big, "filler line {n}").unwrap();
    }
    std::fs::write(
        &path,
        format!("# Root\nword in root\n## Big\n{big}## Target\nthe word here\n"),
    )
    .unwrap();
    let mut client = mcp_client::serve(&["--limit", "600"], &[]);
    client.handshake();
    let plain = client.call("doc_find", &json!({"path": path, "patterns": ["word"]}));
    let with = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "whole": true}),
    );
    let target = client.call("doc_read", &json!({"path": path, "sections": ["Target"]}));
    assert_eq!(utf8(&client.close()), "");
    for body in [&plain, &with, &target] {
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
    }
    assert!(
        plain
            .text
            .ends_with("@section 44-45 ## Target\n45: the word here\n"),
        "{}",
        plain.text
    );
    assert!(
        target.text.starts_with("@section 44-45 fp="),
        "{}",
        target.text
    );
    let big_bytes = "## Big\n".len() + big.len();
    assert_eq!(
        with.text,
        format!(
            "{}@section 1-45\n@text 1-2\n# Root\nword in root\n\
             @more section 3-43 bytes={big_bytes} ## Big\n{}",
            plain.text, target.text
        )
    );
}

#[test]
fn ambiguous_path_written_with_an_escape_edits_nothing() {
    use crate::spec_read::{ESCAPED_ITEM_NOT_UNIQUE, ESCAPED_PARENTS};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("escaped.md");
    std::fs::write(&path, ESCAPED_PARENTS).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = client.call("doc_read", &json!({"path": path, "sections": ["Item"]}));
    assert!(!read.rpc_error && !read.is_error, "{}", read.text);
    let labels: Vec<&str> = read
        .text
        .lines()
        .filter(|line| line.starts_with("@section "))
        .map(|line| {
            line.split_once(" fp=")
                .unwrap()
                .1
                .split_once(' ')
                .unwrap()
                .1
        })
        .collect();
    assert_eq!(labels, ["path=ambiguous ## Item", "# V\\0331 > ## Item"]);
    let edit = |heading: &str| json!({"path": path, "edits": [{"section": heading, "old": "same", "new": "NEW"}]});
    let rejected = client.call("doc_edit", &edit("## Item"));
    assert!(
        !rejected.rpc_error && !rejected.is_error,
        "{}",
        rejected.text
    );
    assert_eq!(rejected.text, ESCAPED_ITEM_NOT_UNIQUE);
    assert_eq!(std::fs::read(&path).unwrap(), ESCAPED_PARENTS.as_bytes());
    let saved = client.call("doc_edit", &edit("# V\\0331 > ## Item"));
    assert!(!saved.rpc_error && !saved.is_error, "{}", saved.text);
    assert_eq!(
        saved.text,
        "@edited 6 shift=0 # V\\0331 > ## Item\n@saved\n@text\nNEW\n"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "# V\u{1b}1\n## Item\nsame\n# V\\0331\n## Item\nNEW\n".as_bytes()
    );
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn written_label_never_edits_another_section() {
    use crate::spec_read::{ESCAPED_SIBLINGS, SEPARATOR_IN_A_HEADING, SEPARATOR_PATH_NOT_UNIQUE};

    let dir = tempfile::tempdir().unwrap();
    let book = dir.path().join("book.md");
    std::fs::write(&book, SEPARATOR_IN_A_HEADING).unwrap();
    let chapter = dir.path().join("chapter.md");
    std::fs::write(&chapter, ESCAPED_SIBLINGS).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = client.call("doc_read", &json!({"path": book, "lines": [[3, 3]]}));
    assert!(!read.rpc_error && !read.is_error, "{}", read.text);
    assert_eq!(read.text, "@lines 3 path=ambiguous ## A > B\n@text\nsame\n");
    let edit = client.call(
        "doc_edit",
        &json!({"path": book, "edits": [{"section": "## A > B", "old": "same", "new": "NEW"}]}),
    );
    assert!(!edit.rpc_error && !edit.is_error, "{}", edit.text);
    assert_eq!(edit.text, SEPARATOR_PATH_NOT_UNIQUE);
    assert_eq!(
        std::fs::read(&book).unwrap(),
        SEPARATOR_IN_A_HEADING.as_bytes()
    );
    let read = client.call("doc_read", &json!({"path": chapter, "lines": [[3, 3]]}));
    assert!(!read.rpc_error && !read.is_error, "{}", read.text);
    assert_eq!(read.text, "@lines 3 path=ambiguous\n@text\nsame\n");
    assert_eq!(
        std::fs::read(&chapter).unwrap(),
        ESCAPED_SIBLINGS.as_bytes()
    );
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn outline_line_that_would_name_another_section_is_not_a_label() {
    use crate::spec_read::{OUTLINE_HIDES_ANOTHER, OUTLINE_HIDES_ANOTHER_DEPTH_TWO};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hidden.md");
    std::fs::write(&path, OUTLINE_HIDES_ANOTHER).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let outline = client.call("doc_read", &json!({"path": path}));
    assert!(!outline.rpc_error && !outline.is_error, "{}", outline.text);
    assert_eq!(
        outline.text,
        format!(
            "@file 1-5 bytes=38 hidden.md\n{}@more sections=1 blocks=0\n",
            &OUTLINE_HIDES_ANOTHER_DEPTH_TWO
                [..OUTLINE_HIDES_ANOTHER_DEPTH_TWO.rfind("@section").unwrap()]
        )
    );
    let edit = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"section": "# Elsewhere", "old": "same", "new": "NEW"}]}),
    );
    assert!(!edit.rpc_error && !edit.is_error, "{}", edit.text);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        "# V\u{1b}1\nsame\n# Elsewhere\n## V\\0331\nNEW\n".as_bytes(),
        "the section listed without a label keeps its bytes"
    );
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn inline_hits_allow_different_spacing_but_edits_need_the_printed_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let original = "# Release\n### Fixed\nImprove French translation.\n";
    std::fs::write(&path, original).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let heading = "# Release > ## Fixed";
    let read = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
    assert!(!read.rpc_error && !read.is_error, "{}", read.text);
    assert!(read.text.starts_with("@section 2-3 fp="), "{}", read.text);
    assert!(
        read.text
            .ends_with("@text\n### Fixed\nImprove French translation.\n")
    );
    let pattern = "Improve  French translation.";
    let found = client.call(
        "doc_find",
        &json!({"path": path, "patterns": [pattern], "section": heading}),
    );
    assert!(!found.rpc_error && !found.is_error, "{}", found.text);
    assert_eq!(
        found.text,
        "@pattern hits=1 Improve  French translation. match=inline\n\
         @section 2-3 ### Fixed\n3: Improve French translation.\n"
    );
    let edit = |old: &str| json!({"path": path, "edits": [{"section": heading, "old": old, "new": "Updated."}]});
    let rejected = client.call("doc_edit", &edit(pattern));
    assert!(
        !rejected.rpc_error && !rejected.is_error,
        "{}",
        rejected.text
    );
    assert_eq!(
        rejected.text,
        "@error old 3 kind=whitespace not found\n@lines 3 ### Fixed\n@text\nImprove French translation.\n"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    let printed = found.text.split_once("3: ").unwrap().1.trim_end();
    let saved = client.call("doc_edit", &edit(printed));
    assert!(!saved.rpc_error && !saved.is_error, "{}", saved.text);
    assert_eq!(
        saved.text,
        "@edited 3 shift=0 ### Fixed\n@saved\n@text\nUpdated.\n"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Release\n### Fixed\nUpdated.\n"
    );
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn edit_with_all_replaces_every_place_and_a_line_break_is_a_tool_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "# A\nold x old\n# B\nold\n").unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let found = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["old"], "section": "A"}),
    );
    assert!(!found.rpc_error && !found.is_error, "{}", found.text);
    assert_eq!(
        found.text,
        "@pattern hits=1 count=2 old match=inline\n@section 1-2 # A\n2: old x old\n"
    );
    let edit = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [
            {"section": "A", "old": "old", "new": "new", "all": true},
            {"old": "# B", "new": "# C", "all": false}
        ]}),
    );
    assert!(!edit.rpc_error && !edit.is_error, "{}", edit.text);
    assert_eq!(
        edit.text,
        "@replaced 2 edit=1 count=2 remaining=0 shift=0\n@edited 3 edit=2 shift=0\n@saved\n@text\n# C\n"
    );
    let written = "# A\nnew x new\n# C\nold\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    let broken = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"old": "new", "new": "a\nb", "all": true}]}),
    );
    mcp_client::assert_tool_error(
        &broken,
        "error: new text cannot contain line breaks when replacing all\n",
    );
    let missing = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"old": "absent", "new": "x", "all": true}]}),
    );
    assert!(!missing.rpc_error && !missing.is_error, "{}", missing.text);
    assert!(
        missing.text.starts_with("@error old not found"),
        "{}",
        missing.text
    );
    let wrong_type = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"old": "new", "new": "x", "all": "yes"}]}),
    );
    mcp_client::assert_parameter_rejected(&wrong_type);
    assert_eq!(utf8(&client.close()), "");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
}

/// The words after `fp=` on the first line of `text` that has them.
fn fingerprint_of(text: &str) -> String {
    let words = text
        .split_once(" fp=")
        .map(|(_, rest)| rest)
        .unwrap_or_default();
    words
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[test]
fn passage_echo_shows_the_unchanged_lines_with_text_around_what_it_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(
        &path,
        "# Guide\n## Steps\nkeep\nold one\n\nfirst\na\nlast\n\ntail\n",
    )
    .unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let steps = json!({"path": path, "sections": ["Steps"]});
    let heading = format!(
        "fp={}",
        fingerprint_of(&client.call("doc_read", &steps).text)
    );
    let edited = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [
            {"section": heading, "old": "first", "end": "last", "new": "P"},
            {"section": heading, "old": "old one", "new": "OLD"}
        ]}),
    );
    assert!(!edited.rpc_error && !edited.is_error, "{}", edited.text);
    let heading = format!(
        "fp={}",
        fingerprint_of(&client.call("doc_read", &steps).text)
    );
    assert_eq!(
        edited.text,
        format!(
            "@edited 4 edit=2 shift=0 ## Steps\n@saved\n@text\nOLD\n\
             @edited 6 edit=1 shift=-2 ## Steps\n@saved\n@text\nP\n7- \n8- tail\n\
             @section 2-8 {heading} ## Steps\n"
        )
    );
    let edited = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{
            "section": heading, "old": "keep", "end": "OLD", "new": "1\n2\n3\n4\n5\n6\n7\n8"
        }]}),
    );
    assert!(!edited.rpc_error && !edited.is_error, "{}", edited.text);
    let heading = format!(
        "fp={}",
        fingerprint_of(&client.call("doc_read", &steps).text)
    );
    assert_eq!(
        edited.text,
        format!(
            "@edited 3-10 shift=6 ## Steps\n@saved\n@text 3-4,9-10\n2- ## Steps\n1\n2\n7\n8\n11- \n12- P\n\
             @more text 5-8\n@section 2-14 {heading} ## Steps\n"
        )
    );
    let edited = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [
            {"section": heading, "old": "1", "end": "2", "new": "A"},
            {"section": heading, "old": "4", "end": "5", "new": "B"}
        ]}),
    );
    assert!(!edited.rpc_error && !edited.is_error, "{}", edited.text);
    let heading = format!(
        "fp={}",
        fingerprint_of(&client.call("doc_read", &steps).text)
    );
    assert_eq!(
        edited.text,
        format!(
            "@edited 3 edit=1 shift=-1 ## Steps\n@saved\n@text\n2- ## Steps\nA\n4- 3\n\
             @edited 5 edit=2 shift=-1 ## Steps\n@saved\n@text\nB\n6- 6\n\
             @section 2-12 {heading} ## Steps\n"
        )
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Guide\n## Steps\nA\n3\nB\n6\n7\n8\n\nP\n\ntail\n"
    );
}

#[test]
fn passage_edit_takes_old_through_end_only_while_its_section_is_as_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let text =
        "# Guide\nintro\n## Steps\nfirst step\n- a\n- b\nend of steps\n## After\nend of steps\n";
    std::fs::write(&path, text).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let read = client.call("doc_read", &json!({"path": path, "sections": ["Steps"]}));
    let taken = fingerprint_of(&read.text);
    std::fs::write(&path, text.replace("- b", "- B")).unwrap();
    let passage = |heading: &str| {
        json!({"path": path, "edits": [{
            "section": heading, "old": "first step", "end": "end of steps", "new": "one step"
        }]})
    };
    let stale = client.call("doc_edit", &passage(&taken));
    assert!(!stale.rpc_error && !stale.is_error, "{}", stale.text);
    let current = fingerprint_of(&stale.text);
    assert_eq!(
        stale.text,
        format!(
            "@error section changed since its fingerprint; if the edit still fits, retry with the new fp in section\n\
             @section 3-7 fp={current} state=changed\n@text\n## Steps\nfirst step\n- a\n- B\nend of steps\n"
        )
    );
    assert_ne!(current, taken);
    let edited = client.call("doc_edit", &passage(&format!("fp={current}")));
    assert!(!edited.rpc_error && !edited.is_error, "{}", edited.text);
    let after = fingerprint_of(
        &client
            .call("doc_read", &json!({"path": path, "sections": ["Steps"]}))
            .text,
    );
    assert_eq!(
        edited.text,
        format!(
            "@edited 4 shift=-3 ## Steps\n@saved\n@text\n3- ## Steps\none step\n5- ## After\n\
             @section 3-4 fp={after} ## Steps\n"
        )
    );
    let written = "# Guide\nintro\n## Steps\none step\n## After\nend of steps\n";
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

    let mut fingerprint_read = |heading: &str| {
        let read = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
        format!("fp={}", fingerprint_of(&read.text))
    };
    let guide = fingerprint_read("Guide");
    let steps = fingerprint_read("Steps");
    let mut ends = |old: &str, end: &str, heading: &str| {
        client.call(
            "doc_edit",
            &json!({"path": path, "edits": [{"section": heading, "old": old, "end": end, "new": "x"}]}),
        )
    };
    let outside = ends("one step", "end of steps", &steps);
    assert!(
        outside
            .text
            .starts_with("@error end not found\n@lines 5-6\n@text\n## After\nend of steps\n"),
        "{}",
        outside.text
    );
    let before = ends("one step", "## Steps", &steps);
    assert!(
        before.text.starts_with("@error end not found"),
        "{}",
        before.text
    );
    let many = ends("intro", "step", &guide);
    assert!(
        many.text.starts_with("@error end 4,6 not unique"),
        "{}",
        many.text
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn heading_fp_limits_any_edit_and_a_passage_needs_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    let written = "# Guide\nintro\n## Steps\none step\n## After\nend of steps\n";
    std::fs::write(&path, written).unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let mut fingerprint_read = |heading: &str| {
        let read = client.call("doc_read", &json!({"path": path, "sections": [heading]}));
        format!("fp={}", fingerprint_of(&read.text))
    };
    let guide = fingerprint_read("Guide");
    let steps = fingerprint_read("Steps");
    let refused = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"section": guide, "old": "intro", "new": "x", "end": "one step", "all": true}]}),
    );
    mcp_client::assert_parameter_rejected(&refused);
    let without = format!(
        "@error end 2-4 not valid: section is not an fp; nothing written; \
         to replace the lines below, retry with the fp below in section\n\
         @section 1-6 {guide} # Guide\n@lines 2-4 # Guide\n@text\nintro\n## Steps\none step\n"
    );
    for heading in [None, Some("Guide")] {
        let failed = client.call(
            "doc_edit",
            &json!({"path": path, "edits": [{"section": heading, "old": "intro", "new": "x", "end": "one step"}]}),
        );
        assert!(!failed.rpc_error && !failed.is_error, "{}", failed.text);
        assert_eq!(failed.text, without, "{heading:?}");
    }
    let failed = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"section": "fp=NoSuchWords", "old": "intro", "new": "x", "end": "one step"}]}),
    );
    mcp_client::assert_tool_error(
        &failed,
        "error: invalid fingerprint 'fp=NoSuchWords': unknown word\n",
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), written);
    let batch = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [
            {"section": guide, "old": "intro", "new": "Intro"},
            {"section": steps, "old": "## Steps", "end": "one step", "new": "## Steps\nonly step"},
            {"old": "end of steps", "new": "the end"}
        ]}),
    );
    assert!(!batch.rpc_error && !batch.is_error, "{}", batch.text);
    let since = client.call(
        "doc_edit",
        &json!({"path": path, "edits": [{"section": guide, "old": "Intro", "new": "x"}]}),
    );
    assert!(
        since
            .text
            .starts_with("@error section changed since its fingerprint;"),
        "{}",
        since.text
    );
    assert_eq!(utf8(&client.close()), "");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "# Guide\nIntro\n## Steps\nonly step\n## After\nthe end\n"
    );
}

#[test]
fn heading_in_plain_text_points_to_content_or_lines_and_the_edit_keeps_its_scope() {
    let dir = tempfile::tempdir().unwrap();
    let rst = dir.path().join("guide.rst");
    let md = dir.path().join("guide.md");
    let text = "A Minimal Application\n---------------------\n\n\
                .. code-block:: python\n\n    def hello_world():\n        return \"<p>Hello, World!</p>\"\n";
    std::fs::write(&rst, text).unwrap();
    std::fs::write(&md, text).unwrap();
    let heading = "A Minimal Application";
    let old = "        return \"<p>Hello, World!</p>\"";
    let new_text = "        return \"<p>Hello, Flask!</p>\"";
    let hint = format!(
        "@error section {heading} not found: \
         plain text has no headings; find by content or read lines\n"
    );
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let found = client.call(
        "doc_find",
        &json!({"path": path_str(&rst), "patterns": ["Hello, World!"], "section": heading,
                "whole": true}),
    );
    let read = client.call(
        "doc_read",
        &json!({"path": path_str(&rst), "sections": [heading]}),
    );
    let mut scoped = edit_input(&rst, old, new_text);
    scoped["edits"][0]["section"] = json!(heading);
    let replace = client.call("doc_edit", &scoped);
    scoped["edits"][0]["all"] = json!(true);
    let replace_all = client.call("doc_edit", &scoped);
    let mut markdown = edit_input(&md, old, new_text);
    markdown["edits"][0]["section"] = json!("Quickstart");
    let markdown = client.call("doc_edit", &markdown);
    assert_eq!(utf8(&client.close()), "");
    for body in [&found, &replace, &replace_all] {
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
        assert_eq!(body.text, hint);
    }
    assert!(!read.rpc_error && !read.is_error, "{}", read.text);
    assert!(read.text.starts_with(&hint), "{}", read.text);
    assert_eq!(std::fs::read_to_string(&rst).unwrap(), text);
    assert!(
        !markdown.rpc_error && !markdown.is_error,
        "{}",
        markdown.text
    );
    assert!(
        markdown
            .text
            .starts_with("@error section Quickstart not found\n"),
        "{}",
        markdown.text
    );
    assert_eq!(std::fs::read_to_string(&md).unwrap(), text);
}

#[test]
fn doc_find_with_whole_adds_no_sections_in_plain_text() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("guide.rst");
    let long = "long 1\nlong 2\nlong 3\nlong 4\nlong 5\nlong 6\nlong 7\nlong 8\nlong 9\n";
    std::fs::write(
        &path,
        format!("Quickstart\n==========\n\nword here\n\n{long}word\n"),
    )
    .unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let plain = client.call("doc_find", &json!({"path": path, "patterns": ["word"]}));
    let with = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["word"], "whole": true}),
    );
    assert_eq!(utf8(&client.close()), "");
    for body in [&plain, &with] {
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
    }
    assert_eq!(
        plain.text,
        "@pattern hits=2 word match=inline\n4: word here\n14- long 9\n15: word\n"
    );
    assert_eq!(with.text, plain.text);
}

#[test]
fn empty_relative_and_dash_paths_are_call_errors() {
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    for (path, call_error) in [
        ("", "error: path cannot be empty\n"),
        ("handbook.md", "error: path must be absolute\n"),
        ("-", "error: path must be absolute\n"),
    ] {
        for (tool, arguments) in [
            ("doc_read", json!({"path": path})),
            ("doc_find", json!({"path": path, "patterns": ["word"]})),
            ("doc_edit", edit_input(Path::new(path), "old", "new")),
        ] {
            mcp_client::assert_tool_error(&client.call(tool, &arguments), call_error);
        }
    }
    let _ = client.close();
}

/// An edit follows the symlink but uses the link's name for format detection and errors.
/// A section target distinguishes Markdown from plain text, which has no headings.
#[cfg(unix)]
#[test]
fn edit_through_a_link_takes_the_format_and_the_error_path_from_the_link() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    for (file, link, has_headings) in [
        ("notes.txt", "alias.md", true),
        ("guide.md", "alias.txt", false),
    ] {
        let file = dir.path().join(file);
        let link = dir.path().join(link);
        std::fs::write(&file, "# Notes\n\nold\n").unwrap();
        std::os::unix::fs::symlink(&file, &link).unwrap();
        let body = client.call(
            "doc_edit",
            &json!({
                "path": path_str(&link),
                "edits": [{"section": "Notes", "old": "old", "new": "new"}],
            }),
        );
        assert!(!body.rpc_error && !body.is_error, "{}", body.text);
        let written = std::fs::read_to_string(&file).unwrap();
        if has_headings {
            assert_eq!(body.text, "@edited 3 shift=0 # Notes\n@saved\n@text\nnew\n");
            assert_eq!(written, "# Notes\n\nnew\n");
        } else {
            assert!(
                body.text.contains("plain text has no headings"),
                "{}",
                body.text
            );
            assert_eq!(written, "# Notes\n\nold\n");
        }
        assert_eq!(std::fs::read_link(&link).unwrap(), file);

        std::fs::write(&file, "old\0\n").unwrap();
        mcp_client::assert_tool_error(
            &client.call("doc_edit", &edit_input(&link, "old", "new")),
            &format!("error: file '{}' is binary\n", link.display()),
        );
    }
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn batch_edits_commit_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let mut failures = Vec::new();
    for case in ["equal", "long", "short", "gap", "fence", "fence-gap"] {
        let two = "alpha\nbeta\n";
        let (before, first, second) = match case {
            "equal" => (two, "ALPHA", "BETA"),
            "long" => (two, "A", "BETA-PLUS"),
            "short" => (two, "ALPHA-PLUS", "B"),
            "gap" => ("alpha\n\nbeta\n", "ALPHA", "BETA"),
            "fence" => ("# A\nalpha\nbeta\n# B\n", "```", "```"),
            "fence-gap" => ("# A\nalpha\n# In\nbeta\n# B\n", "```", "```"),
            _ => unreachable!(),
        };
        let ext = if before.starts_with('#') { "md" } else { "txt" };
        let path = dir.path().join(format!("{case}.{ext}"));
        std::fs::write(&path, before).unwrap();
        let outline = json!({"path": path});
        let edits = json!([
            {"old": "alpha", "new": first},
            {"old": "beta", "new": second}
        ]);
        let edit = client.call("doc_edit", &json!({"path": path, "edits": edits}));
        assert!(!edit.rpc_error, "{}", edit.text);
        let written = std::fs::read(&path).unwrap();
        if edit.is_error {
            assert_eq!(written, before.as_bytes(), "{case}");
            failures.push(format!("{case}: {}", edit.text));
        } else {
            let expected = before.replace("alpha", first).replace("beta", second);
            assert_eq!(written, expected.as_bytes(), "{case}");
        }
        let body = json!({"path": path, "lines": [[1, before.lines().count()]]});
        let section = json!({"path": path, "sections": ["A"]});
        for request in [&outline, &body]
            .into_iter()
            .chain((ext == "md").then_some(&section))
        {
            let reopened = client.call("doc_read", request);
            assert!(!reopened.is_error, "{}", reopened.text);
        }
    }
    assert_eq!(utf8(&client.close()), "");
    assert!(failures.is_empty(), "{}", failures.concat());
}

#[test]
fn edits_queue_on_one_file_and_overlap_on_two() {
    let dir = tempfile::tempdir().unwrap();
    let same = dir.path().join("same.md");
    std::fs::write(&same, "ALPHA\nBETA\n").unwrap();
    let fast = dir.path().join("fast.md");
    std::fs::write(&fast, "FAST\n").unwrap();
    let slow = large_file(dir.path(), "slow.md", "SLOW");
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let slow_id = client.send_call("doc_edit", &edit_input(&slow, "SLOW", "SLOW_DONE"));
    let alpha_id = client.send_call("doc_edit", &edit_input(&same, "ALPHA", "ALPHA_DONE"));
    let fast_id = client.send_call("doc_edit", &edit_input(&fast, "FAST", "FAST_DONE"));
    let beta_id = client.send_call("doc_edit", &edit_input(&same, "BETA", "BETA_DONE"));
    let collected = client.collect(&[slow_id, alpha_id, fast_id, beta_id]);
    let position = |id: i64| {
        collected
            .order
            .iter()
            .position(|got| *got == id)
            .unwrap_or_else(|| panic!("missing {id}"))
    };
    assert!(
        position(fast_id) < position(slow_id),
        "different files did not overlap: {:?}",
        collected.order
    );
    for id in [slow_id, alpha_id, fast_id, beta_id] {
        let body = &collected.bodies[&id];
        assert!(!body.rpc_error, "{}", body.text);
        assert!(!body.is_error, "{}", body.text);
        assert!(
            !body.text.contains("changed while reading"),
            "{}",
            body.text
        );
    }
    let same_text = std::fs::read_to_string(&same).unwrap();
    assert!(same_text.contains("ALPHA_DONE\n"), "{same_text}");
    assert!(same_text.contains("BETA_DONE\n"), "{same_text}");
    assert_eq!(std::fs::read_to_string(&fast).unwrap(), "FAST_DONE\n");
    assert!(
        std::fs::read_to_string(&slow)
            .unwrap()
            .contains("SLOW_DONE\n")
    );
    let stderr = client.close();
    assert_eq!(utf8(&stderr), "");
}

/// Unix only: the in-flight replace is paused with `File::lock`, the same advisory lock the
/// two-process test uses, so cancelling it is observed before the swap.
#[cfg(unix)]
#[test]
fn cancelled_edit_swaps_before_the_lock_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, "TOKEN_ONE\n").unwrap();
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    file.lock().unwrap();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let first = client.send_call("doc_edit", &edit_input(&path, "TOKEN_ONE", "TOKEN_TWO"));
    process_fixture::wait_for_fingerpost_temps(dir.path(), 1);
    client.cancel(first);
    let second = client.send_call("doc_edit", &edit_input(&path, "TOKEN_TWO", "TOKEN_THREE"));
    file.unlock().unwrap();
    let collected = client.collect(&[second]);
    let body = &collected.bodies[&second];
    assert!(!body.rpc_error, "{}", body.text);
    assert!(!body.is_error, "{}", body.text);
    assert!(
        !body.text.contains("changed while reading"),
        "{}",
        body.text
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "TOKEN_THREE\n");
    process_fixture::assert_no_fingerpost_temps(dir.path());
    let _ = client.close();
}

/// The advisory lock stalls the first swap while the second edit waits in
/// `PathLocks`. A third edit on the same path drains the queue before we inspect it.
#[cfg(unix)]
#[test]
fn cancelling_a_queued_edit_leaves_its_target_unchanged() -> std::io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("queued.md");
    std::fs::write(&path, "START\nKEEP\nEND\n")?;
    let file = std::fs::File::options()
        .read(true)
        .write(true)
        .open(&path)?;
    file.lock()?;
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let first = client.send_call("doc_edit", &edit_input(&path, "START", "READY"));
    process_fixture::wait_for_fingerpost_temps(dir.path(), 1);
    let queued = client.send_call("doc_edit", &edit_input(&path, "KEEP", "CANCELLED"));
    // Round trips on either side of the notification keep the first swap
    // blocked until the server has received both the request and its cancellation.
    let read = client.call(
        "doc_read",
        &json!({"path": path_str(&path), "lines": [[2, 2]]}),
    );
    assert!(read.text.contains("KEEP"), "{}", read.text);
    client.cancel(queued);
    assert!(client.tools()["result"]["tools"].is_array());
    file.unlock()?;
    let completed = client.collect(&[first]);
    let first = &completed.bodies[&first];
    assert!(first.text.contains("READY"), "{}", first.text);
    let last = client.call("doc_edit", &edit_input(&path, "END", "DONE"));
    assert!(last.text.contains("DONE"), "{}", last.text);
    assert_eq!(utf8(&client.close()), "");
    process_fixture::assert_no_fingerpost_temps(dir.path());
    assert_eq!(std::fs::read_to_string(&path)?, "READY\nKEEP\nDONE\n");
    Ok(())
}

/// The process tests open a fixture document here when the command-line tests are not built.
#[cfg(not(feature = "cli"))]
#[test]
fn process_fixture_opens_plain_text_without_headings() {
    let path = process_fixture::core_fixture("no-headings.txt");
    let _doc = process_fixture::open_fixture(&path);
}

#[test]
fn doc_find_matches_u3000_and_nbsp_literally() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("spaces.md");
    std::fs::write(&file, "chapter\u{3000}intro\nfoo\u{00a0}bar\n").unwrap();
    let path = path_str(&file);
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();

    let found = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["chapter\u{3000}intro", "foo\u{00a0}bar"]}),
    );
    assert!(!found.is_error, "{}", found.text);
    assert_eq!(
        found.text,
        "@pattern hits=1 chapter\u{3000}intro match=inline\n\
         @pattern hits=1 foo\u{00a0}bar match=inline\n\
         1: chapter\u{3000}intro\n\
         2: foo\u{00a0}bar\n"
    );

    let miss = client.call(
        "doc_find",
        &json!({"path": path, "patterns": ["chapter intro"]}),
    );
    assert!(!miss.is_error, "{}", miss.text);
    assert_eq!(miss.text, "@error pattern hits=0 chapter intro not found\n");

    let _ = client.close();
}

#[test]
fn one_server_reads_finds_and_edits_autodetected_gbk_and_utf8_files() {
    let dir = tempfile::tempdir().unwrap();
    let gbk_md = dir.path().join("notes.md");
    let utf8_md = dir.path().join("guide.md");
    let gbk_text = format!(
        "# 标题\n{}旧正文\n",
        "这是一段用于自动识别的中文内容。\n".repeat(20)
    );
    let (gbk_bytes, _, unmappable) = encoding_rs::GBK.encode(&gbk_text);
    assert!(!unmappable);
    std::fs::write(&gbk_md, &*gbk_bytes).unwrap();
    std::fs::write(&utf8_md, "# Heading\nplain line\n").unwrap();

    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();

    let gbk_read = client.call(
        "doc_read",
        &json!({
            "path": path_str(&gbk_md),
            "sections": ["标题"]
        }),
    );
    assert!(!gbk_read.is_error, "{}", gbk_read.text);
    assert!(gbk_read.text.contains("旧正文\n"), "{}", gbk_read.text);

    let utf8_read = client.call(
        "doc_read",
        &json!({
            "path": path_str(&utf8_md),
            "sections": ["Heading"]
        }),
    );
    assert!(!utf8_read.is_error, "{}", utf8_read.text);
    assert!(
        utf8_read.text.contains("plain line\n"),
        "{}",
        utf8_read.text
    );

    let gbk_find = client.call(
        "doc_find",
        &json!({
            "path": path_str(&gbk_md),
            "patterns": ["旧正文"],
            "section": "标题"
        }),
    );
    assert!(!gbk_find.is_error, "{}", gbk_find.text);
    assert!(gbk_find.text.contains("22: 旧正文\n"), "{}", gbk_find.text);

    let gbk_edit = client.call(
        "doc_edit",
        &json!({
            "path": path_str(&gbk_md),
            "edits": [{"section": "标题", "old": "旧正文", "new": "新正文"}]
        }),
    );
    assert!(!gbk_edit.is_error, "{}", gbk_edit.text);
    assert!(gbk_edit.text.contains("@saved"), "{}", gbk_edit.text);
    let expected_text = gbk_text.replace("旧正文", "新正文");
    let (expected_gbk, _, _) = encoding_rs::GBK.encode(&expected_text);
    assert_eq!(std::fs::read(&gbk_md).unwrap(), &*expected_gbk);

    for (tool, args) in [
        (
            "doc_read",
            json!({"path": path_str(&utf8_md), "encoding": "utf-8"}),
        ),
        (
            "doc_find",
            json!({"path": path_str(&utf8_md), "patterns": ["plain"], "format": "text"}),
        ),
        (
            "doc_edit",
            json!({"path": path_str(&utf8_md), "encoding": "utf-8", "edits": [{"old": "plain", "new": "PLAIN"}]}),
        ),
    ] {
        let rejected = client.call(tool, &args);
        mcp_client::assert_parameter_rejected(&rejected);
        assert!(rejected.text.contains("unknown field"), "{}", rejected.text);
    }

    assert_eq!(utf8(&client.close()), "");
}

fn large_file(dir: &Path, name: &str, token: &str) -> PathBuf {
    let mut text = String::new();
    text.push_str(token);
    text.push('\n');
    let line = "padding line keeps the scan busy\n";
    while text.len() < 4 * 1024 * 1024 {
        text.push_str(line);
    }
    let path = dir.join(name);
    std::fs::write(&path, &text).unwrap();
    path
}
