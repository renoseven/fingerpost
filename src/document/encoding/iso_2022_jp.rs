// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! ISO-2022-JP: the character sets its escape sequences switch to, decoding lines from one of
//! them, a single state machine shared by length counting and byte writing (with halfwidth
//! katakana written directly instead of through `encoding_rs`), and seam stitching for
//! in-place replacements.

use std::ops::{Range, RangeInclusive};

use encoding_rs::{Encoder, EncoderResult, ISO_2022_JP};

use super::{ENCODED_CHAR_MAX_LEN, decode_with};

/// The byte that starts an ISO-2022-JP escape sequence.
const ESC: u8 = 0x1b;

/// The length of every recognized ISO-2022-JP escape sequence: 3 bytes.
const ESCAPE_LEN: usize = 3;

/// `ESC ( B`: switches ISO-2022-JP to ASCII.
const ASCII_ESCAPE: &[u8] = b"\x1b(B";

/// `ESC ( I`: switches ISO-2022-JP to halfwidth katakana.
const KATAKANA_ESCAPE: &[u8] = b"\x1b(I";

/// The halfwidth katakana, U+FF61 to U+FF9F.
const HALFWIDTH_KATAKANA: RangeInclusive<char> = '\u{ff61}'..='\u{ff9f}';

/// The byte that stands for U+FF61 after `ESC ( I`; each later katakana is one more.
const KATAKANA_FIRST_BYTE: u8 = 0x21;

/// A character set ISO-2022-JP switches to with an escape sequence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Iso2022JpState {
    /// `ESC ( B`: ASCII, the initial state.
    #[default]
    Ascii,
    /// `ESC ( J`: JIS X 0201 Roman.
    Roman,
    /// `ESC $ B`, or the older `ESC $ @`: JIS X 0208.
    JisX0208,
    /// `ESC ( I`: halfwidth katakana.
    Katakana,
}

impl Iso2022JpState {
    /// The most bytes one character written by our encoder takes in ISO-2022-JP: the escape
    /// sequence before it and the two bytes of JIS X 0208.
    pub const CHAR_MAX_LEN: usize = ESCAPE_LEN + 2;

    /// The state after `bytes`, starting in this one: the state of their last escape sequence,
    /// or this one if they have none.
    #[must_use]
    pub fn advance(self, bytes: &[u8]) -> Self {
        Self::last_escape_state(bytes).unwrap_or(self)
    }

    /// The state the last known escape sequence in `bytes` switches to, if they have one.
    #[must_use]
    pub fn last_escape_state(bytes: &[u8]) -> Option<Self> {
        memchr::memrchr_iter(ESC, bytes).find_map(|index| {
            bytes
                .get(index..index + ESCAPE_LEN)
                .and_then(Self::from_escape)
        })
    }

    /// Appends to `text` the ISO-2022-JP `bytes` decoded from this state on, each sequence
    /// that does not decode as U+FFFD. Bytes that do not start with a known escape sequence
    /// are read in this character set, as if its escape sequence came first.
    pub fn decode_into(self, bytes: &[u8], text: &mut String) {
        if bytes.is_empty() {
            return;
        }
        let mut decoder = ISO_2022_JP.new_decoder_without_bom_handling();
        if self != Self::Ascii && Self::leading_escape_state(bytes).is_none() {
            decode_with(&mut decoder, self.escape(), text, false);
        }
        decode_with(&mut decoder, bytes, text, true);
    }

    /// Decodes ISO-2022-JP `bytes` line by line from this state into `text`, calling
    /// `on_line_start(raw_offset, text_index, line_state)` at the start of every line,
    /// including the trailing position after a final `\n` (or at `(0, text.len(), self)` when
    /// `bytes` is empty).
    pub fn decode_lines_with(
        self,
        bytes: &[u8],
        text: &mut String,
        mut on_line_start: impl FnMut(usize, usize, Self),
    ) {
        let mut state = self;
        let mut from = 0;
        for end in memchr::memchr_iter(b'\n', bytes) {
            on_line_start(from, text.len(), state);
            let line = bytes.get(from..end).unwrap_or_default();
            state.decode_into(line, text);
            state = state.advance(line);
            text.push('\n');
            from = end + 1;
        }
        on_line_start(from, text.len(), state);
        if from < bytes.len() {
            let line = bytes.get(from..).unwrap_or_default();
            state.decode_into(line, text);
        }
    }

    /// Decodes ISO-2022-JP `bytes` line by line from this state into `text`, without building
    /// line-start metadata tables.
    pub fn decode_lines_into(self, bytes: &[u8], text: &mut String) {
        self.decode_lines_with(bytes, text, |_, _, _| {});
    }

    /// Starts an ISO-2022-JP encoder in this character set. Both length counting and byte
    /// writing consume the same state transitions from it.
    #[must_use]
    pub fn encoder(self) -> Iso2022JpEncoder {
        Iso2022JpEncoder::new(self)
    }

    /// The number of bytes `text` takes in ISO-2022-JP written from this state on, as
    /// [`super::FileEncoding::encode_into`] writes it: text that continues in this character
    /// set needs no escape sequence first, and unmappable characters take zero bytes and leave
    /// the state unchanged.
    #[must_use]
    pub fn encoded_len(self, text: &str) -> usize {
        self.encoder().encoded_len(text)
    }

    /// Appends `text` in ISO-2022-JP to `bytes` from the initial ASCII state, returning the
    /// characters that cannot be written, in order, repeats included.
    #[must_use]
    pub fn encode_into(text: &str, bytes: &mut Vec<u8>) -> Vec<char> {
        Self::Ascii.encoder().encode_into(text, bytes)
    }

    /// The escape sequence that switches to this state.
    #[must_use]
    fn escape(self) -> &'static [u8] {
        match self {
            Self::Ascii => ASCII_ESCAPE,
            Self::Roman => b"\x1b(J",
            Self::JisX0208 => b"\x1b$B",
            Self::Katakana => KATAKANA_ESCAPE,
        }
    }

    /// The state the escape sequence at the start of `bytes` switches to, if they start with a
    /// whole known one.
    #[must_use]
    fn leading_escape_state(bytes: &[u8]) -> Option<Self> {
        bytes.get(..ESCAPE_LEN).and_then(Self::from_escape)
    }

    /// `bytes` without back-to-back known escape sequences at their end.
    #[must_use]
    fn trim_trailing_escapes(mut bytes: &[u8]) -> &[u8] {
        while let Some((rest, escape)) = bytes.split_last_chunk::<ESCAPE_LEN>()
            && Self::from_escape(escape).is_some()
        {
            bytes = rest;
        }
        bytes
    }

    /// The state `bytes` switch to, if they are one of the known escape sequences.
    fn from_escape(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [ESC, b'(', b'B'] => Some(Self::Ascii),
            [ESC, b'(', b'J'] => Some(Self::Roman),
            [ESC, b'$', b'B' | b'@'] => Some(Self::JisX0208),
            [ESC, b'(', b'I'] => Some(Self::Katakana),
            _ => None,
        }
    }

    /// The byte that stands for `c` after `ESC ( I`, if `c` is halfwidth katakana.
    fn katakana_byte(c: char) -> Option<u8> {
        if !HALFWIDTH_KATAKANA.contains(&c) {
            return None;
        }
        let offset = u32::from(c) - u32::from(*HALFWIDTH_KATAKANA.start());
        u8::try_from(offset)
            .ok()
            .map(|offset| offset + KATAKANA_FIRST_BYTE)
    }
}

/// One transition step produced by [`Iso2022JpEncoder`].
enum EncodedStep {
    /// An optional state-switch escape sequence followed by 1 or 2 payload bytes.
    Bytes {
        escape: Option<&'static [u8]>,
        payload: [u8; 2],
        payload_len: usize,
    },
    /// A character ISO-2022-JP cannot represent; emits 0 bytes and leaves the state unchanged.
    Unmappable(char),
}

/// Stateful ISO-2022-JP encoder whose single transition function drives both length counting
/// and byte writing, so `encoded_len` and `encode_into` are guaranteed to agree on every input
/// and across arbitrary segment splits.
pub struct Iso2022JpEncoder {
    state: Iso2022JpState,
    jis_encoder: Encoder,
    jis_state: Iso2022JpState,
}

impl Iso2022JpEncoder {
    /// Starts an encoder in `state`.
    #[must_use]
    fn new(state: Iso2022JpState) -> Self {
        Self {
            state,
            jis_encoder: ISO_2022_JP.new_encoder(),
            jis_state: Iso2022JpState::Ascii,
        }
    }

    /// The character set the encoder is currently in.
    #[must_use]
    pub fn state(&self) -> Iso2022JpState {
        self.state
    }

    /// Advances the encoder across `text` and returns the exact number of bytes
    /// [`Iso2022JpEncoder::encode_into`] would append for `text`.
    #[must_use]
    pub fn encoded_len(&mut self, text: &str) -> usize {
        let mut len = 0;
        for c in text.chars() {
            if let EncodedStep::Bytes {
                escape,
                payload_len,
                ..
            } = self.step(c)
            {
                len += escape.map_or(0, <[u8]>::len) + payload_len;
            }
        }
        len
    }

    /// Advances the encoder across `text`, appending its ISO-2022-JP bytes to `bytes` without
    /// switching back to ASCII at the end. Returns unmappable characters in order, repeats
    /// included; unmappable characters emit zero bytes and leave the state unchanged.
    #[must_use]
    pub fn encode_into(&mut self, text: &str, bytes: &mut Vec<u8>) -> Vec<char> {
        let mut unmappable = Vec::new();
        for c in text.chars() {
            match self.step(c) {
                EncodedStep::Bytes {
                    escape,
                    payload,
                    payload_len,
                } => {
                    if let Some(escape) = escape {
                        bytes.extend_from_slice(escape);
                    }
                    bytes.extend_from_slice(payload.get(..payload_len).unwrap_or_default());
                }
                EncodedStep::Unmappable(ch) => unmappable.push(ch),
            }
        }
        unmappable
    }

    /// Transitions the state machine by one character `c`.
    fn step(&mut self, c: char) -> EncodedStep {
        if let Some(byte) = Iso2022JpState::katakana_byte(c) {
            return self.emit_one(Iso2022JpState::Katakana, byte);
        }
        if c.is_ascii() {
            let byte = c as u8;
            if matches!(byte, 0x0e | 0x0f | ESC) {
                return EncodedStep::Unmappable(c);
            }
            let target = if self.state == Iso2022JpState::Roman && !matches!(byte, b'\\' | b'~') {
                Iso2022JpState::Roman
            } else {
                Iso2022JpState::Ascii
            };
            return self.emit_one(target, byte);
        }
        if c == '\u{00a5}' {
            return self.emit_one(Iso2022JpState::Roman, b'\\');
        }
        if c == '\u{203e}' {
            return self.emit_one(Iso2022JpState::Roman, b'~');
        }
        self.step_jis_x0208(c)
    }

    /// Emits a single payload `byte` in `target`, switching state if needed.
    fn emit_one(&mut self, target: Iso2022JpState, byte: u8) -> EncodedStep {
        let escape = (self.state != target).then(|| target.escape());
        self.state = target;
        EncodedStep::Bytes {
            escape,
            payload: [byte, 0],
            payload_len: 1,
        }
    }

    /// Encodes a non-ASCII, non-katakana, non-Roman character through `encoding_rs` to obtain
    /// its JIS X 0208 payload while keeping the outer state machine authoritative.
    fn step_jis_x0208(&mut self, c: char) -> EncodedStep {
        let mut char_buf = [0_u8; 4];
        let mut out_buf = [0_u8; ENCODED_CHAR_MAX_LEN];
        let (result, _, written) = self.jis_encoder.encode_from_utf8_without_replacement(
            c.encode_utf8(&mut char_buf),
            &mut out_buf,
            false,
        );
        if matches!(result, EncoderResult::Unmappable(_)) {
            self.jis_state = Iso2022JpState::Ascii;
            return EncodedStep::Unmappable(c);
        }
        let out = out_buf.get(..written).unwrap_or_default();
        let raw_payload = if let Some(switched) = Iso2022JpState::leading_escape_state(out) {
            self.jis_state = switched;
            out.get(ESCAPE_LEN..).unwrap_or_default()
        } else {
            out
        };
        if raw_payload.is_empty() || raw_payload.len() > 2 {
            return EncodedStep::Unmappable(c);
        }
        let target = self.jis_state;
        let escape = (self.state != target).then(|| target.escape());
        self.state = target;
        let mut payload = [0_u8; 2];
        for (slot, &byte) in payload.iter_mut().zip(raw_payload) {
            *slot = byte;
        }
        EncodedStep::Bytes {
            escape,
            payload,
            payload_len: raw_payload.len(),
        }
    }
}

/// Stitches ordered byte-range replacements into raw ISO-2022-JP line bytes, keeping bytes
/// outside the replacements untouched while inserting minimal state-switch escapes at the
/// seams so adjacent escape sequences never meet and decoded text matches the encoded bytes.
pub struct Iso2022JpStitcher<'a> {
    raw: &'a [u8],
    scan_pos: usize,
    scan_state: Iso2022JpState,
    kept_from: usize,
    kept_state: Iso2022JpState,
    written_state: Option<Iso2022JpState>,
}

impl<'a> Iso2022JpStitcher<'a> {
    /// Starts stitching `raw` from `line_start`, tracking the ISO-2022-JP state from the start
    /// of `raw` (ASCII) up to `line_start`.
    #[must_use]
    pub fn new(raw: &'a [u8], line_start: usize) -> Self {
        let mut stitcher = Self {
            raw,
            scan_pos: 0,
            scan_state: Iso2022JpState::Ascii,
            kept_from: line_start,
            kept_state: Iso2022JpState::Ascii,
            written_state: None,
        };
        stitcher.kept_state = stitcher.advance_to(line_start);
        stitcher
    }

    /// Appends the kept bytes before `cut_range`, appends the replacement text via
    /// `append_new_text`, encodes that replacement directly from the seam's active state into
    /// `encoded_lines`, and restores `end_state` when needed before the kept bytes up to
    /// `next_cut_start` (or the end of `raw`). Returns the UTF-8 byte range of the replacement
    /// inside `decoded_text`.
    pub fn push_replacement(
        &mut self,
        cut_range: Range<usize>,
        next_cut_start: Option<usize>,
        encoded_lines: &mut Vec<u8>,
        decoded_text: &mut String,
        append_new_text: impl FnOnce(&mut String),
    ) -> Range<usize> {
        let kept = Iso2022JpState::trim_trailing_escapes(
            self.raw
                .get(self.kept_from..cut_range.start)
                .unwrap_or_default(),
        );
        let cut_start = self.kept_from + kept.len();
        let advanced_start = self.advance_to(cut_start);
        let start_state = self.written_state.take().unwrap_or(advanced_start);
        let end_state = self.advance_to(cut_range.end);

        self.kept_state.decode_lines_into(kept, decoded_text);
        encoded_lines.extend_from_slice(kept);

        let text_start = decoded_text.len();
        append_new_text(decoded_text);
        let text_range = text_start..decoded_text.len();
        let new_text = decoded_text.get(text_range.clone()).unwrap_or_default();

        let mut encoder = start_state.encoder();
        let _ = encoder.encode_into(new_text, encoded_lines);
        let new_state = encoder.state();

        let following = match next_cut_start {
            Some(next_start) => Iso2022JpState::trim_trailing_escapes(
                self.raw.get(cut_range.end..next_start).unwrap_or_default(),
            ),
            None => self.raw.get(cut_range.end..).unwrap_or_default(),
        };
        if following.is_empty() && next_cut_start.is_some() {
            self.written_state = Some(new_state);
        } else if new_state != end_state
            && Iso2022JpState::leading_escape_state(following).is_none()
        {
            encoded_lines.extend_from_slice(end_state.escape());
        }

        self.kept_from = cut_range.end;
        self.kept_state = end_state;
        text_range
    }

    /// Appends and decodes the remaining original suffix after the last replacement.
    pub fn finish(self, encoded_lines: &mut Vec<u8>, decoded_text: &mut String) {
        let suffix = self.raw.get(self.kept_from..).unwrap_or_default();
        encoded_lines.extend_from_slice(suffix);
        self.kept_state.decode_lines_into(suffix, decoded_text);
    }

    /// Advances the incremental raw-byte state cursor to `target`.
    fn advance_to(&mut self, target: usize) -> Iso2022JpState {
        if target > self.scan_pos {
            self.scan_state = self
                .scan_state
                .advance(self.raw.get(self.scan_pos..target).unwrap_or_default());
            self.scan_pos = target;
        }
        self.scan_state
    }
}

#[cfg(test)]
mod tests {
    use encoding_rs::ISO_2022_JP;

    use super::{Iso2022JpState, Iso2022JpStitcher};

    const ALL_STATES: [Iso2022JpState; 4] = [
        Iso2022JpState::Ascii,
        Iso2022JpState::Roman,
        Iso2022JpState::JisX0208,
        Iso2022JpState::Katakana,
    ];

    #[test]
    fn iso_2022_jp_length_goes_on_from_the_state() {
        assert_eq!(Iso2022JpState::Ascii.encoded_len("日"), 5);
        assert_eq!(Iso2022JpState::JisX0208.encoded_len("日"), 2);
        assert_eq!(Iso2022JpState::JisX0208.encoded_len("a"), 4);
        assert_eq!(Iso2022JpState::Roman.encoded_len("a\u{a5}"), 2);
        assert_eq!(Iso2022JpState::Katakana.encoded_len("\u{ff71}"), 1);
        assert_eq!(Iso2022JpState::Katakana.encoded_len("a"), 4);
        for state in ALL_STATES {
            assert_eq!(state.encoded_len(""), 0);
        }
    }

    #[test]
    fn unmappable_chars_emit_zero_bytes_and_no_adjacent_or_trailing_escapes() {
        let mut bytes = Vec::new();
        let bad = Iso2022JpState::encode_into("\u{FF71}✅", &mut bytes);
        assert_eq!(bad, vec!['✅']);
        assert_eq!(bytes, b"\x1b(I1");
        assert_eq!(Iso2022JpState::Ascii.encoded_len("\u{FF71}✅"), bytes.len());

        bytes.clear();
        let bad = Iso2022JpState::encode_into("\u{FF71}✅\u{FF72}", &mut bytes);
        assert_eq!(bad, vec!['✅']);
        assert_eq!(bytes, b"\x1b(I12");
        assert_eq!(
            Iso2022JpState::Ascii.encoded_len("\u{FF71}✅\u{FF72}"),
            bytes.len()
        );
        let mut decoded = String::new();
        Iso2022JpState::Ascii.decode_into(&bytes, &mut decoded);
        assert_eq!(decoded, "\u{FF71}\u{FF72}");

        bytes.clear();
        let bad = Iso2022JpState::encode_into("日✅本", &mut bytes);
        assert_eq!(bad, vec!['✅']);
        assert_eq!(bytes, b"\x1b$BF|K\\");
        assert_eq!(Iso2022JpState::Ascii.encoded_len("日✅本"), bytes.len());

        bytes.clear();
        let bad = Iso2022JpState::encode_into("日\u{FF71}", &mut bytes);
        assert_eq!(bad, [] as [char; 0]);
        assert_eq!(bytes, b"\x1b$BF|\x1b(I1");
        assert_eq!(Iso2022JpState::Ascii.encoded_len("日\u{FF71}"), bytes.len());
    }

    #[test]
    fn whole_and_split_segment_encoding_and_lengths_match_for_all_states() {
        let samples = [
            "",
            "abc",
            "日\u{FF71}a\u{a5}\u{203e}\\~本",
            "\u{FF71}✅\u{FF72}❌a日\u{1b}b",
            "\u{a5}a\\~\u{203e}日\u{FF71}\u{FF9F}",
        ];
        for state in ALL_STATES {
            for sample in samples {
                let mut whole_bytes = Vec::new();
                let whole_bad = state.encoder().encode_into(sample, &mut whole_bytes);
                let whole_len = state.encoded_len(sample);
                assert_eq!(whole_len, whole_bytes.len(), "{state:?} {sample:?}");

                for (split, _) in sample.char_indices() {
                    let (left, right) = sample.split_at(split);
                    let mut split_bytes = Vec::new();
                    let mut enc = state.encoder();
                    let mut split_bad = enc.encode_into(left, &mut split_bytes);
                    split_bad.extend(enc.encode_into(right, &mut split_bytes));
                    assert_eq!(split_bytes, whole_bytes, "{state:?} {sample:?} @{split}");
                    assert_eq!(split_bad, whole_bad, "{state:?} {sample:?} @{split}");

                    let mut len_enc = state.encoder();
                    let split_len = len_enc.encoded_len(left) + len_enc.encoded_len(right);
                    assert_eq!(split_len, whole_len, "{state:?} {sample:?} @{split}");
                }
            }
        }
    }

    #[test]
    fn stateful_encoder_computes_multi_cut_prefix_lengths_in_a_single_pass() {
        let line = "日\u{FF71}abc\u{a5}本語\u{FF72}xyz".repeat(20);
        let offsets: Vec<usize> = line
            .char_indices()
            .map(|(i, _)| i)
            .chain(std::iter::once(line.len()))
            .collect();
        for state in ALL_STATES {
            let mut encoder = state.encoder();
            let mut cursor = 0;
            let mut total = 0;
            for &offset in &offsets {
                total += encoder.encoded_len(&line[cursor..offset]);
                cursor = offset;
                assert_eq!(
                    total,
                    state.encoded_len(&line[..offset]),
                    "{state:?} @{offset}"
                );
            }
        }
    }

    #[test]
    fn iso_2022_jp_decodes_from_the_state_unless_a_known_escape_switches_first() {
        let mut text = String::new();
        Iso2022JpState::JisX0208.decode_into(b"F|", &mut text);
        assert_eq!(text, "日");
        Iso2022JpState::JisX0208.decode_into(b"\x1b(Babc", &mut text);
        assert_eq!(text, "日abc");
        Iso2022JpState::Ascii.decode_into(b"F|", &mut text);
        assert_eq!(text, "日abcF|");

        // An invalid leading ESC sequence must NOT skip restoring the active state.
        let mut line_decoded = String::new();
        Iso2022JpState::JisX0208.decode_into(b"\x1bzF|", &mut line_decoded);
        let (whole_decoded, _) = ISO_2022_JP.decode_without_bom_handling(b"\x1b$B\x1bzF|");
        assert_eq!(line_decoded, whole_decoded);
    }

    #[test]
    fn decode_lines_into_matches_decode_lines_with_across_edge_inputs() {
        let cases: &[&[u8]] = &[
            b"",
            b"\n",
            b"a\n",
            b"a\nb",
            b"\x1b$BF|\nK\\",
            b"\x1b$BF|\nK\\\n\x1b(I1\n",
        ];
        for &bytes in cases {
            let mut plain = String::new();
            Iso2022JpState::Ascii.decode_lines_into(bytes, &mut plain);
            let mut tracked = String::new();
            let mut starts = Vec::new();
            Iso2022JpState::Ascii.decode_lines_with(bytes, &mut tracked, |off, idx, st| {
                starts.push((off, idx, st));
            });
            assert_eq!(plain, tracked, "{bytes:?}");
            assert!(!starts.is_empty(), "{bytes:?}");
        }
    }

    #[test]
    fn stitcher_restores_state_before_an_invalid_leading_esc_in_suffix() {
        // Original line: switches to JIS X 0208, has `日` (`F|`), then an invalid ESC `\x1bz`
        // followed by `本` (`K\`). Replacing `日` with ASCII `A` must emit `ESC $ B` before
        // `\x1bzK\` so encoded bytes decode to the exact same text as `decoded_text`.
        let raw = b"\x1b$BF|\x1bzK\\\n";
        let mut stitcher = Iso2022JpStitcher::new(raw, 0);
        let mut encoded = Vec::new();
        let mut decoded = String::new();
        let range = stitcher.push_replacement(3..5, None, &mut encoded, &mut decoded, |text| {
            text.push('A');
        });
        stitcher.finish(&mut encoded, &mut decoded);
        assert_eq!(&decoded[range], "A");

        let mut redecoded = String::new();
        Iso2022JpState::Ascii.decode_lines_into(&encoded, &mut redecoded);
        assert_eq!(redecoded, decoded);
    }

    #[test]
    fn iso_2022_jp_reads_escape_sequences_at_either_end() {
        assert_eq!(
            Iso2022JpState::leading_escape_state(b"\x1b$@F|"),
            Some(Iso2022JpState::JisX0208)
        );
        assert_eq!(Iso2022JpState::leading_escape_state(b"\x1b("), None);
        assert_eq!(Iso2022JpState::leading_escape_state(b"\x1bz"), None);
        assert_eq!(Iso2022JpState::leading_escape_state(b"a\x1b(B"), None);
        assert_eq!(
            Iso2022JpState::trim_trailing_escapes(b"ab\x1b$B\x1b(I"),
            b"ab"
        );
        assert_eq!(Iso2022JpState::trim_trailing_escapes(b"\x1b(B"), b"");
        assert_eq!(
            Iso2022JpState::trim_trailing_escapes(b"\x1b(Bab"),
            b"\x1b(Bab"
        );
        assert_eq!(Iso2022JpState::trim_trailing_escapes(b"(B"), b"(B");
    }
}
