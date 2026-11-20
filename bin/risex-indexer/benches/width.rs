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

use criterion::{Criterion, criterion_group, criterion_main};
use risex_indexer::monitor::{Monitor, MonitorOptions};
use risex_testkit::{multiplied, replay_state, scale_mark};
use risex_views::At;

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
                let mut state = base.clone();
                let mut monitor = Monitor::start(
                    &MonitorOptions {
                        shards,
                        wake: true,
                        queue: 1_024,
                        shard_queue: 65_536,
                        batch: 1,
                        out: None,
                        hold: None,
                        shard_hold: None,
                        feed: None,
                    },
                    &mut state,
                )
                .unwrap();
                monitor.units();
                let mut tx = 0u32;
                group.bench_function(format!("{shards}_shards/{name}/{part}"), |b| {
                    b.iter_custom(|iters| {
                        let mut spent = Duration::ZERO;
                        for _ in 0..iters {
                            for (num, den) in [(95, 100), (100, 95)] {
                                for &market in &markets {
                                    scale_mark(&mut state, market, num, den);
                                }
                                tx += 1;
                                let began = Instant::now();
                                monitor.after_tx(&mut state, false, At { block: 1, tx }, None);
                                let sent = began.elapsed();
                                if part == "until_done" {
                                    black_box(monitor.units());
                                    spent += began.elapsed();
                                } else {
                                    spent += sent;
                                    // Not timed: let the shards finish before the next move.
                                    black_box(monitor.units());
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
