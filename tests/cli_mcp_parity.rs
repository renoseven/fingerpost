// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The MCP server against the command line: the tool result's text equals stdout or stderr,
//! except for CLI-only hints.

use std::fmt::Write as _;
use std::process::Output;

use serde_json::json;

use crate::library_fixture::handbook;
use crate::mcp_client::{self, ToolBody, path_str};
use crate::process_fixture::{self, utf8};
use crate::snapshot::expected_output;

#[test]
fn doc_find_matches_numbered_cli_hits_and_scoped_misses() {
    let readme = handbook();
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let plain = client.call(
        "doc_find",
        &json!({"path": path_str(readme), "patterns": ["pipefail"]}),
    );
    let cli = cli_output(["find", "-n", path_str(readme), "pipefail"]);
    assert_same_success(&plain, &cli);
    assert_eq!(utf8(&cli.stdout), &expected_output("find-pipefail"));
    let bare = cli_output(["find", path_str(readme), "pipefail"]);
    assert_ne!(bare.stdout, cli.stdout);
    let scoped = client.call(
        "doc_find",
        &json!({"path": path_str(readme), "patterns": ["pipefail"], "section": "前言"}),
    );
    let cli = cli_output([
        "find",
        "-n",
        path_str(readme),
        "--section",
        "前言",
        "pipefail",
    ]);
    assert_eq!(cli.status.code(), Some(1));
    assert_eq!(scoped.text, utf8(&cli.stdout));
    assert_eq!(
        scoped.text,
        "@error pattern hits=0 pipefail not found in 前言\n"
    );
    let _ = client.close();
}

#[test]
fn obsolete_tokenizer_setting_leaves_cli_and_mcp_read_limits_unchanged() {
    use std::path;

    // MCP needs an absolute path on the machine running the test, even for a cross-build.
    let fixture = path::absolute(process_fixture::core_fixture("short-section.md")).unwrap();
    let path = path_str(&fixture);
    let env = [
        ("FINGERPOST_TOKENIZER", "missing.json"),
        ("FINGERPOST_LIMIT", "0"),
    ];
    let mut command = process_fixture::command(process_fixture::fingerpost_program());
    let cli = process_fixture::output_of(
        command
            .envs(env)
            .args(["read", "--limit", "1", path, "1-2"]),
    );
    assert_eq!(
        utf8(&cli.stdout),
        "@lines 1-2 # Part\n@text 1\n# Part\n@more text 2\n"
    );

    let mut client = mcp_client::serve(&["--limit", "1"], &env);
    client.handshake();
    let request = json!({"path": path, "lines": [[1, 2]]});
    for _ in 0..2 {
        assert_same_success(&client.call("doc_read", &request), &cli);
    }
    assert_eq!(utf8(&client.close()), "");
}

#[test]
fn doc_find_rejects_relative_paths() {
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let body = client.call(
        "doc_find",
        &json!({"path": "handbook.md", "patterns": ["pipefail"]}),
    );
    mcp_client::assert_tool_error(&body, "error: path must be absolute\n");
    let _ = client.close();
}

#[test]
fn doc_find_reports_the_same_missing_file_error_as_cli_stderr() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.md");
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let body = client.call(
        "doc_find",
        &json!({"path": path_str(&missing), "patterns": ["pipefail"]}),
    );
    let cli = cli_output(["find", path_str(&missing), "pipefail"]);
    assert_same_error(&body, &cli);
    let _ = client.close();
}

#[test]
fn doc_read_distinguishes_numeric_headings_from_line_numbers_like_the_cli() {
    let dir = tempfile::tempdir().unwrap();
    let years = dir.path().join("years.md");
    let mut text = String::from("# 2024\nthe year\n# Other\n");
    for number in 4..=2100 {
        writeln!(text, "line {number}").unwrap();
    }
    std::fs::write(&years, text).unwrap();
    let path = path_str(&years);
    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let heading = client.call("doc_read", &json!({"path": path, "sections": ["2024"]}));
    assert_same_success(&heading, &cli_output(["read", path, "# 2024"]));
    assert!(heading.text.contains("the year\n"), "{}", heading.text);
    let line = client.call("doc_read", &json!({"path": path, "lines": [[2024, 2024]]}));
    assert_same_success(&line, &cli_output(["read", path, "2024"]));
    assert!(line.text.contains("line 2024\n"), "{}", line.text);
    let _ = client.close();
}

#[test]
fn only_cli_suggests_encoding_for_invalid_edit_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("malformed.txt");
    // UTF-8 BOM locks auto-detection to UTF-8 so line 2 has malformed UTF-8 bytes without --encoding.
    let original = b"\xef\xbb\xbfbom\n\xffa\nZ\n";
    std::fs::write(&file, original)?;
    let path = path_str(&file);

    let cli = cli_output(["edit", path, "--old", "a", "--new", "X"]);
    assert_eq!(cli.status.code(), Some(1), "{}", utf8(&cli.stderr));
    assert_eq!(utf8(&cli.stderr), "");
    let stdout = utf8(&cli.stdout);
    assert_eq!(
        stdout,
        "@error old 2 not valid: bytes there are not UTF-8; pass --encoding with a matching encoding\n"
    );
    assert_eq!(stdout.matches("UTF-8").count(), 1);
    assert_eq!(std::fs::read(&file)?, original);

    let mut client = mcp_client::serve(&[], &[]);
    client.handshake();
    let body = client.call(
        "doc_edit",
        &json!({
            "path": path,
            "edits": [{"old": "a", "new": "X"}]
        }),
    );
    assert!(!body.is_error, "{}", body.text);
    assert!(!body.rpc_error, "{}", body.text);
    assert_eq!(
        body.text,
        "@error old 2 not valid: bytes there are not UTF-8\n"
    );
    assert!(!body.text.contains("encoding"), "{}", body.text);
    assert_eq!(body.text.matches("UTF-8").count(), 1);
    assert_eq!(std::fs::read(&file)?, original);
    assert_eq!(utf8(&client.close()), "");
    Ok(())
}

fn assert_same_success(body: &ToolBody, cli: &Output) {
    assert_eq!(cli.status.code(), Some(0), "{}", utf8(&cli.stderr));
    assert_eq!(utf8(&cli.stderr), "");
    assert!(!body.is_error, "{}", body.text);
    assert!(!body.rpc_error, "{}", body.text);
    assert_eq!(body.text, utf8(&cli.stdout));
}

fn assert_same_error(body: &ToolBody, cli: &Output) {
    assert_eq!(cli.status.code(), Some(2), "{}", utf8(&cli.stderr));
    assert_eq!(utf8(&cli.stdout), "");
    assert!(body.is_error, "{}", body.text);
    assert!(!body.rpc_error, "{}", body.text);
    assert_eq!(body.text, utf8(&cli.stderr));
}

fn cli_output<const N: usize>(args: [&str; N]) -> Output {
    let mut command = process_fixture::command(process_fixture::fingerpost_program());
    command.args(args);
    process_fixture::output_of(&mut command)
}
