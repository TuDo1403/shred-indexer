//! The sealed path: a block's shreds are checked against its sealed receipts.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{logless, sealed, sealed_of, shred, tx, tx_item};
use risex_order::{Cause, OrderError, Ordered, Orderer};
use risex_source::{Block, shred::Shred};

/// An orderer started at block 10 that has taken `shreds`; what they emitted is dropped.
fn after(shreds: &[Shred]) -> Orderer {
    let mut orderer = Orderer::new(10);
    let mut out = Vec::new();
    for s in shreds {
        orderer.on_shred(s, &mut out);
    }
    orderer
}

/// What `on_sealed(block)` emits.
fn seal(orderer: &mut Orderer, block: Block) -> Vec<Ordered> {
    let mut out = Vec::new();
    orderer.on_sealed(block, &mut out).unwrap();
    out
}

const fn from_shreds(block: Block) -> Ordered {
    Ordered::Seal {
        block,
        from_shreds: true,
    }
}

const fn from_receipts(block: Block) -> Ordered {
    Ordered::Seal {
        block,
        from_shreds: false,
    }
}

const fn rollback(block: u64, cause: Cause) -> Ordered {
    Ordered::Rollback { block, cause }
}

#[test]
fn matching_block_seals_from_shreds() {
    let mut o = after(&[shred(10, 0, 1), shred(11, 0, 2)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1])),
        [from_shreds(sealed(10, &[1]))]
    );
    assert_eq!((o.next_sealed(), o.pending_tip()), (11, 11));
    assert_eq!(o.stats().seals_from_shreds, 1);
}

#[test]
fn open_block_that_matches_seals_and_advances() {
    let mut o = after(&[shred(10, 0, 1)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1])),
        [from_shreds(sealed(10, &[1]))]
    );
    assert_eq!(o.pending_tip(), 11);
}

#[test]
fn catch_up_without_shreds_does_not_roll_back() {
    let mut o = Orderer::new(10);
    assert_eq!(
        seal(&mut o, sealed(10, &[1])),
        [tx_item(10, 0, 1), from_receipts(sealed(10, &[1]))]
    );
    assert_eq!(
        seal(&mut o, sealed(11, &[2])),
        [tx_item(11, 0, 2), from_receipts(sealed(11, &[2]))]
    );
    assert_eq!(o.stats().rollbacks, 0);
    assert_eq!(o.stats().seals_from_receipts, 2);
}

#[test]
fn different_logs_roll_back() {
    let mut o = after(&[shred(10, 0, 1)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[2])),
        [
            rollback(10, Cause::Logs),
            tx_item(10, 0, 2),
            from_receipts(sealed(10, &[2]))
        ]
    );
    assert_eq!(o.stats().rollbacks, 1);
}

#[test]
fn incomplete_block_rolls_back() {
    let mut o = after(&[shred(10, 0, 1)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1, 2])),
        [
            rollback(10, Cause::Incomplete),
            tx_item(10, 0, 1),
            tx_item(10, 1, 2),
            from_receipts(sealed(10, &[1, 2]))
        ]
    );
}

#[test]
fn broken_block_with_nothing_emitted_does_not_roll_back() {
    let mut o = after(&[shred(10, 3, 1)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1])),
        [tx_item(10, 0, 1), from_receipts(sealed(10, &[1]))]
    );
    assert_eq!(o.stats().rollbacks, 0);
}

#[test]
fn broken_block_with_transactions_emitted_rolls_back() {
    let mut o = after(&[shred(10, 0, 1), shred(10, 2, 2)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1])),
        [
            rollback(10, Cause::Broken),
            tx_item(10, 0, 1),
            from_receipts(sealed(10, &[1]))
        ]
    );
}

#[test]
fn timestamp_difference_rolls_back() {
    let mut o = after(&[shred(10, 0, 1)]);
    let mut block = sealed(10, &[1]);
    block.timestamp += 1;
    let tx_at_seal = Ordered::Tx {
        block: 10,
        timestamp: block.timestamp,
        tx: tx(0, 1),
    };
    assert_eq!(
        seal(&mut o, block.clone()),
        [
            rollback(10, Cause::Timestamp),
            tx_at_seal,
            from_receipts(block)
        ]
    );
    assert_eq!(o.stats().timestamp_mismatches, 1);
}

#[test]
fn later_blocks_are_emitted_again_after_a_rollback() {
    let mut o = after(&[shred(10, 0, 1), shred(11, 0, 2), shred(12, 0, 3)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[9])),
        [
            rollback(10, Cause::Logs),
            tx_item(10, 0, 9),
            from_receipts(sealed(10, &[9])),
            tx_item(11, 0, 2),
            tx_item(12, 0, 3)
        ]
    );
    assert_eq!(o.pending_tip(), 12);
}

#[test]
fn buffered_future_block_is_emitted_when_the_tip_arrives() {
    let mut o = after(&[shred(12, 0, 3), shred(13, 0, 4)]);
    assert_eq!(seal(&mut o, sealed(10, &[1])).len(), 2);
    assert_eq!(
        seal(&mut o, sealed(11, &[2])),
        [
            tx_item(11, 0, 2),
            from_receipts(sealed(11, &[2])),
            tx_item(12, 0, 3),
            tx_item(13, 0, 4)
        ]
    );
}

#[test]
fn logless_transaction_missing_from_shreds_still_matches() {
    let mut o = after(&[shred(10, 0, 1)]);
    let block = sealed_of(10, vec![logless(0, 7), tx(1, 1)]);
    assert_eq!(seal(&mut o, block.clone()), [from_shreds(block)]);
    assert_eq!(o.stats().logless_differences, 1);
}

#[test]
fn matching_block_without_logless_difference_counts_none() {
    let mut o = after(&[shred(10, 0, 1)]);
    seal(&mut o, sealed(10, &[1]));
    assert_eq!(o.stats().logless_differences, 0);
}

#[test]
fn sealed_out_of_order_is_an_error() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    assert_eq!(
        o.on_sealed(sealed(11, &[1]), &mut out),
        Err(OrderError::OutOfOrder {
            expected: 10,
            got: 11
        })
    );
    assert!(out.is_empty());
    assert_eq!(o.next_sealed(), 10);
}

#[test]
fn shreds_of_a_sealed_block_are_ignored_afterwards() {
    let mut o = Orderer::new(10);
    seal(&mut o, sealed(10, &[1]));
    let mut out = Vec::new();
    o.on_shred(&shred(10, 0, 1), &mut out);
    assert!(out.is_empty());
}

#[test]
fn pending_is_ahead_only_while_it_holds_an_unsealed_transaction() {
    let mut o = after(&[shred(10, 0, 1)]);
    assert!(o.pending_ahead());
    seal(&mut o, sealed(10, &[1]));
    assert!(!o.pending_ahead());
}

/// The last shred of block 10 arrives after the first of block 11: pending already moved on without it.
#[test]
fn shred_arriving_after_pending_moved_on_rolls_back() {
    let mut o = after(&[shred(10, 0, 1), shred(11, 0, 3), shred(10, 1, 2)]);
    assert_eq!(
        seal(&mut o, sealed(10, &[1, 2])),
        [
            rollback(10, Cause::Broken),
            tx_item(10, 0, 1),
            tx_item(10, 1, 2),
            from_receipts(sealed(10, &[1, 2])),
            tx_item(11, 0, 3)
        ]
    );
}
