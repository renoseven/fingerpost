// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! One command of the command line: makes the `Fingerpost` of the command, opens the document
//! from it, calls the command and writes its result to standard output.

use std::fmt;
use std::io::{self, BufWriter, Write};

use fingerpost::{
    DocumentOptions, EditOptions, FindOptions, Fingerpost, ReadOptions, RenderOptions,
};

use crate::args::{Args, EditMode, FileOptions, Subcommand};
use crate::error::{CliError, StdoutError};
use crate::prompt;

/// The bytes standard output is buffered by before each write: 256 KiB.
const STDOUT_BUFFER_LEN: usize = 256 * 1024;

/// How one command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliStatus {
    /// No business failure, even when `@more` reports omitted content.
    Success,
    /// The written result reports a business failure.
    Failure,
}

impl FileOptions {
    /// Translate the shared file switches into the library's three settings.
    fn library_options(&self) -> (Fingerpost, DocumentOptions<'_>, RenderOptions) {
        (
            Fingerpost::new().threads(self.threads),
            DocumentOptions::new()
                .encoding(self.encoding.as_deref())
                .format(self.format.as_deref()),
            RenderOptions::new().limit(self.limit),
        )
    }
}

/// Runs `args` and writes its result to standard output; returns
/// `CliStatus::Failure` once written when the result holds a failure.
///
/// # Errors
///
/// Returns `CliError::Core` for a library error, and for a result not written in full
/// `CliError::WriteAfterEdit` when the file was edited and `CliError::Write` when nothing was.
/// Edit switch usage errors are already reported by `Args::try_parse`.
pub fn run(args: Args) -> Result<CliStatus, CliError> {
    let has_failures = match args.command {
        Subcommand::Prompt(prompt_args) => {
            write_stdout(|stdout| prompt::write_into(stdout, prompt_args.skill))?;
            false
        }
        Subcommand::Find(find_args) => {
            let (fingerpost, open_options, render_options) = find_args.options.library_options();
            let find_options = FindOptions::new(&find_args.patterns)
                .section(find_args.section.as_deref())
                .regex(find_args.regex)
                .ignore_case(find_args.ignore_case)
                .whole_word(find_args.whole_word)
                .whole(find_args.whole);
            let render_options = render_options
                .brief(find_args.brief)
                .line_number(find_args.line_number);
            let document = fingerpost.open_with(&find_args.file, open_options)?;
            let occurrences = document.find(&find_options, render_options)?;
            write_stdout(|stdout| occurrences.write_into(stdout))?;
            occurrences.has_failures()
        }
        Subcommand::Read(read_args) => {
            let (fingerpost, open_options, render_options) = read_args.options.library_options();
            let read_options = ReadOptions::new()
                .targets(&read_args.targets)
                .depth(read_args.depth);
            let render_options = render_options
                .brief(read_args.brief)
                .line_number(read_args.line_number);
            let document = fingerpost.open_with(&read_args.file, open_options)?;
            let content = document.read(&read_options, render_options)?;
            write_stdout(|stdout| content.write_into(stdout))?;
            content.has_failures()
        }
        Subcommand::Edit(edit_args) => {
            let (fingerpost, open_options, render_options) = edit_args.options.library_options();
            let mut edit_options = EditOptions::new();
            for edit in &edit_args.edits {
                let section = edit.section.as_deref();
                edit_options = match &edit.mode {
                    EditMode::Passage { end } => {
                        edit_options.edit_passage(section, &edit.old, end, &edit.new)
                    }
                    EditMode::All => edit_options.edit_all(section, &edit.old, &edit.new),
                    EditMode::One => edit_options.edit(section, &edit.old, &edit.new),
                };
            }
            let document = fingerpost.open_with(&edit_args.file, open_options)?;
            let edited = document.edit(&edit_options, render_options)?;
            let written = write_stdout(|stdout| {
                edited.write_with_malformed_bytes_hint(
                    stdout,
                    "pass --encoding with a matching encoding",
                )
            });
            // The edits are made all or none: without a failure, the file is edited.
            let has_failures = edited.has_failures();
            written.map_err(|source| {
                if has_failures {
                    CliError::Write(source)
                } else {
                    CliError::WriteAfterEdit {
                        path: edit_args.file,
                        source,
                    }
                }
            })?;
            has_failures
        }
    };
    Ok(if has_failures {
        CliStatus::Failure
    } else {
        CliStatus::Success
    })
}

/// Writes to standard output what `write` writes, as [`BufferedOutput::write`] does.
fn write_stdout(
    write: impl FnOnce(&mut BufferedOutput<io::StdoutLock<'static>>) -> fmt::Result,
) -> Result<(), StdoutError> {
    BufferedOutput::write(io::stdout().lock(), write)
}

/// An output taken as a `fmt::Write`: each part goes into a buffer of [`STDOUT_BUFFER_LEN`]
/// bytes, written out each time it fills, and the error of writing it out is kept, as
/// `fmt::Error` carries none.
struct BufferedOutput<W: Write> {
    buffer: BufWriter<W>,
    error: Option<io::Error>,
}

impl<W: Write> BufferedOutput<W> {
    /// Writes to `out` what `write` writes into the buffer it is handed: a result, piece by
    /// piece through its `write_into`, without a formatter and without first making the whole
    /// of it a `String`. After an error nothing more is written: what is still buffered is
    /// dropped, so a result that fails to write itself leaves nothing of a shorter output.
    fn write(
        out: W,
        write: impl FnOnce(&mut BufferedOutput<W>) -> fmt::Result,
    ) -> Result<(), StdoutError> {
        let mut output = BufferedOutput {
            buffer: BufWriter::with_capacity(STDOUT_BUFFER_LEN, out),
            error: None,
        };
        let written = write(&mut output);
        let BufferedOutput { mut buffer, error } = output;
        let result = match (error, written) {
            (Some(error), _) => Err(StdoutError::Write(error)),
            (None, Err(error)) => Err(StdoutError::Format(error)),
            (None, Ok(())) => buffer.flush().map_err(StdoutError::Write),
        };
        // Dropped whole, the buffer would write out what is left in it.
        drop(buffer.into_parts());
        result
    }
}

impl<W: Write> fmt::Write for BufferedOutput<W> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.buffer.write_all(text.as_bytes()).map_err(|error| {
            self.error = Some(error);
            fmt::Error
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::{self, Write as _};
    use std::io::{self, Write};

    use crate::error::StdoutError;

    use super::{BufferedOutput, STDOUT_BUFFER_LEN};

    /// Takes `room` bytes, then has none left. Counts the writes it refuses.
    struct SmallDisk {
        taken: Vec<u8>,
        room: usize,
        refused: usize,
    }

    impl SmallDisk {
        fn new(room: usize) -> Self {
            Self {
                taken: Vec::new(),
                room,
                refused: 0,
            }
        }
    }

    impl Write for &mut SmallDisk {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let free = self.room - self.taken.len();
            if free == 0 {
                self.refused += 1;
                return Err(io::Error::from(io::ErrorKind::StorageFull));
            }
            let count = bytes.len().min(free);
            self.taken.extend_from_slice(&bytes[..count]);
            Ok(count)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn result_is_written_whole() {
        let mut disk = SmallDisk::new(100);
        BufferedOutput::write(&mut disk, |out| {
            out.write_str("@file\n")?;
            out.write_str("text\n")
        })
        .unwrap();
        assert_eq!(disk.taken, b"@file\ntext\n");
    }

    #[test]
    fn result_that_fails_to_write_itself_is_a_format_error_and_leaves_no_output() {
        let mut disk = SmallDisk::new(100);
        let error = BufferedOutput::write(&mut disk, |out| {
            out.write_str("@file\n")?;
            Err(fmt::Error)
        })
        .unwrap_err();
        assert!(matches!(error, StdoutError::Format(_)), "{error:?}");
        assert_eq!(disk.taken, b"");
    }

    /// The output fails while the result is written, or only when the rest is flushed. Either
    /// way what was written before stays, and the rest is not tried again.
    #[test]
    fn output_that_fails_midway_keeps_its_error_and_is_not_written_again() {
        for parts in [1, 3] {
            let mut disk = SmallDisk::new(10);
            let part = "x".repeat(STDOUT_BUFFER_LEN - 1);
            let error = BufferedOutput::write(&mut disk, |out| {
                (0..parts).try_for_each(|_| out.write_str(&part))
            })
            .unwrap_err();
            assert!(
                matches!(&error, StdoutError::Write(source)
                    if source.kind() == io::ErrorKind::StorageFull),
                "{error:?}"
            );
            assert_eq!(disk.taken.len(), 10);
            assert_eq!(disk.refused, 1, "{parts} parts");
        }
    }
}
