// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Small-file latency. Check every call against the same snapshots as the specification tests.

use std::path::Path;
use std::time::Duration;

use fingerpost::{EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::command::{Expected, Operation, Session};
use crate::example::{self, Example, snapshot};
use crate::gate::Group;
use crate::harness;

const READ_ONLY: Duration = Duration::from_millis(5);
const WRITE: Duration = Duration::from_millis(10);

pub fn read(group: &mut Group<'_, '_>, example: &Example<'_>) {
    let heading = ["日常使用".to_owned()];
    let lines = ["145-159".to_owned()];
    let fingerprint = [example::fingerprint().to_owned()];
    let section = ReadOptions::new().sections(&heading);
    let daily = snapshot(example::DAILY);
    let full = RenderOptions::new();
    for (name, options, render, text) in [
        (
            "read-outline",
            ReadOptions::new(),
            full,
            snapshot(include_str!("../tests/expected/outline-handbook.snap")),
        ),
        ("read-heading-fresh", section, full, daily),
        (
            "read-heading-limit-6000b",
            section,
            full.limit(Some(6000)),
            snapshot(example::LIMITED),
        ),
        (
            "read-line-range",
            ReadOptions::new().lines(&lines),
            full,
            snapshot(example::LINES),
        ),
        (
            "read-fingerprint-same",
            ReadOptions::new().sections(&fingerprint),
            full,
            snapshot(example::SAME),
        ),
    ] {
        let read = Operation::Read(options);
        group.bench(name, Some(READ_ONLY), || {
            read.measure(
                example.path(),
                Session::Fresh(1),
                render,
                Expected::Success(text),
            )
        });
    }
    reuse(
        group,
        "read-heading-reused",
        example,
        &Operation::Read(section),
        RenderOptions::new(),
        daily,
    );
}

pub fn find(group: &mut Group<'_, '_>, example: &Example<'_>) {
    let pattern = ["pipefail".to_owned()];
    let literal = FindOptions::new(&pattern);
    let hits = snapshot(include_str!("../tests/expected/find-pipefail.snap"));
    let missing = ["日常用法".to_owned(), "Bahs".to_owned()];
    // find-pipefail.snap is the numbered output the specification tests accept.
    let numbered = RenderOptions::new().line_number(true);
    for (name, options, render, expected) in [
        (
            "find-literal-fresh",
            literal,
            numbered,
            Expected::Success(hits),
        ),
        (
            "find-regex",
            literal.regex(true),
            numbered,
            Expected::Success(hits),
        ),
        (
            "find-missing-patterns",
            FindOptions::new(&missing),
            RenderOptions::new(),
            Expected::Failure(snapshot(include_str!(
                "../tests/expected/find-missing.snap"
            ))),
        ),
    ] {
        let find = Operation::Find(options);
        group.bench(name, Some(READ_ONLY), || {
            find.measure(example.path(), Session::Fresh(1), render, expected)
        });
    }
    reuse(
        group,
        "find-literal-reused",
        example,
        &Operation::Find(literal),
        numbered,
        hits,
    );
}

pub fn edit(group: &mut Group<'_, '_>, example: &Example<'_>, dir: &Path) {
    let copy = dir.join("copy.md");
    let mut buffer = Vec::new();
    let edited = example
        .text
        .replacen("`set -x` 跟踪展开后的命令", "`set -x` 打印展开后的命令", 1);
    let echo = snapshot(include_str!("../tests/expected/edit-phrase.snap"));
    let miss = snapshot(include_str!("../tests/expected/edit-not-found.snap"));
    let replace = |heading| {
        EditOptions::new().edit(
            heading,
            "`set -x` 跟踪展开后的命令",
            "`set -x` 打印展开后的命令",
        )
    };
    for (name, options, expected) in [
        (
            "edit-phrase-unscoped",
            replace(None),
            Expected::Success(echo),
        ),
        (
            "edit-phrase-scoped",
            replace(Some("日常使用")),
            Expected::Success(echo),
        ),
        (
            "edit-missing-text",
            EditOptions::new().edit(
                None,
                "- 学会用 `man` 命令查阅文档。",
                "- 学会用 `man` 读文档。",
            ),
            Expected::Failure(miss),
        ),
    ] {
        let edit = Operation::Edit(options);
        group.bench(name, Some(WRITE), || {
            harness::restore(&copy, &example.text);
            let elapsed = edit.measure(&copy, Session::Fresh(1), RenderOptions::new(), expected);
            let wanted = match expected {
                Expected::Success(_) => edited.as_bytes(),
                Expected::Failure(_) => example.text.as_bytes(),
            };
            harness::assert_file(&copy, wanted, &mut buffer);
            elapsed
        });
    }
}

/// The untimed preflight primes the reused pools.
fn reuse(
    group: &mut Group<'_, '_>,
    name: &str,
    example: &Example<'_>,
    operation: &Operation<'_>,
    render: RenderOptions,
    text: &str,
) {
    let session = Fingerpost::new().threads(Some(1));
    group.bench(name, None, || {
        operation.measure(
            example.path(),
            Session::Reused(&session),
            render,
            Expected::Success(text),
        )
    });
}
