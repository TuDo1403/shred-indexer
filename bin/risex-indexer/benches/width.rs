//! The monitor on 1, 2, 4 and 8 shards over the replay fixture's state with 16 times the accounts (a copy of
//! an account has the original's positions, collateral, gaps and resting orders under a new user id).
//!
//! Each scenario moves marks down and back inside one measurement. Two times are taken: what the loop
//! pays (`after_tx` returning, the shard threads still working), and the time until every shard has taken
//! what was sent (the loop's cost plus the slowest shard's work).
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use criterion::{Criterion, criterion_group, criterion_main};
use rise_engine::host::Host;
use rise_plugin::At;
use rise_source::TxLogs;
use risex_dapp::Risex;
use risex_indexer::monitor::{MONITOR_QUEUE, MonitorOptions, SHARD_QUEUE};
use risex_risk::{Risk, RiskWorker, Unit};
use risex_testkit::{multiplied, replay_state, scale_mark};

/// The units that are not healthy, over all shards; waits for the shard threads to take what was sent.
fn units(host: &mut Host<Risex>) -> Vec<Unit> {
    host.probe::<Risk, _>(|worker: &RiskWorker| worker.shard().units())
        .into_iter()
        .flatten()
        .collect()
}

fn width(c: &mut Criterion) {
    let base = multiplied(&replay_state(), 16);
    let largest = base
        .markets()
        .map(|(id, _)| {
            let held = base
                .positions()
                .filter(|((m, _), p)| *m == id && p.size != 0)
                .count();
            (held, id)
        })
        .max()
        .unwrap()
        .1;
    let all: Vec<u16> = base.markets().map(|(id, _)| id).collect();
    let mut group = c.benchmark_group("width/16x");
    group.sample_size(10);
    for shards in [1usize, 2, 4, 8] {
        for (name, markets) in [("mark_largest", vec![largest]), ("mark_all", all.clone())] {
            for part in ["until_done", "loop"] {
                let mut state = Risex::new(base.clone());
                let plugins = MonitorOptions {
                    shards,
                    wake: true,
                    queue: MONITOR_QUEUE,
                    shard_queue: SHARD_QUEUE,
                    batch: 1,
                    out: None,
                    hold: None,
                    shard_hold: None,
                    feed: None,
                }
                .plugins()
                .unwrap();
                let mut monitor =
                    Host::start(plugins.hosted, &plugins.options, &mut state).unwrap();
                units(&mut monitor);
                let mut tx = 0u32;
                group.bench_function(format!("{shards}_shards/{name}/{part}"), |b| {
                    b.iter_custom(|iters| {
                        let mut spent = Duration::ZERO;
                        for _ in 0..iters {
                            for (num, den) in [(95, 100), (100, 95)] {
                                for &market in &markets {
                                    scale_mark(&mut state.state, market, num, den);
                                }
                                tx += 1;
                                let began = Instant::now();
                                let logs = TxLogs {
                                    tx_index: tx,
                                    tx_hash: B256::ZERO,
                                    from: Default::default(),
                                    first_log_index: 0,
                                    logs: Vec::new(),
                                };
                                monitor.note_tx(
                                    &mut state,
                                    &logs,
                                    false,
                                    At { block: 1, tx },
                                    None,
                                );
                                monitor.flush(&state);
                                let sent = began.elapsed();
                                if part == "until_done" {
                                    black_box(units(&mut monitor));
                                    spent += began.elapsed();
                                } else {
                                    spent += sent;
                                    // Not timed: let the shards finish before the next move.
                                    black_box(units(&mut monitor));
                                }
                            }
                        }
                        spent / 2
                    });
                });
                black_box(monitor.finish());
            }
        }
    }
    group.finish();
}

criterion_group!(benches, width);
criterion_main!(benches);
