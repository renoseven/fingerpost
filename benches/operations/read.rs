// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Separate acquisition, selection, verification and rendering.

use std::cell::LazyCell;
use std::fs;
use std::hint::black_box;
use std::path::Path;

use criterion::{Criterion, Throughput};
use fingerpost::{
    Document, DocumentContent, DocumentOptions, Fingerpost, ReadOptions, RenderOptions,
};

use crate::example::{self, DAILY, Example, LIMITED, LINES, SAME};
use crate::harness;

use super::measure;

pub fn bench(criterion: &mut Criterion, dir: &Path, example: &Example<'_>) {
    acquisition(criterion, example);
    selection(criterion, example, dir);
    verification(criterion, example, dir);
    rendering(criterion, example);
}

fn acquisition(criterion: &mut Criterion, example: &Example<'_>) {
    let mut group = criterion.benchmark_group("op-open");
    let library = Fingerpost::new().threads(Some(1));
    for (id, encoding) in [("encoding-auto", None), ("encoding-utf8", Some("utf-8"))] {
        let open_options = DocumentOptions::new().encoding(encoding);
        measure::bench(
            &mut group,
            id,
            || example.path(),
            |path| harness::open_with(&library, path, open_options),
            |document| {
                let lines = ["145-159".to_owned()];
                let result = read(&document, &ReadOptions::new().lines(&lines), None);
                assert_content(&result, LINES);
            },
        );
    }
}

fn selection(criterion: &mut Criterion, example: &Example<'_>, dir: &Path) {
    let mut group = criterion.benchmark_group("op-read");
    let headings = ["日常使用".to_owned()];
    let lines = ["145-159".to_owned()];
    let heading = ReadOptions::new().sections(&headings);
    let range = ReadOptions::new().lines(&lines);
    for (id, options, limit, expected) in [
        ("line-range-utf8", range, None, LINES),
        ("heading", heading, None, DAILY),
        ("heading-limit-6000b", heading, Some(6000), LIMITED),
    ] {
        let library = Fingerpost::new().threads(Some(1));
        measure::bench(
            &mut group,
            id,
            || harness::open(&library, example.path()),
            |document| read(document, &options, limit),
            |result| assert_content(&result, expected),
        );
    }

    let library = Fingerpost::new().threads(Some(1));
    measure::bench(
        &mut group,
        "line-range-utf16le",
        || {
            let path = dir.join("utf16.md");
            let bytes: Vec<_> = std::iter::once(0xfeff)
                .chain(example.text.encode_utf16())
                .flat_map(u16::to_le_bytes)
                .collect();
            fs::write(&path, bytes).unwrap_or_else(|error| panic!("write UTF-16: {error}"));
            harness::open(&library, &path)
        },
        |document| read(document, &range, None),
        |result| assert_content(&result, LINES),
    );
}

fn verification(criterion: &mut Criterion, example: &Example<'_>, dir: &Path) {
    let mut group = criterion.benchmark_group("op-check");
    let fingerprints = [example::fingerprint().to_owned()];
    let options = ReadOptions::new().sections(&fingerprints);
    let mut verify = |id: &str, expected: &str, change: Option<fn(&str) -> String>| {
        let library = Fingerpost::new().threads(Some(1));
        measure::bench(
            &mut group,
            id,
            || {
                let Some(change) = change else {
                    return harness::open(&library, example.path());
                };
                let path = dir.join(format!("{id}.md"));
                fs::write(&path, change(&example.text))
                    .unwrap_or_else(|error| panic!("write {id}: {error}"));
                harness::open(&library, &path)
            },
            |document| read(document, &options, None),
            |result| assert_content(&result, expected),
        );
    };
    verify("same", SAME, None);
    verify(
        "moved",
        include_str!("../../tests/expected/check-moved.snap"),
        Some(|text| format!("one\ntwo\nthree\nfour\n{text}")),
    );
    verify(
        "changed",
        include_str!("../../tests/expected/check-changed-line.snap"),
        Some(|text| {
            text.replacen(
                "可以借助 Git。",
                "可以借助 Git 或者 `chezmoi` 这类工具。",
                1,
            )
        }),
    );
}

fn rendering(criterion: &mut Criterion, example: &Example<'_>) {
    let mut group = criterion.benchmark_group("op-render");
    let content = LazyCell::new(|| {
        let library = Fingerpost::new().threads(Some(1));
        let document = harness::open(&library, example.path());
        let headings = ["日常使用".to_owned()];
        let result = read(&document, &ReadOptions::new().sections(&headings), None);
        assert_content(&result, DAILY);
        result
    });
    let expected = example::snapshot(DAILY);
    measure::bench(
        &mut group,
        "output-len",
        || LazyCell::force(&content),
        |&result| black_box(result).output_len(),
        |len| assert_eq!(len, expected.len()),
    );
    group.throughput(Throughput::Bytes(expected.len() as u64));
    let mut buffer = String::with_capacity(expected.len());
    measure::bench(
        &mut group,
        "write-into",
        || LazyCell::force(&content),
        |&result| {
            buffer.clear();
            result
                .write_into(&mut buffer)
                .unwrap_or_else(|error| panic!("write: {error}"));
            black_box(&buffer);
            buffer.len()
        },
        |len| assert_eq!(len, expected.len()),
    );
}

fn read(document: &Document<'_>, options: &ReadOptions<'_>, limit: Option<u64>) -> DocumentContent {
    document
        .read(options, RenderOptions::new().limit(limit))
        .unwrap_or_else(|error| panic!("read: {error}"))
}

fn assert_content(result: &DocumentContent, snapshot: &str) {
    assert!(!result.has_failures());
    let mut text = String::with_capacity(result.output_len());
    result
        .write_into(&mut text)
        .unwrap_or_else(|error| panic!("write: {error}"));
    assert_eq!(text, example::snapshot(snapshot));
    assert_eq!(text.len(), result.output_len());
}
