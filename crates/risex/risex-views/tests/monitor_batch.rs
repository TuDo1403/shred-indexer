//! Folding a touched account once per batch of transactions: `Publisher::note_tx` and `Publisher::flush`.
//! A batch of one is `after_tx`; at every flush the shards equal the full pass.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::I256;
use common::*;
use risex_state::state::State;
use risex_views::{At, Publisher, Update};

/// `base` with reporting on, and a publisher that has published it.
fn started() -> (State, Publisher) {
    let mut s = base(100 * W);
    s.report_touched(true);
    s.take_touched();
    let mut publisher = Publisher::new(1);
    publisher.start(&s, &mut |_, _| {});
    (s, publisher)
}

fn updates(f: impl FnOnce(&mut dyn FnMut(Option<usize>, Update))) -> Vec<(Option<usize>, Update)> {
    let mut out = Vec::new();
    f(&mut |to, update| out.push((to, update)));
    out
}

#[test]
fn an_account_touched_ten_times_in_a_batch_is_folded_once() {
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 1);
    for n in 0..10 {
        s.set_balance(USDC, USER, I256::try_from((100 - n) * W).unwrap());
        monitor.note_tx(&mut s, false, 1);
    }
    assert_eq!(monitor.publisher.pending_notes(), 10);
    assert_eq!(monitor.folds, 0, "noting publishes nothing");
    monitor.flush(&s);
    assert_eq!(monitor.folds, 1, "one record for ten transactions");
    assert_eq!(monitor.publisher.pending_notes(), 0);
    assert_equals_sweep(&monitor, &s);
    // The old way folds it ten times.
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 1);
    for n in 0..10 {
        s.set_balance(USDC, USER, I256::try_from((100 - n) * W).unwrap());
        monitor.note_tx(&mut s, false, 1);
        monitor.flush(&s);
    }
    assert_eq!(monitor.folds, 10);
}

#[test]
fn a_change_that_appears_and_disappears_inside_a_batch_is_not_reported() {
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 1);
    s.set_balance(USDC, USER, i(-47 * W));
    monitor.note_tx(&mut s, false, 1);
    s.set_balance(USDC, USER, i(100 * W));
    monitor.note_tx(&mut s, false, 1);
    assert!(monitor.flush(&s).is_empty(), "healthy at the boundary");
    assert!(monitor.units().is_empty());
    // The same two steps with a flush between them report both.
    s.set_balance(USDC, USER, i(-47 * W));
    monitor.note_tx(&mut s, false, 1);
    assert_eq!(monitor.flush(&s).len(), 1);
    s.set_balance(USDC, USER, i(100 * W));
    monitor.note_tx(&mut s, false, 1);
    assert_eq!(monitor.flush(&s).len(), 1);
}

#[test]
fn batch_of_one_is_the_old_behaviour() {
    let steps: [&dyn Fn(&mut State); 4] = [
        &|s| s.set_balance(USDC, USER, i(-47 * W)),
        &|s| scale_mark(s, M, 80, 100),
        &|s| s.set_balance(USDC, USER, i(100 * W)),
        &|s| s.begin_block(NOW + 200),
    ];
    let (mut old_state, mut old) = started();
    let (mut new_state, mut new) = started();
    for (n, step) in steps.iter().enumerate() {
        let at = At {
            block: 1,
            tx: n as u32,
        };
        step(&mut old_state);
        step(&mut new_state);
        let before = updates(|emit| old.after_tx(&mut old_state, n == 1, at, emit));
        let after = updates(|emit| {
            new.note_tx(&mut new_state, n == 1, at);
            new.flush(&new_state, emit);
        });
        assert!(!before.is_empty());
        assert_eq!(before, after, "step {n}");
    }
}

#[test]
fn a_rollback_with_notes_unflushed_republishes_them() {
    let mut s = base(100 * W);
    let sealed = s.clone();
    let mut monitor = Monitor::start(&mut s, 1);
    // Pending moves ahead of sealed: one transaction published, then one noted and not flushed.
    s.set_balance(USDC, USER, i(-47 * W));
    monitor.note_tx(&mut s, false, 1);
    monitor.flush(&s);
    assert_eq!(monitor.units().len(), 1);
    scale_mark(&mut s, M, 80, 100);
    monitor.note_tx(&mut s, false, 1);
    assert_eq!(monitor.publisher.pending_notes(), 1);
    // Pending is replaced by sealed.
    let mut restored = sealed;
    restored.report_touched(true);
    monitor.rolled_back(&restored);
    assert_eq!(monitor.publisher.pending_notes(), 0);
    assert_equals_sweep(&monitor, &restored);
    assert!(monitor.units().is_empty());
}

/// Replays the first `blocks` blocks of the fixture with batches of `batch` transactions that end at the end
/// of a block, and compares the shards with the full pass at every `stride`th flush and after every push of
/// the largest market's mark. Returns how many comparisons were made.
fn replay(batch: usize, blocks: usize, stride: usize) -> usize {
    let (mut state, all) = fixture();
    let blocks = &all[..blocks.min(all.len())];
    let largest = state
        .markets()
        .max_by_key(|(_, market)| market.open_interest)
        .map(|(id, _)| id)
        .unwrap();
    let mut monitor = Monitor::start_wake(&mut state, 1, true);
    let pushes = [(95u64, 100u64), (80, 95), (110, 80), (100, 110)];
    let (mut flushes, mut checks, mut pushed, mut at_flush) = (0usize, 0usize, 0usize, 0usize);
    let check = |monitor: &Monitor, state: &State, what: &str| {
        assert_units(&monitor.units(), &sweep_unhealthy(state), what);
    };
    for (b, block) in blocks.iter().enumerate() {
        state.begin_block(block.timestamp);
        if block.txs.is_empty() {
            monitor.time_moved(&state);
        }
        for (t, tx) in block.txs.iter().enumerate() {
            let report = state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            monitor.note_tx(&mut state, !report.is_clean(), block.number);
            at_flush += 1;
            if at_flush == batch {
                monitor.flush(&state);
                at_flush = 0;
                flushes += 1;
                if flushes % stride == 0 {
                    check(
                        &monitor,
                        &state,
                        &format!("block {b}, tx {t}, batch {batch}"),
                    );
                    checks += 1;
                }
            }
        }
        // A batch never spans a block.
        monitor.flush(&state);
        at_flush = 0;
        monitor.publisher.sealed(block.number);
        if b % 3 == 2 && pushed < pushes.len() {
            let (target, from) = pushes[pushed];
            scale_mark(&mut state, largest, target, from);
            pushed += 1;
            monitor.note_tx(&mut state, false, block.number);
            monitor.flush(&state);
            check(
                &monitor,
                &state,
                &format!("marks at {target} %, batch {batch}"),
            );
            checks += 1;
        }
    }
    assert_eq!(monitor.publisher.pending_notes(), 0);
    println!("batch {batch}: {flushes} flushes, {checks} comparisons");
    checks
}

#[test]
fn at_every_flush_the_shard_equals_the_full_pass_with_batches_of_1_8_and_32() {
    for batch in [1, 8, 32] {
        assert!(replay(batch, 12, 10) > 6);
    }
}

#[test]
#[ignore = "a full pass at every flush of the fixture: cargo test --release -p risex-views --test monitor_batch -- --ignored"]
fn at_every_flush_of_the_whole_fixture_the_shard_equals_the_full_pass() {
    for batch in [1, 8, 32] {
        assert!(replay(batch, usize::MAX, 1) > 100);
    }
}

/// The block's time moving with a transaction still noted: in release the note is published first, so the
/// account it names is in the same batch as the rows the time moved. In a debug build the caller's duty is
/// asserted instead.
#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "the time moves with notes not flushed")
)]
fn a_note_outstanding_at_a_time_move_is_published_before_the_rows() {
    let (mut s, mut publisher) = started();
    s.set_balance(USDC, USER, i(-47 * W));
    publisher.note_tx(&mut s, false, At { block: 1, tx: 1 });
    let sent = updates(|emit| publisher.time_moved(&s, emit));
    let record = sent
        .iter()
        .position(|(_, update)| matches!(update, Update::Record(_)))
        .expect("the noted account was not published");
    assert_eq!(publisher.pending_notes(), 0);
    let last = sent.len() - 1;
    assert_eq!(sent[last].1, Update::Commit);
    assert!(record < last);
}

#[test]
fn a_rollback_republishes_each_user_touched_since_the_seal_once() {
    let (mut s, mut publisher) = started();
    let sealed = s.clone();
    // One account touched by three transactions of one block, each flushed alone.
    for (tx, balance) in [(0, -10), (1, -20), (2, -30)] {
        s.set_balance(USDC, USER, i(balance * W));
        publisher.note_tx(&mut s, false, At { block: 1, tx });
        publisher.flush(&s, &mut |_, _| {});
    }
    let republished = updates(|emit| publisher.rolled_back(&sealed, emit));
    let records: Vec<u32> = republished
        .iter()
        .filter_map(|(_, update)| match update {
            Update::Record(record) => Some(record.user),
            _ => None,
        })
        .collect();
    assert_eq!(records, [USER]);
    // Nothing is left to republish: a second rollback publishes no record.
    let again = updates(|emit| publisher.rolled_back(&sealed, emit));
    assert!(
        again
            .iter()
            .all(|(_, update)| !matches!(update, Update::Record(_)))
    );
}
