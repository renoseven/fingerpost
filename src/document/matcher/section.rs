// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pointing at a section by fingerprint or heading and finding where it lands.

use crate::base::escape::Escape;
use crate::document::fingerprint::{Fingerprint, FingerprintError, FingerprintMatch};
use crate::document::format::FileFormat;
use crate::document::layout::{Layout, ScanPlan, Section, SectionSummary};
use crate::document::syntax::{FINGERPRINT_PREFIX, SECTION_RECORD_KEYS};

use super::heading::{HeadingMatch, HeadingTarget};

/// A section pointed at by a heading or a decoded fingerprint. Internal payloads stay sealed
/// inside `matcher` so callers interact through [`SectionTarget`] methods and [`SectionMatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionTarget<'a> {
    kind: SectionTargetKind<'a>,
}

impl<'a> SectionTarget<'a> {
    /// Explicit prefix marking a fingerprint argument.
    pub const FINGERPRINT_PREFIX: &'static str = FINGERPRINT_PREFIX;

    /// An argument that names a section: after `fp=` a fingerprint, with the heading of its
    /// section if one is written after it, and nothing else; bare, the same when its first
    /// word decodes as a fingerprint, else a heading in format `format`, unless its first word
    /// has fingerprint shape (at least as many capitalized words as the shortest fingerprint),
    /// so that a fingerprint copied wrong—with or without a trailing heading—is reported as
    /// one rather than falling back to a heading search.
    ///
    /// # Errors
    ///
    /// Returns the reason the fingerprint cannot be decoded.
    pub fn parse(text: &'a str, format: FileFormat) -> Result<Self, FingerprintError> {
        let trimmed = text.trim();
        if let Some(words) = trimmed.strip_prefix(Self::FINGERPRINT_PREFIX) {
            return Self::parse_fingerprint(words, format);
        }
        let (first_word, _) = Self::split_record_tail(trimmed);
        match Self::parse_fingerprint(trimmed, format) {
            Ok(target) => Ok(target),
            Err(reason) if Fingerprint::has_fingerprint_shape(first_word) => Err(reason),
            Err(_) => Ok(Self {
                kind: SectionTargetKind::Heading(HeadingTarget::new(text, format)),
            }),
        }
    }

    /// Whether this target names a section by fingerprint.
    #[must_use]
    pub fn is_fingerprint(&self) -> bool {
        matches!(self.kind, SectionTargetKind::Fingerprint(_))
    }

    /// The requested heading text as written, or `None` for a fingerprint target.
    #[must_use]
    pub fn heading_text(&self) -> Option<&'a str> {
        match &self.kind {
            SectionTargetKind::Heading(heading) => Some(heading.text()),
            SectionTargetKind::Fingerprint(_) => None,
        }
    }

    /// The scan plan columns needed to resolve this section target.
    #[must_use]
    pub fn scan_plan(&self) -> ScanPlan {
        match &self.kind {
            SectionTargetKind::Heading(_) => ScanPlan::NORMALIZED_HEADINGS,
            SectionTargetKind::Fingerprint(target) => target.scan_plan(),
        }
    }

    /// Where the section lands on `layout` for `read`: a heading as [`HeadingTarget::resolve`]
    /// gives (without fuzzy similarity search), or a fingerprint as
    /// [`FingerprintTarget::verify`] finds it.
    #[must_use]
    pub fn resolve<'l>(&'l self, layout: &'l Layout) -> SectionMatch<'l> {
        match &self.kind {
            SectionTargetKind::Heading(heading) => SectionMatch::Heading {
                requested: heading.text(),
                heading_match: heading.resolve(layout),
            },
            SectionTargetKind::Fingerprint(target) => SectionMatch::Fingerprint {
                fingerprint: target.fingerprint(),
                fingerprint_match: target.verify(layout),
            },
        }
    }

    /// Where the section lands as a single search/edit scope on `layout`: a heading as
    /// [`HeadingTarget::resolve_scope`] gives (without fuzzy similarity search), or a
    /// fingerprint as [`FingerprintTarget::verify`] finds it.
    #[must_use]
    pub fn resolve_scope<'l>(&'l self, layout: &'l Layout) -> SectionMatch<'l> {
        match &self.kind {
            SectionTargetKind::Heading(heading) => SectionMatch::Heading {
                requested: heading.text(),
                heading_match: heading.resolve_scope(layout),
            },
            SectionTargetKind::Fingerprint(target) => SectionMatch::Fingerprint {
                fingerprint: target.fingerprint(),
                fingerprint_match: target.verify(layout),
            },
        }
    }

    /// On-demand single closest heading for a missed heading target; `None` for a fingerprint
    /// target or when no heading reaches the similarity threshold.
    #[must_use]
    pub fn closest_section<'l>(&self, layout: &'l Layout) -> Option<Section<'l>> {
        match &self.kind {
            SectionTargetKind::Heading(heading) => heading.closest_section(layout),
            SectionTargetKind::Fingerprint(_) => None,
        }
    }

    /// On-demand up to `limit` closest headings for a missed heading target; empty for a
    /// fingerprint target.
    #[must_use]
    pub fn closest_sections<'l>(&self, layout: &'l Layout, limit: usize) -> Vec<Section<'l>> {
        match &self.kind {
            SectionTargetKind::Heading(heading) => heading.closest_sections(layout, limit),
            SectionTargetKind::Fingerprint(_) => Vec::new(),
        }
    }

    /// A fingerprint requested explicitly, with no heading fallback: its words, then, after
    /// whitespace, what its record writes after them (`state=`, `parent=`, `path=`), which
    /// are skipped, and the heading of its section in format `format`, which the section it
    /// finds must have.
    fn parse_fingerprint(text: &'a str, format: FileFormat) -> Result<Self, FingerprintError> {
        let (words, heading) = Self::split_record_tail(text);
        Ok(Self {
            kind: SectionTargetKind::Fingerprint(Box::new(FingerprintTarget {
                fingerprint: words.parse()?,
                heading: heading.map(|heading| HeadingTarget::new(heading, format)),
            })),
        })
    }

    /// The words of `text` before its first whitespace, and what is left after the record
    /// keys that follow them, `None` when nothing is.
    fn split_record_tail(text: &'a str) -> (&'a str, Option<&'a str>) {
        let text = text.trim();
        let Some((words, mut rest)) = text.split_once(char::is_whitespace) else {
            return (text, None);
        };
        loop {
            rest = rest.trim_start();
            let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            if !SECTION_RECORD_KEYS.iter().any(|key| token.starts_with(key)) {
                break;
            }
            rest = after;
        }
        (words, (!rest.is_empty()).then_some(rest))
    }
}

impl From<Fingerprint> for SectionTarget<'static> {
    fn from(fingerprint: Fingerprint) -> Self {
        Self {
            kind: SectionTargetKind::Fingerprint(Box::new(FingerprintTarget {
                fingerprint,
                heading: None,
            })),
        }
    }
}

/// Internal representation of [`SectionTarget`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum SectionTargetKind<'a> {
    /// A heading.
    Heading(HeadingTarget<'a>),
    /// Words that decode as a fingerprint, with the heading written after them if any: found
    /// by it, and by nothing else when it is not.
    Fingerprint(
        /// The fingerprint and its heading, boxed: a fingerprint is far larger than a heading.
        Box<FingerprintTarget<'a>>,
    ),
}

/// A fingerprint pointed at, and the heading written after it, as its record writes the
/// heading of its section, which the section it finds must have.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FingerprintTarget<'a> {
    fingerprint: Fingerprint,
    heading: Option<HeadingTarget<'a>>,
}

impl FingerprintTarget<'_> {
    /// The fingerprint.
    #[must_use]
    fn fingerprint(&self) -> &Fingerprint {
        &self.fingerprint
    }

    /// What the scan builds to check it: what checking the fingerprint reads, and with a
    /// heading the headings' normalized text, to be compared with it.
    #[must_use]
    fn scan_plan(&self) -> ScanPlan {
        if self.heading.is_some() {
            Fingerprint::SCAN_PLAN | ScanPlan::NORMALIZED_HEADINGS
        } else {
            Fingerprint::SCAN_PLAN
        }
    }

    /// Returns the result of [`Fingerprint::verify`] unless the supplied heading
    /// fails to name the matched section, in which case the result is `NotFound`.
    #[must_use]
    fn verify<'l>(&self, layout: &'l Layout) -> FingerprintMatch<'l> {
        let found = self.fingerprint.verify(layout);
        let Some(heading) = &self.heading else {
            return found;
        };
        match &found {
            FingerprintMatch::Found(section)
                if !Self::heading_matches_section(heading, &section.section()) =>
            {
                tracing::info!("fingerprint heading names another section");
                FingerprintMatch::NotFound
            }
            FingerprintMatch::Found(_)
            | FingerprintMatch::NotUnique(_)
            | FingerprintMatch::NotFound => found,
        }
    }

    /// Whether `heading` names `section`: it matches the section's printed record label, or
    /// lands on the section as a heading (checked without running fuzzy similarity search).
    fn heading_matches_section(heading: &HeadingTarget<'_>, section: &Section<'_>) -> bool {
        let matches_label = SectionSummary::with_minimal_path(section)
            .label()
            .is_some_and(|label| {
                let escaped = label.escape();
                if escaped.is_verbatim() {
                    label == heading.text()
                } else {
                    escaped.to_string() == heading.text()
                }
            });
        matches_label || heading.matches_section(section)
    }
}

/// Where a section pointed at lands on the layout; by fingerprint, with the fingerprint.
#[derive(Debug, Clone)]
pub enum SectionMatch<'a> {
    /// By heading: the heading text as written and where it lands.
    Heading {
        /// The requested heading text as written.
        requested: &'a str,
        /// Where the heading lands.
        heading_match: HeadingMatch<'a>,
    },
    /// By fingerprint: the fingerprint, and what checking it found.
    Fingerprint {
        /// The fingerprint pointed at.
        fingerprint: &'a Fingerprint,
        /// Its one section, or why checking found no one section.
        fingerprint_match: FingerprintMatch<'a>,
    },
}

#[cfg(test)]
mod tests {
    use crate::document::fingerprint::{
        Fingerprint, FingerprintError, FingerprintMatch, FingerprintState,
    };
    use crate::document::format::FileFormat;
    use crate::document::layout::{Layout, LineNumber, ScanPlan};
    use crate::document::matcher::heading::HeadingMatch;
    use crate::document::matcher::section::{SectionMatch, SectionTarget};
    use crate::document::output::{ParentState, Record, RecordKind};

    const DOC: &str = "\
# Intro
intro body

## Basics
basics body

## Daily
daily body
";

    fn scan(text: &str) -> Layout {
        crate::document::fixture::scan_utf8(
            text.as_bytes(),
            FileFormat::Markdown,
            ScanPlan::HEADINGS
                | ScanPlan::PREFIX_HASHES
                | ScanPlan::NORMALIZED_HEADINGS
                | ScanPlan::OUTPUT_BYTES,
        )
    }

    fn fp_of_line(layout: &Layout, line: u32) -> Fingerprint {
        let section = layout
            .section_starting_at(LineNumber::new(line).unwrap())
            .unwrap();
        Fingerprint::from_section(&section).unwrap()
    }

    #[test]
    fn section_target_parses_headings_bare_fingerprints_prefixed_fingerprints_and_record_tails() {
        let layout = scan(DOC);
        let fp = fp_of_line(&layout, 7).to_string();

        let heading = SectionTarget::parse("Daily", FileFormat::Markdown).unwrap();
        assert!(!heading.is_fingerprint());
        assert_eq!(heading.heading_text(), Some("Daily"));
        assert_eq!(heading.scan_plan(), ScanPlan::NORMALIZED_HEADINGS);

        let bare = SectionTarget::parse(&fp, FileFormat::Markdown).unwrap();
        assert!(bare.is_fingerprint());
        assert_eq!(bare.heading_text(), None);
        assert_eq!(bare.scan_plan(), Fingerprint::SCAN_PLAN);

        let tail_input = format!("  fp={fp} state=moved parent=different path=ambiguous ## Daily");
        let with_tail = SectionTarget::parse(&tail_input, FileFormat::Markdown).unwrap();
        assert!(with_tail.is_fingerprint());
        assert_eq!(
            with_tail.scan_plan(),
            Fingerprint::SCAN_PLAN | ScanPlan::NORMALIZED_HEADINGS
        );
        assert!(matches!(
            with_tail.resolve(&layout),
            SectionMatch::Fingerprint {
                fingerprint_match: FingerprintMatch::Found(_),
                ..
            }
        ));
    }

    #[test]
    fn mistyped_bare_fingerprint_with_or_without_heading_is_rejected_not_treated_as_heading() {
        let layout = scan(DOC);
        let fp = fp_of_line(&layout, 7).to_string();
        let bad_fp = format!("Zzz{fp}");
        assert!(matches!(
            SectionTarget::parse(&bad_fp, FileFormat::Markdown),
            Err(FingerprintError::UnknownWord)
        ));
        assert!(matches!(
            SectionTarget::parse(&format!("{bad_fp} ## Daily"), FileFormat::Markdown),
            Err(FingerprintError::UnknownWord)
        ));
        assert!(matches!(
            SectionTarget::parse("fp=NotAFingerprint", FileFormat::Markdown),
            Err(FingerprintError::UnknownWord)
        ));
    }

    /// A heading that names another section invalidates the fingerprint match.
    #[test]
    fn fingerprint_with_mismatched_heading_resolves_to_not_found_per_spec() {
        let layout = scan(DOC);
        let daily_fp = fp_of_line(&layout, 7).to_string();

        let matched_input = format!("fp={daily_fp} ## Daily");
        let matched = SectionTarget::parse(&matched_input, FileFormat::Markdown).unwrap();
        assert!(matches!(
            matched.resolve(&layout),
            SectionMatch::Fingerprint {
                fingerprint_match: FingerprintMatch::Found(_),
                ..
            }
        ));

        let mismatched_input = format!("fp={daily_fp} ## Basics");
        let mismatched = SectionTarget::parse(&mismatched_input, FileFormat::Markdown).unwrap();
        assert!(matches!(
            mismatched.resolve(&layout),
            SectionMatch::Fingerprint {
                fingerprint_match: FingerprintMatch::NotFound,
                ..
            }
        ));
    }

    #[test]
    fn section_target_resolves_scope_and_computes_closest_headings_on_demand() {
        let layout = scan(DOC);
        let miss = SectionTarget::parse("Dailz", FileFormat::Markdown).unwrap();
        assert!(matches!(
            miss.resolve_scope(&layout),
            SectionMatch::Heading {
                heading_match: HeadingMatch::NotFound,
                ..
            }
        ));
        let closest = miss.closest_section(&layout).unwrap();
        assert_eq!(closest.heading().unwrap().text(), "## Daily");
        assert_eq!(miss.closest_sections(&layout, 2).len(), 1);
    }

    /// `SectionTarget::parse` skips every key `Record` writes between `fp=` and the
    /// section label.
    #[test]
    fn section_target_parses_record_tail_written_by_output_record() {
        let layout = scan(DOC);
        let fp = fp_of_line(&layout, 7);
        let words = fp.to_words();
        let record = Record {
            fingerprint: Some(&words),
            state: Some(FingerprintState::Moved),
            parent: Some(ParentState::Different),
            is_path_ambiguous: true,
            label: Some("## Daily"),
            ..Record::new(RecordKind::Section)
        };
        let rendered = record.to_string();
        let (_, from_fp) = rendered.split_once("fp=").unwrap();
        let arg = format!("fp={}", from_fp.trim_end());
        let parsed = SectionTarget::parse(&arg, FileFormat::Markdown).unwrap();
        assert!(matches!(
            parsed.resolve(&layout),
            SectionMatch::Fingerprint {
                fingerprint_match: FingerprintMatch::Found(_),
                ..
            }
        ));
    }
}
