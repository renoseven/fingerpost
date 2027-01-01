// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Time only the operation and dropping its return value. Criterion black-boxes the
//! return value and times a batch, so even sub-microsecond cases pay no per-call clock.

use std::cell::LazyCell;

use criterion::BenchmarkGroup;
use criterion::measurement::WallTime;

/// Prepare only selected cases, once. The checked call also primes reusable buffers.
/// The same operation runs in preflight and in the timed loop.
pub fn bench<I, O>(
    group: &mut BenchmarkGroup<'_, WallTime>,
    id: &str,
    prepare: impl FnOnce() -> I,
    mut run: impl FnMut(&I) -> O,
    check: impl FnOnce(O),
) {
    let input = LazyCell::new(prepare);
    let mut check = Some(check);
    group.bench_function(id, |bencher| {
        let input = LazyCell::force(&input);
        if let Some(check) = check.take() {
            check(run(input));
        }
        bencher.iter(|| run(input));
    });
}
