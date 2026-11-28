//! A shred's storage words travel with the last transaction of that shred, and only there.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::sync::Arc;

use common::{sealed, shred, shred_of, shred_tx};
use rise_order::{Ordered, Orderer};

fn text(s: &str) -> Option<Arc<str>> {
    Some(s.into())
}

/// `(block, tx_index, storage)` of every transaction in `out`.
fn storage(out: &[Ordered]) -> Vec<(u64, u32, Option<&str>)> {
    out.iter()
        .filter_map(|item| match item {
            Ordered::Tx {
                block, tx, storage, ..
            } => Some((*block, tx.tx_index, storage.as_deref())),
            _ => None,
        })
        .collect()
}

#[test]
fn the_words_are_on_the_last_transaction_of_the_shred() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    o.on_shred(shred(10, 0, 1), None, &mut out);
    let three = shred_of(10, 1, vec![shred_tx(2), shred_tx(3), shred_tx(4)]);
    o.on_shred(three, text("words"), &mut out);
    assert_eq!(
        storage(&out),
        [
            (10, 0, None),
            (10, 1, None),
            (10, 2, None),
            (10, 3, Some("words"))
        ]
    );
}

/// The stream gives a shred whose frame had no `stateChanges` the text `null`. It reaches that shred's own last
/// transaction, and the next shred's words reach the next shred's: a text does not move from one shred to another.
#[test]
fn a_null_text_stays_with_its_shred_and_the_next_shreds_words_with_theirs() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    o.on_shred(
        shred_of(10, 0, vec![shred_tx(1), shred_tx(2)]),
        text("null"),
        &mut out,
    );
    o.on_shred(shred_of(10, 1, vec![shred_tx(3)]), text("words"), &mut out);
    assert_eq!(
        storage(&out),
        [(10, 0, None), (10, 1, Some("null")), (10, 2, Some("words"))]
    );
}

#[test]
fn a_shred_buffered_behind_an_earlier_block_carries_its_words_when_drained() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    // Block 11 comes first: nothing is emitted until block 10 is in.
    o.on_shred(shred(11, 0, 2), text("eleven"), &mut out);
    assert!(out.is_empty());
    o.on_sealed(sealed(10, &[1]), &mut out).unwrap();
    assert_eq!(storage(&out), [(10, 0, None), (11, 0, Some("eleven"))]);
}

/// Pending is rolled back and a later block's shreds are applied again with their words.
#[test]
fn after_a_rollback_the_replayed_shreds_carry_their_words_again() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    o.on_shred(shred(10, 0, 1), text("ten"), &mut out);
    o.on_shred(shred(11, 0, 2), text("eleven"), &mut out);
    assert_eq!(
        storage(&out),
        [(10, 0, Some("ten")), (11, 0, Some("eleven"))]
    );
    out.clear();
    // The chain's block 10 holds another transaction: pending is undone and given the block from receipts.
    o.on_sealed(sealed(10, &[9]), &mut out).unwrap();
    assert!(matches!(out[0], Ordered::Rollback { .. }));
    assert_eq!(storage(&out), [(10, 0, None), (11, 0, Some("eleven"))]);
}

#[test]
fn a_block_completed_from_receipts_carries_no_words() {
    let mut o = Orderer::new(10);
    let mut out = Vec::new();
    o.on_shred(shred(10, 0, 1), text("ten"), &mut out);
    out.clear();
    // The receipts hold a second transaction the shreds never delivered.
    o.on_sealed(sealed(10, &[1, 2]), &mut out).unwrap();
    assert_eq!(storage(&out), [(10, 1, None)]);
}
