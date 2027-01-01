// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Search identical bytes. A phrase can wrap; a single token can use the sparse
//! search path. The marker pair straddles the 64-line partial-scan cutoff.

use std::fmt::Write as _;

use criterion::{Criterion, Throughput};
use fingerpost::{FindOptions, Fingerpost, RenderOptions};

use crate::harness;

use super::fixed::{Fixed, MARKER_STRIDE, SECTION_LINES};
use super::measure;

const RARE_ROW: usize = 250_123;

pub fn bench(criterion: &mut Criterion, file: &Fixed) {
    let mut group = criterion.benchmark_group("op-find");
    group.throughput(Throughput::Bytes(file.bytes() as u64));
    let library = Fingerpost::new().threads(Some(1));
    // The checks below rebuild each displayed row with its line number.
    let full = RenderOptions::new().line_number(true);
    let brief = full.brief(true);
    for (id, needle, render) in [
        ("sparse-phrase", Needle::Phrase, full),
        ("sparse-phrase-brief", Needle::Phrase, brief),
        ("sparse-regex", Needle::Regex, full),
        ("sparse-token", Needle::Token, full),
        ("sparse-token-brief", Needle::Token, brief),
        ("marker-hits-64", Needle::Marker, full),
        ("marker-hits-65", Needle::ExtraMarker, full),
        ("dense-token", Needle::Paragraph, full),
        (
            "dense-token-limit-512b",
            Needle::Paragraph,
            full.limit(Some(512)),
        ),
    ] {
        let patterns = [needle.pattern().to_owned()];
        let options = FindOptions::new(&patterns).regex(matches!(needle, Needle::Regex));
        measure::bench(
            &mut group,
            id,
            || harness::open(&library, file.path()),
            |document| {
                document
                    .find(&options, render)
                    .unwrap_or_else(|error| panic!("{id}: {error}"))
            },
            |result| {
                assert!(!result.has_failures(), "{id}: {result}");
                let output = result.to_string();
                assert_eq!(result.output_len(), output.len(), "{id}");
                needle.check(file, render, &output);
            },
        );
    }
}

#[derive(Clone, Copy)]
enum Needle {
    Phrase,
    Regex,
    Token,
    Marker,
    ExtraMarker,
    Paragraph,
}

impl Needle {
    fn pattern(self) -> &'static str {
        match self {
            Self::Phrase => "row 250123",
            Self::Regex => "row 25012[3x]",
            Self::Token => "250123",
            Self::Marker => "edge-a",
            Self::ExtraMarker => "edge-b",
            Self::Paragraph => "paragraph",
        }
    }

    fn check(self, file: &Fixed, render: RenderOptions, output: &str) {
        let hits = match self {
            Self::Phrase | Self::Regex | Self::Token => 1,
            Self::Marker => 64,
            Self::ExtraMarker => 65,
            Self::Paragraph => file.rows() - file.rows() / SECTION_LINES,
        };
        let header = format!("@pattern hits={hits} {} match=inline", self.pattern());
        let mut lines = output.lines();
        assert_eq!(lines.next(), Some(header.as_str()));
        let markers = (1..file.rows()).step_by(MARKER_STRIDE);
        match self {
            Self::Phrase | Self::Regex | Self::Token => {
                let mut expected = format!("{header}\n");
                if !render.is_brief() {
                    expected.push_str(&section(file, RARE_ROW));
                    source(&mut expected, file, RARE_ROW - 1, '-');
                }
                source(&mut expected, file, RARE_ROW, ':');
                if !render.is_brief() {
                    source(&mut expected, file, RARE_ROW + 1, '-');
                }
                assert_eq!(output, expected);
            }
            Self::Marker => check_many(file, render, lines, markers.take(40)),
            Self::ExtraMarker => {
                let rows = [1, 2].into_iter().chain(markers.skip(1));
                check_many(file, render, lines, rows.take(40));
            }
            Self::Paragraph => {
                // With the pattern and section records, six rows fit in 512 bytes.
                let shown = if render.size_limit().is_some() { 6 } else { 40 };
                check_many(file, render, lines, 1..=shown);
            }
        }
    }
}

fn section(file: &Fixed, row: usize) -> String {
    let start = row / SECTION_LINES * SECTION_LINES;
    format!(
        "@section {}-{} {}\n",
        start + 1,
        start + SECTION_LINES,
        file.row(start).trim_end()
    )
}

fn source(text: &mut String, file: &Fixed, row: usize, label: char) {
    write!(text, "{}{label} {}", row + 1, file.row(row)).unwrap_or_else(|error| panic!("{error}"));
}

/// Derive displayed rows from the fixture, without re-reading and searching 16 MiB.
fn check_many(
    file: &Fixed,
    render: RenderOptions,
    mut lines: std::str::Lines<'_>,
    rows: impl Iterator<Item = usize>,
) {
    let mut previous = None;
    let mut expected = String::new();
    for row in rows {
        let chapter = row / SECTION_LINES;
        if previous != Some(chapter) {
            assert_eq!(lines.next(), Some(section(file, row).trim_end()));
            previous = Some(chapter);
        }
        expected.clear();
        source(&mut expected, file, row, ':');
        assert_eq!(lines.next(), Some(expected.trim_end_matches('\n')));
    }
    for _ in 0..15 {
        let line = lines.next().unwrap_or_default();
        assert!(line.starts_with("@more section "), "{line}");
    }
    let rest = lines.next().unwrap_or_default();
    assert!(rest.starts_with("@more text "), "{rest}");
    // A limit can leave enough omitted ranges to shorten the list. No limit writes every range.
    let abbreviated = rest.contains(",…,");
    assert_eq!(abbreviated, render.size_limit().is_some(), "{rest}");
    if abbreviated {
        assert!(rest.contains(" hits="), "{rest}");
        assert!(rest.contains(" next="), "{rest}");
    }
    assert_eq!(lines.next(), None);
}
