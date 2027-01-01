// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! MCP startup arguments: version, unknown flags, and output limits.

use std::path::Path;

use crate::process_fixture::{self, utf8};

#[test]
fn version_is_the_package_version_and_an_unknown_flag_exits_two() {
    let mut version = process_fixture::command(Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp")));
    version.arg("--version");
    let version = process_fixture::output_of(&mut version);
    assert_eq!(version.status.code(), Some(0), "{}", utf8(&version.stderr));
    assert_eq!(utf8(&version.stderr), "");
    assert_eq!(
        utf8(&version.stdout),
        format!("fingerpost-mcp {}\n", env!("FINGERPOST_VERSION"))
    );

    for flag in ["--bogus", "--tokenizer", "-k", "--encoding", "--format"] {
        let mut unknown = process_fixture::command(Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp")));
        process_fixture::assert_unexpected_argument(
            &process_fixture::output_of(unknown.arg(flag)),
            flag,
        );
    }
}

#[test]
fn empty_numeric_environment_values_prevent_startup() {
    for (name, flag) in [
        ("FINGERPOST_LIMIT", "--limit <LIMIT>"),
        ("FINGERPOST_THREADS", "--threads <THREADS>"),
    ] {
        let mut command = process_fixture::command(Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp")));
        command.env(name, "");
        let output = process_fixture::output_of(&mut command);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(utf8(&output.stdout), "");
        assert_eq!(
            utf8(&output.stderr),
            format!(
                "error: invalid value '' for '{flag}': cannot parse integer from empty string\n\nFor more information, try '--help'.\n"
            )
        );
    }
}

#[test]
fn limit_12k_exits_two_and_help_exits_zero() {
    let mut limit = process_fixture::command(Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp")));
    limit.env("FINGERPOST_LIMIT", "12k");
    let limit = process_fixture::output_of(&mut limit);
    assert_eq!(limit.status.code(), Some(2));
    assert_eq!(utf8(&limit.stdout), "");
    assert_eq!(
        utf8(&limit.stderr),
        "error: invalid value '12k' for '--limit <LIMIT>': invalid digit found in string\n\nFor more information, try '--help'.\n"
    );

    let program = Path::new(env!("CARGO_BIN_EXE_fingerpost-mcp"));
    let mut help = process_fixture::command(program);
    help.arg("-h");
    let help = process_fixture::output_of(&mut help);
    assert_eq!(help.status.code(), Some(0));
    assert_eq!(utf8(&help.stderr), "");
    let name = program.file_name().unwrap().to_str().unwrap();
    assert_eq!(
        utf8(&help.stdout),
        format!(
            "\
MCP server that looks up and edits long documents by section and fingerprint, over stdio

Usage: {name} [OPTIONS]

Options:
  -l, --limit <LIMIT>      Limit in bytes on one output. 0 means unset [env: FINGERPOST_LIMIT=] [default: 32768]
      --threads <THREADS>  How many threads to use. 0 or omitted follows the size of the job [env: FINGERPOST_THREADS=]
  -v, --verbose...         Write diagnostics to stderr. Repeat for more detail
  -h, --help               Print help
  -V, --version            Print version
"
        )
    );
}
