// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared process-test fixtures.
//!
//! A child is started with every `FINGERPOST_` variable removed and then only the
//! variables that case sets. Other variables, including `LLVM_PROFILE_FILE`, stay.
//! The test process does not change its own environment or current directory.
//! Children that are not the long-running MCP server get a closed standard input.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::LazyLock;
use std::thread;
use std::time::{Duration, Instant};

use fingerpost::{Document, Fingerpost};

/// The `fingerpost` binary. Compiled only when that binary is built.
#[cfg(feature = "cli")]
#[must_use]
pub fn fingerpost_program() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_fingerpost"))
}

/// A command for `program` with `FINGERPOST_*` removed, stdout and stderr piped, and stdin closed.
///
/// Callers that need a live stdin, the MCP server, replace the stdin afterwards.
#[must_use]
pub fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"FINGERPOST_") {
            command.env_remove(key);
        }
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

/// Runs `command` to completion and keeps its output.
#[must_use]
pub fn output_of(command: &mut Command) -> Output {
    command
        .output()
        .unwrap_or_else(|error| panic!("spawn {}: {error}", program_of(command)))
}

/// Reads a child's stderr on another thread so a full pipe cannot stall it.
pub fn stderr_reader(child: &mut Child) -> thread::JoinHandle<Vec<u8>> {
    let mut stderr = child.stderr.take().unwrap();
    thread::spawn(move || {
        let mut buf = Vec::new();
        stderr.read_to_end(&mut buf).unwrap();
        buf
    })
}

/// Reads a child's stdout on another thread.
#[cfg(all(unix, feature = "cli"))]
pub fn stdout_reader(child: &mut Child) -> thread::JoinHandle<Vec<u8>> {
    let mut stdout = child.stdout.take().unwrap();
    thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).unwrap();
        buf
    })
}

/// Waits for `child`, and kills it if it is still running after `timeout`.
pub fn wait_child(child: &mut Child, timeout: Duration) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not exit within {timeout:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

/// UTF-8 text of `bytes`, or the lossy text in the panic.
#[track_caller]
#[must_use]
pub fn utf8(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap_or_else(|_| panic!("not utf-8: {bytes:?}"))
}

#[track_caller]
pub fn assert_unexpected_argument(output: &Output, switch: &str) {
    assert_eq!(output.status.code(), Some(2), "{}", utf8(&output.stderr));
    assert_eq!(utf8(&output.stdout), "");
    let stderr = utf8(&output.stderr);
    assert!(
        stderr.starts_with(&format!("error: unexpected argument '{switch}' found\n")),
        "{stderr}"
    );
}

/// A file under `tests/fixtures`.
#[must_use]
pub fn core_fixture(name: &str) -> PathBuf {
    core_dir().join("tests/fixtures").join(name)
}

/// Opens a fixture document, from the one `Fingerpost` the process tests share.
#[must_use]
pub fn open_fixture(path: &Path) -> Document<'static> {
    static FINGERPOST: LazyLock<Fingerpost> = LazyLock::new(Fingerpost::new);
    FINGERPOST
        .open(path)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
}

/// Waits until `dir` holds at least `count` `.fingerpost-` temporary files.
#[cfg(unix)]
pub fn wait_for_fingerpost_temps(dir: &Path, count: usize) {
    let start = Instant::now();
    while fingerpost_temp_count(dir) < count {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "timed out waiting for {count} temp files in {}",
            dir.display()
        );
        thread::sleep(Duration::from_millis(10));
    }
}

/// `dir` has no `.fingerpost-` temporary file left.
#[cfg(unix)]
#[track_caller]
pub fn assert_no_fingerpost_temps(dir: &Path) {
    let left = fingerpost_temp_count(dir);
    assert_eq!(left, 0, "temp files left in {}", dir.display());
}

/// How many `.fingerpost-` temporary files `dir` holds.
#[cfg(unix)]
#[must_use]
fn fingerpost_temp_count(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter(|entry| {
            entry.as_ref().is_ok_and(|entry| {
                entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b".fingerpost-")
            })
        })
        .count()
}

fn core_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn program_of(command: &Command) -> String {
    command.get_program().to_string_lossy().into_owned()
}
