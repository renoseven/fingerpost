// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The places a caller points at, one way of pointing each, and where they land on the
//! layout: a heading, by three levels of comparison, with on-demand closest-heading
//! suggestions when it lands on nothing; a section, by heading or fingerprint; lines by
//! number, landing on the lines they name now; the patterns of a find, literal or regular
//! expressions, found as the scan goes, with their unescaped forms; and the text of an edit,
//! found as the scan goes as given, with its whitespace taken loosely and without line
//! labels, with the lines most like it when it is found nowhere. The low-level matching
//! engines stay inside `engine`, and so does the error of a regular expression that does not
//! compile.

mod engine;
mod heading;
mod lines;
mod patterns;
mod section;
mod text;

pub use crate::error::MatcherError;
pub use engine::PatternFlags;
pub use heading::HeadingMatch;
pub use lines::{LinesMatch, LinesTarget};
pub use patterns::{CaseMatch, CaseProbeStatus, PatternMatch, PatternOccurrence, Patterns};
pub use section::{SectionMatch, SectionTarget};
pub use text::{ChunkSearchText, LineLabels, MatchedText, TextMatch, TextOccurrence, TextTarget};
