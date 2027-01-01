// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The `fingerpost` command line.

mod args;
mod cli;
mod error;
mod prompt;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use fingerpost::error::ErrorChain;
use fingerpost::logger;

use crate::args::Args;
use crate::cli::CliStatus;
use crate::error::{CliError, StdoutError};

/// The exit code of a failure in the result.
const EXIT_BUSINESS_FAILURE: u8 = 1;
/// The exit code of a call error.
const EXIT_CALL_ERROR: u8 = 2;

/// Runs `run`; on an error writes what the error has to say first, then gives the exit code
/// for how the command ended or the error.
fn main() -> ExitCode {
    let result = run();
    if let Err(error) = &result
        && let Err(io_error) = write_error(error, &mut io::stderr().lock())
    {
        // There is nowhere else to report it.
        tracing::warn!(error = %io_error, "could not write the error to stderr");
    }
    exit_code(&result)
}

/// Parses the arguments, installs the logger for the count of `-v`, runs the command and
/// writes its result to standard output.
fn run() -> Result<CliStatus, CliError> {
    let mut args = match Args::try_parse() {
        Ok(args) => args,
        Err(help) if !help.use_stderr() => {
            help.print().map_err(StdoutError::Write)?;
            return Ok(CliStatus::Success);
        }
        Err(usage) => return Err(CliError::Args(usage)),
    };
    args.pair_edits().map_err(CliError::Args)?;
    logger::install(args.verbose)?;
    cli::run(args)
}

/// Whether standard output could not be written because the pipe was closed.
fn is_broken_pipe(error: &CliError) -> bool {
    match error {
        CliError::Write(StdoutError::Write(source))
        | CliError::WriteAfterEdit {
            source: StdoutError::Write(source),
            ..
        } => source.kind() == io::ErrorKind::BrokenPipe,
        CliError::Write(StdoutError::Format(_))
        | CliError::WriteAfterEdit {
            source: StdoutError::Format(_),
            ..
        }
        | CliError::Args(_)
        | CliError::Core(_)
        | CliError::Logger(_) => false,
    }
}

/// Writes what the error has to say: nothing for a closed pipe; a usage error as `clap` writes
/// it to standard error; the rest as an `ErrorChain` into `stderr`.
fn write_error(error: &CliError, stderr: &mut impl Write) -> io::Result<()> {
    if is_broken_pipe(error) {
        return Ok(());
    }
    match error {
        CliError::Args(usage) => usage.print(),
        CliError::Core(_)
        | CliError::Logger(_)
        | CliError::Write(_)
        | CliError::WriteAfterEdit { .. } => writeln!(stderr, "{}", ErrorChain::new(error)),
    }
}

/// The exit code of the command: 0 for success, 1 for a business failure; for an
/// error, 0 when the pipe was closed and 2 otherwise.
fn exit_code(result: &Result<CliStatus, CliError>) -> ExitCode {
    match result {
        Ok(CliStatus::Success) => ExitCode::SUCCESS,
        Ok(CliStatus::Failure) => ExitCode::from(EXIT_BUSINESS_FAILURE),
        Err(error) if is_broken_pipe(error) => ExitCode::SUCCESS,
        Err(
            CliError::Args(_)
            | CliError::Core(_)
            | CliError::Logger(_)
            | CliError::Write(_)
            | CliError::WriteAfterEdit { .. },
        ) => ExitCode::from(EXIT_CALL_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::path::PathBuf;
    use std::process::ExitCode;

    use fingerpost::error::{ChecksumError, EditError, Error};
    use fingerpost::logger;

    use crate::args::Args;
    use crate::cli::CliStatus;
    use crate::error::{CliError, StdoutError};

    use super::{exit_code, write_error};

    /// The error of a write to standard output of kind `kind`, before and after an edit.
    fn output_errors(kind: io::ErrorKind) -> [CliError; 2] {
        let source = || StdoutError::from(io::Error::new(kind, "injected"));
        [
            CliError::from(source()),
            CliError::WriteAfterEdit {
                path: PathBuf::from("notes.md"),
                source: source(),
            },
        ]
    }

    #[test]
    fn exit_code_of_each_ending() {
        assert_eq!(exit_code(&Ok(CliStatus::Success)), ExitCode::from(0));
        assert_eq!(exit_code(&Ok(CliStatus::Failure)), ExitCode::from(1));

        let usage = {
            use clap::{CommandFactory, FromArgMatches};
            fn strip(command: clap::Command) -> clap::Command {
                command
                    .mut_args(|arg| arg.env(None::<&'static str>))
                    .mut_subcommands(strip)
            }
            match strip(Args::command()).try_get_matches_from(["fingerpost"]) {
                Ok(matches) => Args::from_arg_matches(&matches).unwrap_err(),
                Err(error) => error,
            }
        };
        assert_eq!(exit_code(&Err(CliError::Args(usage))), ExitCode::from(2));

        let core = CliError::from(Error::from(EditError::NoEdit));
        assert_eq!(exit_code(&Err(core)), ExitCode::from(2));

        assert_eq!(
            exit_code(&Err(CliError::Logger(logger::LoggerError))),
            ExitCode::from(2),
        );

        for error in output_errors(io::ErrorKind::StorageFull) {
            assert_eq!(exit_code(&Err(error)), ExitCode::from(2));
        }
        for error in output_errors(io::ErrorKind::BrokenPipe) {
            assert_eq!(exit_code(&Err(error)), ExitCode::from(0));
        }
    }

    /// Usage errors go to standard error through `clap`, not into the writer: `tests/cli.rs`
    /// checks what they say.
    #[test]
    fn write_error_writes_the_chain_of_each_variant_but_a_closed_pipe() {
        let written = |error: &CliError| {
            let mut stderr = Vec::new();
            write_error(error, &mut stderr).unwrap();
            String::from_utf8(stderr).unwrap()
        };
        let unreadable = ChecksumError::Read {
            path: PathBuf::from("notes.md"),
            source: io::Error::other("injected"),
        };
        assert_eq!(
            written(&CliError::from(Error::from(unreadable))),
            "error: cannot read file 'notes.md'\n\nCaused by:\n    injected\n"
        );
        assert_eq!(
            written(&CliError::from(Error::from(EditError::NoEdit))),
            "error: no edit provided\n"
        );
        assert_eq!(
            written(&CliError::Logger(logger::LoggerError)),
            "error: logger already installed\n"
        );
        assert_eq!(
            output_errors(io::ErrorKind::StorageFull).map(|error| written(&error)),
            [
                "error: output may be incomplete\n\nCaused by:\n    injected\n",
                "error: file 'notes.md' was edited, but output may be incomplete\n\n\
                 Caused by:\n    injected\n",
            ]
        );
        for error in output_errors(io::ErrorKind::BrokenPipe) {
            assert_eq!(written(&error), "");
        }
    }

    /// The writer that fails here is standard error itself: `main` logs it.
    #[test]
    fn write_error_gives_back_the_error_of_standard_error() {
        let error = CliError::from(Error::from(EditError::NoEdit));
        assert!(write_error(&error, &mut io::Cursor::new([0_u8; 4])).is_err());
    }
}
