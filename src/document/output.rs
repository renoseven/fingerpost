// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Formatting, budgeting, reading excerpts, and shared cross-command business reports for
//! output: rendering options ([`RenderOptions`], [`LineNumbering`]), decimal formatting,
//! record lines, output-size accounting against the limit, source excerpts read back on
//! demand, whole-file / scope / invalid-fingerprint business failures, and fingerprint
//! verification reports.
//!
//! Dependencies inside this module are one-way: `record` uses root `DecimalInt`, `budget` and
//! `excerpt` use `record` and root `RenderOptions` / `LineNumbering`, neither `record` nor
//! `budget` knows `excerpt`, `excerpt` reads only through `LayoutReader`, and `report` /
//! `fingerprint_check` sit atop these primitives.

mod budget;
mod excerpt;
mod fingerprint_check;
mod record;
mod report;

pub use budget::{Budget, Budgeted};
pub use excerpt::{Excerpt, ExcerptBuffers, ExcerptReader, ExcerptRun};
pub use fingerprint_check::{FingerprintCheck, FingerprintCheckReader, VerifyFailure};
pub use record::{
    AppliedCounts, FileLabel, MismatchKind, OmittedCounts, ParentState, Record, RecordKind,
    RecordSink, RecordSubject, SizedSection,
};
pub use report::{FileFailure, HeadingNotUnique, InvalidFingerprint, ScopeHeadingNotFound};

use std::fmt;
use std::num::NonZeroU64;

use bitflags::bitflags;

use crate::document::layout::{LineNumber, LineRange};

/// How a call writes its output: the limit of the whole output, if any, and whether it takes
/// the brief form (`-b`) and puts line numbers before the lines of the file (`-n`).
///
/// `RenderOptions::new()` is the default: no limit, not brief, no line numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RenderOptions {
    limit: Option<NonZeroU64>,
    flags: RenderFlags,
}

impl RenderOptions {
    /// No limit, not brief, no line numbers.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the UTF-8 byte limit for one output; `None` and `Some(0)` set none.
    #[must_use]
    pub fn limit(mut self, limit: Option<u64>) -> Self {
        self.limit = limit.and_then(NonZeroU64::new);
        self
    }

    /// Sets whether the output takes the brief form.
    #[must_use]
    pub fn brief(mut self, brief: bool) -> Self {
        self.flags.set(RenderFlags::BRIEF, brief);
        self
    }

    /// Sets whether each line of the file is written after its number and a colon.
    #[must_use]
    pub fn line_number(mut self, line_number: bool) -> Self {
        self.flags.set(RenderFlags::LINE_NUMBER, line_number);
        self
    }

    /// The UTF-8 byte limit for one output; `None` when there is none.
    #[must_use]
    pub fn size_limit(self) -> Option<NonZeroU64> {
        self.limit
    }

    /// Whether the output takes the brief form.
    #[must_use]
    pub fn is_brief(self) -> bool {
        self.flags.contains(RenderFlags::BRIEF)
    }

    /// Whether each line of the file is written after its number and a colon.
    #[must_use]
    pub fn has_line_numbers(self) -> bool {
        self.flags.contains(RenderFlags::LINE_NUMBER)
    }
}

bitflags! {
    /// The switches of `RenderOptions`; empty is neither.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    struct RenderFlags: u8 {
        /// The brief form, `-b`.
        const BRIEF = 1;
        /// Line numbers before the lines of the file, `-n`.
        const LINE_NUMBER = 1 << 1;
    }
}

/// What a line of the file is written after: nothing, or its number, a colon or a hyphen, and
/// a space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineNumbering {
    /// No line number.
    None,
    /// The number, a colon and a space, as `find -n` writes its hit lines and `read -n` every
    /// line.
    ColonSpace,
    /// The number, a hyphen and a space, as `find -n` writes a line around a hit and a check a
    /// line that did not change next to one that did.
    HyphenSpace,
}

impl LineNumbering {
    /// Whether a line number is written.
    #[must_use]
    pub fn is_numbered(self) -> bool {
        self != Self::None
    }

    /// The bytes written before line `number`: its decimal digits, a colon or a hyphen, and
    /// the space.
    #[must_use]
    pub fn prefix_len(self, number: LineNumber) -> u64 {
        match self {
            Self::None => 0,
            Self::ColonSpace | Self::HyphenSpace => {
                DecimalInt::from(number.as_u32()).output_len() as u64 + 2
            }
        }
    }

    /// The bytes written before line `number`, as `usize`.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "lib.rs asserts 64-bit usize, so a u64 prefix length fits"
    )]
    pub fn prefix_len_usize(self, number: LineNumber) -> usize {
        self.prefix_len(number) as usize
    }

    /// The bytes written before each of `lines`, summed.
    #[must_use]
    pub fn prefixes_len(self, lines: LineRange) -> u64 {
        if self == Self::None {
            return 0;
        }
        let start = u64::from(lines.start().as_u32());
        let end = u64::from(lines.end().as_u32());
        let mut total = 0_u64;
        let mut lo = 1_u64;
        let mut width = 3_u64;
        while lo <= end {
            let hi = lo * 10 - 1;
            if hi >= start {
                let from = start.max(lo);
                let to = end.min(hi);
                total += (to - from + 1) * width;
            }
            lo *= 10;
            width += 1;
        }
        total
    }

    /// The bytes written before each of `lines`, summed, as `usize`.
    ///
    /// The library builds only for 64-bit targets, so the `u64` total fits.
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        reason = "lib.rs asserts 64-bit usize, so a u64 prefix total fits"
    )]
    pub fn prefixes_len_usize(self, lines: LineRange) -> usize {
        self.prefixes_len(lines) as usize
    }

    /// Writes what goes before line `number` in one piece.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_prefix<W: fmt::Write + ?Sized>(
        self,
        out: &mut W,
        number: LineNumber,
    ) -> fmt::Result {
        let suffix: &[u8] = match self {
            Self::None => return Ok(()),
            Self::ColonSpace => b": ",
            Self::HyphenSpace => b"- ",
        };
        DecimalInt::from(number.as_u32()).write_with_suffix(suffix, out)
    }
}

/// The numbering `render_options` asks for: the number, a colon and a space with `-n`, else
/// none.
impl From<RenderOptions> for LineNumbering {
    fn from(render_options: RenderOptions) -> Self {
        if render_options.has_line_numbers() {
            Self::ColonSpace
        } else {
            Self::None
        }
    }
}

/// A count or a line number output writes in decimal: its digits are put into a buffer on the
/// stack, last first, and written in one piece.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalInt(u64);

impl DecimalInt {
    /// The most digits a number has: those of `u64::MAX`.
    const MAX_DIGITS: usize = 20;

    /// The bytes [`DecimalInt::write_into`] writes: the number of digits.
    #[must_use]
    pub fn output_len(self) -> usize {
        self.0.checked_ilog10().unwrap_or_default() as usize + 1
    }

    /// Writes the digits into `out`.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_into<W: fmt::Write + ?Sized>(self, out: &mut W) -> fmt::Result {
        let mut buf = [0_u8; Self::MAX_DIGITS];
        let first = self.write_digits_before(&mut buf, Self::MAX_DIGITS);
        Self::write_from(out, &buf, first)
    }

    /// Writes this line number followed by `suffix` (at most 2 ASCII bytes, such as `:` /
    /// `: ` / `- `) into `out` in one `write_str` call.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_with_suffix<W: fmt::Write + ?Sized>(
        self,
        suffix: &[u8],
        out: &mut W,
    ) -> fmt::Result {
        debug_assert!(suffix.len() <= 2 && suffix.is_ascii());
        let mut buf = [0_u8; Self::MAX_DIGITS + 2];
        let total_len = Self::MAX_DIGITS + suffix.len();
        if let Some(tail) = buf.get_mut(Self::MAX_DIGITS..total_len) {
            tail.copy_from_slice(suffix);
        }
        let first = self.write_digits_before(&mut buf, Self::MAX_DIGITS);
        Self::write_from(out, buf.get(..total_len).ok_or(fmt::Error)?, first)
    }

    /// Writes the run of lines from this line number through `end` into `out`, in one piece:
    /// `start`, or `start-end` when `end` is another line.
    ///
    /// # Errors
    ///
    /// Returns the error `out` returns.
    pub fn write_range<W: fmt::Write + ?Sized>(self, end: Self, out: &mut W) -> fmt::Result {
        let mut buf = [0_u8; 2 * Self::MAX_DIGITS + 1];
        let mut first = buf.len();
        if self != end {
            first = end.write_digits_before(&mut buf, first);
            first -= 1;
            if let Some(slot) = buf.get_mut(first) {
                *slot = b'-';
            }
        }
        first = self.write_digits_before(&mut buf, first);
        Self::write_from(out, &buf, first)
    }

    /// Writes the decimal digits into `buf` from right to left, ending just before `end`, an
    /// exclusive index, so the last digit is at `end - 1`, and returns the index of the first
    /// digit. `buf` must have room for the digits before `end`.
    fn write_digits_before(self, buf: &mut [u8], end: usize) -> usize {
        let mut index = end;
        let mut value = self.0;
        loop {
            index -= 1;
            let [digit, ..] = (value % 10).to_le_bytes();
            if let Some(slot) = buf.get_mut(index) {
                *slot = b'0' + digit;
            }
            value /= 10;
            if value == 0 {
                return index;
            }
        }
    }

    /// Writes the bytes of `buf` from `first` on into `out`.
    fn write_from<W: fmt::Write + ?Sized>(out: &mut W, buf: &[u8], first: usize) -> fmt::Result {
        let text = buf
            .get(first..)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .ok_or(fmt::Error)?;
        out.write_str(text)
    }
}

impl From<u32> for DecimalInt {
    fn from(value: u32) -> Self {
        Self(u64::from(value))
    }
}

impl From<u64> for DecimalInt {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl From<usize> for DecimalInt {
    fn from(value: usize) -> Self {
        Self(value as u64)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use crate::document::layout::{LineNumber, LineRange};

    use super::{DecimalInt, LineNumbering, RenderFlags, RenderOptions};

    fn written(write: impl FnOnce(&mut String) -> std::fmt::Result) -> String {
        let mut out = String::new();
        write(&mut out).unwrap();
        out
    }

    #[test]
    fn render_options_new_equals_default() {
        let new = RenderOptions::new();
        let default = RenderOptions::default();
        assert_eq!(new, default);
        assert_eq!(new.size_limit(), None);
        assert!(!new.is_brief());
        assert!(!new.has_line_numbers());
        assert_eq!(new.flags, RenderFlags::empty());
    }

    #[test]
    fn limit_zero_and_none_set_no_limit() {
        assert_eq!(RenderOptions::new().limit(Some(0)).size_limit(), None);
        assert_eq!(RenderOptions::new().limit(None).size_limit(), None);
    }

    #[test]
    fn chaining_sets_the_limit_and_both_switches() {
        let options = RenderOptions::new()
            .limit(Some(8))
            .brief(true)
            .line_number(true);
        assert_eq!(options.size_limit(), NonZeroU64::new(8));
        assert!(options.is_brief());
        assert!(options.has_line_numbers());
        assert_eq!(options.flags, RenderFlags::BRIEF | RenderFlags::LINE_NUMBER);
    }

    #[test]
    fn line_numbers_number_with_a_colon_and_a_space() {
        assert_eq!(
            LineNumbering::from(RenderOptions::new()),
            LineNumbering::None
        );
        assert_eq!(
            LineNumbering::from(RenderOptions::new().line_number(true)),
            LineNumbering::ColonSpace
        );
    }

    #[test]
    fn hyphen_numbering_writes_the_number_a_hyphen_and_a_space_and_counts_them() {
        let number = LineNumber::new(125).unwrap();
        let mut written_text = String::new();
        LineNumbering::HyphenSpace
            .write_prefix(&mut written_text, number)
            .unwrap();
        assert_eq!(written_text, "125- ");
        assert_eq!(LineNumbering::HyphenSpace.prefix_len(number), 5);
        let lines = LineRange::new(LineNumber::new(8).unwrap(), LineNumber::new(12).unwrap());
        assert_eq!(
            LineNumbering::HyphenSpace.prefixes_len(lines.unwrap()),
            "8- 9- 10- 11- 12- ".len() as u64
        );
        assert!(LineNumbering::HyphenSpace.is_numbered());
    }

    #[test]
    fn decimal_int_writes_the_digits_and_counts_them() {
        for value in [0, 7, 10, 99, 1_000_000, u64::MAX] {
            let decimal = DecimalInt::from(value);
            let digits = written(|out| decimal.write_into(out));
            assert_eq!(digits, value.to_string());
            assert_eq!(decimal.output_len(), digits.len());
        }
    }

    #[test]
    fn decimal_int_writes_digits_right_to_left_before_the_end_and_returns_the_first() {
        for (value, digits) in [
            (0_u64, "0"),
            (7, "7"),
            (10, "10"),
            (u64::MAX, "18446744073709551615"),
        ] {
            let mut buf = [b'x'; DecimalInt::MAX_DIGITS + 2];
            let end = DecimalInt::MAX_DIGITS + 1;
            let first = DecimalInt::from(value).write_digits_before(&mut buf, end);
            assert_eq!(first, end - digits.len(), "{value}");
            assert_eq!(&buf[first..end], digits.as_bytes(), "{value}");
            assert!(buf[..first].iter().all(|&byte| byte == b'x'), "{value}");
            assert_eq!(buf[end], b'x', "{value}");
        }
        let mut full = [0_u8; DecimalInt::MAX_DIGITS];
        let first =
            DecimalInt::from(u64::MAX).write_digits_before(&mut full, DecimalInt::MAX_DIGITS);
        assert_eq!(first, 0);
        assert_eq!(&full, u64::MAX.to_string().as_bytes());
    }

    #[test]
    fn decimal_int_writes_zero_and_the_largest_number_in_every_form() {
        assert_eq!(written(|out| DecimalInt::from(0_u64).write_into(out)), "0");
        assert_eq!(DecimalInt::from(0_u64).output_len(), 1);
        assert_eq!(
            written(|out| DecimalInt::from(u64::MAX).write_into(out)),
            u64::MAX.to_string()
        );
        assert_eq!(DecimalInt::from(u64::MAX).output_len(), 20);
        assert_eq!(
            written(|out| DecimalInt::from(0_u32).write_with_suffix(b":", out)),
            "0:"
        );
        assert_eq!(
            written(|out| DecimalInt::from(u64::MAX).write_with_suffix(b":", out)),
            format!("{}:", u64::MAX)
        );
        assert_eq!(
            written(|out| DecimalInt::from(u64::MAX).write_with_suffix(b"- ", out)),
            format!("{}- ", u64::MAX)
        );
        assert_eq!(
            written(|out| DecimalInt::from(0_u32).write_range(DecimalInt::from(1_u32), out)),
            "0-1"
        );
        assert_eq!(
            written(|out| {
                DecimalInt::from(u64::MAX).write_range(DecimalInt::from(u64::MAX), out)
            }),
            u64::MAX.to_string()
        );
        assert_eq!(
            written(|out| DecimalInt::from(1_u64).write_range(DecimalInt::from(u64::MAX), out)),
            format!("1-{}", u64::MAX)
        );
        assert_eq!(
            written(|out| {
                DecimalInt::from(u64::MAX - 1).write_range(DecimalInt::from(u64::MAX), out)
            }),
            format!("{}-{}", u64::MAX - 1, u64::MAX)
        );
    }

    #[test]
    fn decimal_int_writes_a_line_prefix_and_a_span_in_one_piece() {
        let prefix = written(|out| DecimalInt::from(u32::MAX).write_with_suffix(b": ", out));
        assert_eq!(prefix, format!("{}: ", u32::MAX));
        let one = written(|out| DecimalInt::from(5_u32).write_range(DecimalInt::from(5_u32), out));
        assert_eq!(one, "5");
        let range =
            written(|out| DecimalInt::from(9_u32).write_range(DecimalInt::from(u32::MAX), out));
        assert_eq!(range, format!("9-{}", u32::MAX));
    }
}
