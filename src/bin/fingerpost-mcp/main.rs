// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! `fingerpost-mcp`: the MCP server, speaking over standard input and output.

mod args;
mod description;
mod error;
mod input;
mod locks;
mod server;
mod tool;

use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use fingerpost::Fingerpost;
use fingerpost::error::ErrorChain;
use fingerpost::logger;

use crate::args::Args;
use crate::error::ServerError;
use crate::server::Server;

/// Runs `run`. On error, writes what the error has to say, then returns the exit code.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            write_error(&error);
            exit_code(&error)
        }
    }
}

/// Parses the arguments, installs the logger, builds the runtime, and serves until the client disconnects.
fn run() -> Result<(), ServerError> {
    let args = match Args::try_parse() {
        Ok(args) => args,
        Err(help) if !help.use_stderr() => return help.print().map_err(ServerError::Write),
        Err(usage) => return Err(ServerError::Args(usage)),
    };
    logger::install(args.verbose)?;
    let fingerpost = Fingerpost::new().threads(args.threads);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(ServerError::Runtime)?;
    runtime.block_on(Server::new(fingerpost, args.limit).run())
}

/// The exit code of a call error.
const EXIT_CALL_ERROR: u8 = 2;

/// Writes what a server error has to say. A closed pipe writes nothing. A usage error is written as clap writes it to stderr. Every other error writes `ErrorChain` to stderr.
fn write_error(error: &ServerError) {
    let written = match error {
        ServerError::Write(source) if source.kind() == io::ErrorKind::BrokenPipe => return,
        ServerError::Args(e) => e.print(),
        ServerError::Write(_)
        | ServerError::Runtime(_)
        | ServerError::Handshake(_)
        | ServerError::ServiceTaskJoinFailed(_)
        | ServerError::Logger(_) => writeln!(io::stderr().lock(), "{}", ErrorChain::new(error)),
    };
    if let Err(io_error) = written {
        tracing::warn!(error = %io_error, "could not write the error to stderr");
    }
}

/// The exit code of this error: 0 when the pipe was closed, 2 otherwise.
fn exit_code(error: &ServerError) -> ExitCode {
    match error {
        ServerError::Write(source) if source.kind() == io::ErrorKind::BrokenPipe => {
            ExitCode::SUCCESS
        }
        ServerError::Args(_)
        | ServerError::Write(_)
        | ServerError::Runtime(_)
        | ServerError::Handshake(_)
        | ServerError::ServiceTaskJoinFailed(_)
        | ServerError::Logger(_) => ExitCode::from(EXIT_CALL_ERROR),
    }
}

#[cfg(test)]
mod test_support {
    use std::time::{Duration, Instant};

    /// A multi-thread runtime for tests that wait on locks or blocking work.
    pub fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    /// A `JoinError` from a panic that the runtime caught.
    pub fn join_error_from_panic() -> tokio::task::JoinError {
        runtime().block_on(async {
            tokio::task::spawn_blocking(|| panic!("worker panicked"))
                .await
                .unwrap_err()
        })
    }

    /// Polls until `ready`. The deadline only guards against a hang.
    pub async fn wait_until(mut ready: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while !ready() {
            if start.elapsed() >= Duration::from_secs(10) {
                return false;
            }
            tokio::task::yield_now().await;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::process::ExitCode;

    use fingerpost::logger;
    use rmcp::service::ServerInitializeError;

    use crate::args::Args;
    use crate::error::ServerError;
    use crate::test_support::join_error_from_panic;

    use super::{EXIT_CALL_ERROR, exit_code};

    fn assert_exit(error: &ServerError, code: u8) {
        assert_eq!(
            format!("{:?}", exit_code(error)),
            format!("{:?}", ExitCode::from(code)),
        );
    }

    #[test]
    fn exit_code_is_zero_for_a_broken_pipe_and_two_otherwise() {
        assert_exit(
            &ServerError::Write(io::Error::new(io::ErrorKind::BrokenPipe, "closed")),
            0,
        );
        assert_exit(
            &ServerError::Write(io::Error::other("disk full")),
            EXIT_CALL_ERROR,
        );
        assert_exit(
            &ServerError::Runtime(io::Error::other("runtime")),
            EXIT_CALL_ERROR,
        );

        let usage = {
            use clap::{CommandFactory, FromArgMatches};
            let matches = Args::command()
                .mut_args(|arg| arg.env(None::<&'static str>))
                .try_get_matches_from(["fingerpost-mcp", "--bogus"]);
            match matches {
                Ok(matches) => Args::from_arg_matches(&matches).unwrap_err(),
                Err(error) => error,
            }
        };
        assert_exit(&ServerError::Args(usage), EXIT_CALL_ERROR);
        assert_exit(
            &ServerError::from(Box::new(ServerInitializeError::Cancelled)),
            EXIT_CALL_ERROR,
        );
        assert_exit(
            &ServerError::ServiceTaskJoinFailed(join_error_from_panic()),
            EXIT_CALL_ERROR,
        );
        assert_exit(&ServerError::from(logger::LoggerError), EXIT_CALL_ERROR);
    }
}
