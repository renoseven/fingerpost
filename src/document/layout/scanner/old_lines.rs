// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The old lines a splice reads back around the lines it replaces.

use std::cell::RefCell;
use std::ops::ControlFlow;

use crate::document::chunk::{Chunk, ChunkPool, ChunkReader};
use crate::document::encoding::{DecodingState, LineTerminator};
use crate::document::layout::lines::{LineNumber, LineRange};
use crate::document::layout::{Layout, LineWindows};
use crate::error::Error;

use super::splicer::SpliceRegion;

/// The lines of the file a layout is spliced from, read back as they are asked for and checked
/// to be those the scan saw. A splice of many runs asks for a few lines around each, so the
/// lines around runs that lie close together are read from the file at once.
#[derive(Debug)]
pub struct OldLines<'s> {
    layout: &'s Layout,
    /// Borrowed only within one method: what a method hands to its caller is a copy, or the
    /// text of a line while the caller looks at it.
    windows: RefCell<LineWindows<'s>>,
}

impl<'s> OldLines<'s> {
    /// The old lines of `layout`, in the file of `reader`, for a splice that replaces
    /// `regions`, in line order. Reads nothing yet.
    ///
    /// # Panics
    ///
    /// Panics when `layout` has no line values to check what is read against.
    #[must_use]
    #[track_caller]
    pub fn new<'r>(
        layout: &'s Layout,
        reader: &'s ChunkReader,
        pool: &'s ChunkPool,
        regions: impl IntoIterator<Item = &'r SpliceRegion>,
    ) -> Self {
        let line_count = layout.line_count();
        // The line before a region and the line after it are read for every region.
        let around = regions.into_iter().filter_map(|region| {
            let first = region.first_line().saturating_sub(1).max(1);
            let last = region.after_line().min(line_count);
            LineRange::new(LineNumber::new(first)?, LineNumber::new(last)?)
        });
        Self {
            layout,
            windows: RefCell::new(LineWindows::new(layout, reader, pool, around)),
        }
    }

    /// The layout the lines are of.
    pub fn layout(&self) -> &'s Layout {
        self.layout
    }

    /// Reads the decoding chunk of `lines` and hands it to `f` while the window still holds it.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`LineWindows::read_decoding_chunk`].
    pub fn with_decoding_chunk<T>(
        &self,
        lines: LineRange,
        f: impl FnOnce(&Chunk<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut windows = self.windows.borrow_mut();
        let chunk = windows.read_decoding_chunk(lines)?;
        f(&chunk)
    }

    /// The text of line `line`, without its newline; `None` past the end of the file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`OldLines::visit`].
    pub fn find_text(&self, line: LineNumber) -> Result<Option<String>, Error> {
        let mut found = None;
        self.visit(line.as_u32(), line.as_u32(), |_, text| {
            found = Some(text.to_owned());
            ControlFlow::Break(())
        })?;
        Ok(found)
    }

    /// Hands the lines from `first` through `last` to `visit` in order, each with its number and
    /// its text without its newline, until `visit` breaks. `visit` reads no old line itself.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`LineWindows::read_decoding_chunk`].
    pub fn visit(
        &self,
        first: u32,
        last: u32,
        mut visit: impl FnMut(u32, &str) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        let Some(lines) = LineNumber::new(first)
            .zip(LineNumber::new(last))
            .and_then(|(first, last)| LineRange::new(first, last))
        else {
            return Ok(());
        };
        let mut windows = self.windows.borrow_mut();
        for location in self.layout.locations(lines) {
            let chunk = windows.read_decoding_chunk(location.line_range())?;
            let Some(text) = location.text_in(&chunk.text()) else {
                panic!("lines are not in the chunk read to decode them");
            };
            for (line, with_ending) in
                (location.line_range().start().as_u32()..).zip(text.split_inclusive('\n'))
            {
                if visit(line, LineTerminator::strip(with_ending)).is_break() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The state of ISO-2022-JP decoding at the start of line `line`: for a line that does not
    /// start in the initial state, the state the bytes from the nearest line before it that
    /// does leave. The new lines of a splice end in the state the old lines they replace end
    /// in, so an old line starts in the same state in the new file.
    ///
    /// # Errors
    ///
    /// Returns the errors of [`LineWindows::read_decoding_chunk`].
    pub fn read_decoding_state(&self, line: u32) -> Result<DecodingState, Error> {
        let layout = self.layout;
        if !LineNumber::new(line).is_some_and(|line| layout.is_non_initial_line(line)) {
            return Ok(DecodingState::INITIAL);
        }
        let before = layout
            .decoding_start(line)
            .and_then(|from| layout.line_index().line_number(from))
            .zip(line.checked_sub(1).and_then(LineNumber::new))
            .and_then(|(first, last)| LineRange::new(first, last));
        let Some(before) = before else {
            return Ok(DecodingState::INITIAL);
        };
        let mut windows = self.windows.borrow_mut();
        let chunk = windows.read_decoding_chunk(before)?;
        Ok(layout
            .encoding
            .end_state(chunk.as_bytes(), DecodingState::INITIAL))
    }
}
