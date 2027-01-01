// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Keeping the output under the limit: required records that are charged and always
//! written, optional records and lines of the file that are charged only when they fit,
//! and unbilled `@more` written after the cut. Once the output is cut, nothing optional
//! after is included. It only adds up the sizes handed to it; it does not know the text
//! and reads no file.

use std::num::NonZeroU64;

use super::RenderOptions;
use super::record::Record;
use crate::error::Error;

/// Accounts for the output of one result against the limit, in the order it is written:
/// the limit, the size charged so far, whether any line of the file has been
/// charged, and whether the output has been cut: an item was not included, or a run of
/// lines of the file was not written to its end. Once it is cut, nothing optional after
/// is included. Required records are still charged and written.
///
/// Without a limit every optional item is included unless the output is already cut, its
/// lines of the file are written, and nothing is measured: the size charged stays 0, which
/// is not the size written.
#[derive(Debug)]
pub struct Budget {
    limit: Option<NonZeroU64>,
    charged_size: u64,
    has_file_line: bool,
    is_truncated: bool,
}

impl Budget {
    /// A fresh output budget with the byte limit from `render_options`.
    #[must_use]
    pub fn new(render_options: RenderOptions) -> Self {
        Self::with_limit(render_options.size_limit())
    }

    /// A budget with `limit` bytes, used to try a local cap without touching another budget.
    #[must_use]
    pub fn with_limit(limit: Option<NonZeroU64>) -> Self {
        Self {
            limit,
            charged_size: 0,
            has_file_line: false,
            is_truncated: false,
        }
    }

    /// A budget with the byte limit from `render_options` for output that goes on after
    /// `written_size` bytes already written, a line of the file among them: what is left is
    /// the limit less those bytes, and no later line of the file is written over the limit.
    #[must_use]
    pub fn continue_from(render_options: RenderOptions, written_size: u64) -> Self {
        Self {
            limit: render_options.size_limit(),
            charged_size: written_size,
            has_file_line: true,
            is_truncated: false,
        }
    }

    /// Starts accounting for one item. The item's record lines and lines of the file are
    /// staged in the transaction it gives, and its `commit_if_accepted` says whether the item
    /// is included. Once the output is cut, the transaction stages nothing and the item is
    /// not included.
    pub fn begin(&mut self) -> BudgetTransaction<'_> {
        let charged_size_before = self.charged_size;
        let has_file_line_before = self.has_file_line;
        let is_rejected = self.is_truncated;
        BudgetTransaction {
            budget: self,
            charged_size_before,
            has_file_line_before,
            pending_record_size: 0,
            is_rejected,
            is_closed: false,
        }
    }

    /// Optional billed records: charged and true only when all of them fit. Otherwise
    /// nothing is charged, the output is cut and false is returned. Once the output is cut
    /// this is false, with or without a limit, and nothing is measured.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting a record line.
    pub fn try_add_records(&mut self, records: &[Record<'_>]) -> Result<bool, Error> {
        if self.is_truncated {
            return Ok(false);
        }
        let Some(limit) = self.limit else {
            return Ok(true);
        };
        let mut total = 0_u64;
        for record in records {
            let size = record.output_len()? as u64;
            let Some(next) = total.checked_add(size) else {
                self.is_truncated = true;
                return Ok(false);
            };
            if !self.is_within_limit(limit, next) {
                self.is_truncated = true;
                return Ok(false);
            }
            total = next;
        }
        self.charged_size += total;
        Ok(true)
    }

    /// Optional billed records already measured as `size` bytes. True when they fit.
    /// Once the output is cut this is false, with or without a limit.
    pub fn try_add_measured(&mut self, size: u64) -> bool {
        if self.is_truncated {
            return false;
        }
        let Some(limit) = self.limit else {
            return true;
        };
        if !self.is_within_limit(limit, size) {
            self.is_truncated = true;
            return false;
        }
        self.charged_size += size;
        true
    }

    /// Required billed records: a failure, which the output may not drop. Its size is
    /// charged even when it does not fit or the output was already cut, and it neither
    /// cuts the output nor counts as a line of the file. Without a limit nothing is
    /// measured.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting a record line.
    pub fn charge_required(&mut self, records: &[Record<'_>]) -> Result<(), Error> {
        if self.limit.is_none() {
            return Ok(());
        }
        for record in records {
            let size = record.output_len()? as u64;
            self.charged_size = self.charged_size.saturating_add(size);
        }
        Ok(())
    }

    /// Optional billed part: `record` and the whole run of the file under it. Charged only
    /// when both fit. Once the output is cut this is false, with or without a limit.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting the record line.
    pub fn try_add_whole(&mut self, record: &Record<'_>, text_size: u64) -> Result<bool, Error> {
        if self.is_truncated {
            return Ok(false);
        }
        if self.limit.is_none() {
            return Ok(self.try_add_whole_text(text_size));
        }
        let Some(value) = (record.output_len()? as u64).checked_add(text_size) else {
            self.is_truncated = true;
            return Ok(false);
        };
        Ok(self.try_add_whole_text(value))
    }

    /// Optional billed run of lines of the file with no record line of its own. Charged
    /// only when it fits. Once the output is cut this is false, with or without a limit.
    pub fn try_add_whole_text(&mut self, text_size: u64) -> bool {
        if self.is_truncated {
            return false;
        }
        let Some(limit) = self.limit else {
            return true;
        };
        if !self.is_within_limit(limit, text_size) {
            self.is_truncated = true;
            return false;
        }
        self.charged_size += text_size;
        self.has_file_line = true;
        true
    }

    /// Adds `size` already settled on a local trial budget, without marking this budget
    /// truncated. Used when a fallback outline was planned under its own cap.
    pub fn commit_charge(&mut self, size: u64) {
        if self.limit.is_some() {
            self.charged_size = self.charged_size.saturating_add(size);
        }
    }

    /// Bytes charged so far. Without a limit this stays 0 unless `continue_from` started it.
    #[must_use]
    pub fn size_charged(&self) -> u64 {
        self.charged_size
    }

    /// Whether the output has been cut: an item was not included, or a run of lines of the
    /// file or an optional part was not written. Nothing optional after is included.
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.is_truncated
    }

    /// Marks the output as cut so no further optional items are included.
    pub fn mark_truncated(&mut self) {
        self.is_truncated = true;
    }

    /// How much of the limit remains uncharged; `None` when no limit is set.
    #[must_use]
    pub fn remaining(&self) -> Option<u64> {
        self.limit
            .map(|limit| limit.get().saturating_sub(self.charged_size))
    }

    /// Whether `size` more keeps the size charged within `limit`.
    fn is_within_limit(&self, limit: NonZeroU64, size: u64) -> bool {
        self.charged_size
            .checked_add(size)
            .is_some_and(|total| total <= limit.get())
    }
}

/// The item of a `Budget` being accounted for. Its record lines and lines of the file are
/// staged here, charged tentatively, and `commit_if_accepted` says whether it is included.
/// An item that is not accepted restores the budget to its pre-transaction state and cuts the
/// output. A transaction dropped before it commits is not accepted.
#[derive(Debug)]
pub struct BudgetTransaction<'b> {
    budget: &'b mut Budget,
    charged_size_before: u64,
    has_file_line_before: bool,
    pending_record_size: u64,
    is_rejected: bool,
    is_closed: bool,
}

impl BudgetTransaction<'_> {
    /// Whether the item can still stage anything: false once the output was cut before it,
    /// or once a record of it was refused. It measures nothing, charges nothing and does not
    /// change whether the item is accepted. Without a limit it is true unless the output was
    /// cut before it.
    #[must_use]
    pub fn can_stage(&self) -> bool {
        !self.is_rejected
    }

    /// Stages `record`, measured as its `Display` writes it. When it fits, it is charged and
    /// true is returned. Before any line of the file has been charged, one that does not fit
    /// is pending and true is returned: the next line of the file is written anyway and takes
    /// it along. After that, one that does not fit is false, and the item is not accepted.
    /// Once the item is not accepted, the output was cut before it, or a later line of this
    /// item was already cut, it is false and not measured.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting the record line.
    pub fn stage_record(&mut self, record: &Record<'_>) -> Result<bool, Error> {
        if self.is_rejected || self.budget.is_truncated {
            return Ok(false);
        }
        let Some(limit) = self.budget.limit else {
            return Ok(true);
        };
        let size = record.output_len()? as u64;
        if self.pending_record_size == 0 && self.budget.is_within_limit(limit, size) {
            self.charge(size);
            return Ok(true);
        }
        if !self.budget.has_file_line {
            self.pending_record_size = self.pending_record_size.saturating_add(size);
            return Ok(true);
        }
        self.is_rejected = true;
        Ok(false)
    }

    /// Stages `records` in order as [`BudgetTransaction::stage_record`] does, up to the first
    /// that is false: true when every one was charged or is pending and the item has not been
    /// refused.
    ///
    /// # Errors
    ///
    /// Returns the [`Error`] of measuring or formatting a record line.
    pub fn stage_records(&mut self, records: &[Record<'_>]) -> Result<bool, Error> {
        for record in records {
            if !self.stage_record(record)? {
                return Ok(false);
            }
        }
        Ok(self.can_stage())
    }

    /// Stages one line of the file, `size` being its size as written. When it fits, it is
    /// charged and true is returned. Before any line of the file has been charged, it is true
    /// even when it does not fit: at least this line is written, over the limit, and the
    /// pending record lines with it. After that, one that does not fit is false; the lines
    /// from it on are not written, the output is cut, and the item can still be accepted.
    /// Once the item is not accepted, or the output is already cut, it is false. Without a
    /// limit it is true unless the item was refused or the output was cut, and nothing is
    /// charged.
    pub fn stage_text_line(&mut self, size: u64) -> bool {
        if self.is_rejected || self.budget.is_truncated {
            return false;
        }
        let Some(limit) = self.budget.limit else {
            return true;
        };
        if self.budget.has_file_line {
            if !self.budget.is_within_limit(limit, size) {
                self.budget.is_truncated = true;
                return false;
            }
            self.charge(size);
            return true;
        }
        let pending_record_size = std::mem::take(&mut self.pending_record_size);
        self.charge(pending_record_size.saturating_add(size));
        self.budget.has_file_line = true;
        true
    }

    /// Ends the item: true when it is accepted, and its tentative charge stays charged. It is
    /// not accepted when a record line did not fit after a line of the file had been charged,
    /// when record lines are still pending because the item charged no line of the file, or
    /// when the output was cut before it; then its tentative charge is taken back, the
    /// pending lines are dropped and the output is cut. Being accepted does not say that every
    /// line of the item was written, or that it stays within the limit: a first line over the
    /// limit is accepted, and the lines cut after it are told by the item. Without a limit it
    /// is true unless the output was cut before it.
    #[must_use]
    pub fn commit_if_accepted(mut self) -> bool {
        let is_accepted =
            !self.is_rejected && (self.budget.limit.is_none() || self.pending_record_size == 0);
        self.close(is_accepted);
        is_accepted
    }

    /// Charges `size` tentatively, as part of this item.
    fn charge(&mut self, size: u64) {
        self.budget.charged_size = self.budget.charged_size.saturating_add(size);
    }

    /// Settles the item once: when it is not accepted, restores the pre-transaction charge and
    /// whether any text line was charged, and cuts the output.
    fn close(&mut self, is_accepted: bool) {
        if self.is_closed {
            return;
        }
        self.is_closed = true;
        if !is_accepted {
            self.budget.charged_size = self.charged_size_before;
            self.budget.has_file_line = self.has_file_line_before;
            self.budget.is_truncated = true;
            self.pending_record_size = 0;
        }
    }
}

impl Drop for BudgetTransaction<'_> {
    fn drop(&mut self) {
        self.close(false);
    }
}

/// One item of a result and whether it is included in the output. The item is kept either
/// way, so cutting the output at the limit loses no data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Budgeted<T> {
    /// The item.
    pub item: T,
    /// Whether the item is written as usual rather than left to `@more`. An item included
    /// may still have lines that were not written, and its first line may be over the limit;
    /// the item tells which of its lines were written.
    pub is_included: bool,
}

impl<T> Budgeted<T> {
    /// The item made into another by `f`, included as it was.
    #[must_use]
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Budgeted<U> {
        Budgeted {
            item: f(self.item),
            is_included: self.is_included,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use crate::document::output::RenderOptions;
    use crate::document::output::record::{Record, RecordKind};
    use crate::error::Error;

    use super::{Budget, Budgeted};

    fn file_record() -> Record<'static> {
        Record::new(RecordKind::File)
    }

    /// A tail that fails as it is written.
    struct FailingTail;

    impl fmt::Display for FailingTail {
        fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result {
            Err(fmt::Error)
        }
    }

    /// `error` reports that formatting failed and keeps the `fmt::Error` as its cause.
    #[track_caller]
    fn assert_format_failure(error: &Error) {
        assert!(matches!(error, Error::OutputFormat(_)), "{error:?}");
        assert_eq!(error.to_string(), "internal error: cannot format output");
        assert!(std::error::Error::source(error).is_some());
    }

    #[test]
    fn pending_record_is_taken_by_the_first_text_line() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size > 1);
        let limit = record_size - 1;
        let line = 1;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(limit)));
        let mut transaction = budget.begin();
        let accepted: bool = transaction.stage_record(&record).unwrap();
        assert!(accepted);
        assert_eq!(transaction.pending_record_size, record_size);
        assert_eq!(transaction.budget.charged_size, 0);
        assert!(!transaction.budget.has_file_line);
        let accepted: bool = transaction.stage_text_line(line);
        assert!(accepted);
        assert_eq!(transaction.pending_record_size, 0);
        assert!(transaction.budget.has_file_line);
        assert_eq!(transaction.budget.charged_size, record_size + line);
        assert!(transaction.budget.charged_size > limit);
        let written = transaction.budget.charged_size;
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(is_accepted);
        assert_eq!(budget.charged_size, written);
        assert!(!budget.is_truncated());
    }

    #[test]
    fn continued_budget_leaves_the_limit_less_what_was_written_and_no_line_over_it() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let render_options = RenderOptions::new().limit(Some(100));
        let mut budget = Budget::continue_from(render_options, 100 - record_size - 2);
        assert_eq!(budget.remaining(), Some(record_size + 2));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert!(transaction.stage_text_line(2));
        assert!(!transaction.stage_text_line(1));
        assert!(transaction.commit_if_accepted());
        assert_eq!(budget.remaining(), Some(0));
        assert!(budget.is_truncated());

        let mut over = Budget::continue_from(render_options, 150);
        assert_eq!(over.remaining(), Some(0));
        let mut transaction = over.begin();
        assert!(!transaction.stage_record(&record).unwrap());
        assert!(!transaction.commit_if_accepted());

        let mut unlimited = Budget::continue_from(RenderOptions::new(), 150);
        assert_eq!(unlimited.remaining(), None);
        assert!(unlimited.try_add_whole_text(1000));
    }

    #[test]
    fn commit_drops_a_pending_record_with_no_text() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size > 1);
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size - 1)));
        let mut transaction = budget.begin();
        let accepted: bool = transaction.stage_record(&record).unwrap();
        assert!(accepted);
        assert_eq!(transaction.pending_record_size, record_size);
        assert_eq!(transaction.budget.charged_size, 0);
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(!is_accepted);
        assert_eq!(budget.charged_size, 0);
        assert!(!budget.has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn record_after_text_that_does_not_fit_is_not_pending() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size >= 1);
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            assert!(transaction.stage_text_line(1));
            assert!(transaction.commit_if_accepted());
        }
        assert!(budget.has_file_line);
        let written = budget.charged_size;
        {
            let mut transaction = budget.begin();
            let accepted: bool = transaction.stage_record(&record).unwrap();
            assert!(!accepted);
            assert_eq!(transaction.pending_record_size, 0);
            assert_eq!(transaction.budget.charged_size, written);
        }
        assert_eq!(budget.charged_size, written);
        assert!(budget.has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn first_text_line_is_kept_when_it_does_not_fit() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size >= 1);
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert_eq!(transaction.pending_record_size, 0);
        assert_eq!(transaction.budget.charged_size, record_size);
        let line = 1;
        let accepted: bool = transaction.stage_text_line(line);
        assert!(accepted);
        assert!(transaction.budget.has_file_line);
        assert_eq!(transaction.budget.charged_size, record_size + line);
        assert!(transaction.budget.charged_size > record_size);
        let written = transaction.budget.charged_size;
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(is_accepted);
        assert_eq!(budget.charged_size, written);
    }

    #[test]
    fn text_line_after_the_first_that_does_not_fit_is_refused() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let first = 1;
        let limit = record_size + first;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(limit)));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert!(transaction.stage_text_line(first));
        assert!(transaction.budget.has_file_line);
        assert_eq!(transaction.budget.charged_size, limit);
        let written = transaction.budget.charged_size;
        let accepted: bool = transaction.stage_text_line(1);
        assert!(!accepted);
        assert_eq!(transaction.pending_record_size, 0);
        assert_eq!(transaction.budget.charged_size, written);
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(is_accepted);
        assert_eq!(budget.charged_size, written);
        assert!(budget.is_truncated());
    }

    #[test]
    fn accepted_charge_keeps_its_size() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let line = 3;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + line)));
        let mut transaction = budget.begin();
        let record_accepted: bool = transaction.stage_record(&record).unwrap();
        assert!(record_accepted);
        assert_eq!(transaction.pending_record_size, 0);
        assert_eq!(transaction.budget.charged_size, record_size);
        let line_accepted: bool = transaction.stage_text_line(line);
        assert!(line_accepted);
        assert_eq!(transaction.budget.charged_size, record_size + line);
        let written = transaction.budget.charged_size;
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(is_accepted);
        assert_eq!(budget.charged_size, written);
        assert!(budget.has_file_line);
        assert!(!budget.is_truncated());
    }

    #[test]
    fn dropped_charge_takes_back_what_it_added_and_cuts_the_output() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let line = 2;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size * 2 + line * 2)));
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            assert!(transaction.stage_text_line(line));
            assert!(transaction.commit_if_accepted());
        }
        let written = budget.charged_size;
        let has_file_line = budget.has_file_line;
        assert!(has_file_line);
        assert_eq!(written, record_size + line);
        assert!(!budget.is_truncated());
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            assert!(transaction.stage_text_line(line));
            assert_eq!(
                transaction.budget.charged_size,
                written + record_size + line
            );
        }
        assert_eq!(budget.charged_size, written);
        assert_eq!(budget.has_file_line, has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn uncommitted_transaction_takes_back_a_pending_record_and_its_first_line() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size > 1);
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size - 1)));
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            assert_eq!(transaction.pending_record_size, record_size);
            assert!(transaction.stage_text_line(2));
            assert_eq!(transaction.budget.charged_size, record_size + 2);
            assert!(transaction.budget.has_file_line);
        }
        assert_eq!(budget.charged_size, 0);
        assert!(!budget.has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn rollback_restores_exact_charge_even_after_u64_saturation() {
        let record = file_record();
        let mut budget = Budget::new(RenderOptions::new().limit(Some(u64::MAX)));
        budget.charged_size = 42;
        {
            let mut transaction = budget.begin();
            assert!(transaction.stage_record(&record).unwrap());
            assert!(transaction.stage_text_line(u64::MAX));
            assert_eq!(transaction.budget.charged_size, u64::MAX);
            // Drop without committing: must restore exact pre-transaction 42, not 0.
        }
        assert_eq!(budget.charged_size, 42);
        assert!(!budget.has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn try_add_records_short_circuits_without_measuring_remaining_records() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let failing = Record {
            tail: Some(&FailingTail),
            ..file_record()
        };
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size - 1)));
        // The first record already exceeds the limit, so `failing` must never be measured.
        assert!(!budget.try_add_records(&[record, failing]).unwrap());
        assert_eq!(budget.charged_size, 0);
        assert!(budget.is_truncated());
    }

    #[test]
    fn first_line_over_the_limit_is_accepted_and_the_next_one_cut() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + 1)));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert!(transaction.stage_text_line(5));
        assert_eq!(transaction.budget.charged_size, record_size + 5);
        assert!(!transaction.budget.is_truncated());
        assert!(!transaction.stage_text_line(1));
        assert!(transaction.budget.is_truncated());
        assert!(transaction.can_stage());
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(is_accepted);
        assert_eq!(budget.charged_size, record_size + 5);
        assert!(budget.is_truncated());
    }

    #[test]
    fn can_stage_measures_nothing_and_turns_false_once_a_record_is_refused() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + 1)));
        {
            let mut transaction = budget.begin();
            assert!(transaction.can_stage());
            assert_eq!(transaction.charged_size_before, 0);
            assert!(transaction.stage_record(&record).unwrap());
            assert!(transaction.stage_text_line(1));
            assert!(transaction.commit_if_accepted());
        }
        let charged_size = budget.charged_size;
        let mut transaction = budget.begin();
        assert!(transaction.can_stage());
        assert!(!transaction.stage_record(&record).unwrap());
        assert!(!transaction.can_stage());
        assert!(!transaction.commit_if_accepted());
        assert_eq!(budget.charged_size, charged_size);

        let mut budget = Budget::new(RenderOptions::new());
        let transaction = budget.begin();
        assert!(transaction.can_stage());
        assert!(transaction.commit_if_accepted());
        assert!(!budget.is_truncated());
    }

    #[test]
    fn item_of_records_is_added_only_when_all_fit() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size * 2)));
        let accepted: bool = budget.try_add_records(&[record, record]).unwrap();
        assert!(accepted);
        assert_eq!(budget.charged_size, record_size * 2);
        assert!(!budget.has_file_line);

        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        let accepted: bool = budget.try_add_records(&[record, record]).unwrap();
        assert!(!accepted);
        assert_eq!(budget.charged_size, 0);
        assert!(!budget.has_file_line);
        assert!(budget.is_truncated());
    }

    #[test]
    fn nothing_fits_once_the_output_is_cut() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        assert!(!budget.try_add_records(&[record, record]).unwrap());
        assert!(budget.is_truncated());
        let accepted: bool = budget.try_add_records(&[record]).unwrap();
        assert!(!accepted);
        assert!(!budget.try_add_records(&[]).unwrap());
        assert!(!budget.try_add_whole(&record, 0).unwrap());
        let mut transaction = budget.begin();
        assert!(!transaction.can_stage());
        assert!(!transaction.stage_records(&[]).unwrap());
        assert!(!transaction.stage_record(&record).unwrap());
        assert!(!transaction.stage_text_line(1));
        assert!(!transaction.commit_if_accepted());
        assert_eq!(budget.charged_size, 0);
    }

    #[test]
    fn cut_line_of_the_file_cuts_the_output_and_its_item_fits() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let line = 1;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + line)));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert!(transaction.stage_text_line(line));
        assert!(!transaction.stage_text_line(line));
        assert!(transaction.commit_if_accepted());
        assert_eq!(budget.charged_size, record_size + line);
        assert!(budget.is_truncated());
        assert!(!budget.try_add_records(&[]).unwrap());
    }

    #[test]
    fn try_add_measured_charges_premeasured_records_and_maps_budgeted() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        let fit = Budgeted {
            item: 1,
            is_included: budget.try_add_measured(record_size),
        };
        assert_eq!(
            fit,
            Budgeted {
                item: 1,
                is_included: true
            }
        );
        assert_eq!(budget.charged_size, record_size);
        let fit = Budgeted {
            item: 2,
            is_included: budget.try_add_measured(record_size),
        };
        assert_eq!(
            fit,
            Budgeted {
                item: 2,
                is_included: false
            }
        );
        assert_eq!(
            fit.map(|item| item * 10),
            Budgeted {
                item: 20,
                is_included: false
            }
        );
        assert_eq!(budget.charged_size, record_size);
    }

    #[test]
    fn record_that_cannot_be_written_is_an_error() {
        let record = Record {
            tail: Some(&FailingTail),
            ..file_record()
        };
        let render_options = RenderOptions::new().limit(Some(100));
        let error = Budget::new(render_options)
            .try_add_records(&[record])
            .unwrap_err();
        assert_format_failure(&error);
        let error = Budget::new(render_options)
            .try_add_whole(&record, 0)
            .unwrap_err();
        assert_format_failure(&error);
    }

    #[test]
    fn required_item_is_added_whether_or_not_it_fits() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        assert!(record_size > 1);

        // It does not fit, and nothing was cut before it: it is counted, and neither cuts
        // the output nor counts as a line of the file.
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size - 1)));
        budget.charge_required(&[record]).unwrap();
        assert_eq!(budget.charged_size, record_size);
        assert!(!budget.has_file_line);
        assert!(!budget.is_truncated());

        // What comes after is settled against what is left.
        assert!(!budget.try_add_records(&[record]).unwrap());
        assert!(budget.is_truncated());

        // After the output was cut it is still added.
        budget.charge_required(&[record, record]).unwrap();
        assert_eq!(budget.charged_size, record_size * 3);
        assert!(budget.is_truncated());

        // Without a limit nothing is measured.
        let record = Record {
            tail: Some(&FailingTail),
            ..file_record()
        };
        let mut budget = Budget::new(RenderOptions::new());
        budget.charge_required(&[record]).unwrap();
        assert_eq!(budget.charged_size, 0);
        let render_options = RenderOptions::new().limit(Some(100));
        let error = Budget::new(render_options)
            .charge_required(&[record])
            .unwrap_err();
        assert_format_failure(&error);
    }

    #[test]
    fn optional_part_that_does_not_fit_is_excluded() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let text = 4;
        assert!(record_size > 1);

        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size - 1)));
        let written = budget.charged_size;
        let accepted: bool = budget.try_add_whole(&record, text).unwrap();
        assert!(!accepted);
        assert_eq!(budget.charged_size, written);
        assert!(!budget.has_file_line);
        assert!(budget.is_truncated());

        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + text)));
        assert!(budget.try_add_whole(&record, 1).unwrap());
        let written = budget.charged_size;
        assert_eq!(written, record_size + 1);
        let accepted: bool = budget.try_add_whole(&record, text).unwrap();
        assert!(!accepted);
        assert_eq!(budget.charged_size, written);
        assert!(budget.is_truncated());
    }

    #[test]
    fn optional_part_that_fits_is_included() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let text = 4;
        let part = record_size + text;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(part * 2)));
        let accepted: bool = budget.try_add_whole(&record, text).unwrap();
        assert!(accepted);
        assert_eq!(budget.charged_size, part);
        assert!(budget.has_file_line);

        let accepted: bool = budget.try_add_whole(&record, text).unwrap();
        assert!(accepted);
        assert_eq!(budget.charged_size, part * 2);
        assert!(!budget.is_truncated());
    }

    #[test]
    fn optional_text_is_charged_only_when_it_fits_and_cuts_the_output_when_not() {
        let mut budget = Budget::new(RenderOptions::new().limit(Some(5)));
        assert!(budget.try_add_whole_text(3));
        assert_eq!(budget.charged_size, 3);
        assert!(budget.has_file_line);
        assert!(!budget.is_truncated());
        assert!(!budget.try_add_whole_text(3));
        assert_eq!(budget.charged_size, 3);
        assert!(budget.is_truncated());
        assert!(!budget.try_add_whole_text(1));
        assert_eq!(budget.charged_size, 3);

        let mut budget = Budget::new(RenderOptions::new());
        assert!(budget.try_add_whole_text(u64::MAX));
        assert_eq!(budget.charged_size, 0);
        assert!(!budget.is_truncated());
    }

    #[test]
    fn no_limit_accepts_everything_without_measuring() {
        let record = Record {
            tail: Some(&FailingTail),
            ..file_record()
        };
        let mut budget = Budget::new(RenderOptions::new());
        let mut transaction = budget.begin();
        let record_accepted: bool = transaction.stage_record(&record).unwrap();
        let line_accepted: bool = transaction.stage_text_line(u64::MAX);
        let is_accepted: bool = transaction.commit_if_accepted();
        assert!(record_accepted);
        assert!(line_accepted);
        assert!(is_accepted);
        assert_eq!(budget.charged_size, 0);
        let optional: bool = budget.try_add_whole(&record, u64::MAX).unwrap();
        assert!(optional);
        assert_eq!(budget.charged_size, 0);
        assert!(!budget.is_truncated());
    }

    #[test]
    fn v6_unlimited_truncated_stage_record_still_returns_true() {
        let record = file_record();
        let mut budget = Budget::new(RenderOptions::new());
        budget.mark_truncated();
        assert!(budget.is_truncated());
        assert!(!budget.try_add_records(&[record]).unwrap());
        assert!(!budget.try_add_whole_text(1));
        let mut transaction = budget.begin();
        assert!(!transaction.can_stage());
        assert!(!transaction.stage_record(&record).unwrap());
        assert!(!transaction.stage_text_line(1));
    }

    #[test]
    fn cut_text_line_refuses_later_smaller_stages_in_the_same_item() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size + 2)));
        let mut transaction = budget.begin();
        assert!(transaction.stage_record(&record).unwrap());
        assert!(transaction.stage_text_line(2));
        assert!(!transaction.stage_text_line(2));
        assert!(transaction.budget.is_truncated());
        assert!(!transaction.stage_text_line(1));
        assert!(!transaction.stage_record(&record).unwrap());
        assert!(transaction.commit_if_accepted());
        assert_eq!(budget.charged_size, record_size + 2);
        assert!(budget.is_truncated());
    }

    #[test]
    fn required_records_are_charged_after_the_output_is_cut() {
        let record = file_record();
        let record_size = record.to_string().len() as u64;
        let mut budget = Budget::new(RenderOptions::new().limit(Some(record_size)));
        assert!(budget.try_add_records(&[record]).unwrap());
        assert!(!budget.try_add_records(&[record]).unwrap());
        assert!(budget.is_truncated());
        budget.charge_required(&[record]).unwrap();
        assert_eq!(budget.charged_size, record_size * 2);
        assert!(budget.is_truncated());
    }

    #[test]
    fn charged_record_bytes_equal_the_written_utf8_length() {
        let record = Record {
            label: Some("marker «§» …"),
            ..file_record()
        };
        let written = record.to_string();
        assert_eq!(record.output_len().unwrap(), written.len());
        assert!(written.len() > written.chars().count());
        let mut budget = Budget::new(RenderOptions::new().limit(Some(written.len() as u64)));
        assert!(budget.try_add_records(&[record]).unwrap());
        assert_eq!(budget.charged_size, written.len() as u64);
        let mut short = Budget::new(RenderOptions::new().limit(Some(written.len() as u64 - 1)));
        assert!(!short.try_add_records(&[record]).unwrap());
        assert_eq!(short.charged_size, 0);
    }

    #[test]
    fn commit_charge_adds_a_local_trial_without_truncating() {
        let mut shared = Budget::new(RenderOptions::new());
        let mut local = Budget::with_limit(std::num::NonZeroU64::new(8));
        assert!(local.try_add_measured(8));
        assert!(!local.try_add_measured(1));
        assert!(local.is_truncated());
        shared.commit_charge(local.size_charged());
        assert!(!shared.is_truncated());
        assert_eq!(shared.size_charged(), 0);
        assert!(shared.try_add_whole_text(1));
    }
}
