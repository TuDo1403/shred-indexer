//! Decode cost per log, over one recorded mainnet block (294 logs).
#![allow(clippy::unwrap_used, missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use risex_abi::decode;

fn decode_fixture_block(c: &mut Criterion) {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/26708390.json"
    );
    let block = risex_source::parse_envelope(26_708_390, &std::fs::read(path).unwrap()).unwrap();
    let logs: Vec<_> = block.txs.into_iter().flat_map(|t| t.logs).collect();

    let mut group = c.benchmark_group("decode");
    // Per-element throughput makes criterion report time per log directly.
    group.throughput(Throughput::Elements(logs.len() as u64));
    group.bench_function("fixture_block", |b| {
        b.iter(|| {
            for log in &logs {
                black_box(decode(black_box(log)).unwrap());
            }
        });
    });
    group.finish();
}

criterion_group!(benches, decode_fixture_block);
criterion_main!(benches);
