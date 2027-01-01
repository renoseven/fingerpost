// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! CLI output must be identical across thread counts.
//!
//! Files shorter than 8 MiB fit in one chunk, so the tests generate a larger file
//! to exercise parallel scans.

use std::path::Path;
use std::process::Output;

use crate::library_fixture::handbook;
use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

#[test]
fn handbook_search_returns_identical_output_across_thread_counts() {
    assert_threads_match("find", &["pipefail"]);
}

#[test]
fn handbook_outline_returns_identical_output_across_thread_counts() {
    assert_threads_match("read", &[]);
}

/// `CHUNK_SPLIT_MIN_LEN` is 8 MiB: a file of at least that length is more than one chunk.
/// Outline with one thread and with four threads is the same bytes.
#[test]
fn multi_chunk_outline_returns_identical_output_across_thread_counts() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wide.md");
    let mut bytes = b"# Start\n\nkept line\n".to_vec();
    bytes.resize(8 * 1024 * 1024, b'\n');
    bytes.extend(b"# Later\n\nend\n");
    assert!(bytes.len() >= 8 * 1024 * 1024);
    std::fs::write(&path, bytes).unwrap();

    let one = run(dir.path(), &["read", "--threads", "1", "wide.md"]);
    let four = run(dir.path(), &["read", "--threads", "4", "wide.md"]);
    assert_same(&one, &four);
    let stdout = utf8(&one.stdout);
    assert!(
        stdout.contains(" # Start\n") && stdout.contains(" # Later\n"),
        "both headings survive the chunk merge:\n{stdout}"
    );
}

fn assert_threads_match(command_name: &str, after_file: &[&str]) {
    let readme = handbook();
    let dir = tempfile::tempdir().unwrap();
    let name = "handbook.md";
    std::fs::copy(readme, dir.path().join(name)).unwrap();
    let mut one_args = vec![command_name, "--threads", "1", name];
    one_args.extend(after_file);
    let mut four_args = vec![command_name, "--threads", "4", name];
    four_args.extend(after_file);
    let one = run(dir.path(), &one_args);
    let four = run(dir.path(), &four_args);
    assert_same(&one, &four);
}

fn assert_same(one: &Output, four: &Output) {
    assert_eq!(one.status.code(), Some(0), "{}", utf8(&one.stderr));
    assert_eq!(four.status.code(), Some(0), "{}", utf8(&four.stderr));
    assert_eq!(one.stderr, b"");
    assert_eq!(four.stderr, b"");
    assert_eq!(one.stdout, four.stdout);
}

fn run(dir: &Path, args: &[&str]) -> Output {
    let mut command = command(fingerpost_program());
    command.args(args).current_dir(dir);
    output_of(&mut command)
}
