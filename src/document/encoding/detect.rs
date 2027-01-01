// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Detecting the encoding of a file from its opening bytes and telling binary files from text.
//!
//! All detection heuristics and incremental sampling state live here, with explicit EOF
//! tracking so truncated samples and complete short files are never conflated. `FileEncoding`'s
//! inherent `impl` in `encoding.rs` delegates to this module.

use std::ops::RangeInclusive;
use std::path::Path;

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::Encoding;

use super::{BinaryKind, EncodingError, FileEncoding};

/// The magic number of each known binary format, in the order they are checked.
const MAGIC_NUMBERS: [(&[u8], BinaryKind); 10] = [
    (b"%PDF", BinaryKind::Pdf),
    (b"PK\x03\x04", BinaryKind::Zip),
    (b"\x7fELF", BinaryKind::Elf),
    (b"MZ", BinaryKind::WindowsProgram),
    (b"\x89PNG\r\n\x1a\n", BinaryKind::Png),
    (b"\xff\xd8\xff", BinaryKind::Jpeg),
    (b"GIF87a", BinaryKind::Gif),
    (b"GIF89a", BinaryKind::Gif),
    (b"\x1f\x8b", BinaryKind::Gzip),
    (b"SQLite format 3\0", BinaryKind::Sqlite),
];

/// The non-ASCII bytes the opening stretch gathers; it ends with the line that holds the last
/// of them.
const DETECTION_WINDOW_NON_ASCII: usize = 512;

/// The fewest UTF-16 code units whose high byte is 0.
const UTF16_MIN_HIGH_ZERO_UNITS: usize = 4;

/// The smallest share of the code units, in percent, whose high byte is 0 in UTF-16.
const UTF16_MIN_HIGH_ZERO_PERCENT: usize = 5;

/// How many times the code units whose high byte is 0 at least outnumber those whose low byte
/// is 0 in UTF-16.
const UTF16_HIGH_TO_LOW_ZERO_RATIO: usize = 2;

/// The UTF-16 high surrogates.
const HIGH_SURROGATES: RangeInclusive<u16> = 0xd800..=0xdbff;

/// The UTF-16 low surrogates.
const LOW_SURROGATES: RangeInclusive<u16> = 0xdc00..=0xdfff;

/// Why a file's opening bytes are rejected as binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryRejection {
    /// Starts with the magic number of a known binary format.
    Known(BinaryKind),
    /// The first 8192 bytes, decoded in the settled encoding, hold NUL or a disallowed control
    /// character.
    ControlChar,
}

impl BinaryRejection {
    /// Turns this rejection into the [`EncodingError`] for `path`.
    #[must_use]
    pub fn into_encoding_error(self, path: &Path) -> EncodingError {
        let path = path.to_path_buf();
        match self {
            Self::Known(kind) => EncodingError::KnownBinary { path, kind },
            Self::ControlChar => EncodingError::Binary { path },
        }
    }
}

/// An in-memory sample for [`FileEncoding::begin_detection`], explicitly recording whether the sample
/// reaches the end of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectionSample<'a> {
    bytes: &'a [u8],
    reaches_eof: bool,
}

impl<'a> DetectionSample<'a> {
    /// A sample containing the entire file through EOF.
    #[must_use]
    pub const fn whole_file(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reaches_eof: true,
        }
    }

    /// A prefix cut off before EOF.
    #[must_use]
    pub const fn truncated(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            reaches_eof: false,
        }
    }
}

/// Decision after inspecting the opening `head` (up to [`FileEncoding::HEAD_LEN`] bytes) of a
/// file.
#[derive(Debug)]
pub enum HeadDetection {
    /// The encoding is settled and the binary check on `head` passed.
    Ready(FileEncoding),
    /// `head` contains a NUL byte and ended on a UTF-16 high surrogate; the caller should read
    /// the next 2 bytes (if available) and call [`FileEncoding::finish_nul_detection`].
    NeedNulPair,
    /// Need bytes past `head` to gather the non-ASCII opening stretch; feed chunks into the
    /// collector until [`WindowCollector::feed`] returns `true` or EOF, then call
    /// [`WindowCollector::finish`].
    NeedWindow(WindowCollector),
}

/// Incremental collector for the non-ASCII opening stretch (from the first non-ASCII byte
/// through the line holding the 512th non-ASCII byte, capped at
/// [`FileEncoding::DETECTION_WINDOW_LEN`]).
#[derive(Debug)]
pub struct WindowCollector {
    bytes: Vec<u8>,
    started: bool,
    non_ascii_count: usize,
    stopped_at_newline: bool,
    truncated_before_eof: bool,
}

impl WindowCollector {
    /// Collector starting in ASCII-skip mode (head was pure ASCII and file has more bytes).
    fn skipping_ascii() -> Self {
        Self {
            bytes: Vec::new(),
            started: false,
            non_ascii_count: 0,
            stopped_at_newline: false,
            truncated_before_eof: false,
        }
    }

    /// Collector seeded with the non-ASCII tail already inside `head`.
    fn seeded(initial: &[u8], non_ascii_count: usize) -> Self {
        let mut bytes = Vec::with_capacity(initial.len());
        bytes.extend_from_slice(initial);
        Self {
            bytes,
            started: true,
            non_ascii_count,
            stopped_at_newline: false,
            truncated_before_eof: false,
        }
    }

    /// Whether no non-ASCII byte has been seen yet, so a whole ASCII chunk can be skipped.
    #[must_use]
    pub fn is_skipping_ascii(&self) -> bool {
        !self.started
    }

    /// Feeds the next sequential `chunk` of file bytes into the collector. Returns `true` as
    /// soon as the detection window is complete and no more bytes need to be read.
    pub fn feed(&mut self, chunk: &[u8]) -> bool {
        if self.stopped_at_newline || self.bytes.len() >= FileEncoding::DETECTION_WINDOW_LEN {
            return true;
        }
        let slice = if self.started {
            chunk
        } else if chunk.is_ascii() {
            return false;
        } else {
            let ascii_len = Encoding::ascii_valid_up_to(chunk);
            self.started = true;
            chunk.get(ascii_len..).unwrap_or_default()
        };
        let remaining = FileEncoding::DETECTION_WINDOW_LEN - self.bytes.len();
        let take = slice.len().min(remaining);
        let piece = slice.get(..take).unwrap_or_default();
        if let Some(end) = scan_window_end(piece, &mut self.non_ascii_count) {
            self.bytes
                .extend_from_slice(piece.get(..end).unwrap_or_default());
            self.stopped_at_newline = true;
            return true;
        }
        self.bytes.extend_from_slice(piece);
        if self.bytes.len() >= FileEncoding::DETECTION_WINDOW_LEN {
            if slice.len() > remaining {
                self.truncated_before_eof = true;
            }
            return true;
        }
        false
    }

    /// Finishes detection once feeding stops. `file_eof` is `true` iff no unread bytes remain
    /// in the file past the last fed chunk.
    ///
    /// # Errors
    ///
    /// Returns [`BinaryRejection::ControlChar`] if `head` decoded in the settled encoding
    /// contains a binary control character.
    pub fn finish(self, head: &[u8], file_eof: bool) -> Result<FileEncoding, BinaryRejection> {
        let encoding = if self.started {
            let window_reaches_eof =
                !self.truncated_before_eof && (self.stopped_at_newline || file_eof);
            from_detection_window(&self.bytes, window_reaches_eof)
        } else {
            FileEncoding::utf8()
        };
        check_head_text(encoding, head)?;
        Ok(encoding)
    }
}

/// Inspects `head` (up to [`FileEncoding::HEAD_LEN`] bytes) and either settles the encoding
/// immediately or asks the caller for the exact additional bytes needed.
pub fn begin_detection(
    sample: DetectionSample<'_>,
    specified: Option<FileEncoding>,
) -> Result<HeadDetection, BinaryRejection> {
    let head = sample.bytes;
    let head_reaches_eof = sample.reaches_eof;
    if let Some(kind) = binary_kind_from_magic(head) {
        return Err(BinaryRejection::Known(kind));
    }
    if let Some(encoding) = specified.or_else(|| from_bom(head)) {
        check_head_text(encoding, head)?;
        return Ok(HeadDetection::Ready(encoding));
    }
    if memchr::memchr(0, head).is_some() {
        return match classify_nul_head(head, None, head_reaches_eof) {
            NulHeadOutcome::Encoding(encoding) => {
                check_head_text(encoding, head)?;
                Ok(HeadDetection::Ready(encoding))
            }
            NulHeadOutcome::NeedNextPair => Ok(HeadDetection::NeedNulPair),
            NulHeadOutcome::NotWide => {
                let encoding = from_head_window(head, head_reaches_eof);
                check_head_text(encoding, head)?;
                Ok(HeadDetection::Ready(encoding))
            }
        };
    }
    let ascii_len = Encoding::ascii_valid_up_to(head);
    if ascii_len == head.len() {
        if head_reaches_eof {
            let encoding = FileEncoding::utf8();
            check_head_text(encoding, head)?;
            return Ok(HeadDetection::Ready(encoding));
        }
        return Ok(HeadDetection::NeedWindow(WindowCollector::skipping_ascii()));
    }
    let non_ascii_tail = head.get(ascii_len..).unwrap_or_default();
    let mut non_ascii_count = 0;
    if let Some(end) = scan_window_end(non_ascii_tail, &mut non_ascii_count) {
        let window = non_ascii_tail.get(..end).unwrap_or_default();
        let encoding = from_detection_window(window, true);
        check_head_text(encoding, head)?;
        return Ok(HeadDetection::Ready(encoding));
    }
    if head_reaches_eof {
        let encoding = from_detection_window(non_ascii_tail, true);
        check_head_text(encoding, head)?;
        return Ok(HeadDetection::Ready(encoding));
    }
    Ok(HeadDetection::NeedWindow(WindowCollector::seeded(
        non_ascii_tail,
        non_ascii_count,
    )))
}

/// Finishes detection for a `head` containing NUL bytes once the 2 bytes immediately after
/// `head` (if present) have been read. `reaches_eof` is `true` if no further 2-byte pair
/// exists after `head` in the file.
pub fn finish_nul_detection(
    head: &[u8],
    next_pair: Option<[u8; 2]>,
    reaches_eof: bool,
) -> Result<FileEncoding, BinaryRejection> {
    let encoding = match classify_nul_head(head, next_pair, reaches_eof) {
        NulHeadOutcome::Encoding(encoding) => encoding,
        NulHeadOutcome::NeedNextPair | NulHeadOutcome::NotWide => {
            from_head_window(head, reaches_eof)
        }
    };
    check_head_text(encoding, head)?;
    Ok(encoding)
}

/// Whether `c` makes a file binary when it is in the decoded first 8192 bytes.
#[must_use]
pub fn is_binary_char(c: char) -> bool {
    c <= '\u{1f}' && !matches!(c, '\t' | '\n' | '\r' | '\x0c' | '\x08' | '\x07' | '\x1b')
}

/// The format whose magic number `bytes`, the first bytes of a file, start with, or `None`
/// if they start with none of them.
fn binary_kind_from_magic(bytes: &[u8]) -> Option<BinaryKind> {
    MAGIC_NUMBERS
        .iter()
        .find(|&&(magic, _)| bytes.starts_with(magic))
        .map(|&(_, kind)| kind)
}

/// Checks `head` for binary control characters in `encoding` without heap allocation.
fn check_head_text(encoding: FileEncoding, head: &[u8]) -> Result<(), BinaryRejection> {
    if encoding.head_has_binary_control(head) {
        Err(BinaryRejection::ControlChar)
    } else {
        Ok(())
    }
}

/// The encoding whose byte order mark `prefix` starts with. UTF-32 LE is tried before UTF-16
/// LE, whose mark starts the same way.
fn from_bom(prefix: &[u8]) -> Option<FileEncoding> {
    FileEncoding::BOM_ENCODINGS
        .into_iter()
        .find(|encoding| encoding.bom_len(prefix) > 0)
}

/// Outcome of the BOM-less NUL-layout check on `head`.
enum NulHeadOutcome {
    Encoding(FileEncoding),
    NeedNextPair,
    NotWide,
}

/// Outcome of the UTF-16 heuristic on `head`.
enum Utf16Check {
    Match,
    NeedNextPair,
    NoMatch,
}

/// For a `head` containing a NUL byte, tries UTF-32 LE, UTF-32 BE, UTF-16 LE,
/// then UTF-16 BE.
fn classify_nul_head(head: &[u8], next_pair: Option<[u8; 2]>, reaches_eof: bool) -> NulHeadOutcome {
    let (quads, _) = head.as_chunks::<4>();
    if matches_utf32_heuristic(quads, u32::from_le_bytes) {
        return NulHeadOutcome::Encoding(FileEncoding::utf32_le());
    }
    if matches_utf32_heuristic(quads, u32::from_be_bytes) {
        return NulHeadOutcome::Encoding(FileEncoding::utf32_be());
    }
    let (pairs, trailing) = head.as_chunks::<2>();
    if reaches_eof && !trailing.is_empty() {
        return NulHeadOutcome::NotWide;
    }
    match check_utf16_heuristic(pairs, next_pair, reaches_eof, u16::from_le_bytes) {
        Utf16Check::Match => return NulHeadOutcome::Encoding(FileEncoding::utf16_le()),
        Utf16Check::NeedNextPair => return NulHeadOutcome::NeedNextPair,
        Utf16Check::NoMatch => {}
    }
    match check_utf16_heuristic(pairs, next_pair, reaches_eof, u16::from_be_bytes) {
        Utf16Check::Match => NulHeadOutcome::Encoding(FileEncoding::utf16_be()),
        Utf16Check::NeedNextPair => NulHeadOutcome::NeedNextPair,
        Utf16Check::NoMatch => NulHeadOutcome::NotWide,
    }
}

/// Whether the sample is nonempty and `to_u32` decodes every unit as a Unicode
/// scalar value other than U+FFFE or U+FFFF.
fn matches_utf32_heuristic(units: &[[u8; 4]], to_u32: fn([u8; 4]) -> u32) -> bool {
    !units.is_empty()
        && units.iter().all(|&unit| {
            char::from_u32(to_u32(unit)).is_some_and(|c| !matches!(c, '\u{fffe}' | '\u{ffff}'))
        })
}

/// Checks whether `units`, a sample read by `to_u16`, look like UTF-16: enough of them have a
/// high byte of 0, none is U+FFFE or U+FFFF, and there is no lone surrogate. When `units` ends
/// on a high surrogate:
/// - if `next` is `Some(unit)`, it must be a low surrogate;
/// - if `next` is `None` and `reaches_eof` is `true`, it is a lone surrogate (`NoMatch`);
/// - if `next` is `None` and `reaches_eof` is `false`, asks for the next pair.
fn check_utf16_heuristic(
    units: &[[u8; 2]],
    next: Option<[u8; 2]>,
    reaches_eof: bool,
    to_u16: fn([u8; 2]) -> u16,
) -> Utf16Check {
    let mut high_zero_units: usize = 0;
    let mut low_zero_units: usize = 0;
    let mut after_high_surrogate = false;
    for &unit in units {
        let value = to_u16(unit);
        if value >= 0xfffe || after_high_surrogate != LOW_SURROGATES.contains(&value) {
            return Utf16Check::NoMatch;
        }
        let [high, low] = value.to_be_bytes();
        high_zero_units += usize::from(high == 0);
        low_zero_units += usize::from(low == 0);
        after_high_surrogate = HIGH_SURROGATES.contains(&value);
    }
    let ratio_ok = high_zero_units >= UTF16_MIN_HIGH_ZERO_UNITS
        && high_zero_units * 100 >= units.len() * UTF16_MIN_HIGH_ZERO_PERCENT
        && high_zero_units >= low_zero_units * UTF16_HIGH_TO_LOW_ZERO_RATIO;
    if !ratio_ok {
        return Utf16Check::NoMatch;
    }
    if after_high_surrogate {
        match next {
            Some(unit) if LOW_SURROGATES.contains(&to_u16(unit)) => Utf16Check::Match,
            Some(_) => Utf16Check::NoMatch,
            None if reaches_eof => Utf16Check::NoMatch,
            None => Utf16Check::NeedNextPair,
        }
    } else {
        Utf16Check::Match
    }
}

/// Scans `piece` updating `non_ascii_count` and returns the byte length through the `\n`
/// ending the line that holds the [`DETECTION_WINDOW_NON_ASCII`]-th non-ASCII byte, if
/// reached inside `piece`.
fn scan_window_end(piece: &[u8], non_ascii_count: &mut usize) -> Option<usize> {
    let mut search_newline_from = if *non_ascii_count >= DETECTION_WINDOW_NON_ASCII {
        Some(0)
    } else {
        let mut found = None;
        for (index, &byte) in piece.iter().enumerate() {
            if !byte.is_ascii() {
                *non_ascii_count += 1;
                if *non_ascii_count == DETECTION_WINDOW_NON_ASCII {
                    found = Some(index);
                    break;
                }
            }
        }
        found
    };
    if let Some(from) = search_newline_from.take() {
        let tail = piece.get(from..).unwrap_or_default();
        if let Some(nl) = memchr::memchr(b'\n', tail) {
            return Some(from + nl + 1);
        }
    }
    None
}

/// Runs the non-ASCII window check directly on `head` (used when `head` contains NUL bytes
/// that do not match UTF-32 or UTF-16).
fn from_head_window(head: &[u8], reaches_eof: bool) -> FileEncoding {
    let ascii_len = Encoding::ascii_valid_up_to(head);
    if ascii_len == head.len() {
        return FileEncoding::utf8();
    }
    let tail = head.get(ascii_len..).unwrap_or_default();
    let mut count = 0;
    let (window, complete) = match scan_window_end(tail, &mut count) {
        Some(end) => (tail.get(..end).unwrap_or_default(), true),
        None => (tail, reaches_eof),
    };
    from_detection_window(window, complete)
}

/// UTF-8 if `stretch` is valid UTF-8 (or, only when `!window_reaches_eof`, cut off inside its
/// last character), and the guess of `chardetng` otherwise.
fn from_detection_window(stretch: &[u8], window_reaches_eof: bool) -> FileEncoding {
    let is_utf8 = match simdutf8::compat::from_utf8(stretch) {
        Ok(_) => true,
        Err(error) => !window_reaches_eof && error.error_len().is_none(),
    };
    if is_utf8 {
        return FileEncoding::utf8();
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(stretch, window_reaches_eof);
    FileEncoding::from_whatwg(detector.guess(None, Utf8Detection::Deny))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::str::FromStr;

    use crate::document::encoding::{BinaryKind, EncodingError};
    use crate::document::fixture::encode_bytes;

    use super::{
        BinaryRejection, DetectionSample, FileEncoding, HeadDetection, begin_detection,
        binary_kind_from_magic, finish_nul_detection,
    };

    fn detect_sample(
        sample: DetectionSample<'_>,
        specified: Option<FileEncoding>,
    ) -> Result<FileEncoding, BinaryRejection> {
        let head = sample
            .bytes
            .get(..FileEncoding::HEAD_LEN)
            .unwrap_or(sample.bytes);
        let rest = sample.bytes.get(head.len()..).unwrap_or_default();
        let head_sample = if sample.reaches_eof && rest.is_empty() {
            DetectionSample::whole_file(head)
        } else {
            DetectionSample::truncated(head)
        };
        match begin_detection(head_sample, specified)? {
            HeadDetection::Ready(encoding) => Ok(encoding),
            HeadDetection::NeedNulPair => {
                let next_pair = rest.first_chunk::<2>().copied();
                let pair_reaches_eof = sample.reaches_eof && next_pair.is_none();
                finish_nul_detection(head, next_pair, pair_reaches_eof)
            }
            HeadDetection::NeedWindow(mut collector) => {
                let _ = collector.feed(rest);
                collector.finish(head, sample.reaches_eof)
            }
        }
    }

    fn path() -> &'static Path {
        Path::new("sample.txt")
    }

    fn encoding(name: &str) -> FileEncoding {
        FileEncoding::from_str(name).unwrap()
    }

    fn utf16_le(text: &str) -> Vec<u8> {
        encode_bytes(encoding("utf-16le"), text)
    }

    fn utf32_le(text: &str) -> Vec<u8> {
        encode_bytes(encoding("utf-32le"), text)
    }

    #[track_caller]
    fn detect(prefix: &[u8]) -> Result<FileEncoding, EncodingError> {
        detect_sample(DetectionSample::whole_file(prefix), None)
            .map_err(|rejection| rejection.into_encoding_error(path()))
    }

    #[track_caller]
    fn assert_known_binary(prefix: &[u8], kind: BinaryKind, display: &str) {
        let error = detect(prefix).unwrap_err();
        assert!(
            matches!(
                &error,
                EncodingError::KnownBinary { path, kind: found }
                    if path == Path::new("sample.txt") && *found == kind
            ),
            "{error:?}"
        );
        assert_eq!(error.to_string(), display);
    }

    #[test]
    fn ascii_detects_as_utf8() {
        let encoding = detect(b"hello\n").unwrap();
        assert!(encoding.is_utf8());
        assert_eq!(encoding.name(), "UTF-8");
    }

    #[test]
    fn utf8_bom_decodes_without_the_mark() {
        let prefix = b"\xef\xbb\xbfhello";
        let encoding = detect(prefix).unwrap();
        assert!(encoding.is_utf8());
        assert_eq!(encoding.name(), "UTF-8");
        assert_eq!(encoding.bom_len(prefix), 3);
        assert_eq!(encoding.decode(prefix), "hello");
    }

    #[test]
    fn utf16_le_bom_decodes_without_the_mark() {
        let mut prefix = vec![0xff, 0xfe];
        prefix.extend(utf16_le("hi"));
        let encoding = detect(&prefix).unwrap();
        assert_eq!(encoding.name(), "UTF-16LE");
        assert_eq!(encoding.bom_len(&prefix), 2);
        assert_eq!(encoding.decode(&prefix), "hi");
    }

    #[test]
    fn utf32_le_bom_decodes_one_character() {
        let mut prefix = vec![0xff, 0xfe, 0x00, 0x00];
        prefix.extend(utf32_le("A"));
        let encoding = detect(&prefix).unwrap();
        assert_eq!(encoding.name(), "UTF-32LE");
        assert_eq!(encoding.decode(&prefix), "A");
    }

    #[test]
    fn utf16_le_without_bom_detects_from_zero_high_bytes() {
        let prefix = utf16_le("hello");
        let encoding = detect(&prefix).unwrap();
        assert_eq!(encoding.name(), "UTF-16LE");
        assert_eq!(encoding.decode(&prefix), "hello");
    }

    #[test]
    fn utf32_le_without_bom_detects_from_zero_bytes() {
        let prefix = utf32_le("hi");
        let encoding = detect(&prefix).unwrap();
        assert_eq!(encoding.name(), "UTF-32LE");
        assert_eq!(encoding.decode(&prefix), "hi");
    }

    #[test]
    fn valid_utf8_is_not_a_legacy_guess() {
        let encoding = detect("café résumé".as_bytes()).unwrap();
        assert!(encoding.is_utf8());
        assert_eq!(encoding.name(), "UTF-8");
    }

    #[test]
    fn short_latin1_file_at_eof_is_not_taken_for_truncated_utf8() {
        let detected = detect(b"caf\xe9").unwrap();
        assert!(!detected.is_utf8(), "{}", detected.name());
        // The exact same bytes truncated mid-character before EOF still count as UTF-8.
        let truncated = detect_sample(DetectionSample::truncated(b"caf\xe9"), None).unwrap();
        assert!(truncated.is_utf8(), "{}", truncated.name());
    }

    #[test]
    fn lone_high_surrogate_at_eof_is_not_utf16() {
        let mut bytes = utf16_le("hell");
        bytes.extend_from_slice(&0xd800_u16.to_le_bytes());
        assert_eq!(
            detect_sample(DetectionSample::whole_file(&bytes), None),
            Err(BinaryRejection::ControlChar)
        );
    }

    #[test]
    fn split_surrogate_pair_at_the_head_boundary_decides_from_the_next_pair() {
        let mut valid = utf16_le(&"a".repeat(FileEncoding::HEAD_LEN / 2 - 1));
        valid.extend_from_slice(&0xd83d_u16.to_le_bytes());
        assert_eq!(valid.len(), FileEncoding::HEAD_LEN);
        assert!(matches!(
            FileEncoding::begin_detection(DetectionSample::truncated(&valid), None).unwrap(),
            HeadDetection::NeedNulPair
        ));
        valid.extend_from_slice(&0xde00_u16.to_le_bytes());
        assert_eq!(detect(&valid).unwrap(), encoding("utf-16le"));

        let mut broken = valid[..FileEncoding::HEAD_LEN].to_vec();
        broken.extend_from_slice(&0x0061_u16.to_le_bytes());
        assert_eq!(
            detect_sample(DetectionSample::whole_file(&broken), None),
            Err(BinaryRejection::ControlChar)
        );

        let mut one_byte_left = valid[..FileEncoding::HEAD_LEN].to_vec();
        one_byte_left.push(0x00);
        assert_eq!(
            detect_sample(DetectionSample::whole_file(&one_byte_left), None),
            Err(BinaryRejection::ControlChar)
        );
    }

    #[test]
    fn odd_length_short_file_at_eof_is_not_utf16() {
        let mut bytes = utf16_le("hell");
        bytes.push(0x00);
        assert_eq!(
            detect_sample(DetectionSample::whole_file(&bytes), None),
            Err(BinaryRejection::ControlChar)
        );
    }

    #[test]
    fn gbk_bytes_do_not_detect_as_utf8() {
        let (bytes, _, unmappable) = encoding_rs::GBK.encode("中文测试");
        assert!(!unmappable);
        assert!(std::str::from_utf8(&bytes).is_err());
        let encoding = detect(&bytes).unwrap();
        assert!(!encoding.is_utf8());
        let name = encoding.name();
        assert!(
            name == "GBK" || name == "gb18030",
            "detected name is {name}"
        );
    }

    #[test]
    fn specified_encoding_overrides_bom_and_heuristics_but_not_known_magic() {
        let bytes = b"\xef\xbb\xbfhello";
        let specified = encoding("gbk");
        let detected = detect_sample(DetectionSample::whole_file(bytes), Some(specified)).unwrap();
        assert_eq!(detected, specified);
        let own = detect(bytes).unwrap();
        assert!(own.is_utf8());
        assert_ne!(detected, own);

        // Explicit UTF-8 overrides BOM-less UTF-16LE heuristics (and rejects NUL as binary),
        // while explicit UTF-16LE accepts it.
        let wide = utf16_le("hello");
        assert_eq!(
            detect_sample(
                DetectionSample::whole_file(&wide),
                Some(encoding("utf-16le"))
            ),
            Ok(encoding("utf-16le"))
        );
        assert_eq!(
            detect_sample(
                DetectionSample::whole_file(&wide),
                Some(FileEncoding::utf8())
            ),
            Err(BinaryRejection::ControlChar)
        );

        // A known binary signature takes precedence over the requested encoding.
        assert_eq!(
            detect_sample(DetectionSample::whole_file(b"%PDF-1.4"), Some(specified)),
            Err(BinaryRejection::Known(BinaryKind::Pdf))
        );
        assert_eq!(
            detect_sample(
                DetectionSample::whole_file(b"MZ notes\n"),
                Some(FileEncoding::utf8())
            ),
            Err(BinaryRejection::Known(BinaryKind::WindowsProgram))
        );
    }

    #[test]
    fn pdf_prefix_is_known_binary() {
        assert_known_binary(
            b"%PDF-1.4",
            BinaryKind::Pdf,
            "file 'sample.txt' is binary (PDF); convert it to text first",
        );
    }

    #[test]
    fn zip_prefix_is_known_binary() {
        assert_known_binary(
            b"PK\x03\x04",
            BinaryKind::Zip,
            "file 'sample.txt' is binary (zip); convert it to text first",
        );
    }

    #[test]
    fn windows_program_prefix_is_known_binary() {
        assert_known_binary(
            b"MZ",
            BinaryKind::WindowsProgram,
            "file 'sample.txt' is binary (Windows program); convert it to text first",
        );
    }

    #[test]
    fn utf8_control_byte_is_binary() {
        let error = detect(b"hello\x01").unwrap_err();
        assert!(matches!(
            &error,
            EncodingError::Binary { path } if path == Path::new("sample.txt")
        ));
        assert_eq!(error.to_string(), "file 'sample.txt' is binary");
    }

    #[test]
    fn text_controls_are_not_binary() {
        for byte in *b"\t\n\r\x0c\x08\x07\x1b" {
            let encoding = detect(&[byte]).unwrap_or_else(|error| panic!("{byte:#04x}: {error}"));
            assert!(encoding.is_utf8(), "{byte:#04x}");
        }
    }

    #[test]
    fn nul_past_the_first_8192_bytes_is_utf8() {
        let mut prefix = vec![b'a'; 8192];
        prefix.push(0);
        let encoding = detect(&prefix).unwrap();
        assert!(encoding.is_utf8());
        assert_eq!(encoding.name(), "UTF-8");
    }

    #[test]
    fn binary_kind_recognizes_known_magic_prefixes() {
        assert_eq!(binary_kind_from_magic(b"%PDF-1.7"), Some(BinaryKind::Pdf));
        assert_eq!(
            binary_kind_from_magic(b"MZ"),
            Some(BinaryKind::WindowsProgram)
        );
        assert_eq!(binary_kind_from_magic(b"GIF87a"), Some(BinaryKind::Gif));
        assert_eq!(binary_kind_from_magic(b"GIF89a"), Some(BinaryKind::Gif));
        assert_eq!(binary_kind_from_magic(b"hello"), None);
    }

    #[test]
    fn nul_inside_the_first_8192_bytes_is_binary() {
        let mut prefix = vec![b'a'; 8191];
        prefix.push(0);
        let error = detect(&prefix).unwrap_err();
        assert!(matches!(
            &error,
            EncodingError::Binary { path } if path == Path::new("sample.txt")
        ));
        assert_eq!(error.to_string(), "file 'sample.txt' is binary");
    }

    #[test]
    fn head_with_enough_non_ascii_and_newline_settles_without_reading_more() {
        let text = "€—\n".repeat(2000);
        let head = &text.as_bytes()[..FileEncoding::HEAD_LEN];
        match FileEncoding::begin_detection(DetectionSample::truncated(head), None).unwrap() {
            HeadDetection::Ready(detected) => assert!(detected.is_utf8()),
            other => panic!("expected Ready from head alone, got {other:?}"),
        }
    }

    #[test]
    fn wide_text_is_judged_by_the_sample_alone() {
        let mut prefix = utf16_le(&"ab\n".repeat(1365));
        prefix.extend(utf16_le("a"));
        assert_eq!(prefix.len(), FileEncoding::HEAD_LEN);
        match FileEncoding::begin_detection(DetectionSample::truncated(&prefix), None).unwrap() {
            HeadDetection::Ready(detected) => assert_eq!(detected, encoding("utf-16le")),
            other => panic!("expected Ready(UTF-16LE), got {other:?}"),
        }
        prefix.extend_from_slice(&0xdc00_u16.to_le_bytes());
        assert_eq!(detect(&prefix).unwrap(), encoding("utf-16le"));
    }
}
