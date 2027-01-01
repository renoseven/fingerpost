// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Fingerprint-only `read` verification: resolves each unique fingerprint target once per
//! file version, avoids `ScanPlan::ROOT_BLOCKS` unless a missing fingerprint on a cached plain
//! text file needs them, upgrades at most once while reusing same-version conclusions, and
//! re-verifies automatically if the file version changes before the upgrade completes.

use crate::document::fingerprint::{Fingerprint, FingerprintMatch, FingerprintState};
use crate::document::layout::{Layout, LayoutVersion, ScanPlan};
use crate::document::matcher::{SectionMatch, SectionTarget};
use crate::document::output::{FingerprintCheck, RenderOptions};
use crate::document::view::DocumentView;

use super::composer::{ReadComposer, SelectedContent};
use crate::error::Error;

/// A fingerprint-only read. Uses Plan B (`SCAN_PLAN | OUTPUT_BYTES`, without `ROOT_BLOCKS`) on
/// non-brief reads and `SCAN_PLAN` alone on brief reads, verifying each unique target once per
/// file version and upgrading at most once when an extra column is strictly required.
#[derive(Debug, Clone, Copy)]
pub struct Verifier<'a> {
    view: DocumentView<'a>,
    targets: &'a [SectionTarget<'a>],
    depth: Option<usize>,
}

impl<'a> Verifier<'a> {
    /// Borrows the open document, the fingerprint targets in request order, and the outline
    /// depth.
    #[must_use]
    pub fn new(
        view: DocumentView<'a>,
        targets: &'a [SectionTarget<'a>],
        depth: Option<usize>,
    ) -> Self {
        Self {
            view,
            targets,
            depth,
        }
    }

    /// Checks the fingerprint targets on the minimal sufficient layout and returns the composed
    /// [`SelectedContent`].
    ///
    /// # Errors
    ///
    /// Returns the file or counting error if scanning or reading the result fails.
    pub fn run(self, render_options: RenderOptions) -> Result<SelectedContent, Error> {
        let base_plan = self.base_plan();
        let initial_plan = if render_options.is_brief() {
            base_plan
        } else {
            // Count output bytes on the first scan so changed sections do not need
            // another scan just to measure their text.
            base_plan | ScanPlan::OUTPUT_BYTES
        };
        let mut verify_calls = 0usize;
        self.run_starting_from(initial_plan, render_options, &mut verify_calls)
    }

    /// Runs verification starting with `initial_plan`, counting unique target verifications in
    /// `verify_calls` for white-box tests.
    fn run_starting_from(
        self,
        initial_plan: ScanPlan,
        render_options: RenderOptions,
        verify_calls: &mut usize,
    ) -> Result<SelectedContent, Error> {
        let base_plan = self.base_plan();
        let layout = self.view.scan_layout(initial_plan)?;
        let outcome = self.evaluate_on_layout(&layout, base_plan, render_options, verify_calls)?;
        let (needed, held) = match outcome {
            PassOutcome::Done(content) => return Ok(content),
            PassOutcome::Upgrade { needed, held } => (needed, held),
        };
        let upgraded = self.view.scan_layout(needed)?;
        self.compose_after_upgrade(&upgraded, held, render_options, verify_calls)
    }

    /// Minimal columns needed to run `SectionTarget::resolve` for every target in this batch.
    fn base_plan(self) -> ScanPlan {
        self.targets
            .iter()
            .fold(Fingerprint::SCAN_PLAN, |plan, target| {
                plan | target.scan_plan()
            })
    }

    /// Resolves each unique target once on `layout`, then either composes immediately or
    /// captures owned [`FingerprintCheck`] conclusions and requests one targeted upgrade.
    fn evaluate_on_layout(
        self,
        layout: &Layout,
        base_plan: ScanPlan,
        render_options: RenderOptions,
        verify_calls: &mut usize,
    ) -> Result<PassOutcome, Error> {
        let batch = self.resolve_unique(layout, verify_calls);
        let needed = Self::required_plan(base_plan, batch.unique(), render_options);
        if layout.has_plan(needed) {
            let content = self.compose_resolved(layout, &batch, render_options)?;
            return Ok(PassOutcome::Done(content));
        }
        let unique = batch.unique();
        let checks = match batch.order() {
            Some(order) => order
                .iter()
                .map(|&index| {
                    let entry = &unique[index];
                    FingerprintCheck::new(layout, entry.fingerprint, &entry.matched, render_options)
                })
                .collect(),
            None => unique
                .iter()
                .map(|entry| {
                    FingerprintCheck::new(layout, entry.fingerprint, &entry.matched, render_options)
                })
                .collect(),
        };
        Ok(PassOutcome::Upgrade {
            needed,
            held: HeldVerification {
                version: layout.content_version(),
                checks,
            },
        })
    }

    /// Resolves each distinct target in `self.targets` once on `layout`, preserving duplicates
    /// in `order` (only allocated when a duplicate is present) so no target is dropped while no
    /// identical target is verified twice.
    fn resolve_unique<'l>(self, layout: &'l Layout, verify_calls: &mut usize) -> ResolvedBatch<'l>
    where
        'a: 'l,
    {
        if let [target] = self.targets {
            return match target.resolve(layout) {
                SectionMatch::Fingerprint {
                    fingerprint,
                    fingerprint_match,
                } => {
                    *verify_calls += 1;
                    ResolvedBatch::One(ResolvedTarget {
                        target,
                        fingerprint,
                        matched: fingerprint_match,
                    })
                }
                SectionMatch::Heading { .. } => ResolvedBatch::Empty,
            };
        }
        let mut unique: Vec<ResolvedTarget<'l>> = Vec::with_capacity(self.targets.len());
        let mut order: Option<Vec<usize>> = None;
        for target in self.targets {
            if let Some(pos) = unique.iter().position(|seen| seen.target == target) {
                let map = order.get_or_insert_with(|| {
                    let mut initial = Vec::with_capacity(self.targets.len());
                    initial.extend(0..unique.len());
                    initial
                });
                map.push(pos);
                continue;
            }
            if let SectionMatch::Fingerprint {
                fingerprint,
                fingerprint_match,
            } = target.resolve(layout)
            {
                *verify_calls += 1;
                let pos = unique.len();
                unique.push(ResolvedTarget {
                    target,
                    fingerprint,
                    matched: fingerprint_match,
                });
                if let Some(map) = &mut order {
                    map.push(pos);
                }
            }
        }
        ResolvedBatch::Many { unique, order }
    }

    /// Computes the exact columns needed for `unique` matches under `render_options`:
    /// `OUTPUT_BYTES` only when `!is_brief` and at least one target is `Changed`.
    fn required_plan(
        base_plan: ScanPlan,
        unique: &[ResolvedTarget<'_>],
        render_options: RenderOptions,
    ) -> ScanPlan {
        let mut needed = base_plan;
        let needs_output_bytes = !render_options.is_brief()
            && unique.iter().any(|entry| {
                matches!(
                    &entry.matched,
                    FingerprintMatch::Found(section) if section.state() == FingerprintState::Changed
                )
            });
        if needs_output_bytes {
            needed |= ScanPlan::OUTPUT_BYTES;
        }
        needed
    }

    /// Reuses `held.checks` when `layout` has the same content version, or re-verifies all
    /// unique targets on `layout` when the file changed between scans.
    fn compose_after_upgrade(
        self,
        layout: &Layout,
        held: HeldVerification,
        render_options: RenderOptions,
        verify_calls: &mut usize,
    ) -> Result<SelectedContent, Error> {
        let same_version = held
            .version
            .as_ref()
            .zip(layout.content_version().as_ref())
            .is_some_and(|(old, new)| old.matches(new));
        if same_version {
            return ReadComposer::from_view(self.view).compose_checks(
                layout,
                held.checks,
                self.depth,
                render_options,
            );
        }
        self.verify_and_compose(layout, render_options, verify_calls)
    }

    /// Verifies all unique targets on `layout` and composes the result directly (used on
    /// generation change or direct single-layout tests).
    fn verify_and_compose(
        self,
        layout: &Layout,
        render_options: RenderOptions,
        verify_calls: &mut usize,
    ) -> Result<SelectedContent, Error> {
        let batch = self.resolve_unique(layout, verify_calls);
        self.compose_resolved(layout, &batch, render_options)
    }

    /// Composes `SelectedContent` from resolved unique matches in request order.
    fn compose_resolved(
        self,
        layout: &Layout,
        batch: &ResolvedBatch<'_>,
        render_options: RenderOptions,
    ) -> Result<SelectedContent, Error> {
        let composer = ReadComposer::from_view(self.view);
        let unique = batch.unique();
        match batch.order() {
            Some(order) => composer.compose_matched_checks(
                layout,
                order.iter().map(|&idx| {
                    let entry = &unique[idx];
                    (entry.fingerprint, &entry.matched)
                }),
                self.depth,
                render_options,
            ),
            None => composer.compose_matched_checks(
                layout,
                unique
                    .iter()
                    .map(|entry| (entry.fingerprint, &entry.matched)),
                self.depth,
                render_options,
            ),
        }
    }
}

/// Owned conclusions captured on `version` before a layout upgrade, reused directly if the
/// upgraded layout has the same content version and discarded if the file changed in between.
struct HeldVerification {
    version: Option<LayoutVersion>,
    checks: Vec<FingerprintCheck>,
}

/// One resolved unique fingerprint target on a layout.
struct ResolvedTarget<'l> {
    target: &'l SectionTarget<'l>,
    fingerprint: &'l Fingerprint,
    matched: FingerprintMatch<'l>,
}

/// Unique resolved targets on a layout, avoiding a heap allocation for the common single-target
/// request and allocating `order` only when the batch contains duplicates.
enum ResolvedBatch<'l> {
    Empty,
    One(ResolvedTarget<'l>),
    Many {
        unique: Vec<ResolvedTarget<'l>>,
        order: Option<Vec<usize>>,
    },
}

impl<'l> ResolvedBatch<'l> {
    fn unique(&self) -> &[ResolvedTarget<'l>] {
        match self {
            Self::Empty => &[],
            Self::One(single) => std::slice::from_ref(single),
            Self::Many { unique, .. } => unique,
        }
    }

    fn order(&self) -> Option<&[usize]> {
        match self {
            Self::Empty | Self::One(_) => None,
            Self::Many { order, .. } => order.as_deref(),
        }
    }
}

/// Outcome of inspecting a layout in [`Verifier::run_starting_from`].
enum PassOutcome {
    Done(SelectedContent),
    Upgrade {
        needed: ScanPlan,
        held: HeldVerification,
    },
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::num::NonZeroUsize;
    use std::path::Path;

    use crate::Fingerpost;
    use crate::base::worker::WorkerPool;
    use crate::document::ReadOptions;
    use crate::document::checksum::ChecksumError;
    use crate::document::chunk::ChunkPool;
    use crate::document::fingerprint::Fingerprint;
    use crate::document::fixture::{OpenedDocument, WRITTEN_GUIDE, each_render_options};
    use crate::document::format::FileFormat;
    use crate::document::layout::{
        Layout, LayoutOptions, LayoutScanner, LineNumber, ScanPlan, ScanScratchPool,
    };
    use crate::document::matcher::SectionTarget;
    use crate::document::output::RenderOptions;
    use crate::document::selection::SelectedContent;
    use crate::error::Error;

    use super::Verifier;

    const HEADING: &str = "# Kept section";

    fn write_lines(path: &Path, lines: &[&str]) {
        let mut text = lines.join("\n");
        text.push('\n');
        std::fs::write(path, text).unwrap();
    }

    fn scan_file(path: &Path) -> Layout {
        let reader = crate::document::fixture::open_chunk_reader(path, None).unwrap();
        let pool = ChunkPool::new();
        let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
        let options = LayoutOptions {
            format: FileFormat::Markdown,
            plan: ScanPlan::HEADINGS | ScanPlan::PREFIX_HASHES | ScanPlan::OUTPUT_BYTES,
        };
        LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
            .scan(options)
            .unwrap()
    }

    fn section_target(path: &Path, heading_line: u32) -> SectionTarget<'static> {
        SectionTarget::from(section_fingerprint(path, heading_line))
    }

    fn section_fingerprint(path: &Path, heading_line: u32) -> Fingerprint {
        let layout = scan_file(path);
        let section = layout
            .section_starting_at(LineNumber::new(heading_line).unwrap())
            .unwrap();
        Fingerprint::from_section(&section).unwrap()
    }

    fn verification(path: &Path, targets: &[SectionTarget<'_>]) -> SelectedContent {
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(path).unwrap();
        Verifier::new(document.view(), targets, None)
            .run(RenderOptions::new())
            .unwrap()
    }

    #[track_caller]
    fn assert_written(verification: &SelectedContent) {
        let display = verification.to_string();
        let mut direct = String::new();
        verification.write_into(&mut direct).unwrap();
        assert_eq!(direct, display);
        assert_eq!(verification.output_len(), display.len());
    }

    #[test]
    fn selected_content_writes_directly_what_display_writes() {
        let dir = tempfile::TempDir::new().unwrap();
        let other = dir.path().join("other.md");
        std::fs::write(&other, "# Other\nunrelated body\n").unwrap();
        let path = dir.path().join("guide.md");
        std::fs::write(&path, WRITTEN_GUIDE).unwrap();
        let targets = [
            section_target(&path, 4),
            section_target(&path, 8),
            section_target(&other, 1),
        ];
        let edited = WRITTEN_GUIDE.replace("second intro line", "second intro line, edited");
        let changed = format!("inserted line\n{edited}");
        for text in [WRITTEN_GUIDE, changed.as_str()] {
            std::fs::write(&path, text).unwrap();
            let document_held = OpenedDocument::new(Fingerpost::new());
            let document = document_held.open(&path).unwrap();
            for handed in [&targets[..], &targets[..2]] {
                for render_options in each_render_options() {
                    for depth in [None, Some(0)] {
                        assert_written(
                            &Verifier::new(document.view(), handed, depth)
                                .run(render_options)
                                .unwrap(),
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn check_without_a_failure_has_no_failures() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("guide.md");
        write_lines(&path, &[HEADING, "alpha body", "beta body"]);
        let handed = section_target(&path, 1);
        let checked = verification(&path, &[handed]);
        assert!(!checked.has_failures());
        assert_eq!(
            checked.to_string(),
            "@section 1-3 state=same # Kept section\n"
        );
    }

    #[test]
    fn brief_check_reports_the_new_fingerprint_without_reading_the_whole_change() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("guide.md");
        write_lines(&path, &[HEADING, "old"]);
        let handed = section_target(&path, 1);
        write_lines(&path, &[HEADING, "new"]);
        let layout = scan_file(&path);
        let fresh =
            Fingerprint::from_section(&layout.section_starting_at(LineNumber::FIRST).unwrap())
                .unwrap();

        // A read against the scanned layout now fails its content check.
        write_lines(&path, &[HEADING, "bad"]);
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let compose = |options| {
            let mut calls = 0;
            Verifier::new(document.view(), std::slice::from_ref(&handed), None)
                .verify_and_compose(&layout, options, &mut calls)
        };
        let brief = compose(RenderOptions::new().brief(true)).unwrap();
        assert_eq!(
            brief.to_string(),
            format!("@section 1-2 fp={fresh} state=changed {HEADING}\n")
        );
        assert!(matches!(
            compose(RenderOptions::new()).unwrap_err(),
            Error::Checksum(ChecksumError::Changed { .. })
        ));
    }

    fn six_paragraphs(changed: &[usize]) -> Vec<String> {
        let mut lines = vec![HEADING.to_owned()];
        for index in 0..6 {
            let fill = if changed.contains(&index) { 'y' } else { 'x' };
            let mut line = format!("paragraph {index} ");
            while line.len() < 700 {
                line.push(fill);
            }
            lines.push(line);
            lines.push(String::new());
        }
        lines
    }

    #[test]
    fn changed_paragraphs_come_with_the_unchanged_lines_next_to_them_each_written_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("guide.md");
        let original = six_paragraphs(&[]);
        write_lines(
            &path,
            &original.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let handed = section_target(&path, 1);
        let changed = six_paragraphs(&[1, 3]);
        write_lines(
            &path,
            &changed.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        let fresh = section_fingerprint(&path, 1);
        let header = format!("@section 1-13 fp={fresh} state=changed {HEADING}\n");
        let first = format!(
            "@block 4 state=changed\n@text\n2- {}\n{}\n",
            changed[1], changed[3]
        );
        let between = format!("6- {}\n", changed[5]);
        let second = format!("@block 8 state=changed\n@text\n{}\n", changed[7]);
        let after = format!("10- {}\n", changed[9]);
        let full = format!("{header}{first}{between}{second}{after}");
        let checked = verification(&path, std::slice::from_ref(&handed));
        assert!(!checked.has_failures());
        assert_eq!(checked.to_string(), full);
        assert_written(&checked);

        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let check = |render_options| {
            Verifier::new(document.view(), std::slice::from_ref(&handed), None)
                .run(render_options)
                .unwrap()
                .to_string()
        };
        let limited = |written: &str| {
            let charge = written.len() + " 4".len() + " 8".len();
            RenderOptions::new().limit(Some(u64::try_from(charge).unwrap()))
        };
        assert_eq!(check(limited(&full)), full);
        let without_after = format!("{header}{first}{between}{second}");
        assert_eq!(check(limited(&without_after)), without_after);
        let blocks = format!("{header}{first}{second}");
        let blocks = blocks.replace(&format!("2- {}\n", changed[1]), "");
        assert_eq!(check(limited(&blocks)), blocks);
        assert_eq!(
            check(RenderOptions::new().brief(true)),
            format!("{header}@block 4 state=changed\n@block 8 state=changed\n")
        );
    }

    #[test]
    fn missing_fingerprint_is_a_failure_with_the_outline() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("guide.md");
        write_lines(&path, &[HEADING, "alpha body", "beta body"]);
        let handed = section_target(&path, 1);
        write_lines(&path, &["# Other title", "unrelated body"]);
        let checked = verification(&path, &[handed]);
        assert!(checked.has_failures());
        let text = checked.to_string();
        assert!(
            text.starts_with("@error section 1-3 not found\n@file 1-2 "),
            "{text}"
        );
        assert!(text.contains("@section 1-2 "), "{text}");
        assert_written(&checked);
    }

    #[test]
    fn missing_fingerprint_is_written_past_the_limit() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("guide.md");
        write_lines(&path, &[HEADING, "alpha body", "beta body"]);
        let handed = section_target(&path, 1);
        write_lines(&path, &["# Other title", "unrelated body"]);
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        for limit in [1, 20] {
            let checked = Verifier::new(document.view(), std::slice::from_ref(&handed), None)
                .run(RenderOptions::new().limit(Some(limit)))
                .unwrap();
            assert!(checked.has_failures());
            let text = checked.to_string();
            assert!(text.starts_with("@error section 1-3 not found\n"), "{text}");
            assert_written(&checked);
        }
    }

    #[test]
    fn fallback_shares_the_budget_and_does_not_repeat_file_failures() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("late.md");
        write_lines(&path, &[HEADING, "old"]);
        let handed = section_target(&path, 1);
        write_lines(&path, &["# Other", &"x".repeat(8192), "late\0"]);
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        let check = |limit| {
            Verifier::new(document.view(), std::slice::from_ref(&handed), None)
                .run(RenderOptions::new().limit(limit))
                .unwrap()
                .to_string()
        };
        let failures =
            "@error text 3 not valid: binary from this line on\n@error section 1-2 not found\n";
        let full = check(None);
        let outline = full.strip_prefix(failures).unwrap();
        assert!(outline.starts_with("@file "));
        assert!(!outline.contains("@error"));
        let limit = u64::try_from(failures.len()).unwrap();
        let limited = check(Some(limit));
        let remainder = limited.strip_prefix(failures).unwrap();
        assert!(remainder.starts_with("@more "));
        assert!(!remainder.contains("@error"));
    }

    #[test]
    fn late_nul_is_a_file_failure() {
        let mut bytes = b"# Heading\n".to_vec();
        bytes.extend(vec![b'a'; 8192]);
        bytes.push(b'\n');
        bytes.extend_from_slice(b"tail\0\n");
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("late.md");
        std::fs::write(&path, &bytes).unwrap();
        let target = section_target(&path, 1);
        bytes.splice(10..10, b"inserted\n".iter().copied());
        std::fs::write(&path, bytes).unwrap();
        let checked = verification(&path, &[target]);
        assert!(checked.has_failures());
        let text = checked.to_string();
        assert!(
            text.contains("@error text ") && text.contains("not valid: binary from this line on"),
            "{text}"
        );
    }

    #[test]
    fn mixed_same_and_changed_large_section_preserves_brief_and_non_brief_output() {
        let make_doc = |edited: bool| {
            let mut text = String::from("# Alpha\nalpha body\n\n# Big\n");
            for i in 0..80 {
                if edited && i == 20 {
                    writeln!(text, "paragraph {i:02} EDITED {}", "y".repeat(60)).unwrap();
                } else {
                    writeln!(text, "paragraph {i:02} steady {}", "x".repeat(60)).unwrap();
                }
                if i % 10 == 9 {
                    text.push('\n');
                }
            }
            text
        };
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("mixed.md");
        std::fs::write(&path, make_doc(false)).unwrap();
        let fp_alpha = section_target(&path, 1);
        let fp_big = section_target(&path, 4);

        std::fs::write(&path, make_doc(true)).unwrap();
        let fresh_big = section_fingerprint(&path, 4);
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();

        let full = Verifier::new(document.view(), &[fp_alpha.clone(), fp_big.clone()], None)
            .run(RenderOptions::new())
            .unwrap();
        assert!(!full.has_failures());
        let full_text = full.to_string();
        assert!(
            full_text.starts_with("@section 1-3 state=same # Alpha\n"),
            "{full_text}"
        );
        assert!(
            full_text.contains(&format!(
                "@section 4-92 fp={fresh_big} state=changed # Big\n"
            )),
            "{full_text}"
        );
        assert!(full_text.contains("paragraph 20 EDITED"), "{full_text}");
        assert_written(&full);

        let brief = Verifier::new(document.view(), &[fp_alpha, fp_big], None)
            .run(RenderOptions::new().brief(true))
            .unwrap();
        assert!(!brief.has_failures());
        let brief_text = brief.to_string();
        assert!(
            brief_text.starts_with("@section 1-3 state=same # Alpha\n"),
            "{brief_text}"
        );
        assert!(
            brief_text.contains(&format!(
                "@section 4-92 fp={fresh_big} state=changed # Big\n"
            )),
            "{brief_text}"
        );
        assert!(!brief_text.contains("paragraph 20 EDITED"), "{brief_text}");
        assert_written(&brief);
    }

    #[test]
    fn each_unique_fingerprint_is_verified_once_per_version_even_across_upgrade_and_duplicates() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("batch.md");
        write_lines(
            &path,
            &[
                "# Same",
                "same body",
                "# Moved",
                "moved body",
                "# Changed",
                "old body",
                "# Gone",
                "gone body",
            ],
        );
        let fp_same = section_target(&path, 1);
        let fp_moved = section_target(&path, 3);
        let fp_changed = section_target(&path, 5);
        let fp_gone = section_target(&path, 7);

        write_lines(
            &path,
            &[
                "# Same",
                "same body",
                "# Inserted",
                "extra line",
                "# Moved",
                "moved body",
                "# Changed",
                "new body",
            ],
        );
        let document_held = OpenedDocument::new(Fingerpost::new());
        let document = document_held.open(&path).unwrap();
        // Mix moved, changed, missing, and duplicate targets in one batch.
        let batch = [
            fp_same.clone(),
            fp_moved.clone(),
            fp_changed.clone(),
            fp_gone.clone(),
            fp_moved.clone(),
            fp_changed.clone(),
        ];
        // Force an upgrade from SCAN_PLAN to SCAN_PLAN | OUTPUT_BYTES on the same version.
        let mut verify_calls = 0usize;
        let upgraded = Verifier::new(document.view(), &batch, None)
            .run_starting_from(
                Fingerprint::SCAN_PLAN,
                RenderOptions::new(),
                &mut verify_calls,
            )
            .unwrap();
        // 4 unique targets in a 6-item batch, verified ONCE each even across the upgrade!
        assert_eq!(verify_calls, 4);
        let text = upgraded.to_string();
        assert_eq!(text.matches("state=same").count(), 1, "{text}");
        assert_eq!(text.matches("state=moved").count(), 2, "{text}");
        assert_eq!(text.matches("state=changed").count(), 2, "{text}");
        assert_eq!(text.matches("not found").count(), 1, "{text}");
        assert!(text.contains("@file "), "{text}");
        assert_written(&upgraded);
    }

    #[test]
    fn verifier_handles_moved_not_unique_and_empty_paths() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("dup.md");
        write_lines(&path, &["# Parent", "## Same", "body", "## Other", "x"]);
        let fp_sub = section_target(&path, 2);

        // Two identical candidates under the same parent after moving -> NotUnique.
        write_lines(
            &path,
            &["# Parent", "inserted", "## Same", "body", "## Same", "body"],
        );
        let fingerpost = Fingerpost::new().threads(Some(1));
        let document = fingerpost.open(&path).unwrap();

        // Empty targets -> empty output, no failures.
        let empty = Verifier::new(document.view(), &[], None)
            .run(RenderOptions::new())
            .unwrap();
        assert!(!empty.has_failures());
        assert_eq!(empty.to_string(), "");
        assert_written(&empty);

        let brief = Verifier::new(document.view(), std::slice::from_ref(&fp_sub), None)
            .run(RenderOptions::new().brief(true))
            .unwrap();
        assert!(brief.has_failures());
        assert!(brief.to_string().contains("not unique"), "{brief}");

        let non_brief = Verifier::new(document.view(), std::slice::from_ref(&fp_sub), None)
            .run(RenderOptions::new())
            .unwrap();
        assert_eq!(non_brief.to_string(), brief.to_string());
        assert_written(&non_brief);
    }

    #[test]
    fn cold_non_brief_changed_check_scans_file_once_and_changed_plus_not_found_keeps_neighbors() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("big.md");
        let original = six_paragraphs(&[]);
        let mut doc = original.join("\n");
        doc.push('\n');
        for i in 0..150 {
            writeln!(
                doc,
                "# Extra section {i:03} with long title for fallback cap\nbody {i}"
            )
            .unwrap();
        }
        std::fs::write(&path, &doc).unwrap();
        let fp_big = section_target(&path, 1);
        let other_path = dir.path().join("missing.md");
        std::fs::write(&other_path, "# Missing\nbody\n").unwrap();
        let fp_missing = section_target(&other_path, 1);

        let changed = six_paragraphs(&[1]);
        let mut updated = changed.join("\n");
        updated.push('\n');
        for i in 0..150 {
            writeln!(
                updated,
                "# Extra section {i:03} with long title for fallback cap\nbody {i}"
            )
            .unwrap();
        }
        std::fs::write(&path, &updated).unwrap();

        let document_held = OpenedDocument::new(Fingerpost::new().threads(Some(1)));
        let document = document_held.open(&path).unwrap();
        let one_changed = Verifier::new(document.view(), std::slice::from_ref(&fp_big), None)
            .run(RenderOptions::new())
            .unwrap();
        assert!(one_changed.to_string().contains("state=changed"));

        // Changed + NotFound where fallback outline exceeds CANDIDATE_BYTES (8 KiB):
        // unchanged neighbor lines of Changed are still included because fallback uses a local cap.
        let both = Verifier::new(document.view(), &[fp_big, fp_missing], None)
            .run(RenderOptions::new())
            .unwrap();
        let rendered = both.to_string();
        assert!(rendered.contains("2- paragraph 0 "), "{rendered}");
        assert!(rendered.contains("6- paragraph 2 "), "{rendered}");
        assert!(rendered.contains("@more sections="), "{rendered}");
        assert_written(&both);

        // Fingerprint with trailing heading takes Verifier path via Document::read too.
        let fresh = section_fingerprint(&path, 1);
        let with_tail = [format!("fp={fresh} {HEADING}")];
        let tail_result = document
            .read(
                &ReadOptions::new().targets(&with_tail),
                RenderOptions::new(),
            )
            .unwrap();
        assert!(tail_result.to_string().contains("state=same"));
    }

    #[test]
    fn layout_version_mismatch_forces_reverification_after_upgrade() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("gen.md");
        write_lines(&path, &[HEADING, "v1 body"]);
        let fp_v1 = section_target(&path, 1);

        // First scan with SCAN_PLAN only (missing OUTPUT_BYTES) on a changed v2.
        write_lines(&path, &[HEADING, "v2 body changed"]);
        let scan_minimal = |p: &Path| {
            let reader = crate::document::fixture::open_chunk_reader(p, None).unwrap();
            let pool = ChunkPool::new();
            let worker_pool = WorkerPool::new(Some(NonZeroUsize::MIN));
            let options = LayoutOptions {
                format: FileFormat::Markdown,
                plan: Fingerprint::SCAN_PLAN,
            };
            LayoutScanner::new(&reader, &pool, &worker_pool, &ScanScratchPool::new())
                .scan(options)
                .unwrap()
        };
        let layout_v2_minimal = scan_minimal(&path);
        let document_v2_held = OpenedDocument::new(Fingerpost::new());
        let document_v2 = document_v2_held.open(&path).unwrap();
        let mut verify_calls = 0usize;
        let verifier = Verifier::new(document_v2.view(), std::slice::from_ref(&fp_v1), None);
        let super::PassOutcome::Upgrade { held, .. } = verifier
            .evaluate_on_layout(
                &layout_v2_minimal,
                Fingerprint::SCAN_PLAN,
                RenderOptions::new(),
                &mut verify_calls,
            )
            .unwrap()
        else {
            panic!("expected upgrade from SCAN_PLAN to OUTPUT_BYTES");
        };
        assert_eq!(verify_calls, 1);

        // File mutates to v3 before the upgraded scan completes!
        write_lines(&path, &[HEADING, "v3 newer body"]);
        let layout_v3_full = scan_file(&path);
        let document_v3_held = OpenedDocument::new(Fingerpost::new());
        let document_v3 = document_v3_held.open(&path).unwrap();
        let verifier_v3 = Verifier::new(document_v3.view(), std::slice::from_ref(&fp_v1), None);
        let v3_result = verifier_v3
            .compose_after_upgrade(
                &layout_v3_full,
                held,
                RenderOptions::new(),
                &mut verify_calls,
            )
            .unwrap();
        // Version changed: Verifier MUST re-verify on v3 and return v3 body!
        assert_eq!(verify_calls, 2);
        assert!(
            v3_result.to_string().contains("v3 newer body"),
            "{v3_result}"
        );
        assert_written(&v3_result);
    }
}
