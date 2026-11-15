//! Risk records over the replay fixture's state (`fixtures/replay`: about 25,000 accounts, 54 markets).
//!
//! `record` folds one account from the state; `verdicts` joins records with the market table; `account_view`
//! is the view the record replaces on the monitor's path, for comparison.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{hint::black_box, path::Path};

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

criterion_group!(benches, risk);
criterion_main!(benches);
