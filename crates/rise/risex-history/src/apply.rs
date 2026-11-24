//! The one way a block is applied to a state. `shadow`, the engine and start-up all go through it, so that
//! the order cannot drift between them: the block's time first, then its transactions in index order.

use rise_source::{Block, TxLogs};
use risex_state::state::State;

/// Applies `block` to `state`: sets the block's time, then calls `step` for each transaction whose index is
/// at most `upto` (every one when `None`), in order. `step` applies the transaction itself, so that a
/// caller that times or records each one can; [`apply_block`] is the plain form.
///
/// An index past the block's last transaction is the whole block; one that names a transaction the block
/// does not hold stops after the last one before it. An empty block still moves the time.
pub fn apply_block_with(
    state: &mut State,
    block: &Block,
    upto: Option<u32>,
    mut step: impl FnMut(&mut State, &TxLogs),
) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        // Ordered by index, so the first one past `upto` ends it.
        if upto.is_some_and(|upto| tx.tx_index > upto) {
            break;
        }
        step(state, tx);
    }
}

/// Applies `block` as the live reducer does, and returns the reducer's errors, each with its transaction's
/// index. What the live reducer reads off the state after each transaction, the markets it opened and the
/// positions it could not make exact, is taken here too: both are part of the encoded state, so a state
/// that kept them would differ from the one the live run wrote.
pub fn apply_block(state: &mut State, block: &Block, upto: Option<u32>) -> Vec<(u32, String)> {
    let mut errors = Vec::new();
    apply_block_with(state, block, upto, |state, tx| {
        errors.extend(
            state
                .apply_tx(&tx.logs)
                .errors
                .into_iter()
                .map(|error| (tx.tx_index, error.to_string())),
        );
        state.opened_markets();
        state.take_inexact();
    });
    errors
}
