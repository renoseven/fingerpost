// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Snapshot acceptance and the expected files under `tests/expected`.

use std::path::{Path, PathBuf};

/// The body of the insta snapshot `name` in `tests/expected`: everything after
/// the closing `---` line of the header. That body is the program output.
#[must_use]
pub fn expected_output(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/expected")
        .join(format!("{name}.snap"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let rest = text
        .strip_prefix("---\n")
        .unwrap_or_else(|| panic!("{name}.snap does not start with front matter"));
    let (_, body) = rest
        .split_once("\n---\n")
        .unwrap_or_else(|| panic!("{name}.snap front matter does not close"));
    body.to_owned()
}

/// A raw expected file under `tests/expected` (not a snapshot).
#[must_use]
pub fn expected_file(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/expected")
        .join(name)
}

/// Stores `output` as the snapshot `name` and checks that snapshot's body.
///
/// When the snapshot already exists, its body is compared byte for byte with
/// `output` and nothing is written. The snapshot is written only when it is
/// missing or `INSTA_UPDATE` is set. Insta drops trailing whitespace when it
/// writes a snapshot. The body on disk is put back to `output`, which is what
/// later comparisons read.
pub fn accept(name: &str, output: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/expected");
    let path = dir.join(format!("{name}.snap"));
    if path.is_file() && !insta_update() {
        assert_eq!(output, expected_output(name), "{name}");
        return;
    }
    if !path.is_file() {
        write_new_snapshot(&path, output);
    }
    insta::with_settings!({
        snapshot_path => &dir,
        prepend_module_to_snapshot => false,
        omit_expression => true,
    }, {
        insta::assert_snapshot!(name, output);
    });
    write_exact_body(&path, output);
    assert_eq!(output, expected_output(name), "{name}");
}

/// The bytes of `path` equal the raw expected file `name`.
pub fn assert_edited_file(path: &Path, name: &str) {
    let actual = std::fs::read(path).unwrap();
    let expected = std::fs::read(expected_file(name)).unwrap();
    assert_eq!(actual, expected, "writeback {name}");
}

/// `INSTA_UPDATE` is set to a value that asks for the snapshot to be written.
fn insta_update() -> bool {
    std::env::var("INSTA_UPDATE").is_ok_and(|value| {
        let value = value.trim();
        !value.is_empty() && value != "no"
    })
}

fn write_new_snapshot(path: &Path, output: &str) {
    let mut file = String::from("---\nsource: tests/snapshot.rs\n---\n");
    file.push_str(output);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, file).unwrap();
}

/// Replaces the snapshot body with `output`, keeping the front matter.
fn write_exact_body(path: &Path, output: &str) {
    let text = std::fs::read_to_string(path).unwrap();
    let rest = text
        .strip_prefix("---\n")
        .unwrap_or_else(|| panic!("{} has no front matter", path.display()));
    let close = rest
        .find("\n---\n")
        .unwrap_or_else(|| panic!("{} front matter does not close", path.display()));
    let header_end = "---\n".len() + close + "\n---\n".len();
    let mut file = String::with_capacity(header_end + output.len());
    file.push_str(&text[..header_end]);
    file.push_str(output);
    if std::fs::read(path).unwrap() != file.as_bytes() {
        std::fs::write(path, file).unwrap();
    }
}
