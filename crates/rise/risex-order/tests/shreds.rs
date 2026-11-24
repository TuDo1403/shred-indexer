//! The shred path: buffering per block and emitting transactions in chain order.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{shred, shred_of, shred_tx, tx_item};
use risex_order::{MAX_AHEAD, Ordered, Orderer, tx_logs};
use risex_source::shred::Shred;

/// Feeds `shreds` to an orderer started at block 10 and returns it with everything it emitted.
fn run(shreds: &[Shred]) -> (Orderer, Vec<Ordered>) {
    let mut orderer = Orderer::new(10);
    let mut out = Vec::new();
    for s in shreds {
        orderer.on_shred(s.clone(), None, &mut out);
    }
    (orderer, out)
}

#[test]
fn shreds_of_the_start_block_are_emitted_in_order() {
    let (_, out) = run(&[shred(10, 0, 1), shred(10, 1, 2)]);
    assert_eq!(out, [tx_item(10, 0, 1), tx_item(10, 1, 2)]);
}

#[test]
fn next_block_follows_when_it_starts_at_zero() {
    let (orderer, out) = run(&[shred(10, 0, 1), shred(11, 0, 2)]);
    assert_eq!(out, [tx_item(10, 0, 1), tx_item(11, 0, 2)]);
    assert_eq!(orderer.pending_tip(), 11);
}

#[test]
fn joining_mid_block_emits_nothing_for_that_block() {
    let (orderer, out) = run(&[shred(10, 3, 1), shred(10, 4, 2)]);
    assert!(out.is_empty());
    assert_eq!(orderer.stats().shred_txs, 0);
}

#[test]
fn skipped_index_breaks_the_block() {
    let (orderer, out) = run(&[shred(10, 0, 1), shred(10, 2, 2), shred(10, 3, 3)]);
    assert_eq!(out, [tx_item(10, 0, 1)]);
    assert_eq!(orderer.stats().broken_blocks, 1);
}

#[test]
fn gap_before_the_next_block_breaks_the_open_buffer() {
    let mut orderer = Orderer::new(10);
    let mut out = Vec::new();
    orderer.on_shred(shred(10, 0, 1), None, &mut out);
    orderer.on_gap();
    orderer.on_shred(shred(11, 0, 2), None, &mut out);
    // Block 11 is buffered, not emitted: the end of block 10 may be missing.
    assert_eq!(out, [tx_item(10, 0, 1)]);
    assert_eq!(orderer.pending_tip(), 10);
    assert_eq!(orderer.stats().broken_blocks, 1);
}

#[test]
fn shred_below_the_sealed_tip_is_ignored() {
    let (orderer, out) = run(&[shred(9, 0, 1)]);
    assert!(out.is_empty());
    assert_eq!(orderer.next_sealed(), 10);
}

#[test]
fn failed_transaction_has_no_logs() {
    let mut failed = shred_tx(1);
    failed.receipt.status = Some(0);
    let tx = tx_logs(&failed, 7);
    assert!(tx.logs.is_empty());
    assert_eq!((tx.tx_index, tx.tx_hash), (7, failed.transaction.hash));
}

#[test]
fn shred_with_two_transactions_counts_two_indexes() {
    let (orderer, out) = run(&[
        shred_of(10, 0, vec![shred_tx(1), shred_tx(2)]),
        shred(10, 1, 3),
    ]);
    assert_eq!(
        out,
        [tx_item(10, 0, 1), tx_item(10, 1, 2), tx_item(10, 2, 3)]
    );
    assert_eq!(orderer.stats().shred_txs, 3);
}

/// With the sealed side stalled, shreds must not pile up without bound: a block too far ahead gets no
/// buffer and is applied from its receipts when it seals.
#[test]
fn block_too_far_ahead_of_the_sealed_tip_is_not_buffered() {
    let (orderer, out) = run(&[shred(10 + MAX_AHEAD - 1, 0, 1), shred(10 + MAX_AHEAD, 0, 2)]);
    assert!(out.is_empty());
    assert_eq!(orderer.stats().shred_txs, 1);
}
