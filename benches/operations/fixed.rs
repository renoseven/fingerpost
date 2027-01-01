// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Generate each selected size once. Scan and search share the immutable file;
//! edit restores a separate copy from the original bytes.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const LINE_BYTES: usize = 64;
pub const SECTION_LINES: usize = 256;
pub const MARKER_STRIDE: usize = 16 * SECTION_LINES;

pub struct Fixed {
    pub mib: usize,
    path: PathBuf,
    text: OnceCell<String>,
    written: OnceCell<()>,
}

impl Fixed {
    pub fn new(dir: &Path, mib: usize) -> Self {
        Self {
            mib,
            path: dir.join(format!("fixed-{mib}.md")),
            text: OnceCell::new(),
            written: OnceCell::new(),
        }
    }

    pub fn bytes(&self) -> usize {
        self.mib << 20
    }

    pub fn rows(&self) -> usize {
        self.bytes() / LINE_BYTES
    }

    /// Zero-based row, including padding and the newline.
    pub fn row(&self, index: usize) -> &str {
        let start = index * LINE_BYTES;
        self.text()
            .get(start..start + LINE_BYTES)
            .unwrap_or_else(|| panic!("missing row {index}"))
    }

    pub fn path(&self) -> &Path {
        self.written.get_or_init(|| {
            fs::write(&self.path, self.text())
                .unwrap_or_else(|error| panic!("write {}: {error}", self.path.display()));
        });
        &self.path
    }

    pub fn text(&self) -> &str {
        self.text.get_or_init(|| {
            let mut text = String::with_capacity(self.bytes());
            for row in 0..self.rows() {
                if row.is_multiple_of(SECTION_LINES) {
                    write!(text, "# Chapter {:04}", row / SECTION_LINES)
                } else {
                    let markers = match row % MARKER_STRIDE {
                        1 => "edge-a edge-b",
                        _ if row == 2 => "edge-b",
                        _ => "regular",
                    };
                    write!(
                        text,
                        "row {row:06} {markers} document section and paragraph"
                    )
                }
                .unwrap_or_else(|error| panic!("{error}"));
                let end = (row + 1) * LINE_BYTES;
                text.extend(std::iter::repeat_n(' ', end - text.len() - 1));
                text.push('\n');
            }
            assert_eq!(text.len(), self.bytes());
            text
        })
    }
}
