// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Where a run of lines is to be read back from the file, and the check that what is read is
//! what the scan saw.

use crate::base::byte::{ByteOffset, ByteRange};
use crate::document::chunk::ChunkText;

use super::lines::{LineRange, RollingHash};

/// Where to read a run of lines back from the file, plain data: the lines, their bytes in the
/// file, where to start decoding, and the value the scan gave the run. The run never crosses
/// the boundary of a chunk of the scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReadLocation {
    line_range: LineRange,
    byte_range: ByteRange,
    read_start: ByteOffset,
    range_hash: RollingHash,
}

impl ReadLocation {
    /// The location of the lines `line_range`, which are the bytes `byte_range` of the file,
    /// read from `read_start`, and whose value was `range_hash` when they were scanned.
    #[must_use]
    pub fn new(
        line_range: LineRange,
        byte_range: ByteRange,
        read_start: ByteOffset,
        range_hash: RollingHash,
    ) -> Self {
        Self {
            line_range,
            byte_range,
            read_start,
            range_hash,
        }
    }

    /// The lines.
    #[must_use]
    pub fn line_range(&self) -> LineRange {
        self.line_range
    }

    /// The bytes of the lines in the file, from the first line's start through the last
    /// line's ending.
    #[must_use]
    pub fn byte_range(&self) -> ByteRange {
        self.byte_range
    }

    /// Where to start decoding: the start of the first line, or, in an encoding that switches
    /// by escape sequences, of the nearest line at or before it that starts in the initial
    /// state.
    #[must_use]
    pub fn read_start(&self) -> ByteOffset {
        self.read_start
    }

    /// Whether the decoded line contents hash as they did during the scan. This
    /// compares neither the file bytes nor the choice of LF or CRLF.
    #[must_use]
    pub fn matches_line_hash(&self, text: &str) -> bool {
        let hashed = if text.is_empty() {
            // A located empty run is one unterminated empty line, as a file of only a BOM is.
            RollingHash::hash_line("")
        } else {
            RollingHash::hash_lines(text)
        };
        hashed == self.range_hash
    }

    /// The text of the lines in `text`, read from a range that contains them. `None` when
    /// their bytes do not fall on the text decoded.
    #[must_use]
    pub fn text_in<'t>(&self, text: &ChunkText<'t>) -> Option<&'t str> {
        let from = text.lookup_text_byte_index(self.byte_range.start())?;
        let to = if let Some(index) = text.lookup_text_byte_index(self.byte_range.end()) {
            index
        } else if text.chunk().byte_range().end() == self.byte_range.end() {
            text.as_str().len()
        } else {
            return None;
        };
        text.as_str().get(from..to)
    }

    /// Whether `text`, read from a range that contains the lines, holds them as the scan saw
    /// them.
    #[must_use]
    pub fn is_in(&self, text: &ChunkText<'_>) -> bool {
        self.text_in(text)
            .is_some_and(|lines| self.matches_line_hash(lines))
    }
}

/// How much text reading a location back decodes, as [`crate::document::layout::Layout`] works it
/// out for one read: the length of the decoded text from where the read starts, a byte order
/// mark not counted, and where in that text the location's lines start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecodedSizes {
    /// Decoded UTF-8 bytes from the start of the read, excluding the byte order mark.
    decoded_bytes: u64,
    /// Decoded UTF-8 bytes before the location's first line, included in `decoded_bytes`.
    prefix_decoded_bytes: u64,
}

impl DecodedSizes {
    /// The sizes of one read: `decoded_bytes` from the start of the read, of which
    /// `prefix_decoded_bytes` come before the location's first line.
    #[must_use]
    pub fn new(decoded_bytes: u64, prefix_decoded_bytes: u64) -> Self {
        Self {
            decoded_bytes,
            prefix_decoded_bytes,
        }
    }

    /// Decoded UTF-8 bytes from the start of the read, excluding the byte order mark.
    #[must_use]
    pub fn decoded_bytes(self) -> u64 {
        self.decoded_bytes
    }

    /// Decoded UTF-8 bytes before the location's first line, included in `decoded_bytes`.
    #[must_use]
    pub fn prefix_decoded_bytes(self) -> u64 {
        self.prefix_decoded_bytes
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use crate::base::worker::WorkerPool;
    use crate::document::chunk::{ChunkPool, ChunkReader};
    use crate::document::fixture::{numbered_file_bytes, numbered_line, utf8};
    use crate::document::format::FileFormat;
    use crate::document::layout::ScanScratchPool;
    use crate::document::layout::layout_reader::LayoutReader;
    use crate::document::layout::lines::LineRange;
    use crate::document::layout::{Layout, LayoutOptions, LayoutScanner, ScanPlan};

    use super::ReadLocation;

    fn scan_large() -> (tempfile::TempDir, ChunkReader, ChunkPool, Layout) {
        let bytes = numbered_file_bytes();
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("lines.txt");
        std::fs::write(&path, &bytes).unwrap();
        let reader = crate::document::fixture::open_chunk_reader(&path, Some(utf8())).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::new(1).unwrap()));
        let options = LayoutOptions {
            format: FileFormat::Plain,
            plan: ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES | ScanPlan::MALFORMED_LINES,
        };
        let layout = LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap();
        (dir, reader, pool, layout)
    }

    #[test]
    fn line_range_across_a_chunk_boundary_is_two_locations() {
        let (_dir, reader, pool, layout) = scan_large();
        assert!(layout.chunks.len() >= 2);
        let seam = layout.chunks.get(1).unwrap().byte_start();
        let before = layout
            .line_index()
            .line_number(seam.checked_sub(1).unwrap())
            .unwrap();
        let after = layout.line_index().line_number(seam).unwrap();
        assert!(before < after);
        let locations = layout.locations(LineRange::new(before, after).unwrap());
        assert_eq!(locations.len(), 2);
        let first = locations.first().unwrap();
        let second = locations.get(1).unwrap();
        assert_eq!(first.line_range().end(), before);
        assert_eq!(second.line_range().start(), after);
        let layout_reader = LayoutReader::new(&reader, &pool);
        assert_location_unchanged(&layout_reader, first);
        assert_location_unchanged(&layout_reader, second);
    }

    fn lines_text(range: LineRange) -> String {
        let mut text = String::new();
        for number in range.start().as_u32()..=range.end().as_u32() {
            text.push_str(&numbered_line(number));
        }
        text
    }

    fn assert_location_unchanged(layout_reader: &LayoutReader<'_>, location: &ReadLocation) {
        let text = layout_reader
            .read_text_with(location, str::to_owned)
            .unwrap();
        assert_eq!(text, lines_text(location.line_range()));
        assert!(location.matches_line_hash(&text));
        let mut changed = text.clone();
        let first = changed.remove(0);
        changed.insert(0, if first == 'L' { 'M' } else { 'L' });
        assert!(!location.matches_line_hash(&changed));
    }
}
