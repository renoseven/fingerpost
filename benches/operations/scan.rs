// SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A short read at the end forces a scan but keeps the returned text constant in size.
//! Compare one chunk with many, then change only the format or only the thread count.

use criterion::{Criterion, Throughput};
use fingerpost::{DocumentOptions, Fingerpost, ReadOptions, RenderOptions};

use crate::harness;

use super::fixed::Fixed;
use super::measure;

pub fn bench(criterion: &mut Criterion, inputs: [&Fixed; 2]) {
    let mut group = criterion.benchmark_group("op-scan");
    for file in inputs {
        let lines = [file.rows().to_string()];
        let options = ReadOptions::new().lines(&lines);
        let render = RenderOptions::new().brief(true);
        group.throughput(Throughput::Bytes(file.bytes() as u64));
        for (format, threads) in [("markdown", 1), ("text", 1), ("markdown", 8)] {
            if file.mib == 1 && threads > 1 {
                continue; // A single chunk cannot use multiple workers.
            }
            let library = Fingerpost::new().threads(Some(threads));
            let open_options = DocumentOptions::new().format(Some(format));
            measure::bench(
                &mut group,
                &format!("{format}-{}mib-{threads}t", file.mib),
                || harness::open_with(&library, file.path(), open_options),
                |document| {
                    document
                        .read(&options, render)
                        .unwrap_or_else(|error| panic!("scan: {error}"))
                },
                |result| {
                    assert!(!result.has_failures());
                    let last = file.row(file.rows() - 1);
                    assert_eq!(result.output_len(), last.len());
                    assert_eq!(result.to_string(), last);
                },
            );
        }
    }
}
