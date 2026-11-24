//! A batch of notes that spans two blocks (the third `debug_assert` of `Publisher::note_tx`, register row 80).
//!
//! The monitor flushes at every change of block (`Monitor::before_tx`), so the publisher is never given such a
//! batch; the assertion documents the caller's duty. A caller that broke it would meet this: in a debug build
//! the assertion fires; in a release build the batch is published whole at the next flush, from the state as
//! it is then, and every account it names is tagged with the later block, so it stays among what a rollback
//! publishes again until that block seals. That is the safe side of the mistake (a republish that was not
//! needed, never one that was missed), and it needs no error: the other two assertions of phase 1
//! (`monitor_batch.rs`) were cases where release published the wrong thing; here it does not.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::*;
use risex_risk::{Publisher, Update};
use risex_state::state::State;
use risex_views::At;

/// `base` with a second account, reporting on, and a publisher that has published it.
fn started() -> (State, Publisher) {
    let mut s = base(100 * W);
    s.set_balance(USDC, 8, i(60 * W));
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

/// The accounts a set of updates holds a record of.
fn records(sent: &[(Option<usize>, Update)]) -> Vec<u32> {
    let mut users: Vec<u32> = sent
        .iter()
        .filter_map(|(_, update)| match update {
            Update::Record(record) => Some(record.user),
            _ => None,
        })
        .collect();
    users.sort_unstable();
    users
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a batch of notes spans two blocks")
)]
fn a_batch_of_two_blocks_is_published_whole_and_stays_for_a_rollback() {
    let (mut s, mut publisher) = started();
    let sealed = s.clone();
    // Block 1 touches account 7, block 2 account 8, and nothing flushed between them.
    s.set_balance(USDC, USER, i(-47 * W));
    publisher.note_tx(&mut s, false, At { block: 1, tx: 1 });
    s.set_balance(USDC, 8, i(-70 * W));
    publisher.note_tx(&mut s, false, At { block: 2, tx: 1 });
    let sent = updates(|emit| publisher.flush(&s, emit));
    assert_eq!(
        records(&sent),
        [7, 8],
        "both accounts, from the state as it is"
    );
    // Block 1 seals; block 2 is still pending. A rollback puts pending back to the state after block 1, which
    // holds neither change here (the sealed copy is the state before them): both accounts are published again,
    // since both were tagged with block 2.
    publisher.sealed(1);
    let sent = updates(|emit| publisher.rolled_back(&sealed, emit));
    assert_eq!(
        records(&sent),
        [7, 8],
        "nothing a rollback needed was dropped by the seal of block 1"
    );
}

/// A transaction that touched nothing is noted all the same: its flush is a lone commit, as it always was, and the
/// batch it opened is a batch for the two assertions of the caller's duty.
#[test]
fn a_noted_transaction_that_touched_nothing_flushes_a_lone_commit() {
    let (mut s, mut publisher) = started();
    publisher.note_tx(&mut s, false, At { block: 1, tx: 1 });
    let sent = updates(|emit| publisher.flush(&s, emit));
    assert_eq!(sent, [(None, Update::Commit)]);
    // Nothing is noted now: another flush emits nothing.
    assert!(updates(|emit| publisher.flush(&s, emit)).is_empty());
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "a batch of notes spans two blocks")
)]
fn a_noted_transaction_that_touched_nothing_is_a_batch_that_may_not_span_two_blocks() {
    let (mut s, mut publisher) = started();
    publisher.note_tx(&mut s, false, At { block: 1, tx: 1 });
    publisher.note_tx(&mut s, false, At { block: 2, tx: 1 });
}

#[test]
#[cfg_attr(
    debug_assertions,
    should_panic(expected = "the time moves with notes not flushed")
)]
fn the_time_moves_only_after_a_noted_transaction_that_touched_nothing_is_flushed() {
    let (mut s, mut publisher) = started();
    publisher.note_tx(&mut s, false, At { block: 1, tx: 1 });
    updates(|emit| publisher.time_moved(&s, emit));
}
