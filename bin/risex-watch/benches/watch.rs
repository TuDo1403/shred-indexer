//! What `feed-watch` pays at a commit before it prints anything: `Watcher::commit` after a commit that touched
//! one account, with 0, 100 and 1,000 accounts below zero in the shard (a crash). Only the watcher is timed.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use alloy::primitives::{Address, I256, U256};
use criterion::{Criterion, criterion_group, criterion_main};
use rise_plugin::{At, Frame};
use risex_risk::{Leg, RiskItem, RiskRecord, Shard};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::{LegInput, MarketRow};
use risex_watch::watch::Watcher;

fn wad(n: i128) -> U256 {
    U256::from(n.unsigned_abs()) * U256::from(10u64).pow(U256::from(18))
}

/// A market whose maintenance margin is a twentieth of the notional.
fn row(mark: i128) -> MarketRow {
    MarketRow {
        market: 1,
        mark: Some(wad(mark)),
        accumulated_funding: 0,
        maintenance_margin_factor: wad(20),
        has_book: true,
        trading_halted: false,
    }
}

/// A long of 10 bought at 1,000 with this much collateral behind it: below zero at a mark of 940 when it is 500.
fn account(user: u32, collateral: i128) -> RiskRecord {
    RiskRecord {
        user,
        address: Address::repeat_byte(user as u8),
        active: true,
        stored: Some(I256::from_raw(wad(collateral))),
        legs: vec![Leg {
            market: 1,
            margin_mode: MarginMode::Cross,
            input: Ok(LegInput {
                position: Position {
                    size: 10 * 10i128.pow(18),
                    quote: -10_000 * 10i128.pow(18),
                    last_funding: 0,
                    leverage: 10,
                    margin_mode: MarginMode::Cross,
                    isolated_balance: 0,
                },
                pnl: I256::ZERO,
                buy: U256::ZERO,
                sell: U256::ZERO,
                order_notional: U256::ZERO,
                gaps: Gaps::default(),
                margin_scale: 0,
            }),
        }],
    }
}

fn commit(shard: &mut Shard, frames: Vec<Frame<RiskItem>>) -> Vec<risex_risk::Change> {
    let mut changes = Vec::new();
    for frame in frames {
        shard.apply(frame, &mut changes);
    }
    shard.apply(Frame::Commit(At { block: 1, tx: 0 }), &mut changes);
    changes
}

fn watch(c: &mut Criterion) {
    let mut group = c.benchmark_group("watch_commit");
    for crashed in [0u32, 100, 1_000] {
        let mut shard = Shard::with_wake(true).keep_rechecked();
        let mut watcher = Watcher::default();
        let mut frames = vec![Frame::Record(RiskItem::Market(row(1_000)))];
        // Users 1.. are the crashed ones; user 0 is the one each commit touches, healthy by a wide margin.
        frames.push(Frame::Record(RiskItem::Record(account(0, 100_000))));
        frames.extend((1..=crashed).map(|u| Frame::Record(RiskItem::Record(account(u, 500)))));
        let changes = commit(&mut shard, frames);
        watcher.commit(&shard, &changes, At { block: 1, tx: 0 });
        let changes = commit(&mut shard, vec![Frame::Record(RiskItem::Market(row(940)))]);
        watcher.commit(&shard, &changes, At { block: 2, tx: 0 });
        let mut n = 0u64;
        group.bench_function(format!("{crashed}_below_zero"), |b| {
            b.iter_custom(|iters| {
                let mut spent = Duration::ZERO;
                for _ in 0..iters {
                    n += 1;
                    let changes = commit(
                        &mut shard,
                        vec![Frame::Record(RiskItem::Record(account(
                            0,
                            100_000 + i128::from(n as u32 & 1),
                        )))],
                    );
                    let began = Instant::now();
                    black_box(watcher.commit(&shard, &changes, At { block: 3, tx: 0 }));
                    spent += began.elapsed();
                }
                spent
            });
        });
    }
    group.finish();
}

criterion_group!(benches, watch);
criterion_main!(benches);
