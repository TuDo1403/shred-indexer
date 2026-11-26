//! The one way a block is applied to a reducer. `shadow`, the engine and start-up all go through it, so that
//! the order cannot drift between them: the block's time first, then its transactions in index order.

use rise_plugin::Dapp;
use rise_source::{Block, TxLogs};

/// Applies `block` to `d`: begins the block, then calls `step` for each transaction whose index is at most
/// `upto` (every one when `None`), in order. `step` applies the transaction itself, so that a caller that
/// times or records each one can; [`apply_block`] is the plain form.
///
/// An index past the block's last transaction is the whole block; one that names a transaction the block
/// does not hold stops after the last one before it. An empty block still moves the time.
pub fn apply_block_with<D: Dapp>(
    d: &mut D,
    block: &Block,
    upto: Option<u32>,
    mut step: impl FnMut(&mut D, &TxLogs),
) {
    d.begin_block(block.number, block.timestamp);
    for tx in &block.txs {
        // Ordered by index, so the first one past `upto` ends it.
        if upto.is_some_and(|upto| tx.tx_index > upto) {
            break;
        }
        step(d, tx);
    }
}

/// Applies `block` as the live reducer does, with no shred words, and returns the first transaction that
/// reported reducer errors with the text of its first error ([`Dapp::first_error`]), or how many there were
/// when the dapp keeps no text. The rest of the block is still applied. Whatever the live reducer drains after
/// each transaction is drained by [`Dapp::apply`], so the state left equals the one the live run wrote.
pub fn apply_block<D: Dapp>(d: &mut D, block: &Block, upto: Option<u32>) -> Option<(u32, String)> {
    let mut first = None;
    apply_block_with(d, block, upto, |d, tx| {
        let errors = d.apply(block.number, block.timestamp, tx, None).errors;
        if errors > 0 && first.is_none() {
            let message = d.first_error().map_or_else(
                || format!("the reducer reported {errors} error(s)"),
                str::to_owned,
            );
            first = Some((tx.tx_index, message));
        }
    });
    first
}
