// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the CLI opens paths and displays file names on Unix and Windows.
//!
//! The CLI opens the path as given but writes only the file name in `@file`.
//! Drive letters and junctions are tested on Windows, non-UTF-8 names on Linux.
//!
//! The test process does not change its own environment or current directory.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Output;

use crate::process_fixture::{command, fingerpost_program, output_of, utf8};

const BODY: &str = "# Title\n\nbody\n";

/// On Unix, `\` is part of the file name, so `@file` keeps it.
#[cfg(unix)]
#[test]
fn unix_paths_keep_backslashes_in_file_names() {
    let dir = tempfile::tempdir().unwrap();
    let name = "docs\\note.md";
    std::fs::write(dir.path().join(name), BODY).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), OsStr::new(name)]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("docs\\note.md"));
}

/// A `:` in a file name is not a drive letter and not an `rg -n` line number. Windows file
/// names cannot contain `:`; that platform's drive-letter case is separate.
#[cfg(unix)]
#[test]
fn colon_in_the_file_name_is_part_of_the_path() {
    let dir = tempfile::tempdir().unwrap();
    let name = "note:1.md";
    std::fs::write(dir.path().join(name), BODY).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), OsStr::new(name)]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("note:1.md"));
}

/// In the file argument, `-` names a file rather than a flag or standard input.
#[test]
fn file_named_dash_is_a_path() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("-"), BODY).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), OsStr::new("-")]);
    assert_ok(&output);
    assert_eq!(
        utf8(&output.stdout),
        "@file 1-3 bytes=14 -\n@block 1-3 bytes=14 # Title\n"
    );
}

/// Even for a long path, `@file` omits the directories.
#[test]
fn long_path_writes_only_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let component = "a".repeat(50);
    let mut relative = std::path::PathBuf::new();
    while relative.join("note.md").to_string_lossy().len() <= 260 {
        relative.push(&component);
    }
    relative.push("note.md");
    assert!(relative.to_string_lossy().len() > 260);
    let path = dir.path().join(&relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, BODY).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), relative.as_os_str()]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("note.md"));
}

/// APFS rejects invalid UTF-8 names (`EILSEQ`); Linux allows the bytes.
#[cfg(target_os = "linux")]
#[test]
fn non_utf8_file_name_is_written_with_the_replacement_character() {
    use std::os::unix::ffi::OsStringExt;

    let dir = tempfile::tempdir().unwrap();
    let name = std::ffi::OsString::from_vec(b"note-\xff.md".to_vec());
    std::fs::write(dir.path().join(&name), BODY).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), name.as_os_str()]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("note-\u{FFFD}.md"));
}

#[cfg(unix)]
#[test]
fn symlink_is_opened_as_the_path_that_was_given() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("real.md"), "# Linked\n\nbody\n").unwrap();
    std::os::unix::fs::symlink("real.md", dir.path().join("link.md")).unwrap();
    let output = run(dir.path(), &[OsStr::new("read"), OsStr::new("link.md")]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), linked_outline("link.md"));
}

/// On Windows, `\` separates directories, so `docs\note.md` is `note.md` in `docs`.
#[cfg(windows)]
#[test]
fn windows_paths_split_on_backslashes_and_display_only_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("docs")).unwrap();
    std::fs::write(dir.path().join("docs").join("note.md"), BODY).unwrap();
    let output = run(
        dir.path(),
        &[OsStr::new("read"), OsStr::new("docs\\note.md")],
    );
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("note.md"));

    let missing = run(
        dir.path(),
        &[OsStr::new("read"), OsStr::new("docs\\missing.md")],
    );
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(missing.stdout, b"");
    assert_open_error(utf8(&missing.stderr), "docs/missing.md");
}

/// For a drive-letter path, `@file` shows only the file name. Errors show the full path
/// with `/` separators and no `\\?\` prefix.
#[cfg(windows)]
#[test]
fn drive_letter_path_writes_only_the_file_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.md");
    std::fs::write(&path, BODY).unwrap();
    let shown = path.to_string_lossy();
    assert!(
        shown.contains(':'),
        "this path includes a drive letter: {shown}"
    );
    let output = run(dir.path(), &[OsStr::new("read"), path.as_os_str()]);
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), title_outline("note.md"));

    let missing = run(
        dir.path(),
        &[
            OsStr::new("read"),
            OsStr::new("C:\\no\\such\\fingerpost-missing.md"),
        ],
    );
    assert_eq!(missing.status.code(), Some(2));
    assert_eq!(missing.stdout, b"");
    assert_open_error(utf8(&missing.stderr), "C:/no/such/fingerpost-missing.md");
}

/// Opening a file through a directory junction preserves the supplied path.
#[cfg(windows)]
#[test]
fn directory_junction_is_opened_as_the_path_that_was_given() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir(&real).unwrap();
    std::fs::write(real.join("note.md"), "# Linked\n\nbody\n").unwrap();
    let link = dir.path().join("link");
    let status = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&link)
        .arg(&real)
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J");
    let output = run(
        dir.path(),
        &[OsStr::new("read"), OsStr::new("link\\note.md")],
    );
    assert_ok(&output);
    assert_eq!(utf8(&output.stdout), linked_outline("note.md"));
}

fn title_outline(name: &str) -> String {
    format!("@file 1-3 bytes=14 {name}\n@section 1-3 bytes=14 # Title\n")
}

fn linked_outline(name: &str) -> String {
    format!("@file 1-3 bytes=15 {name}\n@section 1-3 bytes=15 # Linked\n")
}

/// The whole open error: the call line, a blank line, `Caused by:`, and the operating
/// system's own line. The last line is the system's wording.
#[cfg(windows)]
fn assert_open_error(stderr: &str, path: &str) {
    let mut lines = stderr.lines();
    assert_eq!(
        lines.next(),
        Some(format!("error: cannot open file '{path}'")).as_deref()
    );
    assert_eq!(lines.next(), Some(""));
    assert_eq!(lines.next(), Some("Caused by:"));
    let cause = lines.next().unwrap_or_default();
    assert!(cause.starts_with("    "), "{stderr}");
    assert_eq!(lines.next(), None, "{stderr}");
    assert!(!stderr.contains("\\\\?\\"), "{stderr}");
}

fn assert_ok(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{}", utf8(&output.stderr));
    assert_eq!(output.stderr, b"");
}

fn run(dir: &Path, args: &[&OsStr]) -> Output {
    let mut command = command(fingerpost_program());
    command.args(args).current_dir(dir);
    output_of(&mut command)
}
