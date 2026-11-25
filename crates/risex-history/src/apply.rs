//! The one way a block is applied to a state. `shadow`, the engine and start-up all go through it, so that
//! the order cannot drift between them: the block's time first, then its transactions in index order.

use risex_source::{Block, TxLogs};
use risex_state::{reduce::Inexact, state::State};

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

/// A position the reducer could not make exact, and the transaction that made it so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InexactAt {
    /// The transaction's index in its block.
    pub tx_index: u32,
    /// The market.
    pub market: u16,
    /// The user whose position it is.
    pub user: u32,
    /// Why it is not exact.
    pub why: Inexact,
}

/// What the reducer reported while a block was applied.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BlockReport {
    /// The reducer's errors, each with its transaction's index.
    pub errors: Vec<(u32, String)>,
    /// The positions it could not make exact, in transaction order.
    pub inexact: Vec<InexactAt>,
}

/// Applies `block` as the live reducer does, and returns the reducer's errors, each with its transaction's
/// index. What the live reducer reads off the state after each transaction, the markets it opened and the
/// positions it could not make exact, is taken here too: both are part of the encoded state, so a state
/// that kept them would differ from the one the live run wrote.
pub fn apply_block(state: &mut State, block: &Block, upto: Option<u32>) -> Vec<(u32, String)> {
    apply_block_reporting(state, block, upto).errors
}

/// [`apply_block`], and the positions the reducer could not make exact, each with its transaction, instead
/// of dropping them. The state it leaves is the one [`apply_block`] leaves.
pub fn apply_block_reporting(state: &mut State, block: &Block, upto: Option<u32>) -> BlockReport {
    apply_observed(state, block, upto, |_, _| {})
}

/// [`apply_block_reporting`] over the whole block, with `observe` called on the state where it is read:
/// once with `None` after the block's time is set and before its first transaction (after the time alone
/// when the block has none), then with the transaction after each one is applied, its opened markets and
/// inexact positions taken. A reader of the state between transactions, such as the one that stores each
/// account's values, goes through this and not through a loop of its own, so the order cannot drift.
pub fn apply_block_observed(
    state: &mut State,
    block: &Block,
    observe: impl FnMut(&mut State, Option<&TxLogs>),
) -> BlockReport {
    apply_observed(state, block, None, observe)
}

fn apply_observed(
    state: &mut State,
    block: &Block,
    upto: Option<u32>,
    mut observe: impl FnMut(&mut State, Option<&TxLogs>),
) -> BlockReport {
    let mut report = BlockReport::default();
    let mut timed = false;
    apply_block_with(state, block, upto, |state, tx| {
        if !timed {
            timed = true;
            observe(state, None);
        }
        report.errors.extend(
            state
                .apply_tx(&tx.logs)
                .errors
                .into_iter()
                .map(|error| (tx.tx_index, error.to_string())),
        );
        state.opened_markets();
        report
            .inexact
            .extend(
                state
                    .take_inexact()
                    .into_iter()
                    .map(|(market, user, why)| InexactAt {
                        tx_index: tx.tx_index,
                        market,
                        user,
                        why,
                    }),
            );
        observe(state, Some(tx));
    });
    if !timed {
        observe(state, None);
    }
    report
}
