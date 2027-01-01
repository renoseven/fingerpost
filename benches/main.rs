// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Whole calls and individual operations: `cargo bench --no-default-features --bench metrics`.
//! Add `-- --test` to check all outputs without sampling, or `-- --list` for filters.

mod command;
mod example;
mod gate;
mod handbook;
mod harness;
mod large;
mod latency;
mod operations;

pub use gate::{Gates, Group};

use criterion::measurement::WallTime;

use example::Example;

fn main() {
    latency::check();
    let gates = Gates::default();
    let mut criterion = harness::criterion(&gates);
    let dir = tempfile::tempdir().unwrap_or_else(|error| panic!("benchmark directory: {error}"));
    let example = Example::new(dir.path());
    {
        let mut group = gates.group(&mut criterion, "call-handbook");
        handbook::read(&mut group, &example);
        handbook::find(&mut group, &example);
        handbook::edit(&mut group, &example, dir.path());
    }
    large::bench(
        &mut gates.group(&mut criterion, "call-generated"),
        dir.path(),
    );

    // Only whole calls need per-call samples and latency limits.
    let mut criterion = criterion.with_measurement(WallTime);
    operations::bench(&mut criterion, dir.path(), &example);
    criterion.final_summary();
    gates.assert_inside();
}
