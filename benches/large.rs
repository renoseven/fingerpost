// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Parallel scaling on identical input. Full outline vs one line by location or by content.

use std::cell::LazyCell;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::ops::Range;
use std::path::Path;
use std::time::Duration;

use fingerpost::{FindOptions, ReadOptions, RenderOptions};

use crate::command::{Expected, Operation, Session};
use crate::gate::Group;

const FILE_MIB: usize = 100;
const FILE_LEN: usize = FILE_MIB * 1024 * 1024;
const ONE_THREAD_LIMIT: Duration = Duration::from_millis(500);
const EIGHT_THREADS_LIMIT: Duration = Duration::from_millis(150);
const NEEDLE: &str = "# Section 2000 part 2000";

/// The words the lines are made of, ASCII and accented UTF-8.
const WORDS: [&str; 32] = [
    "outline",
    "section",
    "paragraph",
    "heading",
    "block",
    "chunk",
    "line",
    "table",
    "scan",
    "thread",
    "agent",
    "document",
    "the",
    "of",
    "and",
    "file",
    "café",
    "résumé",
    "naïve",
    "façade",
    "über",
    "cliché",
    "protégé",
    "touché",
    "soufflé",
    "fiancé",
    "attaché",
    "détour",
    "entré",
    "mêlée",
    "passé",
    "soirée",
];

/// The bytes a line of words reaches before it ends.
const LINE_MIN_LEN: usize = 56;

pub fn bench(group: &mut Group<'_, '_>, dir: &Path) {
    let path = dir.join("large.md");
    let fixture = LazyCell::new(|| {
        write_markdown(&path).unwrap_or_else(|error| panic!("generate large.md: {error}"))
    });
    let patterns = [NEEDLE.to_owned()];
    let brief = RenderOptions::new().brief(true);
    for (threads, limit) in [(1, ONE_THREAD_LIMIT), (8, EIGHT_THREADS_LIMIT)] {
        let session = Session::Fresh(threads);
        let size_and_threads = format!("{FILE_MIB}mib-{threads}t");
        group.bench(
            &format!("read-outline-{size_and_threads}"),
            Some(limit),
            || {
                Operation::Read(ReadOptions::new()).measure(
                    &path,
                    session,
                    RenderOptions::new(),
                    Expected::Success(&fixture.outline),
                )
            },
        );
        group.bench(&format!("read-line-{size_and_threads}"), None, || {
            Operation::Read(ReadOptions::new().lines(&fixture.target)).measure(
                &path,
                session,
                brief,
                Expected::Success(&fixture.line),
            )
        });
        group.bench(&format!("find-sparse-{size_and_threads}"), None, || {
            Operation::Find(FindOptions::new(&patterns)).measure(
                &path,
                session,
                brief.line_number(true),
                Expected::Success(&fixture.hit),
            )
        });
    }
}

struct Fixture {
    outline: String,
    target: [String; 1],
    line: String,
    hit: String,
}

/// The generator knows all headings (none occur inside fences). The next heading
/// of equal or smaller depth ends a section, independently of the library scanner.
struct Heading {
    text: Range<usize>,
    depth: usize,
    line: usize,
    offset: usize,
}

/// Writes sections to `path` until the file reaches `FILE_LEN`. Every sixteenth section opens
/// a part with a level-1 heading; each has a level-2 heading, a paragraph, a list, a level-3
/// heading every other section, two more paragraphs and a code fence between them.
fn write_markdown(path: &Path) -> Result<Fixture, Box<dyn std::error::Error + Send + Sync>> {
    let mut file = BufWriter::new(File::create(path)?);
    let mut words = Words::new();
    let mut section = String::new();
    let mut headings = Vec::new();
    let mut labels = String::new();
    let mut target = None;
    let mut lines = 0;
    let mut written = 0;
    let mut index = 0_u64;
    while written < FILE_LEN {
        section.clear();
        let part = index / 16 + 1;
        if index.is_multiple_of(16) {
            writeln!(section, "# Section {part} part {part}\n")?;
        }
        write!(section, "## {part}.{index} ")?;
        words.line(&mut section, 16);
        section.push('\n');
        words.paragraph(&mut section, "", 8);
        words.paragraph(&mut section, "- ", 5);
        if index.is_multiple_of(2) {
            write!(section, "### {part}.{index}.1 ")?;
            words.line(&mut section, 12);
            section.push('\n');
        }
        words.paragraph(&mut section, "", 8);
        section.push_str("```sh\n");
        for _ in 0..4 {
            section.push_str("fingerpost find ");
            words.line(&mut section, 24);
        }
        section.push_str("```\n\n");
        words.paragraph(&mut section, "", 6);
        file.write_all(section.as_bytes())?;
        for line in section.split_inclusive('\n') {
            lines += 1;
            if line.starts_with('#') {
                let label = line.trim_end();
                if label == NEEDLE {
                    assert!(target.replace(lines).is_none(), "duplicate target");
                }
                let start = labels.len();
                labels.push_str(label);
                headings.push(Heading {
                    text: start..labels.len(),
                    depth: line.bytes().take_while(|&b| b == b'#').count(),
                    line: lines,
                    offset: written,
                });
            }
            written += line.len();
        }
        index += 1;
    }
    file.flush()?;
    // Without a depth the outline lists the first layer with more than one heading, the
    // parts, and counts the deeper headings in one `@more`.
    let mut outline = format!("@file 1-{lines} bytes={written} large.md\n");
    let mut deeper = 0;
    for (i, heading) in headings.iter().enumerate() {
        if heading.depth > 1 {
            deeper += 1;
            continue;
        }
        let next = headings[i + 1..].iter().find(|h| h.depth <= heading.depth);
        let last = next.map_or(lines, |h| h.line - 1);
        let bytes = next.map_or(written, |h| h.offset) - heading.offset;
        writeln!(
            outline,
            "@section {}-{last} bytes={bytes} {}",
            heading.line,
            &labels[heading.text.clone()]
        )?;
    }
    writeln!(outline, "@more sections={deeper} blocks=0")?;
    let target = target.ok_or("missing target")?;
    Ok(Fixture {
        outline,
        target: [target.to_string()],
        line: format!("{NEEDLE}\n"),
        hit: format!("@pattern hits=1 {NEEDLE} match=inline\n{target}: {NEEDLE}\n"),
    })
}

/// A stream of words picked by xorshift from a fixed seed, so every run writes the same file.
struct Words {
    state: u64,
}

impl Words {
    fn new() -> Self {
        Self {
            state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    /// Pushes `lines` lines of words, each starting with `prefix`, then a blank line.
    fn paragraph(&mut self, text: &mut String, prefix: &str, lines: usize) {
        for _ in 0..lines {
            text.push_str(prefix);
            self.line(text, LINE_MIN_LEN);
        }
        text.push('\n');
    }

    /// Pushes words until the line has `min_len` bytes, then a full stop and the newline.
    fn line(&mut self, text: &mut String, min_len: usize) {
        let start = text.len();
        text.push_str(self.word());
        while text.len() - start < min_len {
            text.push(' ');
            text.push_str(self.word());
        }
        text.push_str(".\n");
    }

    fn word(&mut self) -> &'static str {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        let [high, ..] = self.state.to_be_bytes();
        WORDS[usize::from(high) % WORDS.len()]
    }
}
