// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The call errors of the command line.

use std::path::PathBuf;
use std::{fmt, io};

use fingerpost::error::{self, Error};
use fingerpost::logger;

/// Why a text is not on standard output in full. Part of it may be there.
#[derive(Debug, thiserror::Error)]
pub enum StdoutError {
    /// Standard output cannot be written.
    #[error(transparent)]
    Write(#[from] io::Error),
    /// The result failed to write itself, with standard output fine.
    #[error("cannot format result")]
    Format(#[from] fmt::Error),
}

/// A call error of one command: a usage error, a call error of the library, a logger
/// installed twice, or standard output not written in full.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// A usage error; help and version are written by `run`, not returned here.
    #[error(transparent)]
    Args(#[from] clap::Error),
    /// A call error of the library. An edit that returns one changed nothing.
    #[error(transparent)]
    Core(#[from] Error),
    /// A program defect: the subscriber installed twice.
    #[error(transparent)]
    Logger(#[from] logger::LoggerError),
    /// Standard output, help and version included, could not be written in full. No file was
    /// changed.
    #[error("output may be incomplete")]
    Write(#[from] StdoutError),
    /// The file was edited, and then standard output could not be written in full. The edit
    /// stands: running the command again would edit the file twice.
    #[error("file '{}' was edited, but output may be incomplete", error::display_path(.path))]
    WriteAfterEdit {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of writing the result of the edit.
        source: StdoutError,
    },
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::{fmt, io};

    use fingerpost::error::{EditError, Error, ErrorChain};
    use fingerpost::logger;

    use crate::args::Args;

    use super::{CliError, StdoutError};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<CliError>();
    };

    #[test]
    fn cli_error_displays_each_variant() {
        let usage = {
            use clap::{CommandFactory, FromArgMatches};
            fn strip(command: clap::Command) -> clap::Command {
                command
                    .mut_args(|arg| arg.env(None::<&'static str>))
                    .mut_subcommands(strip)
            }
            let matches = strip(Args::command()).try_get_matches_from(["fingerpost"]);
            match matches {
                Ok(matches) => Args::from_arg_matches(&matches).unwrap_err(),
                Err(error) => error,
            }
        };
        let args = CliError::Args(usage);
        assert_eq!(
            args.to_string(),
            "\
Look up and edit long documents by section and fingerprint

Usage: fingerpost [OPTIONS] <COMMAND>

Commands:
  find    Find patterns in the whole document or one section
  read    Read sections or lines and check fingerprints. Omit targets for the outline
  edit    Replace exact passages in one document, all or none
  prompt  Print vendor-neutral agent instructions for using the CLI
  help    Print this message or the help of the given subcommand(s)

Options:
  -v, --verbose...  Write diagnostics to stderr. Repeat for more detail
  -h, --help        Print help
  -V, --version     Print version
"
        );

        assert_eq!(
            CliError::Logger(logger::LoggerError).to_string(),
            "logger already installed"
        );
        let no_edit = Error::from(EditError::NoEdit);
        assert_eq!(
            CliError::from(no_edit).to_string(),
            EditError::NoEdit.to_string()
        );
    }

    /// Whether the file was edited is in the first line; what went wrong with the output, once,
    /// under it.
    #[test]
    fn output_error_says_whether_the_file_was_edited_and_gives_the_cause_once() {
        let after_edit = |source| CliError::WriteAfterEdit {
            path: PathBuf::from("it's.md"),
            source,
        };
        let disk_full = || StdoutError::from(io::Error::other("disk full"));
        let format = || StdoutError::from(fmt::Error);
        for (error, expected) in [
            (
                CliError::from(disk_full()),
                "error: output may be incomplete\n\nCaused by:\n    disk full".to_owned(),
            ),
            (
                after_edit(disk_full()),
                "error: file 'it's.md' was edited, but output may be incomplete\n\n\
                 Caused by:\n    disk full"
                    .to_owned(),
            ),
            (
                CliError::from(format()),
                format!(
                    "error: output may be incomplete\n\n\
                     Caused by:\n    cannot format result\n    {}",
                    fmt::Error
                ),
            ),
        ] {
            assert_eq!(ErrorChain::new(&error).to_string(), expected);
        }
    }
}
