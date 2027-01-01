// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Chunk seams classify like a one-pass scan, and a splice matches a fresh scan.
//!
//! A file shorter than 8 MiB is one chunk. A longer file is cut into nominal chunks of
//! `clamp(file_len / (threads × 4), 1 MiB, 4 MiB)`; a chunk ends at the first newline at or
//! after its nominal end. The seam these tests place a construct on is that newline at offset
//! 8 MiB, which falls on an exact nominal boundary with four threads (1 MiB nominal chunks).

use std::path::{Path, PathBuf};

use fingerpost::{
    DocumentOptions, EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions,
};

use crate::library_fixture::{open, strings, write_text};
use crate::snapshot::accept;

/// A file shorter than this is one chunk. At this offset a longer file has a nominal end.
const BOUNDARY: usize = 8 * 1024 * 1024;

#[test]
fn one_chunk_and_several_chunks_print_the_same_section() {
    let prefix = "# Kept\n\nkept line\n\n# After\n";
    let dir = tempfile::tempdir().unwrap();
    let small = write_padded(dir.path(), "small.md", prefix, BOUNDARY - 1);
    let large = write_padded(dir.path(), "large.md", prefix, BOUNDARY);

    let (small_outline, small_failed) = outline_text(&small, None);
    let (large_outline, large_failed) = outline_text(&large, None);
    assert!(!small_failed, "{small_outline}");
    assert!(!large_failed, "{large_outline}");
    assert_eq!(
        kept_record(&small_outline),
        kept_record(&large_outline),
        "a section that the padding does not change is the same from one chunk and from several"
    );

    let small_read = read_kept(&small);
    let large_read = read_kept(&large);
    assert_eq!(small_read, large_read);
    assert_eq!(read_kept(&small), small_read);
    accept("file-chunks-read", &small_read);
}

/// The record of the section `# Kept` in `outline`.
fn kept_record(outline: &str) -> &str {
    outline
        .lines()
        .find(|line| line.starts_with("@section ") && line.ends_with(" # Kept"))
        .unwrap_or_else(|| panic!("no section # Kept in:\n{outline}"))
}

fn read_kept(path: &Path) -> String {
    let targets = strings(&["Kept"]);
    let doc = open(path);
    let result = doc
        .read(&ReadOptions::new().targets(&targets), RenderOptions::new())
        .unwrap();
    assert!(!result.has_failures(), "{}", result.to_string());
    result.to_string()
}

fn write_padded(dir: &Path, name: &str, prefix: &str, len: usize) -> PathBuf {
    let mut bytes = prefix.as_bytes().to_vec();
    assert!(bytes.len() < len);
    bytes.resize(len, b'\n');
    write_bytes(dir, name, &bytes)
}

#[test]
fn iso_2022_jp_continues_roman_across_a_chunk_boundary() -> Result<(), Box<dyn std::error::Error>> {
    // In JIS Roman, 0x5C and 0x7E mean yen and overline. LF leaves that set active.
    // Match every line so find returns the scan's own text, without a separate reread.
    let mut bytes = format!("tag{}\n", "p".repeat(BOUNDARY / 16 - 4))
        .repeat(16)
        .into_bytes();
    bytes.truncate(BOUNDARY - 4);
    bytes.extend_from_slice(b"\x1b(Jx\n\\~\x1b(B tag\n");
    assert_eq!(bytes.get(BOUNDARY), Some(&b'\n'));
    let (whole, malformed) = encoding_rs::ISO_2022_JP.decode_without_bom_handling(&bytes);
    assert!(!malformed);
    assert!(whole.ends_with("x\n¥‾ tag\n"));
    let dir = tempfile::tempdir()?;
    let path = write_bytes(dir.path(), "roman.txt", &bytes);
    let fingerpost = Fingerpost::new().threads(Some(4));
    let document =
        fingerpost.open_with(&path, DocumentOptions::new().encoding(Some("iso-2022-jp")))?;
    let patterns = strings(&["tag"]);
    let found = document.find(
        &FindOptions::new(&patterns),
        RenderOptions::new().line_number(true),
    )?;
    let output = found.to_string();
    let mut hits = output
        .lines()
        .filter_map(|line| line.split_once(": ").map(|(_, text)| text));
    for expected in whole.lines() {
        assert_eq!(hits.next(), Some(expected));
    }
    assert_eq!(hits.next(), None);
    Ok(())
}

#[test]
fn sparse_find_after_one_leading_lf_keeps_the_first_heading()
-> Result<(), Box<dyn std::error::Error>> {
    let mut bytes = b"\n# First\nneedle\n# Padding\n".to_vec();
    pad_to(&mut bytes, BOUNDARY);
    let dir = tempfile::tempdir()?;
    let path = write_bytes(dir.path(), "leading-lf.md", &bytes);
    let fingerpost = Fingerpost::new().threads(Some(4));
    let document = fingerpost.open(&path)?;
    let patterns = strings(&["needle"]);
    // A regex of the same literal uses the full scan.
    let render = RenderOptions::new().line_number(true);
    let full = document
        .find(&FindOptions::new(&patterns).regex(true), render)?
        .to_string();
    assert!(
        full.contains("# First") && full.contains("3: needle"),
        "{full}"
    );
    let found = document.find(&FindOptions::new(&patterns), render);
    assert!(found.is_ok(), "sparse scan failed: {found:?}");
    assert_eq!(found?.to_string(), full);
    Ok(())
}

struct Seam {
    /// The file the chunked scan reads: padding, then the construct across `BOUNDARY`.
    chunked: Vec<u8>,
    /// The construct alone. Shorter than 8 MiB, so a scan of it is one pass.
    one_pass: String,
}

/// `seam_line` ends at the newline at offset 8 MiB. `rest` is the next chunk.
fn seam_file(preamble: &str, seam_line: &str, rest: &str) -> Seam {
    assert!(
        preamble.is_empty() || preamble.ends_with('\n'),
        "preamble must end on a line"
    );
    assert!(!seam_line.contains('\n'), "the seam is between lines");
    let seam = seam_line.as_bytes();
    let before = preamble.as_bytes();
    assert!(
        before.len() + seam.len() < BOUNDARY,
        "the construct must start after the padding"
    );
    let mut chunked = Vec::new();
    pad_to(&mut chunked, BOUNDARY - seam.len() - before.len());
    chunked.extend_from_slice(before);
    chunked.extend_from_slice(seam);
    chunked.push(b'\n');
    assert_eq!(chunked.len(), BOUNDARY + 1);
    assert_eq!(chunked[BOUNDARY], b'\n');
    assert!(chunked[..BOUNDARY].ends_with(seam));
    chunked.extend_from_slice(rest.as_bytes());
    assert!(chunked.len() > BOUNDARY);
    let one_pass = format!("{preamble}{seam_line}\n{rest}");
    Seam { chunked, one_pass }
}

fn pad_to(buf: &mut Vec<u8>, len: usize) {
    assert!(buf.len() <= len);
    let line = b"A harmless paragraph of padding.\n";
    while buf.len() + line.len() <= len {
        buf.extend_from_slice(line);
    }
    let gap = len - buf.len();
    if gap == 0 {
        return;
    }
    if gap == 1 {
        buf.push(b'\n');
        return;
    }
    buf.extend(std::iter::repeat_n(b'p', gap - 1));
    buf.push(b'\n');
}

fn write_bytes(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// The outline of the whole file: a read with no target.
fn outline_text(path: &Path, threads: Option<usize>) -> (String, bool) {
    let fingerpost = Fingerpost::new().threads(threads);
    let doc = fingerpost.open(path).unwrap();
    let result = doc.read(&ReadOptions::new(), RenderOptions::new()).unwrap();
    let failed = result.has_failures();
    (result.to_string(), failed)
}

fn find_text(path: &Path, pattern: &str, threads: Option<usize>) -> (String, bool) {
    let patterns = strings(&[pattern]);
    let fingerpost = Fingerpost::new().threads(threads);
    let doc = fingerpost.open(path).unwrap();
    let result = doc
        .find(&FindOptions::new(&patterns), RenderOptions::new())
        .unwrap();
    let failed = result.has_failures();
    (result.to_string(), failed)
}

/// Drop absolute line numbers and file-wide fingerprints. Keep each record's span
/// and distinguish hits from context on both sides of a chunk seam.
fn structure(output: &str) -> String {
    let mut text = String::new();
    for line in output.lines() {
        if line.starts_with("@file") {
            continue;
        }
        if line.starts_with('@') {
            text.push_str(&normalize_record(line));
        } else {
            text.push_str(without_line_number(line));
        }
        text.push('\n');
    }
    text
}

/// Remove the number, keeping `: ` for hits and `- ` for context.
fn without_line_number(line_text: &str) -> &str {
    let rest = line_text.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.starts_with(": ") || rest.starts_with("- ") {
        rest
    } else {
        line_text
    }
}

fn normalize_record(line_text: &str) -> String {
    let mut parts = Vec::new();
    for (index, word) in line_text.split_whitespace().enumerate() {
        if index == 1 && word.starts_with(|c: char| c.is_ascii_digit()) {
            parts.push(format!("span={}", span_len(word)));
        } else if !word.starts_with("bytes=") && !word.starts_with("fp=") {
            parts.push(word.to_owned());
        }
    }
    parts.join(" ")
}

fn span_len(spec: &str) -> u32 {
    spec.split(',').map(range_len).sum()
}

fn range_len(spec: &str) -> u32 {
    spec.split_once('-').map_or(1, |(start, end)| {
        let start: u32 = start.parse().unwrap();
        let end: u32 = end.parse().unwrap();
        end - start + 1
    })
}

/// The section records of `outline`, as [`structure`] gives them: the padding before the
/// construct is blocks of the file's own body, so the blocks are left out.
fn section_structure(outline: &str) -> String {
    let mut sections = String::new();
    for line in structure(outline)
        .lines()
        .filter(|line| line.starts_with("@section"))
    {
        sections.push_str(line);
        sections.push('\n');
    }
    sections
}

fn assert_same_classification(seam: &Seam, heading: &str, pattern: &str) {
    let dir = tempfile::tempdir().unwrap();
    let chunked = write_bytes(dir.path(), "chunked.md", &seam.chunked);
    let one_pass = write_text(dir.path(), "one.md", &seam.one_pass);
    let (one_outline, one_failed) = outline_text(&one_pass, Some(1));
    assert!(!one_failed, "one-pass outline failed:\n{one_outline}");
    assert!(
        section_names(&one_outline)
            .iter()
            .any(|name| name.ends_with(heading)),
        "the one-pass outline lists {heading}:\n{one_outline}"
    );
    let (one_find, one_find_failed) = find_text(&one_pass, pattern, Some(1));
    assert!(
        !one_find_failed,
        "one-pass find of {pattern} failed:\n{one_find}"
    );
    for threads in [None, Some(1), Some(4)] {
        let (chunked_outline, _) = outline_text(&chunked, threads);
        assert_eq!(
            section_structure(&chunked_outline),
            section_structure(&one_outline),
            "section structure (threads={threads:?})\nchunked:\n{chunked_outline}\none pass:\n{one_outline}"
        );
        let (chunked_find, _) = find_text(&chunked, pattern, threads);
        assert_eq!(
            structure(&chunked_find),
            structure(&one_find),
            "hits of {pattern} (threads={threads:?})\nchunked:\n{chunked_find}\none pass:\n{one_find}"
        );
    }
}

#[test]
fn chunk_seam_fence_matches_one_pass() {
    let seam = seam_file(
        "\
# Fence seam

```text
",
        "# inside fence before seam",
        "\
# inside fence after seam NEXTFENCE
```

A following paragraph.

# End marker
",
    );
    assert_same_classification(&seam, "Fence seam", "NEXTFENCE");
}

#[test]
fn chunk_seam_table_matches_one_pass() {
    let seam = seam_file(
        "\
# Table seam

name | value
--- | ---
",
        "alpha | SEAMROW",
        "\
gamma | NEXTROW
delta | TAILROW

A following paragraph.

# End marker
",
    );
    assert_same_classification(&seam, "Table seam", "NEXTROW");
}

#[test]
fn chunk_seam_lazy_continuation_matches_one_pass() {
    let seam = seam_file(
        "\
# Lazy seam

- an item stays open
",
        "    indented SEAMCONT line",
        "    indented NEXTLAZY line\n\nA following paragraph.\n\n# End marker\n",
    );
    assert_same_classification(&seam, "Lazy seam", "NEXTLAZY");
}

#[test]
fn chunk_seam_setext_matches_one_pass() {
    let seam = seam_file(
        "\
# Setext seam

",
        "Seam Title",
        "\
===

After the seam heading.

# End marker
",
    );
    assert_same_classification(&seam, "Seam Title", "Seam Title");
}

#[cfg(feature = "cli")]
#[test]
fn concatenated_corpus_outline_matches_across_scans() {
    let dir = tempfile::tempdir().unwrap();
    let readme = std::fs::read(crate::library_fixture::handbook()).unwrap();
    assert!(readme.ends_with(b"\n"));
    let mut wide = Vec::new();
    while wide.len() <= BOUNDARY {
        wide.extend_from_slice(&readme);
    }
    assert!(wide.len() > BOUNDARY);
    let mut cut = wide[..BOUNDARY]
        .iter()
        .rposition(|&byte| byte == b'\n')
        .unwrap()
        + 1;
    if cut >= BOUNDARY {
        cut = wide[..cut - 1]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .unwrap()
            + 1;
    }
    assert!(cut < BOUNDARY, "the one-pass prefix must be one chunk");
    write_bytes(dir.path(), "wide.md", &wide);
    write_bytes(dir.path(), "prefix.md", &wide[..cut]);

    let one_thread = outline_stdout(dir.path(), &["read", "--threads", "1", "wide.md"]);
    let default_threads = outline_stdout(dir.path(), &["read", "wide.md"]);
    assert_eq!(
        one_thread.status.code(),
        Some(0),
        "{}",
        crate::process_fixture::utf8(&one_thread.stderr)
    );
    assert_eq!(
        default_threads.status.code(),
        Some(0),
        "{}",
        crate::process_fixture::utf8(&default_threads.stderr)
    );
    assert_eq!(one_thread.stderr, b"");
    assert_eq!(default_threads.stderr, b"");
    assert_eq!(one_thread.stdout, default_threads.stdout);

    let prefix_lines = newline_count(&wide[..cut]);
    let one_pass = cli_outline(dir.path(), "prefix.md");
    let chunked = crate::process_fixture::utf8(&one_thread.stdout);
    let one_records = retained_records(&one_pass, prefix_lines);
    let chunked_records = retained_records(chunked, prefix_lines);
    assert!(
        one_records.len() > 1,
        "the one-pass prefix has sections:\n{one_pass}"
    );
    assert_eq!(
        chunked_records, one_records,
        "outline records of the shared prefix"
    );
}

#[cfg(feature = "cli")]
fn outline_stdout(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut command = crate::process_fixture::command(crate::process_fixture::fingerpost_program());
    command.args(args).current_dir(dir);
    crate::process_fixture::output_of(&mut command)
}

#[cfg(feature = "cli")]
fn cli_outline(dir: &Path, file: &str) -> String {
    let output = outline_stdout(dir, &["read", file]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        crate::process_fixture::utf8(&output.stderr)
    );
    assert_eq!(output.stderr, b"");
    crate::process_fixture::utf8(&output.stdout).to_owned()
}

#[cfg(feature = "cli")]
fn newline_count(bytes: &[u8]) -> u32 {
    bytes.iter().map(|&byte| u32::from(byte == b'\n')).sum()
}

/// Section and block records whose section ends before line `last`.
#[cfg(feature = "cli")]
fn retained_records(outline: &str, last: u32) -> Vec<String> {
    let mut is_section_kept = false;
    let mut section_end = 0;
    let mut kept = Vec::new();
    for line in outline.lines() {
        if line.starts_with("@section") {
            let (_, end) = first_line_range(line);
            is_section_kept = end < last;
            section_end = end;
            if is_section_kept {
                kept.push(line.to_owned());
            }
        } else if line.starts_with("@block") {
            let (_, end) = first_line_range(line);
            if is_section_kept && end <= section_end {
                kept.push(line.to_owned());
            }
        }
    }
    kept
}

/// The first and last line of the first run of lines of a record, written right after its
/// kind.
fn first_line_range(line_text: &str) -> (u32, u32) {
    let spec = line_text.split_whitespace().nth(1).unwrap();
    let spec = spec.split(',').next().unwrap();
    spec.split_once('-').map_or_else(
        || {
            let number: u32 = spec.parse().unwrap();
            (number, number)
        },
        |(start, end)| (start.parse().unwrap(), end.parse().unwrap()),
    )
}

struct ListedSection {
    name: String,
    start: u32,
    end: u32,
}

fn section_names(outline: &str) -> Vec<String> {
    outline
        .lines()
        .filter(|line| line.starts_with("@section"))
        .map(|line| label_of(line).to_owned())
        .collect()
}

/// The label at the end of a record: what follows its kind, its lines and its fields.
fn label_of(line_text: &str) -> &str {
    let mut rest = line_text;
    for _ in 0..2 {
        rest = rest.split_once(' ').map_or("", |(_, rest)| rest);
    }
    while rest
        .split_whitespace()
        .next()
        .is_some_and(|word| word.contains('='))
    {
        rest = rest.split_once(' ').map_or("", |(_, rest)| rest);
    }
    rest
}

fn section_containing(outline: &str, line_number: u32) -> ListedSection {
    let mut best: Option<ListedSection> = None;
    for line in outline.lines() {
        if !line.starts_with("@section") {
            continue;
        }
        let (start, end) = first_line_range(line);
        if line_number < start || line_number > end {
            continue;
        }
        let tighter = best
            .as_ref()
            .is_none_or(|best| end - start < best.end - best.start);
        if tighter {
            best = Some(ListedSection {
                name: label_of(line).to_owned(),
                start,
                end,
            });
        }
    }
    best.unwrap_or_else(|| panic!("line {line_number} is in no section:\n{outline}"))
}

fn line_number_of(path: &Path, marker: &str) -> u32 {
    let text = std::fs::read_to_string(path).unwrap();
    let index = text
        .lines()
        .position(|line| line.contains(marker))
        .unwrap_or_else(|| panic!("{marker} is not in {}", path.display()));
    u32::try_from(index).unwrap() + 1
}

fn replace_text(path: &Path, place: &str, new_text: &str) -> String {
    let fingerpost = Fingerpost::new();
    let doc = fingerpost.open(path).unwrap();
    let result = doc
        .edit(
            &EditOptions::new().edit(None, place, new_text),
            RenderOptions::new(),
        )
        .unwrap();
    let output = result.to_string();
    assert!(!result.has_failures(), "{output}");
    output
}

fn assert_replace_matches_fresh(
    path: &Path,
    replace_output: &str,
    edited_marker: &str,
    expected_sections: &[&str],
) {
    let (outline, failed) = outline_text(path, None);
    assert!(!failed, "fresh outline failed:\n{outline}");
    assert_eq!(
        section_names(&outline),
        expected_sections,
        "fresh outline:\n{outline}"
    );
    let fresh = section_containing(&outline, line_number_of(path, edited_marker));
    assert!(
        expected_sections.contains(&fresh.name.as_str()),
        "edited line is in {} after:\n{replace_output}\noutline:\n{outline}",
        fresh.name
    );
}

#[test]
fn edit_fence_comment_matches_fresh_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "fence.md",
        "\
# Outer

```
# comment inside
npm i
```

# Later
",
    );
    let output = replace_text(&path, "# comment inside", "# comment changed");
    assert_replace_matches_fresh(&path, &output, "comment changed", &["# Outer", "# Later"]);
}

#[test]
fn edit_setext_heading_matches_fresh_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "setext.md",
        "\
# Doc

Old Title
===

Body stays.

# After
",
    );
    let output = replace_text(&path, "Old Title", "New Title");
    assert_replace_matches_fresh(
        &path,
        &output,
        "New Title",
        &["# Doc", "New Title", "# After"],
    );
}

#[test]
fn edit_opening_a_fence_matches_fresh_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_text(
        dir.path(),
        "opened.md",
        "\
# Doc

old paragraph

## Later

still here
",
    );
    let output = replace_text(&path, "old paragraph", "```\ninside the fence\n");
    assert_replace_matches_fresh(&path, &output, "inside the fence", &["# Doc"]);
}
