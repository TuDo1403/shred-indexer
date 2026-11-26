//! Folding a touched account once per batch of transactions: `Publisher::note_touched` and `Publisher::flush`.
//! At every flush the shards equal the full pass.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::I256;
use common::*;
use risex_risk::Publisher;
use risex_state::state::State;

/// `base` with reporting on, and a publisher that has published it.
fn published() -> (State, Publisher) {
    let mut s = base(100 * W);
    s.report_touched(true);
    s.take_touched();
    let (publisher, _) = started(&s);
    (s, publisher)
}

#[test]
fn an_account_touched_ten_times_in_a_batch_is_folded_once() {
    let mut s = base(100 * W);
    let mut monitor = Monitor::start(&mut s, 1);
    for n in 0..10 {
        s.set_balance(USDC, USER, I256::try_from((100 - n) * W).unwrap());
        monitor.note_tx(&mut s, false, 1);
    }
    assert_eq!(monitor.pending_notes(), 10);
    assert_eq!(monitor.folds, 0, "noting publishes nothing");
    monitor.flush(&s);
    assert_eq!(monitor.folds, 1, "one record for ten transactions");
    assert_eq!(monitor.pending_notes(), 0);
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
    assert_eq!(monitor.pending_notes(), 1);
    // Pending is replaced by sealed.
    let mut restored = sealed;
    restored.report_touched(true);
    monitor.rolled_back(&restored);
    assert_eq!(monitor.pending_notes(), 0);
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
        monitor.sealed(block.number);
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
    assert_eq!(monitor.pending_notes(), 0);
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
    let (mut s, mut publisher) = published();
    s.set_balance(USDC, USER, i(-47 * W));
    note(&mut publisher, &mut s, 1);
    let sent = items(|out| publisher.time_moved(&s, out));
    assert_eq!(
        record_users(&sent),
        [USER],
        "the noted account was not published"
    );
}

#[test]
fn a_rollback_republishes_each_user_touched_since_the_seal_once() {
    let (mut s, mut publisher) = published();
    let sealed = s.clone();
    // One account touched by three transactions of one block, each flushed alone.
    for balance in [-10, -20, -30] {
        s.set_balance(USDC, USER, i(balance * W));
        note(&mut publisher, &mut s, 1);
        publisher.flush(&s, &mut Vec::new());
    }
    let republished = items(|out| publisher.rolled_back(&sealed, out));
    assert_eq!(record_users(&republished), [USER]);
    // Nothing is left to republish: a second rollback publishes no record.
    let again = items(|out| publisher.rolled_back(&sealed, out));
    assert!(record_users(&again).is_empty());
}

/// A block's first transaction already looked at every market at the block's time, so the seal looks at none; a
/// rollback puts back a state of another time, and the next time move looks at every market again.
#[test]
fn a_seal_after_a_transaction_of_the_block_compares_no_market_again() {
    let (mut s, mut publisher) = published();
    let sealed = s.clone();
    s.begin_block(NOW + 200);
    s.set_balance(USDC, USER, i(90 * W));
    note(&mut publisher, &mut s, 1);
    publisher.flush(&s, &mut Vec::new());
    let compared = publisher.rows_compared();
    assert!(compared > 0, "the first transaction looks at every market");
    publisher.time_moved(&s, &mut Vec::new());
    assert_eq!(publisher.rows_compared(), compared, "nothing moved since");
    publisher.rolled_back(&sealed, &mut Vec::new());
    publisher.time_moved(&sealed, &mut Vec::new());
    assert!(publisher.rows_compared() > compared, "a rollback forgets");
    // A block with no transaction has a time nobody looked at.
    let mut next = sealed.clone();
    next.begin_block(NOW + 400);
    let before = publisher.rows_compared();
    publisher.time_moved(&next, &mut Vec::new());
    assert!(publisher.rows_compared() > before);
}

#[test]
fn a_second_flush_publishes_nothing() {
    let (mut s, mut publisher) = published();
    s.set_balance(USDC, USER, i(-47 * W));
    note(&mut publisher, &mut s, 1);
    assert_eq!(record_users(&items(|out| publisher.flush(&s, out))), [USER]);
    assert!(items(|out| publisher.flush(&s, out)).is_empty());
}

/// What a flush after an oracle write publishes does not depend on the order of the state's hash map: two runs
/// over one input write the same bytes, also when a market was opened since the last comparison.
#[test]
fn market_rows_are_published_in_ascending_market_order() {
    let mut s = base(100 * W);
    for id in 2..=9 {
        add_market_apart(&mut s, id);
    }
    s.report_touched(true);
    s.take_touched();
    let (mut publisher, _) = started(&s);
    for round in 0..2 {
        let ids: Vec<u16> = s.markets().map(|(id, _)| id).collect();
        for &id in &ids {
            scale_mark(&mut s, id, 110, 100);
        }
        note(&mut publisher, &mut s, 1);
        let sent = items(|out| publisher.flush(&s, out));
        let rows: Vec<u16> = sent
            .iter()
            .filter_map(|item| match item {
                risex_risk::RiskItem::Market(row) => Some(row.market),
                risex_risk::RiskItem::Record(_) => None,
            })
            .collect();
        assert!(rows.len() >= 9, "every mark moved: {rows:?}");
        assert!(rows.is_sorted(), "round {round}: {rows:?}");
        add_market_apart(&mut s, 10 + round);
    }
}
