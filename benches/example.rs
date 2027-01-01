// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The same local input and independent expected outputs for both library benchmarks.

use std::cell::{LazyCell, OnceCell};
use std::fs;
use std::path::{Path, PathBuf};

pub const DAILY: &str = include_str!("../tests/expected/read-daily.snap");
pub const LINES: &str = include_str!("../tests/expected/read-lines.snap");
pub const LIMITED: &str = include_str!("../tests/expected/read-daily-limit.snap");
pub const SAME: &str = include_str!("../tests/expected/check-same.snap");

pub struct Example<'a> {
    dir: &'a Path,
    path: OnceCell<PathBuf>,
    pub text: LazyCell<String>,
}

impl<'a> Example<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            path: OnceCell::new(),
            text: LazyCell::new(Self::original),
        }
    }

    pub fn path(&self) -> &Path {
        self.path.get_or_init(|| {
            let path = self.dir.join("handbook.md");
            fs::write(&path, self.text.as_bytes())
                .unwrap_or_else(|error| panic!("write example: {error}"));
            path
        })
    }

    fn original() -> String {
        include_str!("../tests/fixtures/handbook.md").to_owned()
    }
}

pub fn fingerprint() -> &'static str {
    snapshot(DAILY)
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("@section 73-210 fp="))
        .unwrap_or_else(|| panic!("daily section has no fingerprint"))
}

pub fn snapshot(file: &str) -> &str {
    file.split_once("\n---\n")
        .unwrap_or_else(|| panic!("missing snapshot header"))
        .1
}
