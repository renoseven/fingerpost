// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Criterion estimates the mean and confidence interval from equal-sized batches.
//! Keep individual call times too: a percentile of batch averages is not a tail latency.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::time::{Duration, Instant};

use criterion::measurement::{Measurement, ValueFormatter, WallTime};
use criterion::{BenchmarkGroup, Criterion, SamplingMode};

use crate::latency::Samples;

/// Receives Criterion's measured samples and defers threshold failures until the end.
pub struct Gates {
    samples: Option<RefCell<Samples>>,
    over: RefCell<Vec<String>>,
}

impl Gates {
    /// Flat sampling gives each call the same weight in Criterion's mean.
    pub fn group<'a, 'b>(
        &'b self,
        criterion: &'a mut Criterion<&'b Self>,
        name: &'static str,
    ) -> Group<'a, 'b> {
        let mut group = criterion.benchmark_group(name);
        group.sampling_mode(SamplingMode::Flat);
        Group {
            benchmarks: group,
            name,
            gates: self,
        }
    }

    /// # Panics
    ///
    /// Panics with every command that exceeded its budget.
    pub fn assert_inside(&self) {
        let over = self.over.borrow();
        assert!(over.is_empty(), "over the limit:\n{}", over.join("\n"));
    }
}

impl Default for Gates {
    fn default() -> Self {
        // Quick mode doubles the batch length instead of collecting a flat sample.
        let quick = std::env::args_os().any(|arg| arg == "--quick");
        Self {
            samples: (!quick).then(RefCell::default),
            over: RefCell::default(),
        }
    }
}

// Criterion 0.8 converts measured batches to nanoseconds, but only consults its
// own elapsed wall time during warm-up. Never infer warm-up from an iteration count.
impl Measurement for &Gates {
    type Intermediate = Instant;
    type Value = Vec<Duration>;

    fn start(&self) -> Instant {
        Instant::now()
    }

    fn end(&self, start: Instant) -> Self::Value {
        vec![start.elapsed()]
    }

    fn add(&self, left: &Self::Value, right: &Self::Value) -> Self::Value {
        left.iter().chain(right).copied().collect()
    }

    fn zero(&self) -> Self::Value {
        Vec::new()
    }

    fn to_f64(&self, batch: &Self::Value) -> f64 {
        let elapsed = match &self.samples {
            Some(samples) => samples.borrow_mut().record(batch),
            None => batch.iter().sum(),
        };
        WallTime.to_f64(&elapsed)
    }

    fn formatter(&self) -> &dyn ValueFormatter {
        WallTime.formatter()
    }
}

/// Cases that share a command or a large input.
pub struct Group<'a, 'b> {
    benchmarks: BenchmarkGroup<'a, &'b Gates>,
    name: &'static str,
    gates: &'b Gates,
}

impl Group<'_, '_> {
    /// Run a checked call outside Criterion's calibration before collecting samples.
    ///
    /// # Panics
    ///
    /// Panics on invalid samples, a failed check or a report write error.
    pub fn bench(&mut self, id: &str, limit: Option<Duration>, mut call: impl FnMut() -> Duration) {
        let mut preflight = true;
        self.benchmarks.bench_function(id, |bencher| {
            if preflight {
                call();
                preflight = false;
            }
            bencher.iter_custom(|iterations| (0..iterations).map(|_| call()).collect());
        });
        let Some(latency) = self
            .gates
            .samples
            .as_ref()
            .and_then(|samples| samples.borrow_mut().finish())
        else {
            return;
        };
        let mut report = format!("{}/{id}: {latency}", self.name);
        if let Some(limit) = limit {
            let over = latency.exceeds(limit);
            write!(
                report,
                ", limit={limit:?} {}",
                if over { "FAIL" } else { "PASS" }
            )
            .unwrap_or_else(|error| panic!("{error}"));
            if over {
                self.gates.over.borrow_mut().push(report.clone());
            }
        }
        writeln!(io::stdout().lock(), "{report}").unwrap_or_else(|error| panic!("{error}"));
    }
}
