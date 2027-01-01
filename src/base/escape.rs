// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Single-line text and path escaping via [`Escape::escape`]: writes a value without quotes,
//! escaping control characters other than tab (`\n`, `\r`, or three-digit octal such as `\033`).
//!
//! Paths are converted to UTF-8 as `Path::display()` does, with every separator accepted by
//! `std::path::is_separator` written as `/`.

use std::borrow::Cow;
use std::fmt;
use std::path::{self, Path};

/// Formats text and paths for single-line output without quotes.
pub trait Escape {
    /// Returns a [`Display`](fmt::Display) adapter that escapes control characters other than tab
    /// (and rewrites platform path separators to `/` for paths).
    #[must_use]
    fn escape(&self) -> Escaped<'_>;
}

impl Escape for str {
    fn escape(&self) -> Escaped<'_> {
        Escaped::Text(self)
    }
}

impl Escape for Path {
    fn escape(&self) -> Escaped<'_> {
        Escaped::Path(self)
    }
}

/// A borrowed `str` or `Path` formatted for single-line output without quotes.
/// Paths are converted to UTF-8 lossily with platform separators written as `/`.
#[derive(Debug, Clone, Copy)]
pub enum Escaped<'a> {
    /// A borrowed string slice.
    Text(&'a str),
    /// A borrowed filesystem path.
    Path(&'a Path),
}

impl Escaped<'_> {
    /// Whether `Display` writes this value unchanged: no control characters to escape and, for a
    /// path, valid UTF-8 with no platform separator rewritten to `/`.
    #[must_use]
    pub fn is_verbatim(self) -> bool {
        match self {
            Self::Text(text) => !text.bytes().any(Self::needs_control_escape),
            Self::Path(path) => path.to_str().is_some_and(|text| {
                !text.bytes().any(Self::needs_control_escape)
                    && !text.contains(Self::is_other_separator)
            }),
        }
    }

    /// Whether `c` is a platform path separator other than `/`, rewritten as `/` for display.
    fn is_other_separator(c: char) -> bool {
        c != '/' && path::is_separator(c)
    }

    /// Whether `byte` is a control byte escaped by [`Escaped`]:
    /// `0x00..=0x1F` except `b'\t'`, and `0x7F`.
    fn needs_control_escape(byte: u8) -> bool {
        byte != b'\t' && byte.is_ascii_control()
    }
}

impl fmt::Display for Escaped<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (cow, rewrite_separators) = match *self {
            Self::Text(text) => (Cow::Borrowed(text), false),
            Self::Path(path) => (path.to_string_lossy(), true),
        };
        let text = cow.as_ref();

        let mut start = 0;
        for (index, c) in text.char_indices() {
            let replacement = if rewrite_separators && Self::is_other_separator(c) {
                Some("/")
            } else {
                match c {
                    '\n' => Some("\\n"),
                    '\r' => Some("\\r"),
                    _ => None,
                }
            };

            if let Some(replacement) = replacement {
                f.write_str(&text[start..index])?;
                f.write_str(replacement)?;
                start = index + c.len_utf8();
            } else if c != '\t' && c.is_ascii_control() {
                f.write_str(&text[start..index])?;
                write!(f, "\\{:03o}", u32::from(c))?;
                start = index + c.len_utf8();
            }
        }
        f.write_str(&text[start..])
    }
}

#[cfg(test)]
mod tests {
    use std::path::{self, Path};

    use super::Escape;

    #[track_caller]
    fn assert_escaped(text: &str, expected: &str) {
        assert_eq!(text.escape().to_string(), expected);
    }

    #[test]
    fn escape_writes_plain_text_as_it_is() {
        assert_escaped("## Daily usage — café", "## Daily usage — café");
        assert_escaped("it's a\\b\ttab", "it's a\\b\ttab");
    }

    #[test]
    fn text_is_verbatim_without_a_character_to_escape() {
        assert!("## Daily usage — café a\\033\ttab".escape().is_verbatim());
        for text in ["a\u{1b}b", "a\nb", "\r", "\u{7f}", "\0"] {
            assert!(!text.escape().is_verbatim(), "{text:?}");
        }
    }

    #[test]
    fn escape_writes_every_other_control_character_as_three_octal_digits() {
        for c in ('\0'..='\u{1f}').chain(['\u{7f}']) {
            if matches!(c, '\t' | '\n' | '\r') {
                continue;
            }
            let code = u32::from(c);
            assert_escaped(&format!("a{c}b"), &format!("a\\{code:03o}b"));
        }
    }

    #[test]
    fn escape_writes_the_control_characters_of_text_escaped() {
        assert_escaped("set -e\nset -u", r"set -e\nset -u");
        assert_escaped("a\rb", r"a\rb");
        assert_escaped("\u{1b}", r"\033");
        assert_escaped("\u{7f}", r"\177");
        assert!(!"a\nb\u{1b}".escape().to_string().contains(['\n', '\u{1b}']));
    }

    #[test]
    fn escape_keeps_non_control_characters_unchanged() {
        for c in [
            '\u{85}', '\u{9b}', '\u{a0}', '\u{200b}', '\u{2028}', '\u{2029}',
        ] {
            let text = format!("a{c}b");
            assert_escaped(&text, &text);
            assert!(text.escape().is_verbatim());
        }
    }

    #[test]
    fn escape_writes_paths_with_slashes_and_no_quotes() {
        let plain = Path::new("docs/README-zh.md");
        assert_eq!(plain.escape().to_string(), "docs/README-zh.md");
        assert!(plain.escape().is_verbatim());

        let newline = Path::new("docs/it's\n.md");
        assert_eq!(newline.escape().to_string(), r"docs/it's\n.md");
        assert!(!newline.escape().is_verbatim());

        let backslash = Path::new(r"docs\README-zh.md");
        let slash_expected = if path::is_separator('\\') {
            "docs/README-zh.md"
        } else {
            r"docs\README-zh.md"
        };
        assert_eq!(backslash.escape().to_string(), slash_expected);
        assert_eq!(backslash.escape().is_verbatim(), !path::is_separator('\\'));
    }

    #[cfg(unix)]
    #[test]
    fn escape_replaces_non_utf8_path_bytes_with_the_replacement_character() {
        use std::os::unix::ffi::OsStrExt;

        let path = Path::new(std::ffi::OsStr::from_bytes(b"docs/\xff.md"));
        let displayed = path.escape().to_string();
        assert_eq!(displayed, "docs/\u{FFFD}.md");
        assert!(!path.escape().is_verbatim());
    }
}
