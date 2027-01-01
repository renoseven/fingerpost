// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared setup for the library interface tests: open a fixture, and read fingerprints and
//! body lines out of rendered output.

use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};

use fingerpost::{Document, Fingerpost};

/// The fingerprint of the `## 日常使用` section in `tests/fixtures/handbook.md`.
pub const DAILY_FINGERPRINT: &str = "AllocateNationDynamicProvinceYoungPassUsageExitItsLucAlwaysPodsJawWonderHereHahaDebtExpiredTurningFoxMoodWarnIdeSkeleton";

/// The original Chinese handbook fixture under `tests/fixtures/handbook.md`.
///
/// # Panics
///
/// Panics if the path cannot be resolved on this host.
#[must_use]
pub fn handbook() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        let path = fixture("handbook.md");
        if path.is_absolute() {
            path
        } else {
            // A path compiled on another host, such as `/home/...` inside a
            // Windows test, is not absolute there. Resolve it on this machine.
            std::fs::canonicalize(&path)
                .unwrap_or_else(|error| panic!("canonicalize {}: {error}", path.display()))
        }
    })
}

/// A file under `tests/fixtures`.
#[must_use]
pub fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Opens `path` with the default options, from the one `Fingerpost` the library interface
/// tests share, as the calls of an MCP server do.
#[must_use]
pub fn open(path: &Path) -> Document<'static> {
    static FINGERPOST: LazyLock<Fingerpost> = LazyLock::new(Fingerpost::new);
    FINGERPOST.open(path).unwrap()
}

/// Owned copies of `items`.
#[must_use]
pub fn strings(items: &[&str]) -> Vec<String> {
    items.iter().copied().map(str::to_owned).collect()
}

/// The lines of a UTF-8 file, without their endings.
#[must_use]
pub fn lines_of(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Joins `lines` with LF and a trailing LF.
#[must_use]
pub fn join_lines(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Writes `text` as `name` in `dir`.
#[must_use]
pub fn write_text(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
}

/// Copies `src` to `name` in a new temporary directory. The directory must be kept.
#[must_use]
pub fn temp_copy(src: &Path, name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join(name);
    std::fs::copy(src, &dest).unwrap();
    (dir, dest)
}

/// The first `fp=...` value in `output`.
#[must_use]
pub fn first_fingerprint(output: &str) -> &str {
    output
        .lines()
        .find_map(fingerprint_in)
        .unwrap_or_else(|| panic!("no fingerprint in output"))
}

/// The fingerprint on the first line that contains `marker`.
#[must_use]
pub fn fingerprint_on<'a>(output: &'a str, marker: &str) -> &'a str {
    output
        .lines()
        .find(|line| line.contains(marker))
        .and_then(fingerprint_in)
        .unwrap_or_else(|| panic!("no fingerprint on a line containing {marker}"))
}

/// Lines of the file in `output`: not record lines.
pub fn body_lines(output: &str) -> impl Iterator<Item = &str> {
    output
        .lines()
        .filter(|line| !line.trim_start().starts_with('@'))
}

/// `output` contains every record and shown text line of `spec`, in order.
/// A fingerprint written with `…` matches the program's full fingerprint by
/// its prefix and suffix. A shown text line matches a file line that starts
/// with it. The spec closes the first sentence of a long line with `。`; when
/// that whole line is not a prefix, a file line that starts with it minus the
/// final `。` matches. The snapshot still stores the program's full line.
pub fn assert_spec_example(output: &str, spec: &str) {
    let lines: Vec<&str> = output.lines().collect();
    let mut index = 0;
    for spec_line in spec.lines() {
        let found = lines[index..]
            .iter()
            .position(|line| matches_spec_line(line, spec_line));
        let Some(found) = found else {
            let rest = lines[index..]
                .iter()
                .take(40)
                .copied()
                .collect::<Vec<_>>()
                .join("\n");
            panic!("missing spec line:\n{spec_line}\n--- output from here ---\n{rest}");
        };
        index += found + 1;
    }
}

fn fingerprint_in(line_text: &str) -> Option<&str> {
    let start = line_text.find(" fp=")? + " fp=".len();
    let end = line_text[start..]
        .find(' ')
        .map_or(line_text.len(), |end| end + start);
    Some(&line_text[start..end])
}

fn matches_spec_line(actual: &str, spec: &str) -> bool {
    if spec.trim_start().starts_with('@') {
        records_match(actual, spec)
    } else if spec.is_empty() {
        actual.is_empty()
    } else if actual.starts_with(spec) {
        true
    } else {
        spec.strip_suffix('。').is_some_and(|without_period| {
            !without_period.is_empty() && actual.starts_with(without_period)
        })
    }
}

fn records_match(actual: &str, spec: &str) -> bool {
    let (spec_fp, spec_rest) = without_fingerprint(spec);
    let (actual_fp, actual_rest) = without_fingerprint(actual);
    if spec_rest != actual_rest {
        return false;
    }
    match (spec_fp, actual_fp) {
        (None, None) => true,
        (Some(spec_fp), Some(actual_fp)) => fingerprint_matches(actual_fp, spec_fp),
        _ => false,
    }
}

fn without_fingerprint(line_text: &str) -> (Option<&str>, String) {
    let Some(marker) = line_text.find(" fp=") else {
        return (None, line_text.to_owned());
    };
    let fp_start = marker + " fp=".len();
    let fp_end = line_text[fp_start..]
        .find(' ')
        .map_or(line_text.len(), |relative_end| fp_start + relative_end);
    let mut rest = String::with_capacity(line_text.len());
    rest.push_str(&line_text[..marker]);
    rest.push_str(&line_text[fp_end..]);
    (Some(&line_text[fp_start..fp_end]), rest)
}

fn fingerprint_matches(actual: &str, spec: &str) -> bool {
    if let Some((prefix, suffix)) = spec.split_once('…') {
        !prefix.is_empty()
            && !suffix.is_empty()
            && actual.starts_with(prefix)
            && actual.ends_with(suffix)
            && actual.len() > prefix.len() + suffix.len()
    } else {
        actual == spec
    }
}
