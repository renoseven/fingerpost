// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The HTML blocks of Markdown: which line opens one, of which kind, and which line ends it.

use std::cmp::Ordering;

use memchr::memchr_iter;

/// The names of the block-level tags that start an HTML block of the sixth kind, in any
/// case. Kept sorted in ASCII lowercase order for binary search.
const BLOCK_TAGS: [&str; 62] = [
    "address",
    "article",
    "aside",
    "base",
    "basefont",
    "blockquote",
    "body",
    "caption",
    "center",
    "col",
    "colgroup",
    "dd",
    "details",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hr",
    "html",
    "iframe",
    "legend",
    "li",
    "link",
    "main",
    "menu",
    "menuitem",
    "nav",
    "noframes",
    "ol",
    "optgroup",
    "option",
    "p",
    "param",
    "search",
    "section",
    "summary",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "title",
    "tr",
    "track",
    "ul",
];

/// The tags that start an HTML block of the first kind, and so never an opening tag of the
/// seventh.
const RAW_TEXT_TAGS: [&str; 4] = ["script", "pre", "style", "textarea"];

/// The kinds of HTML block, as far as ending one goes. `CommonMark` has seven: five that end
/// at a line with a closer, two that end before a blank line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlBlock {
    /// Ends at the first line, the opening one included, that has this closer; a block that
    /// is never closed runs to the end of the file. Blank lines in it are part of it.
    Until(HtmlCloser),
    /// Ends before the next blank line.
    UntilBlank,
}

impl HtmlBlock {
    /// The kind of block `rest` opens, `rest` being a line after its indentation. The
    /// seventh kind, a complete tag alone on its line, cannot interrupt a paragraph:
    /// `allows_complete_tag_opener` tells whether the line before lets it open.
    #[must_use]
    pub fn open(rest: &str, allows_complete_tag_opener: bool) -> Option<Self> {
        let after = rest.strip_prefix('<')?;
        if after.starts_with("!--") {
            return Some(Self::Until(HtmlCloser::Comment));
        }
        if after.starts_with('?') {
            return Some(Self::Until(HtmlCloser::Instruction));
        }
        if after.starts_with("![CDATA[") {
            return Some(Self::Until(HtmlCloser::CData));
        }
        if after
            .strip_prefix('!')
            .is_some_and(|name| name.starts_with(|c: char| c.is_ascii_alphabetic()))
        {
            return Some(Self::Until(HtmlCloser::Declaration));
        }
        let (is_closing, tag_start) = match after.strip_prefix('/') {
            Some(tail) => (true, tail),
            None => (false, after),
        };
        let (name, tail) = Self::leading_tag_name(tag_start)?;
        if !is_closing
            && Self::is_raw_text_tag(name)
            && (tail.is_empty() || tail.starts_with([' ', '\t', '>']))
        {
            Some(Self::Until(HtmlCloser::RawText))
        } else if (Self::is_block_tag(name)
            && (tail.is_empty() || tail.starts_with([' ', '\t', '>']) || tail.starts_with("/>")))
            || (allows_complete_tag_opener && Self::is_complete_tag_tail(is_closing, name, tail))
        {
            Some(Self::UntilBlank)
        } else {
            None
        }
    }

    /// Whether `line_text` holds the closer of this block, which ends it through that line.
    /// Always false for a block that a blank line ends: it has no closer, and the blank line
    /// that ends it is not part of it.
    #[must_use]
    pub fn has_explicit_closer_in(self, line_text: &str) -> bool {
        match self {
            Self::Until(closer) => closer.is_in(line_text),
            Self::UntilBlank => false,
        }
    }

    /// Extracts a leading HTML tag name from `text` (an ASCII letter followed by ASCII letters,
    /// digits, or `-`) along with the remaining tail after the name.
    fn leading_tag_name(text: &str) -> Option<(&str, &str)> {
        if !text.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) {
            return None;
        }
        let len = text
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
            .count();
        text.split_at_checked(len)
    }

    /// Whether `name` is one of the raw-text tag names (`script`, `pre`, `style`, `textarea`),
    /// compared without regard to ASCII case.
    fn is_raw_text_tag(name: &str) -> bool {
        RAW_TEXT_TAGS
            .iter()
            .any(|tag| tag.eq_ignore_ascii_case(name))
    }

    /// Whether `name` is one of the block-level tag names of the sixth HTML block kind,
    /// compared without regard to ASCII case.
    fn is_block_tag(name: &str) -> bool {
        BLOCK_TAGS
            .binary_search_by(|tag| cmp_lowercase_to_ascii(tag, name))
            .is_ok()
    }

    /// Whether `tail` (the text right after a tag `name`) completes a single open or closing
    /// tag followed only by spaces and tabs. Per `CommonMark` §4.6 type 7, raw-text tag names
    /// are excluded only for open tags, not closing tags.
    fn is_complete_tag_tail(is_closing: bool, name: &str, tail: &str) -> bool {
        let bytes = tail.as_bytes();
        let index = if is_closing {
            Self::skip_spaces_and_tabs(bytes, 0)
        } else {
            if Self::is_raw_text_tag(name) {
                return false;
            }
            let mut index = 0;
            loop {
                let before = index;
                index = Self::skip_spaces_and_tabs(bytes, index);
                if matches!(bytes.get(index), Some(b'/' | b'>')) {
                    break;
                }
                if index == before {
                    return false;
                }
                let Some(end) = Self::attribute_end(bytes, index) else {
                    return false;
                };
                index = end;
            }
            if bytes.get(index) == Some(&b'/') {
                index += 1;
            }
            index
        };
        bytes.get(index) == Some(&b'>')
            && bytes
                .get(index + 1..)
                .is_some_and(|rest| rest.iter().all(|byte| matches!(byte, b' ' | b'\t')))
    }

    /// The index after the spaces and tabs of `bytes` from `index` on.
    fn skip_spaces_and_tabs(bytes: &[u8], mut index: usize) -> usize {
        while matches!(bytes.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        index
    }

    /// The index after the attribute of `bytes` at `index`: a name of letters, digits and
    /// `_.:-` that starts with a letter, `_` or `:`, and then, if a `=` follows it, the
    /// value; `None` when there is no attribute there.
    fn attribute_end(bytes: &[u8], mut index: usize) -> Option<usize> {
        if !bytes
            .get(index)
            .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'_' | b':'))
        {
            return None;
        }
        while bytes.get(index).is_some_and(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'-')
        }) {
            index += 1;
        }
        let equals = Self::skip_spaces_and_tabs(bytes, index);
        if bytes.get(equals) != Some(&b'=') {
            return Some(index);
        }
        let value = Self::skip_spaces_and_tabs(bytes, equals + 1);
        let first = *bytes.get(value)?;
        if matches!(first, b'"' | b'\'') {
            let inner = bytes.get(value + 1..)?;
            let length = inner.iter().position(|&byte| byte == first)?;
            return Some(value + 1 + length + 1);
        }
        let length = bytes
            .get(value..)?
            .iter()
            .take_while(|byte| {
                !matches!(
                    byte,
                    b' ' | b'\t' | b'"' | b'\'' | b'=' | b'<' | b'>' | b'`'
                )
            })
            .count();
        (length > 0).then_some(value + length)
    }
}

/// Compares a lowercase ASCII tag name against `candidate` without regard to ASCII case.
fn cmp_lowercase_to_ascii(lowercase_tag: &str, candidate: &str) -> Ordering {
    lowercase_tag
        .bytes()
        .cmp(candidate.bytes().map(|byte| byte.to_ascii_lowercase()))
}

/// What ends an HTML block that is not ended by a blank line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlCloser {
    /// `</script>`, `</pre>`, `</style>` or `</textarea>`, in any case and with optional
    /// spaces or tabs before `>`, for a block that starts with one of the tags.
    RawText,
    /// `-->`, for a comment, `<!--`.
    Comment,
    /// `?>`, for a processing instruction, `<?`.
    Instruction,
    /// `>`, for a declaration, `<!` and a letter.
    Declaration,
    /// `]]>`, for `<![CDATA[`.
    CData,
}

impl HtmlCloser {
    /// Whether `line_text` has this closer anywhere in it.
    fn is_in(self, line_text: &str) -> bool {
        match self {
            Self::RawText => {
                let bytes = line_text.as_bytes();
                memchr_iter(b'<', bytes).any(|pos| {
                    let Some(rest) = bytes
                        .get(pos + 1..)
                        .and_then(|after| after.strip_prefix(b"/"))
                    else {
                        return false;
                    };
                    RAW_TEXT_TAGS.iter().any(|tag| {
                        let tag_bytes = tag.as_bytes();
                        let Some(after_name) = rest
                            .get(..tag_bytes.len())
                            .filter(|name| name.eq_ignore_ascii_case(tag_bytes))
                            .and_then(|_| rest.get(tag_bytes.len()..))
                        else {
                            return false;
                        };
                        let after_ws = HtmlBlock::skip_spaces_and_tabs(after_name, 0);
                        after_name.get(after_ws) == Some(&b'>')
                    })
                })
            }
            Self::Comment => line_text.contains("-->"),
            Self::Instruction => line_text.contains("?>"),
            Self::Declaration => line_text.contains('>'),
            Self::CData => line_text.contains("]]>"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BLOCK_TAGS, HtmlBlock, HtmlCloser};

    #[test]
    fn block_tags_are_sorted_in_lowercase_ascii() {
        assert!(BLOCK_TAGS.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(
            BLOCK_TAGS
                .iter()
                .all(|tag| tag.bytes().all(|byte| !byte.is_ascii_uppercase()))
        );
    }

    #[test]
    fn only_a_block_with_a_closer_has_one_in_a_line() {
        let comment = HtmlBlock::Until(HtmlCloser::Comment);
        assert!(comment.has_explicit_closer_in("text -->"));
        assert!(!comment.has_explicit_closer_in("text"));
        let raw = HtmlBlock::Until(HtmlCloser::RawText);
        assert!(raw.has_explicit_closer_in("end </PRE> after"));
        assert!(raw.has_explicit_closer_in("end </script > after"));
        assert!(raw.has_explicit_closer_in("end </script\t> after"));
        assert!(!raw.has_explicit_closer_in("</scripting>"));
        assert!(!raw.has_explicit_closer_in("</script\u{00a0}>"));
        assert!(!raw.has_explicit_closer_in("</div>"));
        for line in ["", "-->", "</div>", "?>", ">"] {
            assert!(
                !HtmlBlock::UntilBlank.has_explicit_closer_in(line),
                "{line:?}"
            );
        }
    }

    #[test]
    fn complete_tag_opens_a_block_only_when_allowed() {
        let tag = "<span class=\"x\">";
        assert_eq!(HtmlBlock::open(tag, true), Some(HtmlBlock::UntilBlank));
        assert_eq!(HtmlBlock::open(tag, false), None);
        assert_eq!(HtmlBlock::open("<div>", false), Some(HtmlBlock::UntilBlank));
        assert_eq!(
            HtmlBlock::open("<div-x>", true),
            Some(HtmlBlock::UntilBlank)
        );
        assert_eq!(HtmlBlock::open("<div-x>", false), None);
        assert_eq!(HtmlBlock::open("<script/>", true), None);
        assert_eq!(HtmlBlock::open("</pre>", true), Some(HtmlBlock::UntilBlank));
        assert_eq!(HtmlBlock::open("</pre>", false), None);
        assert_eq!(
            HtmlBlock::open("</script >", true),
            Some(HtmlBlock::UntilBlank)
        );
        assert_eq!(
            HtmlBlock::open("<!--", false),
            Some(HtmlBlock::Until(HtmlCloser::Comment))
        );
    }
}
