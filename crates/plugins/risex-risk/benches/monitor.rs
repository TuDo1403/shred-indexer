//! The liquidatable monitor over the replay fixture's state and the same state with 4 and 16 times the
//! accounts, beside the full pass.
//!
//! A copy of an account has the original's positions, collateral, gaps and resting orders under a new user
//! id (not its pending fills). Each mark scenario moves marks down and back inside one measurement, so that
//! the state it starts from is the state it ends in; only the publisher and the shard are timed.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    hint::black_box,
    time::{Duration, Instant},
};

use alloy::primitives::I256;
use criterion::{Criterion, criterion_group, criterion_main};
use rise_plugin::{At, Frame};
use risex_risk::{Publisher, RiskItem, Shard};
use risex_state::state::State;
use risex_testkit::{multiplied, replay_state, scale_mark};
use risex_views::{sweep, unhealthy};

/// Markets by the number of accounts that hold them, fewest first, those held by nobody left out.
fn by_holders(state: &State) -> Vec<(usize, u16)> {
    let mut held: Vec<(usize, u16)> = state
        .markets()
        .map(|(id, _)| {
            let positions = state
                .positions()
                .filter(|((market, _), position)| *market == id && position.size != 0)
                .count();
            let orders = state.book(id).map_or(0, |book| book.orders().count());
            (positions + orders, id)
        })
        .filter(|(holders, _)| *holders > 0)
        .collect();
    held.sort_unstable();
    held
}

/// One run of a scenario: what the loop pays (publishing into a vector) and what the shard pays on top.
struct Rig {
    state: State,
    publisher: Publisher,
    shard: Shard,
    sink: Vec<RiskItem>,
    tx: u32,
}

impl Rig {
    fn start(mut state: State, wake: bool) -> Self {
        state.report_touched(true);
        state.take_touched();
        let mut publisher = Publisher::new();
        let mut shard = Shard::with_wake(wake);
        let mut changes = Vec::new();
        publisher.prime(&state);
        let mut opening = Vec::new();
        publisher.republish(&state, |_| true, &mut opening);
        shard.apply(Frame::Reset, &mut changes);
        for item in opening {
            shard.apply(Frame::Record(item), &mut changes);
        }
        shard.apply(Frame::Commit(At { block: 0, tx: 0 }), &mut changes);
        Self {
            state,
            publisher,
            shard,
            sink: Vec::new(),
            tx: 0,
        }
    }

    /// Publishes the transaction just applied. Returns `(loop, shard)` time.
    fn publish(&mut self) -> (Duration, Duration) {
        self.tx += 1;
        let at = At {
            block: 1,
            tx: self.tx,
        };
        let began = Instant::now();
        self.sink.clear();
        self.publisher
            .note_touched(&self.state.take_touched(), at.block);
        self.publisher.flush(&self.state, &mut self.sink);
        let published = began.elapsed();
        let began = Instant::now();
        let mut changes = Vec::new();
        for item in self.sink.drain(..) {
            self.shard.apply(Frame::Record(item), &mut changes);
        }
        self.shard.apply(Frame::Commit(at), &mut changes);
        black_box(&changes);
        (published, began.elapsed())
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one benchmark group, scenario after scenario"
)]
fn scenario(c: &mut Criterion, size: &str, base: &State) {
    let held = by_holders(base);
    let pick = |name: &str, market: u16| (name.to_string(), vec![market]);
    let mut marks = vec![
        pick("mark_largest", held.last().unwrap().1),
        pick("mark_median", held[held.len() / 2].1),
        pick("mark_smallest", held.first().unwrap().1),
    ];
    marks.push((
        "mark_all".to_string(),
        base.markets().map(|(id, _)| id).collect(),
    ));
    let mut group = c.benchmark_group(format!("monitor/{size}"));
    group.sample_size(20);
    for (name, markets) in marks {
        // Total, then the loop's share alone; the exact recheck, then the wake filter.
        for (part, wake) in [("total", false), ("total/wake", true), ("loop", false)] {
            let mut rig = Rig::start(base.clone(), wake);
            group.bench_function(format!("{name}/{part}"), |b| {
                b.iter_custom(|iters| {
                    let mut spent = Duration::ZERO;
                    for _ in 0..iters {
                        for (num, den) in [(95, 100), (100, 95)] {
                            for &market in &markets {
                                scale_mark(&mut rig.state, market, num, den);
                            }
                            let (published, shard) = rig.publish();
                            spent += if part == "loop" {
                                published
                            } else {
                                published + shard
                            };
                        }
                    }
                    spent / 2
                });
            });
        }
    }
    // One transaction that touches one account: its collateral moves.
    // One tick of a mark, repeated: the real case, since marks move a little every block. Recheck, then wake.
    for (name, wake) in [("ticks/recheck", false), ("ticks/wake", true)] {
        let mut rig = Rig::start(base.clone(), wake);
        let market = held.last().unwrap().1;
        let before = rig.shard.rechecks();
        let mut count = 0u64;
        group.bench_function(name, |b| {
            b.iter_custom(|iters| {
                let mut spent = Duration::ZERO;
                for i in 0..iters {
                    let (num, den) = if i % 2 == 0 {
                        (10_002, 10_000)
                    } else {
                        (10_000, 10_002)
                    };
                    scale_mark(&mut rig.state, market, num, den);
                    let (published, shard) = rig.publish();
                    spent += published + shard;
                    count += 1;
                }
                spent
            });
        });
        println!(
            "{size} {name}: {} units checked in {count} ticks",
            rig.shard.rechecks() - before
        );
    }
    let mut rig = Rig::start(base.clone(), false);
    // An account with two legs and a balance in the first token that holds one.
    let user = sweep(base)
        .iter()
        .find(|view| view.markets.len() == 2)
        .map(|view| view.user)
        .unwrap();
    let token = base.balance_tokens().next().unwrap();
    group.bench_function("one_account/total", |b| {
        b.iter_custom(|iters| {
            let mut spent = Duration::ZERO;
            for i in 0..iters {
                let balance = rig.state.balance(token, user);
                rig.state
                    .set_balance(token, user, balance + I256::try_from(1 + (i & 1)).unwrap());
                let (published, shard) = rig.publish();
                spent += published + shard;
            }
            spent
        });
    });
    group.sample_size(10);
    group.bench_function("start", |b| {
        b.iter_batched_ref(
            || (base.clone(), Publisher::new(), Shard::new()),
            |(state, publisher, shard)| {
                state.report_touched(true);
                let mut changes = Vec::new();
                let mut opening = Vec::new();
                publisher.prime(state);
                publisher.republish(state, |_| true, &mut opening);
                for item in opening {
                    shard.apply(Frame::Record(item), &mut changes);
                }
                shard.apply(Frame::Commit(At { block: 0, tx: 0 }), &mut changes);
                black_box(&changes);
            },
            criterion::BatchSize::LargeInput,
        );
    });
    group.bench_function("full_pass", |b| {
        b.iter(|| black_box(unhealthy(&sweep(black_box(base)))))
    });
    group.finish();
}

fn monitor(c: &mut Criterion) {
    let base = replay_state();
    for (size, times) in [("1x", 1), ("4x", 4), ("16x", 16)] {
        let state = if times == 1 {
            base.clone()
        } else {
            multiplied(&base, times)
        };
        println!(
            "{size}: {} accounts with a balance or a position",
            sweep(&state).len()
        );
        scenario(c, size, &state);
    }
}

criterion_group!(benches, monitor);
criterion_main!(benches);
