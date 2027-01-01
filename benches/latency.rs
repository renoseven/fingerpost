// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Statistics of individual calls in a flat Criterion sample.

use std::fmt;
use std::time::Duration;

/// Criterion hands back one measured batch at a time. Keep a single flat buffer
/// across cases, not a copy of every batch followed by a second flattened copy.
#[derive(Default)]
pub struct Samples {
    width: Option<usize>,
    calls: Vec<Duration>,
    total: Duration,
}

impl Samples {
    /// Records one batch of call durations and returns its total duration.
    ///
    /// # Panics
    ///
    /// Panics if the batch is empty, its size differs from earlier batches
    /// in this sample, or the accumulated duration overflows.
    pub fn record(&mut self, batch: &[Duration]) -> Duration {
        assert_ne!(batch, []);
        assert_eq!(
            *self.width.get_or_insert(batch.len()),
            batch.len(),
            "non-flat sample"
        );
        self.calls.extend_from_slice(batch);
        let elapsed = batch.iter().sum();
        self.total += elapsed;
        elapsed
    }

    /// A filtered case has no samples; a smoke or profile run has at most one.
    pub fn finish(&mut self) -> Option<Latency> {
        let width = self.width.take()?;
        let total = std::mem::take(&mut self.total);
        let latency = (self.calls.len() > width).then(|| Latency::new(&mut self.calls, total));
        self.calls.clear();
        latency
    }
}

pub struct Latency {
    count: u32,
    total: Duration,
    p50: Duration,
    p95: Duration,
}

impl Latency {
    /// Equal batch sizes make the per-call mean equal to Criterion's mean of means.
    /// Percentiles use nearest ranks over all calls, including slow outliers.
    fn new(calls: &mut [Duration], total: Duration) -> Self {
        let count = u32::try_from(calls.len()).unwrap_or_else(|_| panic!("too many calls"));
        // ceil(0.95 n) = n - floor(n / 20). Only partition the two ranks we need.
        let median = (calls.len() - 1) / 2;
        let high = calls.len() - calls.len() / 20 - 1;
        let (_, &mut p50, upper) = calls.select_nth_unstable(median);
        let p95 = if high == median {
            p50
        } else {
            *upper.select_nth_unstable(high - median - 1).1
        };
        Self {
            count,
            total,
            p50,
            p95,
        }
    }

    /// Returns whether the mean exceeds the limit without rounding it first.
    #[must_use]
    pub fn exceeds(&self, limit: Duration) -> bool {
        self.total.as_nanos() > limit.as_nanos() * u128::from(self.count)
    }
}

impl fmt::Display for Latency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "n={}, mean={:?}, p50={:?}, p95={:?}",
            self.count,
            self.total.div_f64(f64::from(self.count)),
            self.p50,
            self.p95
        )
    }
}

/// Check the statistics against known samples before timing any library calls.
pub fn check() {
    // Every batch has the same mean, but the individual calls range from 1 to 20 ns.
    let mut samples = Samples::default();
    for n in 1..=10 {
        let batch = [Duration::from_nanos(21 - n), Duration::from_nanos(n)];
        assert_eq!(samples.record(&batch), Duration::from_nanos(21));
    }
    let latency = samples
        .finish()
        .unwrap_or_else(|| panic!("missing call samples"));
    assert_eq!(latency.count, 20);
    assert_eq!(latency.p50, Duration::from_nanos(10));
    assert_eq!(latency.p95, Duration::from_nanos(19));
    assert!(latency.exceeds(Duration::from_nanos(10)));
    assert!(!latency.exceeds(Duration::from_nanos(11)));

    // Equality passes, and the slowest call is the p95 of a small sample.
    for ms in [13, 1, 1] {
        samples.record(&[Duration::from_millis(ms)]);
    }
    let latency = samples
        .finish()
        .unwrap_or_else(|| panic!("missing small sample"));
    assert!(!latency.exceeds(Duration::from_millis(5)));
    assert_eq!(latency.p50, Duration::from_millis(1));
    assert_eq!(latency.p95, Duration::from_millis(13));

    // Reusing the buffer must discard incomplete runs and preserve the sorted ranks.
    assert!(samples.finish().is_none());
    samples.record(&[Duration::MAX]);
    assert!(samples.finish().is_none());
    for n in 2..=101 {
        let mut sorted = Vec::new();
        for i in 0..n {
            let call = Duration::from_nanos((37 * i) % 41);
            samples.record(&[call]);
            sorted.push(call);
        }
        sorted.sort_unstable();
        let latency = samples
            .finish()
            .unwrap_or_else(|| panic!("missing sample of {n} calls"));
        assert_eq!(latency.total, sorted.iter().sum());
        assert_eq!(latency.p50, sorted[sorted.len().div_ceil(2) - 1]);
        assert_eq!(latency.p95, sorted[(sorted.len() * 95).div_ceil(100) - 1]);
    }
}
