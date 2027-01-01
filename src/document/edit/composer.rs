// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Preparing the success echo before commit or composing failures with context.

use std::collections::BTreeMap;

use crate::document::layout::{Layout, LayoutReader, LineNumber, LineRange, SectionSummary};
use crate::document::output::{
    Budget, Excerpt, ExcerptReader, FingerprintCheckReader, LineNumbering, Record, RecordKind,
    RenderOptions,
};

use crate::error::Error;

use super::batch::{EchoRun, EditBatch, SplicedGroup};
use super::result::{
    AppliedEdit, AppliedEditKind, EditChange, EditFailure, FailedEdit, ReplacedEdit,
    SectionFingerprint,
};
use super::{DocumentEdit, EveryEditScope};

/// The most lines an edit's text is shown in whole: 6.
const ECHOED_LINES_MAX: u32 = 6;

/// How many lines at each end of a longer text are shown: 2.
const ECHOED_END_LINES: u32 = 2;

/// The output bytes of echoed text after which later runs of one call show no text: 2 KiB.
const ECHOED_TEXT_BYTES: u64 = 2 * 1024;

/// Measures the lines to echo and reads the current text for failed edits.
#[derive(Debug, Clone, Copy)]
pub struct EditComposer<'a> {
    layout_reader: LayoutReader<'a>,
}

impl<'a> EditComposer<'a> {
    /// The composer of a result that reads lines through `layout_reader`.
    #[must_use]
    pub fn new(layout_reader: LayoutReader<'a>) -> Self {
        Self { layout_reader }
    }

    /// Prepares the change of `batch`: first each edit of every place, in the order of the
    /// edits, with the lines of its places in the new file, its record always written and
    /// charged; then each run's echo, in file order, numbering its lines after the shifts of
    /// the runs before it; last, around each run that holds a passage, the lines next to it
    /// that [`Self::read_unchanged_lines`] reads from `layout`, the old file. For a call of
    /// more than one edit, `edit_count` of them, each carries the numbers of the edits it
    /// holds. After the runs come `sections`, the sections of the new file edits limited by a
    /// fingerprint landed in, with their fingerprints now, always written and charged first.
    /// The caller can report the edits as applied only after committing the splices.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OutputFormat`] if a record fails to format, and [`Error::Checksum`] when
    /// reading a line next to a passage fails.
    pub fn compose_success_echo(
        self,
        layout: &Layout,
        batch: &EditBatch,
        edit_count: usize,
        replacements: &[EveryEditScope<'_>],
        sections: Vec<SectionFingerprint>,
        render_options: RenderOptions,
    ) -> Result<EditChange, Error> {
        let mut budget = Budget::new(render_options);
        let replaced = Self::compose_replaced(batch, edit_count, replacements, render_options);
        for edit in &replaced {
            budget.charge_required(std::slice::from_ref(&edit.record()))?;
        }
        for section in &sections {
            budget.charge_required(&[EditChange::section_record(section)])?;
        }
        let affected: Vec<LineRange> = batch.groups().map(SplicedGroup::affected_lines).collect();
        let (mut applied, passages) = Self::echo_runs(
            layout,
            batch,
            edit_count,
            &affected,
            &mut budget,
            render_options,
        )?;
        self.read_unchanged_lines(
            layout,
            &affected,
            &passages,
            &mut applied,
            &mut budget,
            render_options,
        )?;
        Ok(EditChange::Applied {
            replaced,
            edited: applied,
            sections,
        })
    }

    /// The result of `failures` in the file of `layout`, of a call of `edit_count` edits, the
    /// current text each shows read in as far as it fits under the limit of `render_options`:
    /// for more than one edit, first the record that none was written, always written; then
    /// the first place of each failure cut at the limit, and the places after it each whole
    /// or not at all, while everything before them is written.
    ///
    /// # Errors
    ///
    /// Returns an error if the current text cannot be read back or a record fails to format.
    pub fn compose_failures(
        self,
        layout: &Layout,
        edit_count: usize,
        mut failures: Vec<FailedEdit>,
        render_options: RenderOptions,
    ) -> Result<DocumentEdit, Error> {
        let mut budget = Budget::new(render_options);
        if let Some(record) = EditChange::nothing_written_record(edit_count) {
            budget.charge_required(std::slice::from_ref(&record))?;
        }
        let excerpt_reader = ExcerptReader::new(&self.layout_reader, layout, render_options);
        for failed in &mut failures {
            let mut transaction = budget.begin();
            let mut is_added = transaction.stage_records(&failed.records())?;
            let mut is_cut = true;
            if let Some(site) = failed.failure.sites_mut().first_mut() {
                is_added = is_added
                    && transaction.stage_record(&site.record())?
                    && transaction.stage_record(&site.text.text_record())?;
                if is_added {
                    excerpt_reader
                        .read_into(&mut site.text, |size| transaction.stage_text_line(size))?;
                    is_cut = !site.text.unwritten_lines().is_empty();
                }
            }
            let is_committed = transaction.commit_if_accepted();
            if is_committed
                && let EditFailure::SectionNotAsTaken {
                    check,
                    render_options,
                } = &mut failed.failure
                && !check.item.is_failed()
            {
                let check_reader = FingerprintCheckReader::new(&excerpt_reader, *render_options);
                check.is_included = check_reader.settle(&mut check.item, &mut budget)?;
                if check.is_included {
                    check_reader.read_unchanged_lines(&mut check.item, &mut budget)?;
                }
            }
            if !is_committed || is_cut {
                continue;
            }
            for site in failed.failure.sites_mut().iter_mut().skip(1) {
                let lines = site.lines;
                let record = site.record();
                let text_record = site.text.text_record();
                site.text = excerpt_reader.read_whole(&[lines], |size| {
                    let extra = size.saturating_add(text_record.output_len()? as u64);
                    budget.try_add_whole(&record, extra)
                })?;
                if !site.text.unwritten_lines().is_empty() {
                    break;
                }
            }
        }
        Ok(DocumentEdit::from_change(EditChange::Failed {
            edit_count,
            failures,
        }))
    }

    /// Each edit of every place of `batch`, in the order of the edits: the lines of its
    /// places in the new file, summarized past 64 segments when `render_options` sets a limit,
    /// and how many places it replaced and left in its original scope. An unchanged line
    /// cannot hold the old text there, and no old text can span two lines.
    fn compose_replaced(
        batch: &EditBatch,
        edit_count: usize,
        replacements: &[EveryEditScope<'_>],
        render_options: RenderOptions,
    ) -> Vec<ReplacedEdit> {
        if replacements.is_empty() {
            return Vec::new();
        }
        let mut by_edit: BTreeMap<usize, Vec<LineRange>> = BTreeMap::new();
        for place in batch.every_places() {
            by_edit
                .entry(place.edit_number)
                .or_default()
                .push(LineRange::from(place.line));
        }
        replacements
            .iter()
            .map(|scope| {
                let lines = by_edit.remove(&scope.number).unwrap_or_default();
                ReplacedEdit {
                    number: (edit_count > 1).then_some(scope.number),
                    count: lines.len(),
                    remaining: batch.remaining_every(scope.target, scope.scope),
                    lines,
                    summarizes_lines: render_options.size_limit().is_some(),
                }
            })
            .collect()
    }

    /// Echoes each run of `batch` after the shifts of the runs before it.
    fn echo_runs(
        layout: &Layout,
        batch: &EditBatch,
        edit_count: usize,
        affected: &[LineRange],
        budget: &mut Budget,
        render_options: RenderOptions,
    ) -> Result<(Vec<AppliedEdit>, Vec<EchoedPassage>), Error> {
        let mut applied = Vec::new();
        let mut passages = Vec::new();
        let mut shifted = 0_i64;
        let mut echoed = None;
        for run in batch.echo_runs() {
            let old_lines = run.old_lines;
            let section = Self::section_of(layout, old_lines, affected);
            let line_count = Self::line_count(run.line_count());
            let shift = i64::from(line_count) - i64::from(old_lines.line_count());
            let start = u32::try_from(i64::from(old_lines.start().as_u32()) + shifted)
                .ok()
                .and_then(LineNumber::new)
                .unwrap_or_else(|| panic!("edited line number is past the line number range"));
            let shifted_before = shifted;
            shifted += shift;
            let lines = Self::shown_lines(start, old_lines, line_count)
                .unwrap_or_else(|| panic!("edited lines are past the line number range"));
            let edits = if edit_count > 1 {
                run.edit_numbers.clone()
            } else {
                Vec::new()
            };
            let kind = if line_count == 0 {
                let record = AppliedEdit::header_record(
                    RecordKind::Removed,
                    &lines,
                    &edits,
                    shift,
                    run.stripped_line_labels,
                    section.as_ref(),
                );
                budget.charge_required(std::slice::from_ref(&record))?;
                AppliedEditKind::Removed
            } else {
                let record = AppliedEdit::header_record(
                    RecordKind::Edited,
                    &lines,
                    &edits,
                    shift,
                    run.stripped_line_labels,
                    section.as_ref(),
                );
                let plan = EchoPlan::of(&run, lines, line_count);
                let text =
                    Self::budget_echo(&record, lines, plan, &mut echoed, budget, render_options)?;
                if run.is_passage {
                    passages.push(EchoedPassage {
                        applied: applied.len(),
                        old_lines,
                        shifted_before,
                        shifted_after: shifted,
                    });
                }
                AppliedEditKind::Rewritten {
                    text,
                    unchanged_before: None,
                    unchanged_after: None,
                }
            };
            applied.push(AppliedEdit::new(
                lines,
                shift,
                run.stripped_line_labels,
                edits,
                section,
                kind,
            ));
        }
        Ok((applied, passages))
    }

    /// The section a run of the old lines `old_lines` of `layout` is in: the smallest that
    /// holds them all under a heading above them, unless a run of the lines `affected`
    /// rewrote that heading; `None` without one.
    fn section_of(
        layout: &Layout,
        old_lines: LineRange,
        affected: &[LineRange],
    ) -> Option<SectionSummary> {
        let heading_line = layout.enclosing_heading(old_lines)?.line_number();
        if affected.iter().any(|range| range.contains(heading_line)) {
            return None;
        }
        layout
            .section_starting_at(heading_line)
            .map(|section| SectionSummary::with_minimal_path(&section))
    }

    /// The number of lines of a run's replacement.
    #[track_caller]
    fn line_count(count: usize) -> u32 {
        u32::try_from(count).unwrap_or_else(|_| panic!("edited text exceeds the line number range"))
    }

    /// The lines a run's record names from `start` in the new file: the `line_count` it
    /// wrote, or for an entirely empty run as many as its old lines `old_lines`.
    fn shown_lines(start: LineNumber, old_lines: LineRange, line_count: u32) -> Option<LineRange> {
        let shown_count = if line_count == 0 {
            old_lines.line_count()
        } else {
            line_count
        };
        start
            .as_u32()
            .checked_add(shown_count - 1)
            .and_then(LineNumber::new)
            .and_then(|last| LineRange::new(start, last))
    }

    /// Accounts for `record`, the `@edited` record of `lines`, and their text together, the
    /// `@saved` record and the `@text` record charged with the first line. For more than six
    /// lines only the first two and last two can be echoed, even when the budget would fit
    /// all of them. `echoed` holds the text bytes written by the runs before, `None` before
    /// the first: the first run is echoed as before, and later lines are written only while
    /// the total stays within [`ECHOED_TEXT_BYTES`].
    fn budget_echo(
        record: &Record<'_>,
        lines: LineRange,
        plan: EchoPlan,
        echoed: &mut Option<u64>,
        budget: &mut Budget,
        render_options: RenderOptions,
    ) -> Result<Excerpt, Error> {
        let before = *echoed;
        let mut staged = 0_u64;
        let mut saved_size = AppliedEdit::saved_record().output_len()? as u64;
        let mut transaction = budget.begin();
        let is_added = transaction.stage_record(record)?;
        let fits = |size: u64| {
            let total = before
                .unwrap_or(0)
                .saturating_add(staged)
                .saturating_add(size);
            let within = before.is_none() || total <= ECHOED_TEXT_BYTES;
            let fits =
                is_added && within && transaction.stage_text_line(size.saturating_add(saved_size));
            if fits {
                staged = staged.saturating_add(size);
                saved_size = 0;
            }
            fits
        };
        let numbering = LineNumbering::from(render_options);
        let excerpt = match plan.skipped {
            Some(range) => {
                let mut text = plan.head;
                for _ in 0..range.line_count() {
                    text.push('\n');
                }
                text.push_str(&plan.tail);
                Excerpt::with_gap(
                    text,
                    lines,
                    range,
                    render_options.size_limit().is_some(),
                    numbering,
                    fits,
                )
            }
            None => Excerpt::new(
                plan.head,
                lines,
                render_options.size_limit().is_some(),
                numbering,
                fits,
            ),
        };
        Ok(if transaction.commit_if_accepted() {
            *echoed = Some(before.unwrap_or(0).saturating_add(staged));
            excerpt
        } else {
            *echoed = Some(before.unwrap_or(0));
            Excerpt::unwritten(vec![lines])
        })
    }

    /// Reads, for each run of `passages` whose text was written through its first line, the
    /// lines of `layout`, the old file, from the nearest line with text before it that no run
    /// of `affected` affects up to it, those the run before took as its lines after left out,
    /// and through its last line, the lines after it up to the nearest such line; each run
    /// numbered as in the new file and written after its number and a hyphen, only when what
    /// is left of the limit of `budget` holds all of it. It is called once every run is
    /// settled, so these lines take no room from the text of the runs.
    ///
    /// # Errors
    ///
    /// Returns the error of reading or writing such a line.
    fn read_unchanged_lines(
        self,
        layout: &Layout,
        affected: &[LineRange],
        passages: &[EchoedPassage],
        applied: &mut [AppliedEdit],
        budget: &mut Budget,
        render_options: RenderOptions,
    ) -> Result<(), Error> {
        if passages.is_empty() {
            return Ok(());
        }
        let offsets = layout.line_index();
        let has_text =
            |number: &u32| LineNumber::new(*number).is_some_and(|line| offsets.has_text(line));
        let reader = ExcerptReader::new(&self.layout_reader, layout, RenderOptions::new())
            .numbering(LineNumbering::HyphenSpace);
        let mut previous_after = None;
        for passage in passages {
            let Some(AppliedEdit {
                lines,
                kind:
                    AppliedEditKind::Rewritten {
                        text,
                        unchanged_before,
                        unchanged_after,
                    },
                ..
            }) = applied.get_mut(passage.applied)
            else {
                continue;
            };
            let start = passage.old_lines.start().as_u32();
            let end = passage.old_lines.end().as_u32();
            let first_unchanged = affected
                .iter()
                .map(|range| range.end().as_u32())
                .filter(|&last| last < start)
                .max()
                .map_or(1, |last| last.saturating_add(1));
            let last_unchanged = affected
                .iter()
                .map(|range| range.start().as_u32())
                .filter(|&first| first > end)
                .min()
                .map_or(layout.line_count(), |first| first.saturating_sub(1));
            let written = text.written_lines();
            if written
                .first()
                .is_some_and(|run| run.start() == lines.start())
                && let Some(nearest) = (first_unchanged..start).rev().find(has_text)
            {
                let first = if previous_after == Some(nearest) {
                    nearest.saturating_add(1)
                } else {
                    nearest
                };
                if let Some(old) = LineNumber::new(first)
                    .zip(LineNumber::new(start.saturating_sub(1)))
                    .and_then(|(first, last)| LineRange::new(first, last))
                {
                    *unchanged_before = Self::read_unchanged_run(
                        layout,
                        &reader,
                        old,
                        passage.shifted_before,
                        budget,
                        render_options,
                    )?;
                }
            }
            if written.last().is_some_and(|run| run.end() == lines.end())
                && let Some(first_after) = end.checked_add(1)
                && let Some(nearest) = (first_after..=last_unchanged).find(has_text)
                && let Some(old) = LineNumber::new(first_after)
                    .zip(LineNumber::new(nearest))
                    .and_then(|(first, last)| LineRange::new(first, last))
            {
                *unchanged_after = Self::read_unchanged_run(
                    layout,
                    &reader,
                    old,
                    passage.shifted_after,
                    budget,
                    render_options,
                )?;
                if unchanged_after.is_some() {
                    previous_after = Some(nearest);
                }
            }
        }
        Ok(())
    }

    /// The lines `old` of the old file, read through `reader`, numbered `shift` lines on as
    /// in the new file and each written after its number and a hyphen, when what is left of
    /// the limit of `budget` holds them all; `None` when they do not fit.
    fn read_unchanged_run(
        layout: &Layout,
        reader: &ExcerptReader<'_>,
        old: LineRange,
        shift: i64,
        budget: &mut Budget,
        render_options: RenderOptions,
    ) -> Result<Option<Box<Excerpt>>, Error> {
        let shifted = |line: LineNumber| {
            u32::try_from(i64::from(line.as_u32()) + shift)
                .ok()
                .and_then(LineNumber::new)
        };
        let Some(new) = shifted(old.start())
            .zip(shifted(old.end()))
            .and_then(|(first, last)| LineRange::new(first, last))
        else {
            return Ok(None);
        };
        let size = layout
            .range_output_bytes(old)
            .saturating_add(LineNumbering::HyphenSpace.prefixes_len(new));
        if render_options.size_limit().is_some()
            && budget.remaining().is_some_and(|left| size > left)
        {
            return Ok(None);
        }
        if budget.is_truncated() {
            return Ok(None);
        }
        let text = reader.read_whole(&[old], |_| Ok(true))?;
        let Some(text) = text.numbered_from(new.start()) else {
            return Ok(None);
        };
        if text.unwritten_lines().is_empty() && !text.written_lines().is_empty() {
            let mut transaction = budget.begin();
            if transaction.stage_text_line(size) && transaction.commit_if_accepted() {
                return Ok(Some(Box::new(text)));
            }
        }
        Ok(None)
    }
}

/// A run echoed that holds a passage: its index among the runs echoed, its old lines, and how
/// far the runs before it, and those through it, moved the lines after them.
#[derive(Debug, Clone, Copy)]
struct EchoedPassage {
    applied: usize,
    old_lines: LineRange,
    shifted_before: i64,
    shifted_after: i64,
}

/// The visible lines of one echoed run: the ranges they occupy and the text copied for them.
struct EchoPlan {
    skipped: Option<LineRange>,
    head: String,
    tail: String,
}

impl EchoPlan {
    /// The plan of `run` numbered as `lines`: every line when there are at most six, the
    /// first two and last two otherwise. Only those lines are copied.
    fn of(run: &EchoRun<'_>, lines: LineRange, line_count: u32) -> Self {
        if line_count > ECHOED_LINES_MAX {
            let skipped = LineNumber::new(lines.start().as_u32() + ECHOED_END_LINES)
                .zip(LineNumber::new(lines.end().as_u32() - ECHOED_END_LINES))
                .and_then(|(first, last)| LineRange::new(first, last));
            Self {
                skipped,
                head: run.first_lines(usize::try_from(ECHOED_END_LINES).unwrap_or(2)),
                tail: run.last_lines(usize::try_from(ECHOED_END_LINES).unwrap_or(2)),
            }
        } else {
            Self {
                skipped: None,
                head: run.text.clone().into_owned(),
                tail: String::new(),
            }
        }
    }
}
