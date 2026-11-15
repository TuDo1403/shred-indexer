//! The reducer over the replay fixture (`fixtures/replay`: 100 recorded mainnet blocks and the state
//! before them).
//!
//! `replay/all` applies every block the way a replay does and reports time per transaction. Each `kind/<event>`
//! group replays the same blocks but times only the transactions that hold that event, so each of them is
//! applied to the state the chain had just before it; one group per event that occurs at least 100 times.
//! The two clock reads around a timed transaction are inside its time (about 40 ns here), the same before
//! and after a change.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    collections::BTreeMap,
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};

use criterion::{BatchSize, Criterion, Throughput, criterion_group, criterion_main};
use risex_source::Block;
use risex_state::{state::State, touched::Touched};

/// The state before the first block, and the blocks.
fn fixture() -> (State, Vec<Block>) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    let blocks = risex_log::Reader::open(dir)
        .unwrap()
        .blocks(26_946_853, 26_946_952)
        .map(|block| block.unwrap().to_block())
        .collect();
    (state, blocks)
}

/// One transaction, as a replay applies it.
fn apply(state: &mut State, logs: &[alloy::primitives::Log]) {
    black_box(state.apply_tx(logs));
    state.opened_markets();
    state.take_inexact();
}

fn replay(c: &mut Criterion) {
    let (start, blocks) = fixture();
    let txs: u64 = blocks.iter().map(|b| b.txs.len() as u64).sum();
    let mut group = c.benchmark_group("replay");
    group.throughput(Throughput::Elements(txs));
    group.bench_function("all", |b| {
        b.iter_batched_ref(
            || start.clone(),
            |state| {
                for block in &blocks {
                    state.begin_block(block.timestamp);
                    for tx in &block.txs {
                        apply(state, &tx.logs);
                    }
                }
            },
            BatchSize::LargeInput,
        );
    });
    // The same with reporting on and the lists drained after every transaction, as the monitor does.
    group.bench_function("all_reporting", |b| {
        b.iter_batched_ref(
            || {
                let mut state = start.clone();
                state.report_touched(true);
                (state, Touched::default())
            },
            |(state, touched)| {
                for block in &blocks {
                    state.begin_block(block.timestamp);
                    for tx in &block.txs {
                        apply(state, &tx.logs);
                        state.take_touched_into(touched);
                        black_box(&*touched);
                    }
                }
            },
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

fn kinds(c: &mut Criterion) {
    let (start, blocks) = fixture();
    // Per event name: how often it occurs, and which transactions hold it, by block.
    let mut events: BTreeMap<&str, (u64, Vec<Vec<bool>>)> = BTreeMap::new();
    for (b, block) in blocks.iter().enumerate() {
        for (t, tx) in block.txs.iter().enumerate() {
            for log in &tx.logs {
                let Some(name) = log.topics().first().and_then(risex_abi::event_name) else {
                    continue;
                };
                let (count, holds) = events.entry(name).or_insert_with(|| {
                    (0, blocks.iter().map(|b| vec![false; b.txs.len()]).collect())
                });
                *count += 1;
                holds[b][t] = true;
            }
        }
    }
    for (name, (count, holds)) in events {
        if count < 100 {
            continue;
        }
        let timed: u64 = holds.iter().flatten().filter(|held| **held).count() as u64;
        let mut group = c.benchmark_group("kind");
        group.sample_size(20);
        group.throughput(Throughput::Elements(timed));
        group.bench_function(name, |b| {
            b.iter_custom(|iters| {
                let mut total = Duration::ZERO;
                for _ in 0..iters {
                    let mut state = start.clone();
                    for (block, holds) in blocks.iter().zip(&holds) {
                        state.begin_block(block.timestamp);
                        for (tx, held) in block.txs.iter().zip(holds) {
                            if *held {
                                let began = Instant::now();
                                apply(&mut state, &tx.logs);
                                total += began.elapsed();
                            } else {
                                apply(&mut state, &tx.logs);
                            }
                        }
                    }
                }
                total
            });
        });
        group.finish();
    }
}

criterion_group!(benches, replay, kinds);
criterion_main!(benches);
