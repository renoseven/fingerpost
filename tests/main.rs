// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The integration test target: the library interface tests and the process
//! tests of the `fingerpost` and `fingerpost-mcp` binaries.
//! A process test module is declared only with the feature of the binary it starts.

// These modules are `#[cfg(test)]` so the `allow-unwrap-in-tests` setting covers their
// helpers. An integration-test crate does not get that from `#[test]` alone.
#[cfg(test)]
mod library_fixture;
#[cfg(test)]
#[cfg(feature = "mcp")]
mod mcp_client;
#[cfg(test)]
#[cfg(any(feature = "cli", feature = "mcp"))]
mod process_fixture;
#[cfg(test)]
mod snapshot;

#[cfg(test)]
mod chunk_seams;
#[cfg(test)]
mod edit_source;
#[cfg(test)]
mod file_encoding;
#[cfg(test)]
mod find_output;
#[cfg(test)]
mod fingerprint_tracking;
#[cfg(test)]
mod library_output;
#[cfg(test)]
mod render_options;

#[cfg(test)]
mod spec_check;
#[cfg(test)]
mod spec_edit;
#[cfg(test)]
mod spec_find;
#[cfg(test)]
mod spec_outline;
#[cfg(test)]
mod spec_read;

#[cfg(test)]
#[cfg(feature = "cli")]
mod cli;
#[cfg(test)]
#[cfg(feature = "cli")]
mod cli_paths;
#[cfg(test)]
#[cfg(feature = "cli")]
mod cli_threads;

#[cfg(test)]
#[cfg(feature = "mcp")]
mod mcp_schema;
#[cfg(test)]
#[cfg(feature = "mcp")]
mod mcp_startup;
#[cfg(test)]
#[cfg(feature = "mcp")]
mod mcp_tools;

#[cfg(test)]
#[cfg(feature = "cli")]
mod cli_library_parity;
#[cfg(test)]
#[cfg(all(feature = "cli", feature = "mcp"))]
mod cli_mcp_parity;
