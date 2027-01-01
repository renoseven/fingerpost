// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Low-level matching engines shared across the target types: literal substring/multi-pattern
//! search, Unicode-aware regular expressions, loose-whitespace matching, and fuzzy similarity.

mod fuzzy;
mod literal;
mod loose_whitespace;
mod regex;

pub use self::regex::{PatternFlags, RegexCompileError, RegexMatcher, escape_regex_literal};
pub use fuzzy::{FuzzyIndex, FuzzyScratch};
pub use literal::{
    CaseMatch, CaseProbe, CaseProbeStatus, LiteralMatcher, WRAPPABLE_WHITESPACE, contains_crlf,
    for_each_crlf,
};
pub use loose_whitespace::{LooseWhitespaceMatcher, MatchCompleteness};
