//! The monitor on 1, 2, 4 and 8 shards over the replay fixture's state with 16 times the accounts (a copy of
//! an account has the original's positions, collateral, gaps and resting orders under a new user id).
//!
//! Each scenario moves marks down and back inside one measurement. Two times are taken: what the loop
//! pays (`after_tx` returning, the shard threads still working), and the time until every shard has taken
//! what was sent (the loop's cost plus the slowest shard's work).
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};

use alloy::primitives::{I256, U256};
use criterion::{Criterion, criterion_group, criterion_main};
use risex_indexer::monitor::{Monitor, MonitorOptions};
use risex_state::{ids::RestingOrderId, state::State};
use risex_views::At;

fn fixture() -> State {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    risex_store::read(&dir.join("anchors/26946852.snap"))
        .unwrap()
        .1
}

/// `state` with `times` copies of every account (the original is the first).
fn multiplied(state: &State, times: u32) -> State {
    let mut out = state.clone();
    let top = state.accounts().map(|(user, _)| user).max().unwrap() + 1;
    for copy in 1..times {
        let shift = top * copy;
        for ((market, user), position) in state.positions() {
            out.set_position(market, user + shift, *position);
        }
        for ((token, user), balance) in state.balances() {
            out.set_balance(token, user + shift, balance);
        }
        for ((market, user), gaps) in state.gap_book().entries() {
            out.seed_gaps(market, user + shift, gaps);
        }
        for (market, book) in state.books() {
            let mut copied = out.take_book(market).unwrap();
            for (id, order) in book.orders() {
                let own = RestingOrderId::new(id.side(), id.owner() + shift, id.slot());
                copied
                    .rest(
                        own,
                        order.size_steps,
                        order.filled_steps,
                        order.tick,
                        order.fee_ppm,
                        order.reduce_only,
                    )
                    .unwrap();
            }
            out.set_book(market, copied);
        }
    }
    out
}

fn scale_mark(state: &mut State, market: u16, num: u64, den: u64) {
    let scale = |x: U256| x * U256::from(num) / U256::from(den);
    let oracle = state.oracle_mut();
    let m = *oracle.market(market).unwrap();
    for feed in [m.index_feed, m.mark_feed].into_iter().flatten() {
        let feed = oracle.feed_mut(feed);
        feed.stork_value = I256::from_raw(scale(feed.stork_value.into_raw()));
        feed.fallback_price = scale(feed.fallback_price);
    }
    let m = oracle.market_mut(market);
    m.impact_bid = scale(m.impact_bid);
    m.impact_ask = scale(m.impact_ask);
    m.premium_ema = m.premium_ema * i128::from(num) / i128::from(den);
}

fn width(c: &mut Criterion) {
    let base = multiplied(&fixture(), 16);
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
