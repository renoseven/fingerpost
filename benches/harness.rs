// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Calibration defaults and file handling shared by all benchmark groups.

use std::fs;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use criterion::Criterion;
use criterion::measurement::Measurement;
use fingerpost::{Document, DocumentOptions, Fingerpost};

pub fn criterion<M: Measurement>(measurement: M) -> Criterion<M> {
    Criterion::default()
        .with_measurement(measurement)
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(30)
        .configure_from_args()
}

pub fn open<'a>(library: &'a Fingerpost, path: &Path) -> Document<'a> {
    open_with(library, path, DocumentOptions::new())
}

pub fn open_with<'a>(
    library: &'a Fingerpost,
    path: &Path,
    options: DocumentOptions<'_>,
) -> Document<'a> {
    library
        .open_with(path, options)
        .unwrap_or_else(|error| panic!("open {}: {error}", path.display()))
}

/// Restoring and reading back the working copy are never part of an edit timing.
pub fn restore(path: &Path, original: &str) {
    fs::write(path, original).unwrap_or_else(|error| panic!("restore {}: {error}", path.display()));
}

pub fn assert_file(path: &Path, expected: &[u8], buffer: &mut Vec<u8>) {
    buffer.clear();
    fs::File::open(path)
        .and_then(|mut file| file.read_to_end(buffer))
        .unwrap_or_else(|error| panic!("read back {}: {error}", path.display()));
    assert!(
        buffer == expected,
        "incorrect writeback: {}",
        path.display()
    );
}
