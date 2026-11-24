//! The log's codec over the replay fixture (`fixtures/replay`, 100 blocks in one segment): `encode` and
//! `decode` of every block's record (time per block), and sealing and reading one segment of them.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{hint::black_box, path::Path};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use risex_log::{DEFAULT_LEVEL, LoggedBlock, Meta, Reader, decode, encode, write_segment};

const FIRST: u64 = 26_946_853;
const LAST: u64 = 26_946_952;

fn codec(c: &mut Criterion) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/replay"
    ));
    let blocks: Vec<LoggedBlock> = Reader::open(dir)
        .unwrap()
        .blocks(FIRST, LAST)
        .map(Result::unwrap)
        .collect();
    // The reader does not give the segment's header; any list that holds every log's contract encodes.
    let mut tracked = Vec::new();
    for log in blocks.iter().flat_map(|b| &b.txs).flat_map(|tx| &tx.logs) {
        if !tracked.contains(&log.address) {
            tracked.push(log.address);
        }
    }
    let meta = Meta {
        chain_id: 4153,
        contracts: "bench".to_owned(),
        tracked,
    };
    let records: Vec<Vec<u8>> = blocks
        .iter()
        .map(|block| {
            let mut record = Vec::new();
            encode(block, &meta.tracked, &mut record).unwrap();
            record
        })
        .collect();

    let mut group = c.benchmark_group("codec");
    group.throughput(Throughput::Elements(blocks.len() as u64));
    group.bench_function("encode", |b| {
        let mut out = Vec::new();
        b.iter(|| {
            for block in &blocks {
                out.clear();
                encode(black_box(block), &meta.tracked, &mut out).unwrap();
            }
        });
    });
    group.bench_function("decode", |b| {
        b.iter(|| {
            for record in &records {
                black_box(decode(black_box(record), &meta.tracked).unwrap());
            }
        });
    });
    group.finish();

    let mut group = c.benchmark_group("segment");
    group.sample_size(20);
    group.bench_function("seal", |b| {
        b.iter(|| {
            let tmp = tempfile::tempdir().unwrap();
            write_segment(tmp.path(), &meta, &blocks, DEFAULT_LEVEL).unwrap();
        });
    });
    group.bench_function("read", |b| {
        b.iter(|| {
            for block in Reader::open(dir).unwrap().blocks(FIRST, LAST) {
                black_box(block.unwrap());
            }
        });
    });
    group.finish();
}

criterion_group!(benches, codec);
criterion_main!(benches);
