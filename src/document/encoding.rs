// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The encoding of a file: the encoding names it is given by, detecting it from the start of
//! the file, telling a binary file from text, and decoding and encoding text in it.
//!
//! `encoding_rs` decodes and encodes the encodings of the WHATWG Encoding Standard. This file
//! decodes UTF-32 and encodes UTF-16 and UTF-32 itself, re-exports [`EncodingError`] and
//! [`BinaryKind`], houses [`LineTerminator`] and pure `encoding_rs` helpers; `iso_2022_jp` runs
//! the unified
//! ISO-2022-JP state machine (including halfwidth katakana and seam stitching), and `detect`
//! guesses non-UTF-8 encodings and rejects binary files. No type of `encoding_rs`, `simdutf8`,
//! or `chardetng` leaves this module.

mod detect;
mod iso_2022_jp;

pub use detect::{BinaryRejection, DetectionSample, HeadDetection, WindowCollector};
pub use iso_2022_jp::{Iso2022JpState, Iso2022JpStitcher};

use std::collections::HashSet;
use std::str::FromStr;
use std::{fmt, iter};

use encoding_rs::{
    BIG5, CoderResult, Decoder, EUC_JP, EUC_KR, EncoderResult, Encoding, ISO_2022_JP, SHIFT_JIS,
    UTF_8, UTF_16BE, UTF_16LE,
};

pub use crate::error::{BinaryKind, EncodingError};

/// How a line ends in the file: a line feed or a carriage return and a line feed. Not the line
/// ending of a whole file, which may be both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineTerminator {
    /// `\n`.
    Lf,
    /// `\r\n`.
    Crlf,
}

impl LineTerminator {
    /// The characters of the terminator.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
        }
    }

    /// The terminator of the line starting at `start` with its line feed at `lf` in `bytes`.
    #[must_use]
    #[inline]
    pub fn from_lf(bytes: &[u8], start: usize, lf: usize) -> Self {
        if lf > start && bytes.get(lf - 1) == Some(&b'\r') {
            Self::Crlf
        } else {
            Self::Lf
        }
    }

    /// Where the content ends, given the position just past the terminator.
    #[must_use]
    #[inline]
    pub fn content_end(self, line_end: usize) -> usize {
        line_end.saturating_sub(self.as_str().len())
    }

    /// How `with_ending`, the text of a line through its `\n` when it has one, ends: [`Self::Crlf`]
    /// when a `\r` comes before the `\n`, [`Self::Lf`] otherwise; `None` without a `\n`, for
    /// a last line that has no newline.
    #[must_use]
    pub fn trailing(with_ending: &str) -> Option<Self> {
        let lf = with_ending.strip_suffix('\n')?.len();
        Some(Self::from_lf(with_ending.as_bytes(), 0, lf))
    }

    /// The content of `with_ending` when its `terminator` is already known.
    #[must_use]
    pub fn strip_known(with_ending: &str, terminator: Option<Self>) -> &str {
        terminator
            .and_then(|ending| with_ending.strip_suffix(ending.as_str()))
            .unwrap_or(with_ending)
    }

    /// `with_ending`, the text of a line through its `\n` when it has one, without its terminator:
    /// the `\n`, then a `\r` before it, taken off.
    #[must_use]
    pub fn strip(with_ending: &str) -> &str {
        Self::strip_known(with_ending, Self::trailing(with_ending))
    }
}

/// Room for the bytes of any one character in any encoding, an escape sequence included, so
/// that every encoding step makes progress.
const ENCODED_CHAR_MAX_LEN: usize = 8;

/// Stack scratch size for batching `whatwg_len`.
const ENCODED_LEN_SCRATCH: usize = 256;

/// Stack scratch size for streaming binary control-character checks without heap allocation.
const BINARY_CHECK_SCRATCH: usize = 512;

/// Decodes `bytes` with `decoder` onto the end of `text`, `last` when no bytes follow. Room is
/// made first for the most text the decoder can make of them, so that `text` grows at most
/// once; a round that still runs out makes room for as many bytes as are left.
fn decode_with(decoder: &mut Decoder, mut bytes: &[u8], text: &mut String, last: bool) {
    let modest = bytes.len().saturating_add(bytes.len() / 4);
    if let Some(most) = decoder.max_utf8_buffer_length(bytes.len()) {
        text.reserve(modest.min(most));
    } else {
        text.reserve(modest);
    }
    loop {
        text.reserve(bytes.len().max(ENCODED_CHAR_MAX_LEN));
        let (result, read, _) = decoder.decode_to_string(bytes, text, last);
        bytes = bytes.get(read..).unwrap_or_default();
        match result {
            CoderResult::InputEmpty => return,
            CoderResult::OutputFull => {}
        }
    }
}

/// Decodes `bytes` with `decoder` into a stack buffer and returns whether any decoded
/// character satisfies `predicate`, without heap allocation.
#[must_use]
fn decoded_contains(decoder: &mut Decoder, mut bytes: &[u8], predicate: fn(char) -> bool) -> bool {
    let mut scratch = [0_u8; BINARY_CHECK_SCRATCH];
    let Ok(output) = std::str::from_utf8_mut(&mut scratch) else {
        return false;
    };
    loop {
        let (result, read, written, _) = decoder.decode_to_str(bytes, output, true);
        if output
            .get(..written)
            .unwrap_or_default()
            .chars()
            .any(predicate)
        {
            return true;
        }
        bytes = bytes.get(read..).unwrap_or_default();
        match result {
            CoderResult::InputEmpty => return false,
            CoderResult::OutputFull => {}
        }
    }
}

/// The number of bytes `text` takes in `encoding`, an encoding without escape sequences that
/// `encoding_rs` writes, batched into a stack buffer; a character it cannot write takes none.
#[must_use]
fn whatwg_len(encoding: &'static Encoding, text: &str) -> usize {
    let mut encoder = encoding.new_encoder();
    let mut output = [0_u8; ENCODED_LEN_SCRATCH];
    let mut rest = text;
    let mut total = 0;
    loop {
        let (result, read, written) =
            encoder.encode_from_utf8_without_replacement(rest, &mut output, false);
        total += written;
        rest = rest.get(read..).unwrap_or_default();
        match result {
            EncoderResult::InputEmpty => return total,
            EncoderResult::OutputFull | EncoderResult::Unmappable(_) => {}
        }
    }
}

/// Appends `text` in `encoding` to `bytes` through `encoding_rs`, from the initial state and
/// without switching back to it at the end. Returns the characters it cannot write, in order,
/// repeats included.
#[must_use]
fn encode_whatwg(encoding: &'static Encoding, text: &str, bytes: &mut Vec<u8>) -> Vec<char> {
    let mut unmappable = Vec::new();
    let mut encoder = encoding.new_encoder();
    let mut rest = text;
    loop {
        let worst_case = encoder
            .max_buffer_length_from_utf8_without_replacement(rest.len())
            .unwrap_or(rest.len());
        bytes.reserve(worst_case.max(ENCODED_CHAR_MAX_LEN));
        let (result, read) =
            encoder.encode_from_utf8_to_vec_without_replacement(rest, bytes, false);
        let (consumed, tail) = rest.split_at_checked(read).unwrap_or((rest, ""));
        rest = tail;
        match result {
            EncoderResult::InputEmpty => return unmappable,
            EncoderResult::OutputFull => {}
            // ISO-2022-JP reports ESC, SO and SI as U+FFFD; the consumed text has the
            // character itself.
            EncoderResult::Unmappable(_) => unmappable.extend(consumed.chars().next_back()),
        }
    }
}

/// The UTF-8 byte order mark.
const UTF8_BOM: &[u8] = b"\xef\xbb\xbf";

/// The UTF-16 little-endian byte order mark.
const UTF16LE_BOM: &[u8] = b"\xff\xfe";

/// The UTF-16 big-endian byte order mark.
const UTF16BE_BOM: &[u8] = b"\xfe\xff";

/// The UTF-32 little-endian byte order mark.
const UTF32LE_BOM: &[u8] = b"\xff\xfe\0\0";

/// The UTF-32 big-endian byte order mark.
const UTF32BE_BOM: &[u8] = b"\0\0\xfe\xff";

/// `EncodingError::UnexpectedNul` writes `8192` in its message template without introducing a
/// reverse dependency from `error` to `encoding`; keep both in lockstep at compile time.
const _: () = assert!(FileEncoding::HEAD_LEN == 8192);

/// How much of a byte slice is valid UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Utf8Prefix<'a> {
    /// The whole slice, borrowed as text.
    Valid(&'a str),
    /// The byte index of the first sequence that does not decode.
    InvalidAt(usize),
}

/// The encoding a file is read and written in: an encoding of the WHATWG Encoding Standard,
/// or UTF-32 little- or big-endian.
///
/// Decoding turns bytes that do not decode into U+FFFD, and leaves a leading byte order mark
/// out of the text. Encoding writes code units, not UTF-8, and no byte order mark: the mark
/// belongs to the start of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileEncoding {
    codec: Codec,
}

impl FileEncoding {
    /// The bytes at the start of a file that the binary check decodes and whose NUL bytes
    /// tell UTF-16 and UTF-32 without a byte order mark: 8 KB.
    pub const HEAD_LEN: usize = 8192;

    /// The most bytes sampled from the first non-ASCII byte onwards.
    pub const DETECTION_WINDOW_LEN: usize = 1024 * 1024;

    /// The encodings that have a byte order mark, in detection order (UTF-32 LE before UTF-16
    /// LE, whose mark starts with the same two bytes).
    const BOM_ENCODINGS: [Self; 5] = [
        Self {
            codec: Codec::Whatwg(UTF_8),
        },
        Self {
            codec: Codec::Utf32Le,
        },
        Self {
            codec: Codec::Utf32Be,
        },
        Self {
            codec: Codec::Utf16Le,
        },
        Self {
            codec: Codec::Utf16Be,
        },
    ];

    /// UTF-8.
    #[must_use]
    pub fn utf8() -> Self {
        Self::from_whatwg(UTF_8)
    }

    /// UTF-16 little-endian.
    #[must_use]
    fn utf16_le() -> Self {
        Self {
            codec: Codec::Utf16Le,
        }
    }

    /// UTF-16 big-endian.
    #[must_use]
    fn utf16_be() -> Self {
        Self {
            codec: Codec::Utf16Be,
        }
    }

    /// UTF-32 little-endian.
    #[must_use]
    fn utf32_le() -> Self {
        Self {
            codec: Codec::Utf32Le,
        }
    }

    /// UTF-32 big-endian.
    #[must_use]
    fn utf32_be() -> Self {
        Self {
            codec: Codec::Utf32Be,
        }
    }

    /// The name `encoding=` writes. It is the WHATWG name that `encoding_rs` gives, such as
    /// `UTF-8`, `GBK`, `Shift_JIS`, `ISO-2022-JP`, `windows-1252` or `UTF-16LE`, and
    /// `UTF-32LE` or `UTF-32BE` for UTF-32.
    #[must_use]
    pub fn name(self) -> &'static str {
        if let Some(encoding) = self.codec.whatwg_encoding() {
            return encoding.name();
        }
        match self.codec {
            Codec::Utf32Le => "UTF-32LE",
            Codec::Utf32Be => "UTF-32BE",
            Codec::Whatwg(_) | Codec::Utf16Le | Codec::Utf16Be => unreachable!(),
        }
    }

    /// Whether this is UTF-8.
    #[must_use]
    pub fn is_utf8(self) -> bool {
        matches!(self.codec, Codec::Whatwg(encoding) if encoding == UTF_8)
    }

    /// Whether this encoding switches character sets with escape sequences, so that a line
    /// decodes right only from the state the lines before it leave: ISO-2022-JP.
    #[must_use]
    pub fn is_stateful(self) -> bool {
        matches!(self.codec, Codec::Whatwg(encoding) if encoding == ISO_2022_JP)
    }

    /// Whether a line, `bytes` decoded to `text`, may have failed to decode. For UTF-8 the
    /// original `bytes` are checked, so a literal U+FFFD is not taken for an error and the
    /// answer is exact. For other encodings `text` is searched for U+FFFD, which cannot tell
    /// one the file holds from one the decoder put in place of bytes it could not decode.
    #[must_use]
    pub fn may_have_decoding_errors(self, bytes: &[u8], text: &str) -> bool {
        if self.is_utf8() {
            Self::validate_utf8(bytes).is_none()
        } else {
            text.contains(char::REPLACEMENT_CHARACTER)
        }
    }

    /// The code unit of the newline U+000A as this encoding writes it: 0x0A in UTF-8 and the
    /// other encodings that keep ASCII, ISO-2022-JP among them, and the code unit of U+000A
    /// in the byte order of UTF-16 and UTF-32.
    #[must_use]
    pub fn newline_unit(self) -> &'static [u8] {
        match self.codec {
            Codec::Whatwg(_) => b"\n",
            Codec::Utf16Le => b"\n\0",
            Codec::Utf16Be => b"\0\n",
            Codec::Utf32Le => b"\n\0\0\0",
            Codec::Utf32Be => b"\0\0\0\n",
        }
    }

    /// The most bytes of a file in this encoding that decode to one character: 1 in a
    /// single-byte encoding; 2 in `Shift_JIS`, Big5 and EUC-KR; 3 in EUC-JP; 4 in UTF-8,
    /// UTF-16, UTF-32, GBK and gb18030; 5 in ISO-2022-JP, an escape sequence before a two-byte
    /// character. Redundant escape sequences do not lift that bound: one right after another,
    /// with no character between them, decodes to a U+FFFD of its own.
    #[must_use]
    pub fn max_char_len(self) -> usize {
        match self.codec {
            Codec::Whatwg(encoding) if encoding.is_single_byte() => 1,
            Codec::Whatwg(encoding) if encoding == ISO_2022_JP => Iso2022JpState::CHAR_MAX_LEN,
            Codec::Whatwg(encoding) if encoding == EUC_JP => 3,
            Codec::Whatwg(encoding)
                if encoding == SHIFT_JIS || encoding == BIG5 || encoding == EUC_KR =>
            {
                2
            }
            Codec::Whatwg(_)
            | Codec::Utf16Le
            | Codec::Utf16Be
            | Codec::Utf32Le
            | Codec::Utf32Be => 4,
        }
    }

    /// The length of this encoding's byte order mark if `prefix` starts with it, and 0
    /// otherwise: 3 for UTF-8, 2 for UTF-16, 4 for UTF-32. Other encodings have none.
    #[must_use]
    pub fn bom_len(self, prefix: &[u8]) -> usize {
        self.bom()
            .filter(|bom| prefix.starts_with(bom))
            .map_or(0, <[u8]>::len)
    }

    /// `bytes` as UTF-8 when they are valid, checked once with `simdutf8`.
    #[must_use]
    pub fn validate_utf8(bytes: &[u8]) -> Option<&str> {
        simdutf8::basic::from_utf8(bytes).ok()
    }

    /// How much of `bytes` is valid UTF-8, checked with `simdutf8`.
    #[must_use]
    pub fn check_utf8_prefix(bytes: &[u8]) -> Utf8Prefix<'_> {
        match simdutf8::compat::from_utf8(bytes) {
            Ok(text) => Utf8Prefix::Valid(text),
            Err(error) => Utf8Prefix::InvalidAt(error.valid_up_to()),
        }
    }

    /// Inspects `head`, the first up to [`FileEncoding::HEAD_LEN`] bytes of a file (with an
    /// explicit flag recording whether `head` reaches EOF), and either settles its encoding
    /// and binary check immediately or returns what additional bytes are needed.
    ///
    /// # Errors
    ///
    /// Returns [`BinaryRejection::Known`] for a known magic number and
    /// [`BinaryRejection::ControlChar`] for a binary control character in the decoded `head`.
    pub fn begin_detection(
        head: DetectionSample<'_>,
        specified: Option<Self>,
    ) -> Result<HeadDetection, BinaryRejection> {
        detect::begin_detection(head, specified)
    }

    /// Finishes detection after [`HeadDetection::NeedNulPair`], given the 2 bytes immediately
    /// following `head` (if present). `reaches_eof` is `true` iff no 2-byte pair exists past
    /// `head` in the file.
    ///
    /// # Errors
    ///
    /// Returns [`BinaryRejection::ControlChar`] if `head` decoded in the settled encoding
    /// contains a binary control character.
    pub fn finish_nul_detection(
        head: &[u8],
        next_pair: Option<[u8; 2]>,
        reaches_eof: bool,
    ) -> Result<Self, BinaryRejection> {
        detect::finish_nul_detection(head, next_pair, reaches_eof)
    }

    /// Decodes `bytes`, each sequence that does not decode as U+FFFD. A byte order mark of
    /// this encoding at the start of `bytes` is not part of the text.
    #[must_use]
    pub fn decode(self, bytes: &[u8]) -> String {
        let mut text = String::new();
        self.decode_into(bytes, &mut text);
        text
    }

    /// Decodes `bytes` into one string for a stateless encoding, sized from `decoded_len_hint`
    /// so unchanged reads allocate once without worst-case over-allocation. A leading byte
    /// order mark in `bytes` becomes U+FEFF, as in a chunk's decode buffer. Returns `None` for
    /// a stateful encoding, which is decoded line by line.
    #[must_use]
    pub fn try_decode_stateless_keeping_bom(
        self,
        bytes: &[u8],
        decoded_len_hint: usize,
    ) -> Option<String> {
        if self.is_stateful() {
            return None;
        }
        let (marks, rest) = self.leading_boms(bytes);
        let feff_len = marks.saturating_mul('\u{feff}'.len_utf8());
        if rest.is_empty() {
            let mut text = String::new();
            text.reserve_exact(feff_len);
            text.extend(iter::repeat_n('\u{feff}', marks));
            return Some(text);
        }
        if let Some(encoding) = self.codec.whatwg_encoding() {
            return Some(Self::decode_keeping_bom_with(
                &mut encoding.new_decoder_without_bom_handling(),
                rest,
                marks,
                feff_len,
                decoded_len_hint,
            ));
        }
        let to_u32 = match self.codec {
            Codec::Utf32Le => u32::from_le_bytes,
            Codec::Utf32Be => u32::from_be_bytes,
            Codec::Whatwg(_) | Codec::Utf16Le | Codec::Utf16Be => unreachable!(),
        };
        Some(Self::decode_keeping_bom_utf32(
            rest,
            to_u32,
            marks,
            feff_len,
            decoded_len_hint,
        ))
    }

    /// Appends to `text` the decoded `bytes`, keeping any leading byte order mark as U+FEFF
    /// instead of stripping it as `decode_into` does.
    pub fn decode_keeping_bom_into(self, bytes: &[u8], text: &mut String) {
        let (marks, rest) = self.leading_boms(bytes);
        text.extend(iter::repeat_n('\u{feff}', marks));
        self.decode_into(rest, text);
    }

    /// The state decoding is in at the end of `bytes`, given the state it was in at their
    /// start. In ISO-2022-JP it is the character set of their last escape sequence, ASCII
    /// being the initial one, or the state at their start if they have none; every other
    /// encoding has only its initial state.
    #[must_use]
    pub fn end_state(self, bytes: &[u8], start: DecodingState) -> DecodingState {
        if !self.is_stateful() {
            return DecodingState::INITIAL;
        }
        Iso2022JpState::last_escape_state(bytes).map_or(start, DecodingState::from_iso_2022_jp)
    }

    /// The number of bytes `text` takes encoded as [`FileEncoding::encode_into`] encodes it,
    /// from the initial state; a character this encoding cannot write takes none.
    #[must_use]
    pub fn encoded_len(self, text: &str) -> usize {
        match self.codec {
            Codec::Whatwg(encoding) if encoding == UTF_8 => text.len(),
            Codec::Whatwg(encoding) if encoding == ISO_2022_JP => {
                Iso2022JpState::Ascii.encoded_len(text)
            }
            Codec::Whatwg(encoding) => whatwg_len(encoding, text),
            Codec::Utf16Le | Codec::Utf16Be => text.encode_utf16().count() * 2,
            Codec::Utf32Le | Codec::Utf32Be => text.chars().count() * 4,
        }
    }

    /// Appends `text` to `bytes` encoded without a byte order mark, and gives the characters it
    /// cannot write, in order, repeats included, instead of failing: UTF-16 and UTF-32 as code
    /// units of their byte order. A stateful encoding starts in its initial state and does not
    /// switch back to it at the end; unmappable characters emit zero bytes and leave the state
    /// unchanged.
    ///
    /// In ISO-2022-JP each halfwidth katakana (U+FF61 to U+FF9F) switches to `ESC ( I` and
    /// writes one byte (code point minus 0xFF61 plus 0x21); `encoding_rs` would write them as
    /// fullwidth katakana instead.
    #[must_use]
    pub fn encode_into(self, text: &str, bytes: &mut Vec<u8>) -> Vec<char> {
        match self.codec {
            Codec::Whatwg(encoding) if encoding == UTF_8 => {
                bytes.extend_from_slice(text.as_bytes());
                Vec::new()
            }
            Codec::Whatwg(encoding) if encoding == ISO_2022_JP => {
                Iso2022JpState::encode_into(text, bytes)
            }
            Codec::Whatwg(encoding) => encode_whatwg(encoding, text, bytes),
            Codec::Utf16Le => {
                bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
                Vec::new()
            }
            Codec::Utf16Be => {
                bytes.extend(text.encode_utf16().flat_map(u16::to_be_bytes));
                Vec::new()
            }
            Codec::Utf32Le => {
                bytes.extend(text.chars().flat_map(|c| u32::from(c).to_le_bytes()));
                Vec::new()
            }
            Codec::Utf32Be => {
                bytes.extend(text.chars().flat_map(|c| u32::from(c).to_be_bytes()));
                Vec::new()
            }
        }
    }

    /// The characters of `text` that do not come back from writing them in this encoding and
    /// reading them again: those it cannot write, and those it writes as bytes that read back
    /// as another character, such as U+00A5 written as 0x5C in `Shift_JIS`; each once, in the
    /// order they first appear. UTF-8, UTF-16 and UTF-32 write any text, so the text is not
    /// encoded for them.
    #[must_use]
    pub fn non_roundtripping_chars(self, text: &str) -> Vec<char> {
        match self.codec {
            Codec::Whatwg(encoding) if encoding == UTF_8 => Vec::new(),
            Codec::Whatwg(_) => {
                let mut bytes = Vec::new();
                let unmappable = self.encode_into(text, &mut bytes);
                let mut decoded = String::new();
                self.decode_into(&bytes, &mut decoded);
                if unmappable.is_empty() && decoded == text {
                    return Vec::new();
                }
                let mut seen: HashSet<char> = HashSet::new();
                let mut bad = Vec::new();
                let mut char_buf = [0_u8; 4];
                for c in text.chars() {
                    if !seen.insert(c) {
                        continue;
                    }
                    let alone: &str = c.encode_utf8(&mut char_buf);
                    bytes.clear();
                    decoded.clear();
                    let ok = self.encode_into(alone, &mut bytes).is_empty() && {
                        self.decode_into(&bytes, &mut decoded);
                        decoded == alone
                    };
                    if !ok {
                        bad.push(c);
                    }
                }
                bad
            }
            Codec::Utf16Le | Codec::Utf16Be | Codec::Utf32Le | Codec::Utf32Be => Vec::new(),
        }
    }

    /// Wraps an encoding of `encoding_rs`, giving UTF-16 its own codec.
    fn from_whatwg(encoding: &'static Encoding) -> Self {
        let codec = if encoding == UTF_16LE {
            Codec::Utf16Le
        } else if encoding == UTF_16BE {
            Codec::Utf16Be
        } else {
            Codec::Whatwg(encoding)
        };
        Self { codec }
    }

    /// Whether `head`, decoded in this encoding without its leading BOM, contains a binary
    /// control character. Runs with zero heap allocation for every encoding.
    #[must_use]
    fn head_has_binary_control(self, head: &[u8]) -> bool {
        if self.is_utf8() {
            // In WHATWG UTF-8, multi-byte sequences and the UTF-8 BOM only use bytes >= 0x80,
            // invalid sequences decode to U+FFFD, and ASCII bytes 0x00..=0x7F are never
            // swallowed into an invalid sequence, so scanning raw bytes is exact.
            return head
                .iter()
                .any(|&byte| detect::is_binary_char(char::from(byte)));
        }
        let body = head.get(self.bom_len(head)..).unwrap_or_default();
        if let Some(encoding) = self.codec.whatwg_encoding() {
            return decoded_contains(
                &mut encoding.new_decoder_without_bom_handling(),
                body,
                detect::is_binary_char,
            );
        }
        let to_u32 = match self.codec {
            Codec::Utf32Le => u32::from_le_bytes,
            Codec::Utf32Be => u32::from_be_bytes,
            Codec::Whatwg(_) | Codec::Utf16Le | Codec::Utf16Be => unreachable!(),
        };
        let (units, _) = body.as_chunks::<4>();
        units
            .iter()
            .any(|&unit| char::from_u32(to_u32(unit)).is_some_and(detect::is_binary_char))
    }

    /// The byte order mark of this encoding, if it has one.
    fn bom(self) -> Option<&'static [u8]> {
        match self.codec {
            Codec::Whatwg(encoding) => (encoding == UTF_8).then_some(UTF8_BOM),
            Codec::Utf16Le => Some(UTF16LE_BOM),
            Codec::Utf16Be => Some(UTF16BE_BOM),
            Codec::Utf32Le => Some(UTF32LE_BOM),
            Codec::Utf32Be => Some(UTF32BE_BOM),
        }
    }

    /// How many byte order marks `bytes` start with, and the bytes after them.
    fn leading_boms(self, bytes: &[u8]) -> (usize, &[u8]) {
        let mut rest = bytes;
        let mut marks = 0;
        loop {
            let bom_len = self.bom_len(rest);
            if bom_len == 0 {
                break;
            }
            rest = rest.get(bom_len..).unwrap_or_default();
            marks += 1;
        }
        (marks, rest)
    }

    /// Appends `bytes` to `text` decoded as [`FileEncoding::decode`] decodes them, growing
    /// `text` only when it has no room left.
    fn decode_into(self, bytes: &[u8], text: &mut String) {
        let bytes = bytes.get(self.bom_len(bytes)..).unwrap_or_default();
        if let Some(encoding) = self.codec.whatwg_encoding() {
            decode_with(
                &mut encoding.new_decoder_without_bom_handling(),
                bytes,
                text,
                true,
            );
            return;
        }
        match self.codec {
            Codec::Utf32Le => Self::decode_utf32(bytes, u32::from_le_bytes, text),
            Codec::Utf32Be => Self::decode_utf32(bytes, u32::from_be_bytes, text),
            Codec::Whatwg(_) | Codec::Utf16Le | Codec::Utf16Be => unreachable!(),
        }
    }

    /// `rest` decoded after `marks` U+FEFF characters, sized to `decoded_len_hint` + 4 bytes
    /// of decoder headroom so unchanged reads allocate once without 3x worst-case bloat; if
    /// the output exceeds the hint (for instance after a same-length external rewrite),
    /// finishes decoding so the caller's hash check reports `ChecksumError::Changed`.
    fn decode_keeping_bom_with(
        decoder: &mut Decoder,
        rest: &[u8],
        marks: usize,
        feff_len: usize,
        decoded_len_hint: usize,
    ) -> String {
        let capacity = decoded_len_hint.max(feff_len).saturating_add(4);
        let mut text = String::with_capacity(capacity);
        text.extend(iter::repeat_n('\u{feff}', marks));
        let (result, read, _) = decoder.decode_to_string(rest, &mut text, true);
        if result == CoderResult::OutputFull {
            let remaining = rest.get(read..).unwrap_or_default();
            decode_with(decoder, remaining, &mut text, true);
        }
        text
    }

    /// UTF-32 `rest` decoded after `marks` U+FEFF characters, sized to `decoded_len_hint`
    /// without 4x over-allocation on ASCII UTF-32.
    fn decode_keeping_bom_utf32(
        rest: &[u8],
        to_u32: fn([u8; 4]) -> u32,
        marks: usize,
        feff_len: usize,
        decoded_len_hint: usize,
    ) -> String {
        let mut text = String::new();
        text.reserve_exact(decoded_len_hint.max(feff_len));
        text.extend(iter::repeat_n('\u{feff}', marks));
        Self::decode_utf32(rest, to_u32, &mut text);
        text
    }

    /// Appends to `text` the UTF-32 code units of `bytes` read by `to_u32`; a unit that is not
    /// a scalar value, and a cut-off unit at the end, is U+FFFD.
    fn decode_utf32(bytes: &[u8], to_u32: fn([u8; 4]) -> u32, text: &mut String) {
        let (units, rest) = bytes.as_chunks::<4>();
        let min_chars = units.len() + usize::from(!rest.is_empty());
        if text.capacity() - text.len() < min_chars {
            text.reserve(min_chars);
        }
        text.extend(
            units
                .iter()
                .map(|&unit| char::from_u32(to_u32(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)),
        );
        if !rest.is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

impl FromStr for FileEncoding {
    type Err = EncodingError;

    /// Takes an encoding name: a WHATWG label that `encoding_rs` knows, such as `utf-8`,
    /// `gbk`, `gb18030`, `big5`, `shift_jis`, `euc-jp`, `iso-2022-jp`, `euc-kr`,
    /// `windows-1252`, `utf-16le` or `utf-16be` and their aliases, or `utf-32le` or
    /// `utf-32be`. Case and surrounding ASCII whitespace do not matter. The labels of the
    /// replacement encoding, such as `iso-2022-kr`, are not taken: it decodes every file as a
    /// single U+FFFD.
    ///
    /// # Errors
    ///
    /// Returns [`EncodingError::Unknown`] with `name` as given for any other name.
    fn from_str(name: &str) -> Result<Self, EncodingError> {
        let label = name.trim_ascii();
        if label.eq_ignore_ascii_case("utf-32le") {
            return Ok(Self::utf32_le());
        }
        if label.eq_ignore_ascii_case("utf-32be") {
            return Ok(Self::utf32_be());
        }
        Encoding::for_label_no_replacement(label.as_bytes())
            .map(Self::from_whatwg)
            .ok_or_else(|| EncodingError::Unknown {
                name: name.to_owned(),
            })
    }
}

impl fmt::Display for FileEncoding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Who decodes and encodes a [`FileEncoding`], and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Codec {
    /// An encoding that `encoding_rs` decodes and encodes: any of the WHATWG Encoding Standard
    /// but UTF-16 and the replacement encoding.
    Whatwg(&'static Encoding),
    /// UTF-16 little-endian: `encoding_rs` decodes it, this file encodes it.
    Utf16Le,
    /// UTF-16 big-endian: `encoding_rs` decodes it, this file encodes it.
    Utf16Be,
    /// UTF-32 little-endian: this file decodes and encodes it.
    Utf32Le,
    /// UTF-32 big-endian: this file decodes and encodes it.
    Utf32Be,
}

impl Codec {
    /// The `encoding_rs` encoding used for decoding and naming, or `None` for UTF-32.
    fn whatwg_encoding(self) -> Option<&'static Encoding> {
        match self {
            Self::Whatwg(encoding) => Some(encoding),
            Self::Utf16Le => Some(UTF_16LE),
            Self::Utf16Be => Some(UTF_16BE),
            Self::Utf32Le | Self::Utf32Be => None,
        }
    }
}

/// Opaque decoding state carried across chunks of a stateful encoding (ISO-2022-JP). Every
/// non-stateful encoding stays in [`DecodingState::INITIAL`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecodingState(Iso2022JpState);

impl DecodingState {
    /// The initial decoding state of any encoding.
    pub const INITIAL: Self = Self(Iso2022JpState::Ascii);

    /// Wraps an ISO-2022-JP character set into a [`DecodingState`].
    #[must_use]
    const fn from_iso_2022_jp(state: Iso2022JpState) -> Self {
        Self(state)
    }

    /// Whether decoding is in the initial state.
    #[must_use]
    pub const fn is_initial(self) -> bool {
        matches!(self.0, Iso2022JpState::Ascii)
    }

    /// The ISO-2022-JP character set decoding is in: ASCII in the initial state.
    #[must_use]
    pub const fn iso_2022_jp(self) -> Iso2022JpState {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use crate::document::fixture::encode_bytes;

    use super::{DecodingState, EncodingError, FileEncoding, Iso2022JpState};

    fn encoding(name: &str) -> FileEncoding {
        FileEncoding::from_str(name).unwrap()
    }

    #[test]
    fn unknown_encoding_name_is_rejected() {
        let error = FileEncoding::from_str("nope").unwrap_err();
        assert!(matches!(
            &error,
            EncodingError::Unknown { name } if name == "nope"
        ));
        assert_eq!(error.to_string(), "unknown encoding 'nope'");
    }

    #[test]
    fn iso_2022_jp_encodes_halfwidth_katakana() {
        let encoding = encoding("iso-2022-jp");
        let encoded = encode_bytes(encoding, "\u{FF71}");
        let byte = u8::try_from(0x21_u32 + (0xFF71 - 0xFF61)).unwrap();
        assert!(
            encoded.starts_with(&[0x1b, 0x28, 0x49, byte]),
            "{encoded:?}"
        );
    }

    #[test]
    fn longest_character_follows_the_encoding() {
        let lengths = [
            ("windows-1252", 1),
            ("shift_jis", 2),
            ("euc-jp", 3),
            ("utf-8", 4),
            ("utf-16le", 4),
            ("utf-32be", 4),
            ("gbk", 4),
            ("iso-2022-jp", 5),
        ];
        for (name, len) in lengths {
            assert_eq!(encoding(name).max_char_len(), len, "{name}");
        }
    }

    /// Every sequence of up to six of these pieces, redundant and broken escape sequences among
    /// them: the bytes before the end of each line, and before the end of the last character,
    /// are at most five for each character they decode to.
    #[test]
    fn no_iso_2022_jp_bytes_take_more_than_the_longest_character() {
        let iso = encoding("iso-2022-jp");
        let pieces: [&[u8]; 9] = [
            b"\x1b(B", b"\x1b$B", b"\x1b(J", b"\x1b(I", b"\x1b", b"a", b"F|", b"1", b"\n",
        ];
        let mut sequences: Vec<Vec<u8>> = vec![Vec::new()];
        for _ in 0..6 {
            let longer: Vec<Vec<u8>> = sequences
                .iter()
                .flat_map(|sequence| {
                    pieces
                        .iter()
                        .map(move |piece| [sequence.as_slice(), piece].concat())
                })
                .collect();
            for bytes in &longer {
                let chars = iso.decode(bytes).chars().count();
                // What follows the last character belongs to the next one.
                let trailing = if pieces[..4].iter().any(|escape| bytes.ends_with(escape)) {
                    3
                } else {
                    0
                };
                assert!(
                    bytes.len() - trailing <= chars * iso.max_char_len(),
                    "{bytes:02x?} decodes to {chars} characters"
                );
            }
            sequences = longer;
        }
    }

    #[test]
    fn encoded_len_counts_what_encode_writes() {
        let texts = [
            "",
            "plain ascii\n",
            "中文テキスト ✅ mixed\n",
            "\u{FF71}\u{FF72}abc日本\u{FF73}",
            "\u{a5}a\\~\u{203e}日\u{1b}x",
            "日\u{FF71}",
            "\u{FF71}✅\u{FF72}",
            "\u{FF71}✅",
            "日✅本",
        ];
        let names = [
            "utf-8",
            "utf-16le",
            "utf-16be",
            "utf-32le",
            "utf-32be",
            "gbk",
            "gb18030",
            "big5",
            "shift_jis",
            "euc-jp",
            "euc-kr",
            "windows-1252",
            "iso-2022-jp",
        ];
        for name in names {
            let encoding = encoding(name);
            for text in texts {
                let mut bytes = Vec::new();
                let _ = encoding.encode_into(text, &mut bytes);
                assert_eq!(encoding.encoded_len(text), bytes.len(), "{name} {text:?}");
            }
        }
        let states = [
            Iso2022JpState::Ascii,
            Iso2022JpState::Roman,
            Iso2022JpState::JisX0208,
            Iso2022JpState::Katakana,
        ];
        for state in states {
            for text in texts {
                let mut bytes = Vec::new();
                let _ = state.encoder().encode_into(text, &mut bytes);
                assert_eq!(state.encoded_len(text), bytes.len(), "{state:?} {text:?}");
            }
        }
    }

    #[test]
    fn all_encodings_encoded_len_and_split_segments_match_encode_into() {
        let all_encodings = [
            "utf-8",
            "utf-16le",
            "utf-16be",
            "utf-32le",
            "utf-32be",
            "ibm866",
            "iso-8859-2",
            "iso-8859-3",
            "iso-8859-4",
            "iso-8859-5",
            "iso-8859-6",
            "iso-8859-7",
            "iso-8859-8",
            "iso-8859-8-i",
            "iso-8859-10",
            "iso-8859-13",
            "iso-8859-14",
            "iso-8859-15",
            "iso-8859-16",
            "koi8-r",
            "koi8-u",
            "macintosh",
            "windows-874",
            "windows-1250",
            "windows-1251",
            "windows-1252",
            "windows-1253",
            "windows-1254",
            "windows-1255",
            "windows-1256",
            "windows-1257",
            "windows-1258",
            "x-mac-cyrillic",
            "gbk",
            "gb18030",
            "big5",
            "euc-jp",
            "iso-2022-jp",
            "shift_jis",
            "euc-kr",
            "x-user-defined",
        ];
        let samples = [
            "",
            "ascii 123\n",
            "café\n",
            "中文日本語\n",
            "\u{FF71}abc✅\u{FF72}",
        ];
        for name in all_encodings {
            let enc = encoding(name);
            for sample in samples {
                let mut whole_bytes = Vec::new();
                let _ = enc.encode_into(sample, &mut whole_bytes);
                let whole_len = enc.encoded_len(sample);
                assert_eq!(whole_len, whole_bytes.len(), "{name} {sample:?}");

                if !enc.is_stateful() {
                    for (split, _) in sample.char_indices() {
                        let (left, right) = sample.split_at(split);
                        let mut split_bytes = Vec::new();
                        let _ = enc.encode_into(left, &mut split_bytes);
                        let _ = enc.encode_into(right, &mut split_bytes);
                        assert_eq!(split_bytes, whole_bytes, "{name} {sample:?} @{split}");
                        assert_eq!(
                            enc.encoded_len(left) + enc.encoded_len(right),
                            whole_len,
                            "{name} {sample:?} @{split}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn newline_unit_is_a_line_feed_encoded() {
        for name in [
            "utf-8",
            "utf-16le",
            "utf-16be",
            "utf-32le",
            "utf-32be",
            "gbk",
            "shift_jis",
            "iso-2022-jp",
            "windows-1252",
        ] {
            let encoding = encoding(name);
            assert_eq!(
                encoding.newline_unit(),
                encode_bytes(encoding, "\n").as_slice(),
                "{name}"
            );
        }
    }

    #[test]
    fn try_decode_stateless_keeping_bom_sizes_to_hint_and_handles_growth() {
        let cases = [
            ("gbk", encoding_rs::GBK.encode("甲\r\n乙\n").0.into_owned()),
            ("utf-16le", encode_bytes(encoding("utf-16le"), "hi\r\n✅\n")),
            ("utf-32le", encode_bytes(encoding("utf-32le"), "hi\n")),
            ("utf-8", b"ok \xff end\n".to_vec()),
        ];
        for (name, bytes) in cases {
            let encoding = encoding(name);
            let mut expected = String::new();
            encoding.decode_into(&bytes, &mut expected);
            let fixed = encoding
                .try_decode_stateless_keeping_bom(&bytes, expected.len())
                .unwrap_or_else(|| panic!("{name} did not decode"));
            assert_eq!(fixed, expected, "{name}");
            assert!(
                fixed.capacity() <= expected.len() + 16,
                "{name} over-allocated capacity {} for len {}",
                fixed.capacity(),
                expected.len()
            );

            // A too-small hint (e.g. file rewritten to longer UTF-8 text) still finishes.
            let grown = encoding
                .try_decode_stateless_keeping_bom(&bytes, 0)
                .unwrap_or_else(|| panic!("{name} did not finish with zero hint"));
            assert_eq!(grown, expected, "{name} with zero hint");
        }
        assert!(
            encoding("iso-2022-jp")
                .try_decode_stateless_keeping_bom(b"abc", 3)
                .is_none()
        );
    }

    #[test]
    fn decode_into_appends_what_decode_gives() {
        let cases: [(&str, Vec<u8>); 4] = [
            ("utf-8", b"\xef\xbb\xbfok \xff end".to_vec()),
            ("gbk", encoding_rs::GBK.encode("中文测试").0.into_owned()),
            ("utf-16le", encode_bytes(encoding("utf-16le"), "hi ✅")),
            ("utf-32le", encode_bytes(encoding("utf-32le"), "hi ✅")),
        ];
        for (name, bytes) in cases {
            let encoding = encoding(name);
            let mut text = String::with_capacity(64);
            text.push_str("kept:");
            let capacity = text.capacity();
            encoding.decode_into(&bytes, &mut text);
            assert_eq!(text, format!("kept:{}", encoding.decode(&bytes)), "{name}");
            assert_eq!(text.capacity(), capacity, "{name}");
        }
    }

    #[test]
    fn only_utf8_tells_a_real_replacement_character_from_a_decoding_error() {
        let utf8 = encoding("utf-8");
        assert!(!utf8.may_have_decoding_errors("\u{fffd}".as_bytes(), "\u{fffd}"));
        assert!(utf8.may_have_decoding_errors(b"\xff", "\u{fffd}"));
        // GB18030 writes U+FFFD as four bytes; its text alone cannot tell it from an error.
        let gb18030 = encoding("gb18030");
        let real = b"\x84\x31\xa4\x37";
        assert_eq!(gb18030.decode(real), "\u{fffd}");
        assert!(gb18030.may_have_decoding_errors(real, "\u{fffd}"));
        assert!(gb18030.may_have_decoding_errors(b"\xff", &gb18030.decode(b"\xff")));
        assert!(!gb18030.may_have_decoding_errors(b"ab", "ab"));
    }

    #[test]
    fn shift_jis_writes_yen_and_overline_but_does_not_read_them_back() {
        let encoding = encoding("shift_jis");
        let text = "a\u{a5}\u{203e}b\u{a5}";
        let mut bytes = Vec::new();
        assert_eq!(encoding.encode_into(text, &mut bytes), Vec::<char>::new());
        assert_eq!(bytes, b"a\\~b\\");
        assert_eq!(encoding.decode(&bytes), "a\\~b\\");
        assert_eq!(
            encoding.non_roundtripping_chars(text),
            vec!['\u{a5}', '\u{203e}']
        );
        assert_eq!(
            encoding.non_roundtripping_chars("a\\~b"),
            Vec::<char>::new()
        );
    }

    #[test]
    fn decoding_state_wraps_iso_2022_jp_without_extra_states() {
        assert!(DecodingState::INITIAL.is_initial());
        assert_eq!(DecodingState::INITIAL.iso_2022_jp(), Iso2022JpState::Ascii);
        let iso = encoding("iso-2022-jp");
        let switched = iso.end_state(b"\x1b$BF|", DecodingState::INITIAL);
        assert!(!switched.is_initial());
        assert_eq!(switched.iso_2022_jp(), Iso2022JpState::JisX0208);
        let back = iso.end_state(b"\x1b(B", switched);
        assert!(back.is_initial());
    }

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<EncodingError>();
    };

    #[test]
    fn unknown_encoding_formats_without_a_source() {
        let error = EncodingError::Unknown {
            name: "nope".to_owned(),
        };
        assert_eq!(error.to_string(), "unknown encoding 'nope'");
        assert!(std::error::Error::source(&error).is_none());
    }

    #[test]
    fn line_splits_into_its_text_and_its_terminator() {
        use super::LineTerminator;
        let cases = [
            ("text\n", "text", Some(LineTerminator::Lf)),
            ("text\r\n", "text", Some(LineTerminator::Crlf)),
            ("\r\n", "", Some(LineTerminator::Crlf)),
            ("text", "text", None),
            ("text\r", "text\r", None),
            ("", "", None),
        ];
        for (line, text, terminator) in cases {
            assert_eq!(LineTerminator::strip(line), text, "{line:?}");
            assert_eq!(LineTerminator::trailing(line), terminator, "{line:?}");
        }
    }

    #[test]
    fn from_lf_and_content_end_use_the_line_start() {
        use super::LineTerminator;
        let bytes = b"ab\r\ncd\nef";
        assert_eq!(LineTerminator::from_lf(bytes, 0, 3), LineTerminator::Crlf);
        assert_eq!(LineTerminator::from_lf(bytes, 4, 6), LineTerminator::Lf);
        assert_eq!(LineTerminator::from_lf(bytes, 3, 3), LineTerminator::Lf);
        assert_eq!(LineTerminator::Crlf.content_end(4), 2);
        assert_eq!(LineTerminator::Lf.content_end(7), 6);
        assert_eq!(LineTerminator::Lf.content_end(0), 0);
    }
}
