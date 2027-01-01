// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Startup arguments, derived with `clap`. Doc comments on the fields are the help.

use clap::{ArgAction, Parser};

/// Default output limit in bytes (32 KiB).
const DEFAULT_LIMIT: u64 = 32768;

/// MCP server that looks up and edits long documents by section and fingerprint, over stdio.
#[derive(Debug, Parser)]
#[command(name = "fingerpost-mcp", version = env!("FINGERPOST_VERSION"))]
pub struct Args {
    /// Limit in bytes on one output. 0 means unset.
    #[arg(short, long, env = "FINGERPOST_LIMIT", default_value_t = DEFAULT_LIMIT)]
    pub limit: u64,

    /// How many threads to use. 0 or omitted follows the size of the job.
    #[arg(long, env = "FINGERPOST_THREADS")]
    pub threads: Option<usize>,

    /// Write diagnostics to stderr. Repeat for more detail.
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,
}

#[cfg(test)]
mod tests {
    use clap::error::ErrorKind;
    use clap::{CommandFactory, FromArgMatches};

    use super::Args;

    fn command_without_env() -> clap::Command {
        Args::command().mut_args(|arg| arg.env(None::<&'static str>))
    }

    fn try_parse_from(args: &[&str]) -> Result<Args, clap::Error> {
        let matches = command_without_env().try_get_matches_from(args)?;
        Args::from_arg_matches(&matches)
    }

    #[test]
    fn try_parse_from_reads_the_flags() {
        let defaults = try_parse_from(&["fingerpost-mcp"]).unwrap();
        assert_eq!(defaults.limit, 32 * 1024);

        let args =
            try_parse_from(&["fingerpost-mcp", "--limit", "12", "--threads", "2", "-vv"]).unwrap();
        assert_eq!(args.limit, 12);
        assert_eq!(args.threads, Some(2));
        assert_eq!(args.verbose, 2);
    }

    #[test]
    fn numeric_flags_reject_empty_values() {
        for flag in ["--limit=", "--threads="] {
            let error = try_parse_from(&["fingerpost-mcp", flag]).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::ValueValidation, "{error}");
        }
    }

    #[test]
    fn zero_unsets_the_limit() {
        let args = try_parse_from(&["fingerpost-mcp", "--limit", "0"]).unwrap();
        assert_eq!(args.limit, 0);
        assert!(try_parse_from(&["fingerpost-mcp", "--limit", "12k"]).is_err());
    }
}
