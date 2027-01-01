// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A new text checked against the encoding that will write it.

use crate::document::encoding::{FileEncoding, LineTerminator};

/// Characters in a replacement text that the file's encoding cannot round-trip. Not a call
/// error: `edit` turns them into a business failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnencodableChars {
    chars: Vec<char>,
}

impl UnencodableChars {
    /// The characters that cannot be written, each once, in the order they first appear in the
    /// text.
    #[must_use]
    pub fn into_chars(self) -> Vec<char> {
        self.chars
    }
}

/// A new text that its encoding can write, holding the encoding and borrowing the text. Only
/// [`EncodableText::new`] makes one, so every character of it encodes: halfwidth katakana
/// count in ISO-2022-JP, and UTF-8, UTF-16 and UTF-32 take any text.
#[derive(Debug, Clone, Copy)]
pub struct EncodableText<'a> {
    encoding: FileEncoding,
    text: &'a str,
}

impl<'a> EncodableText<'a> {
    /// Checks that `encoding` can write every character of `text` as bytes that read back as
    /// that character.
    ///
    /// # Errors
    ///
    /// Returns [`UnencodableChars`] with the characters `encoding` cannot write so, each once,
    /// in the order they first appear.
    pub fn new(encoding: FileEncoding, text: &'a str) -> Result<Self, UnencodableChars> {
        let non_roundtripping = encoding.non_roundtripping_chars(text);
        if non_roundtripping.is_empty() {
            Ok(Self { encoding, text })
        } else {
            Err(UnencodableChars {
                chars: non_roundtripping,
            })
        }
    }

    /// The encoding the text is checked against.
    #[must_use]
    pub fn encoding(self) -> FileEncoding {
        self.encoding
    }

    /// The text.
    #[must_use]
    pub fn as_str(self) -> &'a str {
        self.text
    }

    /// Appends the text to `text` with each `\r\n` turned into `\n`, then each `\n` into
    /// `line_terminator`. A last line without a line break gets none.
    pub fn append_text_with_terminator(self, line_terminator: LineTerminator, text: &mut String) {
        if matches!(line_terminator, LineTerminator::Lf) && !self.text.contains('\r') {
            text.push_str(self.text);
            return;
        }
        let terminator = line_terminator.as_str();
        text.reserve(self.text.len());
        for with_ending in self.text.split_inclusive('\n') {
            let ending = LineTerminator::trailing(with_ending);
            text.push_str(LineTerminator::strip_known(with_ending, ending));
            if ending.is_some() {
                text.push_str(terminator);
            }
        }
    }

    /// Appends the text to `text` with each `\r\n` turned into `\n`, then each `\n` into
    /// `line_terminator`, and appends what it appended, encoded without a byte order mark, to
    /// `bytes`: once over the new text, once over what it became. A last line without a line
    /// break gets none. It always encodes: every character of the text does, and so do those
    /// of the terminator.
    pub fn normalize_and_encode_into(
        self,
        line_terminator: LineTerminator,
        text: &mut String,
        bytes: &mut Vec<u8>,
    ) {
        let start = text.len();
        self.append_text_with_terminator(line_terminator, text);
        let unmappable = self
            .encoding
            .encode_into(text.get(start..).unwrap_or_default(), bytes);
        debug_assert_eq!(unmappable, [] as [char; 0]);
    }
}

#[cfg(test)]
mod tests {
    use crate::document::encoding::FileEncoding;
    use crate::document::encoding::LineTerminator;
    use crate::document::fixture::utf8;

    use super::{EncodableText, UnencodableChars};

    #[test]
    fn encodable_text_rejects_unrepresentable_characters_once_in_order() {
        let gbk: FileEncoding = "gbk".parse().unwrap();
        let error = EncodableText::new(gbk, "✅❌✅").unwrap_err();
        assert_eq!(error.into_chars(), vec!['✅', '❌']);
        let shift_jis: FileEncoding = "shift_jis".parse().unwrap();
        let error = EncodableText::new(shift_jis, "日😀本").unwrap_err();
        assert_eq!(error.into_chars(), vec!['😀']);
    }

    #[test]
    fn encodable_text_rejects_non_roundtripping_shift_jis_characters_once_in_order() {
        let encoding: FileEncoding = "shift_jis".parse().unwrap();
        let error = EncodableText::new(encoding, "a\u{a5}\u{203e}b\u{a5}").unwrap_err();
        assert_eq!(error.into_chars(), vec!['\u{a5}', '\u{203e}']);
        assert!(EncodableText::new(encoding, "a\\~b").is_ok());
    }

    #[test]
    fn encodable_text_accepts_every_character_in_unicode_and_katakana_in_iso_2022_jp() {
        for name in ["utf-8", "utf-16le", "utf-16be", "utf-32le", "utf-32be"] {
            let encoding: FileEncoding = name.parse().unwrap();
            assert!(EncodableText::new(encoding, "€😀\u{ff71}\u{feff}").is_ok());
        }
        let iso: FileEncoding = "iso-2022-jp".parse().unwrap();
        assert!(EncodableText::new(iso, "abc日本語\u{ff71}\u{ff9f}").is_ok());
    }

    #[test]
    fn line_endings_are_written_only_where_the_new_text_has_line_breaks() {
        for (new_text, written) in [
            ("a\r\nb", "a\r\nb"),
            ("a\nb\n", "a\r\nb\r\n"),
            ("a\rb", "a\rb"),
            ("", ""),
        ] {
            let mut text = "kept:".to_owned();
            let mut bytes = b"kept:".to_vec();
            EncodableText::new(utf8(), new_text)
                .unwrap()
                .normalize_and_encode_into(LineTerminator::Crlf, &mut text, &mut bytes);
            assert_eq!(text, format!("kept:{written}"), "{new_text:?}");
            assert_eq!(
                bytes,
                format!("kept:{written}").into_bytes(),
                "{new_text:?}"
            );
        }
        let utf16le: FileEncoding = "utf-16le".parse().unwrap();
        let mut text = String::new();
        let mut bytes = Vec::new();
        EncodableText::new(utf16le, "x\r\ny")
            .unwrap()
            .normalize_and_encode_into(LineTerminator::Lf, &mut text, &mut bytes);
        assert_eq!(text, "x\ny");
        assert_eq!(bytes, b"x\0\n\0y\0");
    }

    #[test]
    fn lf_without_a_carriage_return_is_copied_as_it_is() {
        let mut text = "kept:".to_owned();
        let mut bytes = b"kept:".to_vec();
        EncodableText::new(utf8(), "a\nb\n")
            .unwrap()
            .normalize_and_encode_into(LineTerminator::Lf, &mut text, &mut bytes);
        assert_eq!(text, "kept:a\nb\n");
        assert_eq!(bytes, b"kept:a\nb\n");
    }

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || assert_send_sync_static::<UnencodableChars>();
}
