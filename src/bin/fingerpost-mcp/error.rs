// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Errors of the MCP server: `ServerError` for the server itself, `ToolError` for one tool call.

use std::path::PathBuf;
use std::{fmt, io};

use fingerpost::error::{self, Error};
use fingerpost::logger;
use rmcp::service::ServerInitializeError;
use tokio::task::JoinError;

/// An error of the server itself: bad startup arguments, a runtime that cannot be built, a
/// failed handshake, failure to join the service task, a logger installed twice, or help and
/// version text that cannot be written.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// Bad startup arguments. `run` writes help and version itself, and they are not errors.
    #[error(transparent)]
    Args(#[from] clap::Error),
    /// The `tokio` runtime could not be built.
    #[error("server not started: cannot create the async runtime")]
    Runtime(#[source] io::Error),
    /// The handshake failed. Boxed so `ServerError` and the `Result` that returns it stay small.
    #[error("server not started: MCP handshake failed")]
    Handshake(#[from] Box<ServerInitializeError>),
    /// `service.waiting()` failed to join the service task, not a returned quit reason.
    #[error("server stopped unexpectedly")]
    ServiceTaskJoinFailed(#[from] JoinError),
    /// A defect of startup or of the server itself: the logger was installed twice.
    #[error(transparent)]
    Logger(#[from] logger::LoggerError),
    /// Help or version text could not be written in full to the process's standard output.
    #[error("output may be incomplete")]
    Write(#[source] io::Error),
}

/// An error of one tool call. It becomes a tool result marked `isError`, and the server stays up.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The path is not empty and is not absolute.
    #[error("path must be absolute")]
    PathNotAbsolute,
    /// A call error from the library. An edit that returns one changed nothing.
    #[error(transparent)]
    Core(#[from] Error),
    /// Writing the tool result into a string failed. No file was changed.
    #[error("tool call failed: cannot format result")]
    Format(#[from] fmt::Error),
    /// The file was edited, and then writing the tool result into a string failed. The edit
    /// stands: making the call again would edit the file twice.
    #[error("file '{}' was edited, but output may be incomplete", error::display_path(.path))]
    FormatAfterEdit {
        /// The path the file was given by.
        path: PathBuf,
        /// The error of writing the result of the edit.
        source: fmt::Error,
    },
    /// Joining the blocking task of a read-only tool, or the one that follows the path of an
    /// edit before the document is opened, failed: nothing was written.
    #[error("tool call failed: worker task did not finish")]
    TaskJoinFailed(#[from] JoinError),
    /// Joining the blocking task of an edit failed, its panic included: whether the edit was
    /// committed is not known.
    #[error("write outcome unknown; verify before retrying")]
    EditOutcomeUnknown(#[source] JoinError),
    /// Cancellation was observed while waiting for the path lock, or under it before opening
    /// the document: nothing was written.
    #[error("tool call cancelled")]
    CancelledBeforeExecution,
}

#[cfg(test)]
mod tests {
    use std::io;

    use fingerpost::Fingerpost;
    use fingerpost::error::ErrorChain;
    use fingerpost::logger;
    use rmcp::service::ServerInitializeError;

    use crate::args::Args;
    use crate::test_support::join_error_from_panic;

    use super::{ServerError, ToolError};

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    const _: fn() = || {
        assert_send_sync_static::<ServerError>();
        assert_send_sync_static::<ToolError>();
    };

    fn assert_sentence(error: &dyn std::error::Error, display: &str) {
        assert_eq!(error.to_string(), display);
        assert!(!display.contains('\n'), "{display:?}");
        assert!(!display.ends_with('.'), "{display:?}");
        let chain = ErrorChain::new(error).to_string();
        match std::error::Error::source(error) {
            None => assert_eq!(chain, format!("error: {display}")),
            Some(source) => {
                assert_eq!(
                    chain,
                    format!("error: {display}\n\nCaused by:\n    {source}")
                );
            }
        }
    }

    #[test]
    fn path_not_absolute_has_no_cause() {
        let error = ToolError::PathNotAbsolute;
        assert_sentence(&error, "path must be absolute");
    }

    #[test]
    fn cancelled_has_no_cause() {
        assert_sentence(&ToolError::CancelledBeforeExecution, "tool call cancelled");
    }

    #[test]
    fn core_is_the_library_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.txt");
        let error = ToolError::from(Fingerpost::new().open(&path).unwrap_err());
        let ToolError::Core(core) = &error else {
            panic!("expected the library error, got {error}");
        };
        assert_eq!(error.to_string(), core.to_string());
        assert_eq!(
            ErrorChain::new(&error).to_string(),
            ErrorChain::new(core).to_string(),
        );
        assert!(error.to_string().contains("cannot open file '"));
        assert!(!error.to_string().contains('\n'));
        assert!(!error.to_string().ends_with('.'));
        assert!(std::error::Error::source(core).is_some());
        assert!(
            ErrorChain::new(&error)
                .to_string()
                .contains("\n\nCaused by:\n")
        );
    }

    #[test]
    fn task_join_failure_names_the_worker_and_keeps_the_join_error() {
        let error = ToolError::TaskJoinFailed(join_error_from_panic());
        assert_sentence(&error, "tool call failed: worker task did not finish");
        let source = std::error::Error::source(&error).unwrap();
        assert!(
            source
                .to_string()
                .contains("panicked with message \"worker panicked\"")
        );
    }

    #[test]
    fn edit_outcome_unknown_says_to_verify_and_keeps_the_join_error() {
        let error = ToolError::EditOutcomeUnknown(join_error_from_panic());
        assert_sentence(&error, "write outcome unknown; verify before retrying");
        let source = std::error::Error::source(&error).unwrap();
        assert!(
            source
                .to_string()
                .contains("panicked with message \"worker panicked\"")
        );
    }

    #[test]
    fn runtime_names_the_runtime_and_keeps_the_io_error() {
        let error = ServerError::Runtime(io::Error::other("runtime"));
        assert_sentence(
            &error,
            "server not started: cannot create the async runtime",
        );
    }

    #[test]
    fn handshake_names_the_handshake_and_keeps_the_initialize_error() {
        let error = ServerError::from(Box::new(ServerInitializeError::Cancelled));
        assert_sentence(&error, "server not started: MCP handshake failed");
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "Cancelled",
        );
    }

    #[test]
    fn service_task_join_failure_keeps_the_join_error() {
        let error = ServerError::ServiceTaskJoinFailed(join_error_from_panic());
        assert_sentence(&error, "server stopped unexpectedly");
        let source = std::error::Error::source(&error).unwrap();
        assert!(
            source
                .to_string()
                .contains("panicked with message \"worker panicked\"")
        );
    }

    #[test]
    fn logger_is_the_logger_error() {
        let error = ServerError::from(logger::LoggerError);
        assert_sentence(&error, "logger already installed");
    }

    #[test]
    fn write_names_output_and_keeps_the_io_error() {
        let error = ServerError::Write(io::Error::other("disk full"));
        assert_sentence(&error, "output may be incomplete");
    }

    #[test]
    fn args_is_the_clap_error() {
        let usage = {
            use clap::{CommandFactory, FromArgMatches};
            match Args::command()
                .mut_args(|arg| arg.env(None::<&'static str>))
                .try_get_matches_from(["fingerpost-mcp", "--bogus"])
            {
                Ok(matches) => Args::from_arg_matches(&matches).unwrap_err(),
                Err(error) => error,
            }
        };
        let display = usage.to_string();
        let error = ServerError::from(usage);
        assert_eq!(error.to_string(), display);
        let chain = ErrorChain::new(&error).to_string();
        match std::error::Error::source(&error) {
            None => assert_eq!(chain, format!("error: {display}")),
            Some(source) => {
                let cause = source.to_string();
                assert_eq!(
                    chain,
                    format!("error: {display}\n\nCaused by:\n    {cause}")
                );
            }
        }
    }
}
