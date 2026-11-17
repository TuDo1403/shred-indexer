//! Risk records over the replay fixture's state (`fixtures/replay`: about 25,000 accounts, 54 markets).
//!
//! `record` folds one account from the state; `verdicts` joins records with the market table; `account_view`
//! is the view the record replaces on the monitor's path, for comparison.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    hint::black_box,
    path::Path,
    time::{Duration, Instant},
};

use criterion::{Criterion, Throughput, criterion_group, criterion_main};
use risex_views::{MarketTable, account_view, market_row, record, sweep, verdicts};

fn risk(c: &mut Criterion) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    // 1,000 accounts that have a leg, spread over the accounts that do.
    let with_leg: Vec<u32> = sweep(&state)
        .into_iter()
        .filter(|view| !view.markets.is_empty())
        .map(|view| view.user)
        .collect();
    let step = (with_leg.len() / 1_000).max(1);
    let users: Vec<u32> = with_leg.iter().copied().step_by(step).take(1_000).collect();
    let mut table = MarketTable::new();
    for (id, _) in state.markets() {
        table.set(market_row(&state, id).unwrap());
    }
    let records: Vec<_> = users.iter().map(|user| record(&state, *user)).collect();
    let legs: usize = records.iter().map(|r| r.legs.len()).sum();
    println!(
        "{} accounts with a leg of {}, {legs} legs in the {} drawn",
        with_leg.len(),
        sweep(&state).len(),
        users.len()
    );

    let mut group = c.benchmark_group("risk");
    group.throughput(Throughput::Elements(users.len() as u64));
    group.bench_function("record", |b| {
        b.iter(|| {
            for user in &users {
                black_box(record(black_box(&state), *user));
            }
        });
    });
    group.bench_function("verdicts", |b| {
        let mut out = Vec::new();
        b.iter(|| {
            for r in &records {
                out.clear();
                verdicts(black_box(r), &table, &mut out);
                black_box(&out);
            }
        });
    });
    // The parts of a record, to see where its time goes.
    group.bench_function("part/active_markets", |b| {
        b.iter(|| {
            for user in &users {
                let n = state
                    .markets()
                    .filter(|&(id, _)| {
                        state.position(id, *user).size != 0
                            || state.book(id).is_some_and(|book| book.has_orders(*user))
                    })
                    .count();
                black_box(n);
            }
        });
    });
    group.bench_function("part/projected_chunks", |b| {
        b.iter(|| {
            for r in &records {
                for leg in &r.legs {
                    black_box(
                        state
                            .book(leg.market)
                            .unwrap()
                            .projected_chunks(r.user)
                            .ok(),
                    );
                }
            }
        });
    });
    group.bench_function("account_view", |b| {
        b.iter(|| {
            for user in &users {
                black_box(account_view(black_box(&state), *user));
            }
        });
    });
    group.finish();
    c.bench_function("risk/market_row_all", |b| {
        let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
        b.iter(|| {
            for id in &ids {
                black_box(market_row(black_box(&state), *id));
            }
        });
    });
}

/// One account's `record` by its size, over the state of the file named by `RISEX_SNAPSHOT` (a state of a
/// mainnet range; it measures nothing without one). The 20 accounts with the most resting orders, the 20 with
/// the most pending fills and 1,000 ordinary ones with a leg: a table of what each costs, by orders and by
/// pending fills, then the three groups.
fn risk_by_size(c: &mut Criterion) {
    let Some(path) = std::env::var_os("RISEX_SNAPSHOT") else {
        println!("RISEX_SNAPSHOT not set: nothing measured by size");
        return;
    };
    let (header, state) = risex_store::read(Path::new(&path)).unwrap();
    // (user, resting orders, pending fills) of every account with an order in a book.
    let mut sizes: std::collections::BTreeMap<u32, (usize, usize)> =
        std::collections::BTreeMap::new();
    for (_, book) in state.books() {
        for (id, _) in book.orders() {
            sizes.entry(id.owner()).or_default().0 += 1;
        }
    }
    for (&user, size) in &mut sizes {
        for (_, book) in state.books() {
            if book.has_orders(user) {
                size.1 += book.projected_chunks(user).map_or(0, |chunks| chunks.len());
            }
        }
    }
    let ranked = |key: fn(&(usize, usize)) -> usize| -> Vec<u32> {
        let mut users: Vec<(u32, (usize, usize))> = sizes.iter().map(|(&u, &s)| (u, s)).collect();
        users.sort_unstable_by_key(|&(user, size)| (std::cmp::Reverse(key(&size)), user));
        users.into_iter().take(20).map(|(user, _)| user).collect()
    };
    let by_orders = ranked(|size| size.0);
    let by_pending = ranked(|size| size.1);
    let with_leg: Vec<u32> = sweep(&state)
        .into_iter()
        .filter(|view| !view.markets.is_empty())
        .map(|view| view.user)
        .collect();
    let step = (with_leg.len() / 1_000).max(1);
    let ordinary: Vec<u32> = with_leg.iter().copied().step_by(step).take(1_000).collect();
    println!(
        "state at block {}: {} accounts with an order, {} with pending fills",
        header.block,
        sizes.len(),
        sizes.values().filter(|size| size.1 > 0).count()
    );
    println!("account, orders, pending, legs, record ns (median of 200)");
    for user in by_orders.iter().chain(&by_pending) {
        let mut times: Vec<Duration> = (0..200)
            .map(|_| {
                let began = Instant::now();
                black_box(record(black_box(&state), *user));
                began.elapsed()
            })
            .collect();
        times.sort_unstable();
        let size = sizes[user];
        println!(
            "{user}, {}, {}, {}, {}",
            size.0,
            size.1,
            record(&state, *user).legs.len(),
            times[100].as_nanos()
        );
    }
    let mut group = c.benchmark_group("risk_by_size");
    for (name, users) in [
        ("most_orders_20", &by_orders),
        ("most_pending_20", &by_pending),
        ("ordinary_1000", &ordinary),
    ] {
        group.throughput(Throughput::Elements(users.len() as u64));
        group.bench_function(name, |b| {
            b.iter(|| {
                for user in users {
                    black_box(record(black_box(&state), *user));
                }
            });
        });
    }
    group.finish();
}

criterion_group!(benches, risk, risk_by_size);
criterion_main!(benches);
