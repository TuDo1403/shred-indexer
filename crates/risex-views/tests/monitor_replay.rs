//! The proof of the monitor: over the replay fixture's blocks, with reporting on, the units the shards
//! maintain equal the units of the full pass after the transactions checked, and the marks of the largest
//! market are pushed down and up so that units cross the line in both directions.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use std::collections::BTreeSet;

/// Replays the first `blocks` blocks of the fixture and compares after every `stride`th transaction and after
/// every pushed mark; at least `crossed` distinct units must have been unhealthy at some push.
fn replay(shards: usize, stride: usize, blocks: usize, crossed: usize, wake: bool) {
    let (mut state, all) = fixture();
    let blocks = &all[..blocks.min(all.len())];
    let largest = state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut monitor = Monitor::start_wake(&mut state, shards, wake);
    assert_equals_sweep(&monitor, &state);
    // Pushes, in order: a market (`None` is every market) to a percentage of the mark the fixture starts with.
    // The first five move the largest market down and up; the next four move every market, so that
    // hundreds of units cross the line.
    let pushes = [
        (Some(largest), 95u64),
        (Some(largest), 90),
        (Some(largest), 80),
        (Some(largest), 110),
        (Some(largest), 100),
        (None, 90),
        (None, 70),
        (None, 50),
        (None, 100),
    ];
    let ids: Vec<u16> = state.markets().map(|(id, _)| id).collect();
    let mut percent: std::collections::HashMap<u16, u64> =
        ids.iter().map(|&id| (id, 100)).collect();
    let (mut pushed, mut txs, mut checks) = (0, 0usize, 0);
    let mut ever: BTreeSet<(u32, Option<u16>)> = BTreeSet::new();
    for (b, block) in blocks.iter().enumerate() {
        state.begin_block(block.timestamp);
        if block.txs.is_empty() {
            monitor.time_moved(&state);
        }
        for (t, tx) in block.txs.iter().enumerate() {
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            monitor.after_tx(&mut state, !report.is_clean());
            txs += 1;
            if txs % stride == 0 {
                assert_units(
                    &monitor.units(),
                    &sweep_unhealthy(&state),
                    &format!("block {b}, tx {t}"),
                );
                assert_rows(&monitor, &state, &format!("block {b}, tx {t}"));
                checks += 1;
            }
        }
        monitor.publisher.sealed(block.number);
        // Every tenth block a synthetic oracle write moves marks.
        if b % 10 == 9 && pushed < pushes.len() {
            let (market, target) = pushes[pushed];
            for &id in market.as_ref().map_or(&ids[..], std::slice::from_ref) {
                scale_mark(&mut state, id, target, percent[&id]);
                percent.insert(id, target);
            }
            pushed += 1;
            monitor.after_tx(&mut state, false);
            assert_units(
                &monitor.units(),
                &sweep_unhealthy(&state),
                &format!("marks pushed to {target} % after block {b}"),
            );
            ever.extend(
                monitor
                    .units()
                    .iter()
                    .map(|&(user, market, _)| (user, market)),
            );
            assert_rows(&monitor, &state, &format!("pushed to {target} %"));
            checks += 1;
        }
    }
    println!(
        "{txs} transactions, {checks} comparisons, {} units were unhealthy at some push",
        ever.len()
    );
    assert!(
        ever.len() >= crossed,
        "only {} units crossed the line: the test proves little",
        ever.len()
    );
}

#[test]
fn the_units_equal_the_full_pass_on_the_start_of_the_replay() {
    replay(1, 2_500, 30, 5, false);
}

#[test]
fn the_units_equal_the_full_pass_on_the_start_of_the_replay_with_thresholds() {
    replay(1, 2_500, 30, 5, true);
}

/// After every transaction. Slow: run with `cargo test --release -p risex-views --test monitor_replay -- --ignored`.
#[test]
#[ignore = "a full pass after every transaction of the fixture"]
fn the_units_equal_the_full_pass_after_every_transaction() {
    replay(1, 1, usize::MAX, 100, false);
    replay(4, 1, usize::MAX, 100, false);
}

#[test]
#[ignore = "a full pass after every transaction of the fixture, with thresholds"]
fn the_units_equal_the_full_pass_after_every_transaction_with_thresholds() {
    replay(1, 1, usize::MAX, 100, true);
    replay(4, 1, usize::MAX, 100, true);
}
