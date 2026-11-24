//! View and state-copy costs over a real snapshot, named by the environment variable `RISEX_SNAPSHOT`.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{hint::black_box, path::Path};

use criterion::{Criterion, criterion_group, criterion_main};
use risex_views::{account_view, market_view, sweep, unhealthy};

fn views(c: &mut Criterion) {
    let Some(path) = std::env::var_os("RISEX_SNAPSHOT") else {
        println!("RISEX_SNAPSHOT not set: nothing measured");
        return;
    };
    let (header, state) = risex_store::read::<risex_state::state::State>(
        Path::new(&path),
        &risex_state::reducer_version(),
    )
    .unwrap();
    let markets: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    let all = sweep(&state);
    let legs: usize = all.iter().map(|view| view.markets.len()).sum();
    let widest = all.iter().max_by_key(|view| view.markets.len()).unwrap();
    println!(
        "snapshot at block {}: {} accounts, {legs} legs, {} markets; widest account has {} legs",
        header.block,
        all.len(),
        markets.len(),
        widest.markets.len()
    );
    let user = widest.user;

    c.bench_function("sweep", |b| b.iter(|| sweep(black_box(&state))));
    c.bench_function("sweep_unhealthy", |b| {
        b.iter(|| unhealthy(&sweep(black_box(&state))));
    });
    c.bench_function("account_view_widest", |b| {
        b.iter(|| account_view(black_box(&state), user));
    });
    c.bench_function("market_view_all", |b| {
        b.iter(|| {
            for &market in &markets {
                black_box(market_view(black_box(&state), market));
            }
        });
    });
    // The cost of one rollback and of one periodic snapshot copy.
    c.bench_function("state_clone", |b| b.iter(|| black_box(&state).clone()));
}

criterion_group!(benches, views);
criterion_main!(benches);
