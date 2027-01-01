// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Change one or eight rows in a single commit. A typo in the last target must
//! reject the entire batch, including all preceding valid edits.

use std::cell::LazyCell;
use std::fmt::Write as _;
use std::path::Path;

use criterion::{BatchSize, Criterion};
use fingerpost::{Document, EditOptions, Fingerpost, RenderOptions};

use crate::harness;

use super::fixed::{Fixed, SECTION_LINES};

pub fn bench(criterion: &mut Criterion, dir: &Path, file: &Fixed) {
    let mut group = criterion.benchmark_group("op-edit");
    let path = dir.join("copy.md");
    let mut buffer = Vec::new();
    for count in [1, 8] {
        let rows: Vec<_> = (0..count).map(|i| 123 + i * 2048).collect();
        let targets: Vec<_> = rows.iter().map(|row| format!("row {row:06}")).collect();
        let typo = format!("row {:05}x", rows[count - 1] / 10);
        let committed = LazyCell::new(|| Committed::new(file, &rows, &targets));
        for (kind, reject) in [("commit", false), ("reject", true)] {
            let id = format!("{kind}-batch-{count}");
            let library = Fingerpost::new().threads(Some(1));
            let mut options = EditOptions::new();
            for (index, target) in targets.iter().enumerate() {
                let old = if reject && index + 1 == count {
                    &typo
                } else {
                    target
                };
                options = options.edit(None, old, "updated");
            }
            let restore = || {
                harness::restore(&path, file.text());
                harness::open(&library, &path)
            };
            let apply = |document: &Document<'_>| {
                document
                    .edit(&options, RenderOptions::new())
                    .unwrap_or_else(|error| panic!("{id}: {error}"))
            };
            let mut checked = false;
            group.bench_function(&id, |bencher| {
                let expected = if reject { file.text() } else { &committed.text };
                if !checked {
                    let result = apply(&restore());
                    let echo = result.to_string();
                    assert_eq!(result.has_failures(), reject, "{echo}");
                    assert_eq!(result.output_len(), echo.len());
                    if reject {
                        let failure = if count == 1 {
                            "@error old not found\n".to_owned()
                        } else {
                            format!(
                                "@write applied=0 of={count}\n@error old edit={count} not found\n"
                            )
                        };
                        assert!(echo.starts_with(&failure), "{echo}");
                        assert!(!echo.contains("@edited "), "{echo}");
                    } else {
                        assert_eq!(echo, committed.echo);
                    }
                    harness::assert_file(&path, expected.as_bytes(), &mut buffer);
                    checked = true;
                }
                // A commit replaces the inode. Never prepare two iterations against
                // the same path at once, and reopen only after restoring it.
                bencher.iter_batched_ref(
                    restore,
                    |document| apply(document),
                    BatchSize::PerIteration,
                );
                harness::assert_file(&path, expected.as_bytes(), &mut buffer);
            });
        }
    }
}

struct Committed {
    text: String,
    echo: String,
}

impl Committed {
    /// Targets are unique row prefixes in file order. Copy each unchanged span once.
    fn new(file: &Fixed, rows: &[usize], targets: &[String]) -> Self {
        let mut text = String::with_capacity(file.bytes());
        let mut rest = file.text();
        let mut echo = String::new();
        for (i, (&row, target)) in rows.iter().zip(targets).enumerate() {
            let (before, after) = rest
                .split_once(target)
                .unwrap_or_else(|| panic!("missing {target}"));
            text.push_str(before);
            text.push_str("updated");
            rest = after;
            let suffix = file
                .row(row)
                .strip_prefix(target)
                .unwrap_or_else(|| panic!("wrong row {row}"));
            let edit = if rows.len() == 1 {
                String::new()
            } else {
                format!(" edit={}", i + 1)
            };
            write!(
                echo,
                "@edited {}{edit} shift=0 {}\n@saved\n@text\nupdated{suffix}",
                row + 1,
                file.row(row / SECTION_LINES * SECTION_LINES).trim_end()
            )
            .unwrap_or_else(|error| panic!("{error}"));
        }
        text.push_str(rest);
        Self { text, echo }
    }
}
