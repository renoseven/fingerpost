// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Encoding detection, explicit decoding, line endings, and binary file rejection.

use std::path::Path;

use fingerpost::{Document, DocumentOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::library_fixture::{body_lines, fixture, open, strings};
use crate::snapshot::accept;

#[test]
fn utf8_bom_is_counted_in_the_first_line_and_does_not_hide_the_heading() {
    let path = fixture("utf8-bom.md");
    let size = std::fs::metadata(&path).unwrap().len();
    let output = outline_whole(&path, DocumentOptions::new());
    assert!(
        output.contains(&format!("bytes={size}")),
        "the BOM counts in the file's bytes: {output}"
    );
    assert!(
        !output.contains("encoding="),
        "detected UTF-8 does not write encoding=: {output}"
    );
    assert!(
        output.contains("# 标题"),
        "a BOM does not hide the first heading: {output}"
    );
    accept("file-utf8-bom", &output);
}

#[test]
fn read_and_find_detect_gbk_after_a_long_ascii_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("long.md");
    let mut bytes = vec![b'a'; 3 * 1024 * 1024 / 2];
    bytes.extend_from_slice(b"\n\xd6\xd0\xce\xc4\xb2\xe2\xca\xd4\n");
    std::fs::write(&path, bytes).unwrap();
    let doc = open(&path);
    let lines = strings(&["2"]);
    let read_result = doc
        .read(&ReadOptions::new().lines(&lines), RenderOptions::new())
        .unwrap();
    assert!(!read_result.has_failures());
    assert!(
        read_result.to_string().ends_with("\n中文测试\n"),
        "{read_result}"
    );
    let patterns = strings(&["中文测试"]);
    let found = doc
        .find(
            &FindOptions::new(&patterns),
            RenderOptions::new().brief(true).line_number(true),
        )
        .unwrap();
    assert!(!found.has_failures());
    let output = found.to_string();
    assert!(output.contains("hits=1 "), "{output}");
    assert!(output.contains("2: 中文测试\n"), "{output}");
}

#[test]
fn utf16_le_without_a_bom_is_detected_and_read() {
    assert_wide("utf16-le.md", "UTF-16LE", DocumentOptions::new());
}

#[test]
fn utf16_be_without_a_bom_is_detected_and_read() {
    assert_wide("utf16-be.md", "UTF-16BE", DocumentOptions::new());
}

#[test]
fn utf32_le_without_a_bom_is_detected_and_read() {
    assert_wide("utf32-le.md", "UTF-32LE", DocumentOptions::new());
}

#[test]
fn utf32_be_without_a_bom_is_detected_and_read() {
    assert_wide("utf32-be.md", "UTF-32BE", DocumentOptions::new());
}

#[test]
fn crlf_is_reported_and_written_back_as_lf() {
    let path = fixture("crlf.md");
    let output = read_whole(&path, DocumentOptions::new());
    assert!(output.contains("newline=crlf"), "{output}");
    assert!(
        !output.contains('\r'),
        "output line endings are LF: {output:?}"
    );
    assert!(output.contains("# 标题"));
    assert!(output.contains("正文"));
    accept("file-crlf", &output);
}

#[test]
fn lone_cr_stays_inside_the_line() {
    let path = fixture("lone-cr.txt");
    let output = read_whole(&path, DocumentOptions::new());
    assert!(
        !output.contains("newline="),
        "a file with no LF does not write newline=: {output:?}"
    );
    assert_eq!(body_lines(&output).count(), 1, "{output:?}");
    let line = body_lines(&output).next().unwrap();
    assert!(line.contains('\r'), "the CR stays in the line: {line:?}");
    assert!(line.contains("alpha"));
    assert!(line.contains("beta"));
    accept("file-lone-cr", &output);
}

#[test]
fn gbk_is_read_with_the_named_encoding() {
    let path = fixture("gbk.md");
    let options = DocumentOptions::new().encoding(Some("gbk"));
    let output = read_whole(&path, options);
    assert!(output.contains("encoding=GBK"), "{output}");
    assert!(output.contains("# 标题"), "{output}");
    assert!(output.contains("正文"), "{output}");
    accept("file-gbk", &output);
}

#[test]
fn bytes_that_do_not_decode_become_the_replacement_character() {
    let path = fixture("undecodable.md");
    let output = read_whole(&path, DocumentOptions::new().encoding(Some("utf-8")));
    assert!(output.contains("encoding=UTF-8"), "{output}");
    assert!(
        output.contains('\u{FFFD}'),
        "an undecodable byte is the replacement character: {output:?}"
    );
    accept("file-undecodable", &output);
}

#[test]
fn binary_file_is_rejected() {
    let path = fixture("binary.pdf");
    let fingerpost = Fingerpost::new();
    let error = fingerpost.open(&path).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("binary (PDF)"),
        "the error should identify the binary format: {message}"
    );
    assert!(
        message.contains("convert it to text first"),
        "the error should recommend converting the file to text: {message}"
    );
}

fn assert_wide(name: &str, encoding: &str, options: DocumentOptions<'_>) {
    let path = fixture(name);
    let output = read_whole(&path, options);
    let size = std::fs::metadata(&path).unwrap().len();
    assert!(output.contains(&format!("encoding={encoding}")), "{output}");
    let outlined = outline_whole(&path, options);
    assert!(
        outlined.contains(&format!("bytes={size}")),
        "bytes= counts the file's bytes: {outlined}"
    );
    assert!(output.contains("# 标题"), "{output}");
    assert!(output.contains("正文"), "{output}");
    assert!(!output.contains("newline="), "{output}");
    let stem = name.trim_end_matches(".md");
    accept(&format!("file-{stem}"), &output);
}

/// The outline of the whole file: a read with no target.
fn outline_whole(path: &Path, options: DocumentOptions<'_>) -> String {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open_with(path, options).unwrap();
    let result = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}

/// The outline of the whole file, which tells how it was read, and then its lines, read by
/// number from the first to past the last.
fn read_whole(path: &Path, options: DocumentOptions<'_>) -> String {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open_with(path, options).unwrap();
    let mut output = outline_whole(path, options);
    output.push_str(&read_all_lines(&doc));
    output
}

/// Every line of the file, read by number.
fn read_all_lines(doc: &Document<'_>) -> String {
    let targets = strings(&["1-999999"]);
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}
