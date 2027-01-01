// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Single source of truth for the lexical grammar of output record fields and round-trip section
//! paths, shared by `layout` (minimal/outline label collision avoidance), `matcher` (stripping
//! trailing record fields copied back with a fingerprint), and `output` (emitting record fields).

/// Separator between a parent heading and a child heading in a path label, as in `Tools > Bash`.
pub const PARENT_SEPARATOR: &str = " > ";

/// Explicit prefix introducing a section fingerprint field (`fp=...`).
pub const FINGERPRINT_PREFIX: &str = "fp=";

/// Key prefix of the fingerprint verification state field (`state=...`).
pub const STATE_KEY: &str = "state=";

/// Key prefix of the parent-heading state field (`parent=...`).
pub const PARENT_KEY: &str = "parent=";

/// Key prefix of the path-disambiguation field (`path=...`).
pub const PATH_KEY: &str = "path=";

/// Bare flag token marking a loose-whitespace match (`loose`).
pub const LOOSE_FLAG: &str = "loose";

/// Full token marking an ambiguous section path label (`path=ambiguous`).
pub const AMBIGUOUS_PATH_FIELD: &str = "path=ambiguous";

/// Record field keys that `Record` may emit between a section's `fp=...` token and its heading
/// label, stripped when a caller pastes a record line back as a section target.
pub const SECTION_RECORD_KEYS: [&str; 3] = [STATE_KEY, PARENT_KEY, PATH_KEY];

/// Whether `text`, written as a label after a record's fields, would read as one more record
/// field: its first space-delimited word is [`LOOSE_FLAG`], or a name of ASCII lowercase letters
/// followed by `=`.
#[must_use]
pub fn reads_as_record_field(text: &str) -> bool {
    let first = text.split(' ').next().unwrap_or_default();
    first == LOOSE_FLAG
        || first.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_lowercase())
        })
}

#[cfg(test)]
mod tests {
    use super::{AMBIGUOUS_PATH_FIELD, LOOSE_FLAG, SECTION_RECORD_KEYS, reads_as_record_field};

    #[test]
    fn reads_as_record_field_matches_record_syntax() {
        for text in [
            "path=ambiguous Other",
            "fp=x",
            LOOSE_FLAG,
            "loose end",
            "bytes=12",
            AMBIGUOUS_PATH_FIELD,
        ] {
            assert!(reads_as_record_field(text), "{text:?}");
        }
        for key in SECTION_RECORD_KEYS {
            assert!(reads_as_record_field(key), "{key:?}");
        }
        for text in [
            "Other", "# path=x", "Path=x", "=x", "a b=c", "looser", "1=2",
        ] {
            assert!(!reads_as_record_field(text), "{text:?}");
        }
    }
}
