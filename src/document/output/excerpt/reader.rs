// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reading the lines of the file a result writes out, as many as fit under the limit.

use crate::document::chunk::{OwnedLines, RetainedChunkTexts};
use crate::document::layout::{
    Layout, LayoutReader, LineNumber, LineRange, ReadLocation, ScanPlan,
};
use crate::document::output::{LineNumbering, RenderOptions};
use crate::error::Error;

use super::{Excerpt, PlannedExcerpt};

/// The most bytes between two runs of lines that reading without a limit reads at once, the
/// lines between included: 4 KiB.
const JOINED_GAP_LEN: u64 = 4 * 1024;

/// Reads the lines of the file a result writes out, as many as fit under the limit. It
/// borrows what stays the same for one assembly of a result: the reader of the file, the
/// layout and whether the call has a limit. When the search kept its chunk
/// text, a run that text holds is cut from it instead of read back.
#[derive(Debug, Clone, Copy)]
pub struct ExcerptReader<'a> {
    layout_reader: &'a LayoutReader<'a>,
    layout: &'a Layout,
    retained: Option<&'a RetainedChunkTexts>,
    limited: bool,
    numbering: LineNumbering,
}

impl<'a> ExcerptReader<'a> {
    /// Reads lines located by `layout` as `render_options` asks.
    #[must_use]
    pub fn new(
        layout_reader: &'a LayoutReader<'a>,
        layout: &'a Layout,
        render_options: RenderOptions,
    ) -> Self {
        Self {
            layout_reader,
            layout,
            retained: None,
            limited: render_options.size_limit().is_some(),
            numbering: LineNumbering::from(render_options),
        }
    }

    /// Writes each line after what `numbering` puts before it, whatever the render options
    /// ask.
    #[must_use]
    pub fn numbering(mut self, numbering: LineNumbering) -> Self {
        self.numbering = numbering;
        self
    }

    /// Takes lines from `retained` when it holds them. The reader still reads by position
    /// when it does not, or when the text does not match the value the scan recorded.
    #[must_use]
    pub fn retained(mut self, retained: Option<&'a RetainedChunkTexts>) -> Self {
        self.retained = retained;
        self
    }

    /// Reads into `excerpt`, a slot of lines none of which is written yet, those that fit:
    /// borrows its unwritten lines, reads the ones that fit as [`ExcerptReader::read`]
    /// does, each line's size handed to `accept_line`, and puts the result back in the same
    /// slot only after every range has been read and checked. A slot that already holds
    /// written lines is left as it is. On error the slot is unchanged.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ExcerptReader::read`].
    pub fn read_into(
        &self,
        excerpt: &mut Excerpt,
        accept_line: impl FnMut(u64) -> bool,
    ) -> Result<(), Error> {
        if !excerpt.written_lines().is_empty() {
            return Ok(());
        }
        let planned = excerpt.planned();
        let loaded = self.read(planned.lines(), accept_line)?;
        *excerpt = loaded;
        Ok(())
    }

    /// Reads the lines of `lines` that fit. Each line's size as written is handed to
    /// `accept_line`; at the first line that does not fit, measuring stops. That line and
    /// all later ones are unwritten. Only lines that fit are read. Without a limit, every
    /// line is read and `accept_line` is not asked. Nearby writable runs are joined the same
    /// way with or without a limit.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] (`ChecksumError::Changed` if
    /// the lines read are not the lines the scan saw, `ChecksumError::Read` if the file cannot be
    /// read).
    ///
    /// # Panics
    ///
    /// Panics when the layout has no written column.
    pub fn read(
        &self,
        lines: &[LineRange],
        mut accept_line: impl FnMut(u64) -> bool,
    ) -> Result<Excerpt, Error> {
        if !self.limited {
            return self.read_all(lines);
        }
        self.require_written();
        let clipped = self.clip_to_file(lines);
        let planned = PlannedExcerpt::new(clipped.as_ref());
        let mut kept = Vec::new();
        let mut skipped = Vec::new();
        let mut is_full = false;
        for &range in planned.lines() {
            if is_full {
                skipped.push(range);
                continue;
            }
            let stop = range.numbers().find(|&number| {
                !accept_line(
                    self.layout.line_output_bytes(number) + self.numbering.prefix_len(number),
                )
            });
            if let Some(stop) = stop {
                if let Some(written) = range.clip_before(Some(stop)) {
                    kept.push(written);
                }
                if let Some(unwritten) = LineRange::new(stop, range.end()) {
                    skipped.push(unwritten);
                }
                is_full = true;
            } else {
                kept.push(range);
            }
        }
        let mut excerpt = if kept.is_empty() {
            Excerpt::new_empty(self.numbering)
        } else {
            self.read_joined(&kept)?
        };
        for range in skipped {
            excerpt.push_unwritten(range);
        }
        Ok(excerpt)
    }

    /// The excerpt of `lines` as an all-or-nothing part: all of them written or none. The size
    /// of all of them as written is handed to `accept_bytes` once; when it fits every line is
    /// written, and when it does not every line is unwritten. Without a limit, every line is
    /// written via merged reads and `accept_bytes` is not asked. An excluded range is never
    /// read. Measuring uses [`Layout::range_output_bytes`] and does not build a
    /// [`crate::document::layout::ReadLocation`] for each range.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Checksum`] (`ChecksumError::Changed` if the
    /// lines read are not the lines the scan saw, `ChecksumError::Read` if the file cannot be
    /// read), or the error returned by `accept_bytes`.
    ///
    /// # Panics
    ///
    /// Panics when the layout has no written column.
    pub fn read_whole(
        &self,
        lines: &[LineRange],
        accept_bytes: impl FnOnce(u64) -> Result<bool, Error>,
    ) -> Result<Excerpt, Error> {
        if !self.limited {
            return self.read_all(lines);
        }
        self.require_written();
        let merged = self.clip_and_join(lines);
        let mut total = 0_u64;
        for &range in &merged {
            total = total
                .saturating_add(self.layout.range_output_bytes(range))
                .saturating_add(self.numbering.prefixes_len(range));
        }
        if !accept_bytes(total)? {
            return Ok(Excerpt::unwritten(merged));
        }
        self.read_all(&merged)
    }

    /// Reads every line of `lines` without asking a limit.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`ExcerptReader::read`].
    pub fn read_all(&self, lines: &[LineRange]) -> Result<Excerpt, Error> {
        self.read_joined(self.clip_to_file(lines).as_ref())
    }

    /// Panics when the layout has no written column, before any line is measured as 0.
    #[track_caller]
    fn require_written(&self) {
        assert!(
            self.layout.has_plan(ScanPlan::OUTPUT_BYTES),
            "the scan plan built no written column"
        );
    }

    /// `lines` clipped to the file, empty ranges dropped. Adjacent ranges stay apart so
    /// each planned run is still written as its own run. When every range is already in
    /// the file, the input is borrowed and nothing is allocated.
    fn clip_to_file<'b>(&self, lines: &'b [LineRange]) -> std::borrow::Cow<'b, [LineRange]> {
        let line_count = self.layout.line_count();
        if lines
            .iter()
            .all(|range| Self::clip_range(*range, line_count) == Some(*range))
        {
            return std::borrow::Cow::Borrowed(lines);
        }
        std::borrow::Cow::Owned(
            lines
                .iter()
                .copied()
                .filter_map(|range| Self::clip_range(range, line_count))
                .collect(),
        )
    }

    /// Clips each range to the file and joins those that follow one another.
    fn clip_and_join(&self, lines: &[LineRange]) -> Vec<LineRange> {
        let mut merged: Vec<LineRange> = Vec::new();
        for clipped in self.clip_to_file(lines).iter().copied() {
            if let Some(last) = merged.last_mut()
                && last.end().as_u32().checked_add(1) == Some(clipped.start().as_u32())
                && let Some(joined) = LineRange::new(last.start(), clipped.end())
            {
                *last = joined;
                continue;
            }
            merged.push(clipped);
        }
        merged
    }

    /// `range` clipped to `1..=line_count`, or `None` when none of it is in the file.
    fn clip_range(range: LineRange, line_count: u32) -> Option<LineRange> {
        if line_count == 0 || range.start().as_u32() > line_count {
            return None;
        }
        let end = range.end().as_u32().min(line_count);
        LineNumber::new(end).and_then(|end| LineRange::new(range.start(), end))
    }

    /// Reads every line of `lines` without a limit, nothing measured, kept as reading each
    /// location alone keeps it. When the runs are in line order and apart, those that lie
    /// close together in one chunk of the scan are read at once, as
    /// [`Layout::joined_locations`] joins them with at most [`JOINED_GAP_LEN`] bytes between
    /// two, and cut apart by the bytes of the decoded buffer. Every location is read and
    /// checked before any run is recorded on the excerpt.
    fn read_joined(&self, lines: &[LineRange]) -> Result<Excerpt, Error> {
        let mut excerpt = Excerpt::new_empty(self.numbering);
        if lines.is_empty() {
            return Ok(excerpt);
        }
        let is_in_order = lines
            .windows(2)
            .all(|pair| matches!(pair, [before, after] if before.end() < after.start()));
        if !is_in_order {
            for location in lines.iter().flat_map(|&range| self.layout.locations(range)) {
                let lines = location.line_range();
                excerpt.push_read(self.read_location(&location)?, lines);
            }
            return Ok(excerpt);
        }
        let mut runs = lines.iter().copied().peekable();
        let mut parts = Vec::new();
        for joined in self.layout.joined_locations(lines, JOINED_GAP_LEN) {
            let joined_lines = joined.line_range();
            parts.clear();
            while let Some(&run) = runs.peek() {
                if run.start() > joined_lines.end() {
                    break;
                }
                parts.extend(LineRange::new(
                    run.start().max(joined_lines.start()),
                    run.end().min(joined_lines.end()),
                ));
                if run.end() > joined_lines.end() {
                    break;
                }
                runs.next();
            }
            let read = self.read_location(&joined)?;
            excerpt.push_joined_read(read, joined_lines, &parts);
        }
        Ok(excerpt)
    }

    /// Reads `location` into one buffer and checks it against the line values. Chunk text
    /// kept from the search is used when it holds the lines and they are the lines the scan
    /// saw; otherwise the lines are read back from the file. The chunk lease does not leave
    /// this call: the result owns the bytes.
    fn read_location(&self, location: &ReadLocation) -> Result<OwnedLines, Error> {
        self.layout_reader
            .read_owned_lines_or_retained(self.layout, location, self.retained)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::{self, Write};
    use std::str::FromStr;

    use crate::document::encoding::FileEncoding;
    use crate::document::fixture::utf8;
    use crate::document::fixture::{ChunkFile, held_buffer_count};
    use crate::document::layout::{Layout, LayoutReader, LineRange};
    use crate::document::output::budget::Budget;
    use crate::document::output::excerpt::Excerpt;
    use crate::document::output::excerpt::tests::{
        TestFile, TextSnapshot, line, lines, normalize, open, shown,
    };
    use crate::document::output::record::{Record, RecordKind};
    use crate::document::output::{LineNumbering, RenderOptions};
    use crate::error::Error;

    use super::ExcerptReader;

    fn read_budget(
        layout: &Layout,
        layout_reader: &LayoutReader<'_>,
        options: RenderOptions,
        line_ranges: &[LineRange],
        limit: u64,
    ) -> (Result<Excerpt, Error>, Vec<u64>) {
        let excerpt_reader = ExcerptReader::new(layout_reader, layout, options);
        let mut calls = Vec::new();
        let mut used = 0;
        let result = excerpt_reader.read(line_ranges, |size| {
            calls.push(size);
            let fits = size <= limit.saturating_sub(used);
            if fits {
                used += size;
            }
            fits
        });
        (result, calls)
    }

    fn read_range(
        layout: &Layout,
        layout_reader: &LayoutReader<'_>,
        options: RenderOptions,
        line_ranges: &[LineRange],
        accept: bool,
    ) -> (Result<Excerpt, Error>, Vec<u64>) {
        let excerpt_reader = ExcerptReader::new(layout_reader, layout, options);
        let mut calls = Vec::new();
        let result = excerpt_reader.read_whole(line_ranges, |size| {
            calls.push(size);
            Ok(accept)
        });
        (result, calls)
    }

    fn flip_at(bytes: &[u8], index: usize) -> Vec<u8> {
        let mut changed = bytes.to_vec();
        changed[index] ^= 0x20;
        changed
    }

    fn crlf_file() -> Vec<u8> {
        b"alpha\r\nbeta\r\ngamma\r\n".to_vec()
    }

    #[test]
    fn read_stops_at_the_first_line_that_does_not_fit() {
        let opened = open(&crlf_file(), utf8());
        assert_eq!(opened.layout.line_output_bytes(line(1)), 6);
        assert_eq!(opened.layout.line_output_bytes(line(2)), 5);
        assert_eq!(opened.layout.line_output_bytes(line(3)), 6);
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let options = RenderOptions::new().limit(Some(12));
        let (result, calls) =
            read_budget(&opened.layout, &layout_reader, options, &[lines(1, 3)], 12);
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                vec![6, 5, 6],
                Ok(TextSnapshot {
                    display: "alpha\nbeta\n".to_string(),
                    texts: vec!["alpha\nbeta\n".to_string()],
                    lines: vec![lines(1, 2)],
                    unwritten: vec![lines(3, 3)],
                }),
            )
        );
    }

    #[test]
    fn read_does_not_read_bytes_past_the_lines_it_writes() {
        let encoded = crlf_file();
        let opened = open(&encoded, utf8());
        let cut = "alpha\r\nbeta\r\n".len();
        let changed = flip_at(&encoded, cut);
        assert_eq!(&changed[..cut], &encoded[..cut]);
        assert_ne!(changed[cut], encoded[cut]);
        assert_eq!(opened.layout.line_output_bytes(line(1)), 6);
        assert_eq!(opened.layout.line_output_bytes(line(2)), 5);
        let changed_file = ChunkFile::write(&changed, utf8());
        let layout_reader = LayoutReader::new(changed_file.reader(), &opened.pool);
        let (result, calls) = read_budget(
            &opened.layout,
            &layout_reader,
            RenderOptions::new().limit(Some(12)),
            &[lines(1, 3)],
            12,
        );
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                vec![6, 5, 6],
                Ok(TextSnapshot {
                    display: "alpha\nbeta\n".to_string(),
                    texts: vec!["alpha\nbeta\n".to_string()],
                    lines: vec![lines(1, 2)],
                    unwritten: vec![lines(3, 3)],
                }),
            )
        );
    }

    #[test]
    fn read_counts_line_number_prefixes_and_skips_the_rest() {
        let encoded = crlf_file();
        let opened = open(&encoded, utf8());
        let cut = "alpha\r\n".len();
        let changed = flip_at(&encoded, cut);
        assert_eq!(&changed[..cut], &encoded[..cut]);
        assert_ne!(changed[cut], encoded[cut]);
        let changed_file = ChunkFile::write(&changed, utf8());
        let layout_reader = LayoutReader::new(changed_file.reader(), &opened.pool);
        let options = RenderOptions::new().limit(Some(12)).line_number(true);
        let (result, calls) =
            read_budget(&opened.layout, &layout_reader, options, &[lines(1, 3)], 12);
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                vec![9, 8],
                Ok(TextSnapshot {
                    display: "1: alpha\n".to_string(),
                    texts: vec!["alpha\n".to_string()],
                    lines: vec![lines(1, 1)],
                    unwritten: vec![lines(2, 3)],
                }),
            )
        );
    }

    #[test]
    fn read_cuts_gbk_like_utf8() {
        let text = "甲\n乙\n丙\n";
        let utf8_opened = open(text.as_bytes(), utf8());
        let gbk = FileEncoding::from_str("gbk").unwrap();
        let gbk_opened = open(&crate::document::fixture::encode_bytes(gbk, text), gbk);
        assert_eq!(utf8_opened.layout.line_output_bytes(line(1)), 4);
        assert_eq!(gbk_opened.layout.line_output_bytes(line(1)), 4);
        assert_eq!(gbk_opened.layout.line_output_bytes(line(2)), 4);
        assert_eq!(gbk_opened.layout.line_output_bytes(line(3)), 4);
        let expected_calls = vec![4, 4, 4];
        let expected = TextSnapshot {
            display: "甲\n乙\n".to_string(),
            texts: vec!["甲\n乙\n".to_string()],
            lines: vec![lines(1, 2)],
            unwritten: vec![lines(3, 3)],
        };
        let options = RenderOptions::new().limit(Some(8));
        let utf8_layout_reader = LayoutReader::new(utf8_opened.file.reader(), &utf8_opened.pool);
        let (utf8_result, utf8_calls) = read_budget(
            &utf8_opened.layout,
            &utf8_layout_reader,
            options,
            &[lines(1, 3)],
            8,
        );
        let gbk_layout_reader = LayoutReader::new(gbk_opened.file.reader(), &gbk_opened.pool);
        let (gbk_result, gbk_calls) = read_budget(
            &gbk_opened.layout,
            &gbk_layout_reader,
            options,
            &[lines(1, 3)],
            8,
        );
        assert_eq!(
            (
                utf8_calls,
                utf8_result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (expected_calls.clone(), Ok(expected.clone()))
        );
        assert_eq!(
            (
                gbk_calls,
                gbk_result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (expected_calls, Ok(expected))
        );
    }

    #[test]
    fn read_without_a_limit_does_not_ask_accept_line() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
        let mut calls = Vec::new();
        let result = excerpt_reader.read(&[lines(1, 3)], |size| {
            calls.push(size);
            false
        });
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                Vec::<u64>::new(),
                Ok(TextSnapshot {
                    display: "alpha\nbeta\ngamma\n".to_string(),
                    texts: vec!["alpha\nbeta\ngamma\n".to_string()],
                    lines: vec![lines(1, 3)],
                    unwritten: Vec::new(),
                }),
            )
        );
    }

    fn read_each_location(
        layout: &Layout,
        layout_reader: &LayoutReader<'_>,
        runs: &[LineRange],
    ) -> (Vec<String>, Vec<LineRange>) {
        runs.iter()
            .flat_map(|&run| layout.locations(run))
            .map(|location| {
                let text = normalize(
                    &layout_reader
                        .read_text_with(&location, str::to_owned)
                        .unwrap(),
                );
                (text, location.line_range())
            })
            .unzip()
    }

    fn assert_read_joined_as_alone(opened: &TestFile, runs: &[LineRange]) {
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
        let read = shown(&excerpt_reader.read(runs, |_| false).unwrap());
        let (texts, lines) = read_each_location(&opened.layout, &layout_reader, runs);
        assert_eq!((read.texts, read.lines), (texts, lines), "{runs:?}");
    }

    #[test]
    fn read_without_a_limit_joins_close_runs_and_keeps_each_as_alone() {
        let mut text = String::new();
        for number in 1..=40 {
            let ending = if number % 3 == 0 { "\r\n" } else { "\n" };
            write!(text, "line {number}{ending}").unwrap();
        }
        text.push_str("last without a newline");
        let runs = [
            lines(1, 1),
            lines(3, 5),
            lines(9, 9),
            lines(10, 12),
            lines(30, 41),
        ];
        let gbk = FileEncoding::from_str("gbk").unwrap();
        for (encoded, encoding) in [
            (text.clone().into_bytes(), utf8()),
            (
                crate::document::fixture::encode_bytes(gbk, &text.replace("line", "行")),
                gbk,
            ),
        ] {
            let opened = open(&encoded, encoding);
            assert_eq!(opened.layout.joined_locations(&runs, 4096).len(), 1);
            let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
            let excerpt_reader =
                ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
            let read = excerpt_reader.read(&runs, |_| false).unwrap();
            assert_eq!(held_buffer_count(&read.buffers), 1, "{encoding}");
            assert_read_joined_as_alone(&opened, &runs);
            assert_read_joined_as_alone(&opened, &[lines(9, 9), lines(3, 5), lines(4, 6)]);
            assert_read_joined_as_alone(&opened, &[lines(40, 45)]);
        }
    }

    #[test]
    fn read_with_a_limit_joins_close_writable_runs() {
        let mut text = String::new();
        for number in 1..=40 {
            let ending = if number % 3 == 0 { "\r\n" } else { "\n" };
            write!(text, "line {number}{ending}").unwrap();
        }
        let runs = [lines(1, 1), lines(3, 5), lines(9, 9), lines(10, 12)];
        let opened = open(text.as_bytes(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader = ExcerptReader::new(
            &layout_reader,
            &opened.layout,
            RenderOptions::new().limit(Some(10_000)),
        );
        let read = excerpt_reader.read(&runs, |_| true).unwrap();
        assert_eq!(held_buffer_count(&read.buffers), 1);
        let unlimited = ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new())
            .read(&runs, |_| false)
            .unwrap();
        assert_eq!(read.to_string(), unlimited.to_string());
        assert_eq!(read.written_lines(), unlimited.written_lines());
    }

    #[test]
    fn read_without_a_limit_splits_joined_runs_at_a_chunk_seam() {
        const LINE_LEN: usize = 64;
        let line_count = 12 * 1024 * 1024 / LINE_LEN;
        let mut bytes = Vec::with_capacity(line_count * LINE_LEN);
        for number in 0..line_count {
            let start = bytes.len();
            bytes.extend_from_slice(format!("L{number:07} ").as_bytes());
            bytes.resize(start + LINE_LEN - 1, b'x');
            bytes.push(b'\n');
        }
        let opened = open(&bytes, utf8());
        let seam_locations = opened
            .layout
            .locations(lines(1, opened.layout.line_count()));
        assert!(seam_locations.len() > 1);
        let seam = seam_locations.first().unwrap().line_range().end().as_u32();
        let runs = [
            lines(seam - 20, seam - 18),
            lines(seam - 2, seam + 2),
            lines(seam + 5, seam + 5),
            lines(seam + 200, seam + 201),
        ];
        assert_eq!(opened.layout.joined_locations(&runs, 4096).len(), 3);
        assert_read_joined_as_alone(&opened, &runs);
    }

    #[test]
    fn read_whole_asks_accept_bytes_once_for_the_whole_range() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let (result, calls) = read_range(
            &opened.layout,
            &layout_reader,
            RenderOptions::new().limit(Some(1)),
            &[lines(1, 3)],
            true,
        );
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                vec![17],
                Ok(TextSnapshot {
                    display: "alpha\nbeta\ngamma\n".to_string(),
                    texts: vec!["alpha\nbeta\ngamma\n".to_string()],
                    lines: vec![lines(1, 3)],
                    unwritten: Vec::new(),
                }),
            )
        );
    }

    #[test]
    fn read_whole_in_bytes_does_not_read_a_span_that_does_not_fit() {
        let encoded = crlf_file();
        let opened = open(&encoded, utf8());
        let changed = flip_at(&encoded, 1);
        assert_eq!(changed[0], encoded[0]);
        assert_ne!(changed[1], encoded[1]);
        assert_eq!(opened.layout.line_output_bytes(line(1)), 6);
        let changed_file = ChunkFile::write(&changed, utf8());
        let layout_reader = LayoutReader::new(changed_file.reader(), &opened.pool);
        let (result, calls) = read_range(
            &opened.layout,
            &layout_reader,
            RenderOptions::new().limit(Some(1)),
            &[lines(1, 3)],
            false,
        );
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                vec![17],
                Ok(TextSnapshot {
                    display: String::new(),
                    texts: Vec::new(),
                    lines: Vec::new(),
                    unwritten: vec![lines(1, 3)],
                }),
            )
        );
    }

    #[test]
    fn read_whole_without_a_limit_does_not_ask_accept_bytes() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let (result, calls) = read_range(
            &opened.layout,
            &layout_reader,
            RenderOptions::new(),
            &[lines(1, 3)],
            false,
        );
        assert_eq!(
            (
                calls,
                result
                    .map(|excerpt| shown(&excerpt))
                    .map_err(|error| error.to_string()),
            ),
            (
                Vec::<u64>::new(),
                Ok(TextSnapshot {
                    display: "alpha\nbeta\ngamma\n".to_string(),
                    texts: vec!["alpha\nbeta\ngamma\n".to_string()],
                    lines: vec![lines(1, 3)],
                    unwritten: Vec::new(),
                }),
            )
        );
    }

    #[test]
    fn read_whole_clips_past_the_end_and_joins_adjacent_unwritten_ranges() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader = ExcerptReader::new(
            &layout_reader,
            &opened.layout,
            RenderOptions::new().limit(Some(1)),
        );
        let excerpt = excerpt_reader
            .read_whole(&[lines(1, 2), lines(3, 9)], |_| Ok(false))
            .unwrap();
        assert_eq!(excerpt.unwritten_lines(), &[lines(1, 3)]);
        assert_eq!(excerpt.text_record().to_string(), "@text 1-3\n");
    }

    #[test]
    fn read_whole_returns_the_error_accept_bytes_gives() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader = ExcerptReader::new(
            &layout_reader,
            &opened.layout,
            RenderOptions::new().limit(Some(100)),
        );
        let err = excerpt_reader
            .read_whole(&[lines(1, 3)], |_| Err(Error::OutputFormat(fmt::Error)))
            .unwrap_err();
        assert!(matches!(err, Error::OutputFormat(_)), "{err:?}");
    }

    #[test]
    fn v6_read_into_keeps_unwritten_when_read_fails() {
        let encoded = crlf_file();
        let opened = open(&encoded, utf8());
        let changed = flip_at(&encoded, 0);
        let changed_file = ChunkFile::write(&changed, utf8());
        let layout_reader = LayoutReader::new(changed_file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
        let mut slot = Excerpt::unwritten(vec![lines(1, 3)]);
        let before = slot.unwritten_lines().to_vec();
        let err = excerpt_reader.read_into(&mut slot, |_| true).unwrap_err();
        let _ = err;
        assert_eq!(slot.unwritten_lines(), before.as_slice());
        assert_eq!(slot.written_lines(), []);
    }

    #[test]
    fn read_into_leaves_a_filled_slot_unchanged() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
        let mut slot = excerpt_reader.read(&[lines(1, 2)], |_| true).unwrap();
        let before = shown(&slot);
        excerpt_reader.read_into(&mut slot, |_| true).unwrap();
        assert_eq!(shown(&slot), before);
    }

    #[test]
    fn failed_second_range_leaves_the_plan_and_budget_reusable() {
        let encoded = b"one\ntwo\nthree\nfour\n".to_vec();
        let opened = open(&encoded, utf8());
        let cut = "one\ntwo\n".len();
        let mut changed = encoded.clone();
        changed[cut] ^= 0x20;
        let changed_file = ChunkFile::write(&changed, utf8());
        let failed_reader = LayoutReader::new(changed_file.reader(), &opened.pool);
        let good_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let options = RenderOptions::new().limit(Some(10_000));
        let record = Record::new(RecordKind::Lines);

        let mut slot = Excerpt::unwritten(vec![lines(1, 2), lines(3, 4)]);
        let planned_lines = slot.unwritten_lines().to_vec();
        let mut budget = Budget::new(options);
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            let excerpt_reader = ExcerptReader::new(&failed_reader, &opened.layout, options);
            let err = excerpt_reader
                .read_into(&mut slot, |size| transaction.stage_text_line(size))
                .unwrap_err();
            let _ = err;
        }
        assert_eq!(slot.unwritten_lines(), planned_lines.as_slice());
        assert_eq!(slot.written_lines(), []);
        assert_eq!(slot.planned().text_record().to_string(), "@text 1-4\n");
        let rolled_back = format!("{budget:?}");
        assert!(rolled_back.contains("charged_size: 0"), "{rolled_back}");

        let mut retry_budget = Budget::new(options);
        {
            let mut transaction = retry_budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            let excerpt_reader = ExcerptReader::new(&good_reader, &opened.layout, options);
            excerpt_reader
                .read_into(&mut slot, |size| transaction.stage_text_line(size))
                .unwrap();
            assert!(transaction.commit_if_accepted());
        }
        assert_eq!(slot.to_string(), "one\ntwo\nthree\nfour\n");

        let mut fresh_slot = Excerpt::unwritten(vec![lines(1, 2), lines(3, 4)]);
        let mut fresh = Budget::new(options);
        {
            let mut transaction = fresh.begin();
            assert!(transaction.stage_record(&record).unwrap());
            let excerpt_reader = ExcerptReader::new(&good_reader, &opened.layout, options);
            excerpt_reader
                .read_into(&mut fresh_slot, |size| transaction.stage_text_line(size))
                .unwrap();
            assert!(transaction.commit_if_accepted());
        }
        assert_eq!(format!("{retry_budget:?}"), format!("{fresh:?}"));
        assert_eq!(slot.to_string(), fresh_slot.to_string());
    }

    #[test]
    fn numbering_override_writes_hyphen_prefixes() {
        let opened = open(&crlf_file(), utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new())
                .numbering(LineNumbering::HyphenSpace);
        let excerpt = excerpt_reader.read(&[lines(1, 2)], |_| true).unwrap();
        assert_eq!(excerpt.to_string(), "1- alpha\n2- beta\n");
    }

    #[test]
    fn adjacent_sparse_gap_empty_and_undecodable_samples_match_byte_for_byte() {
        let samples: &[(&[u8], FileEncoding)] = &[
            (b"alpha\nbeta\ngamma\n", utf8()),
            (b"alpha\n\n\ngamma\n", utf8()),
            (b"", utf8()),
            (b"alpha\n\xffbeta\n", utf8()),
        ];
        for &(encoded, encoding) in samples {
            let opened = open(encoded, encoding);
            if opened.layout.line_count() == 0 {
                continue;
            }
            let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
            let excerpt_reader =
                ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
            let last = opened.layout.line_count();
            let excerpt = excerpt_reader.read(&[lines(1, last)], |_| true).unwrap();
            let mut expected = String::new();
            for location in opened.layout.locations(lines(1, last)) {
                let raw = layout_reader
                    .read_text_with(&location, str::to_owned)
                    .unwrap();
                expected.push_str(&normalize(&raw));
            }
            assert_eq!(excerpt.to_string(), expected, "{encoded:?}");
        }

        let opened = open(b"a\nb\nc\nd\ne\n", utf8());
        let layout_reader = LayoutReader::new(opened.file.reader(), &opened.pool);
        let excerpt_reader =
            ExcerptReader::new(&layout_reader, &opened.layout, RenderOptions::new());
        let sparse = excerpt_reader
            .read(&[lines(1, 1), lines(3, 3), lines(5, 5)], |_| true)
            .unwrap();
        assert_eq!(sparse.to_string(), "a\nc\ne\n");
        assert_eq!(
            sparse.written_lines(),
            &[lines(1, 1), lines(3, 3), lines(5, 5)]
        );
    }
}
