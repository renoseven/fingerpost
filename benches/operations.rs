// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Library operations on prepared inputs.
//! Use the same filter with `--save-baseline before` and `--baseline before`.

mod edit;
mod find;
mod fixed;
mod measure;
mod read;
mod scan;

use std::path::Path;

use criterion::Criterion;

use crate::example::Example;

use fixed::Fixed;

pub fn bench(criterion: &mut Criterion, dir: &Path, example: &Example<'_>) {
    let small = Fixed::new(dir, 1);
    let multi = Fixed::new(dir, 16);
    read::bench(criterion, dir, example);
    scan::bench(criterion, [&small, &multi]);
    find::bench(criterion, &multi);
    edit::bench(criterion, dir, &small);
}
