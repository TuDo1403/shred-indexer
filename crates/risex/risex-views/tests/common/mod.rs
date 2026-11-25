//! A one-market state with a book, a mark of 100 and complete gaps, shared by the view tests.
#![allow(dead_code, unreachable_pub)]

pub use risex_testkit::one_market::*;

/// The replay fixture's state before its first block, and its blocks.
pub fn fixture() -> (risex_state::state::State, Vec<rise_source::Block>) {
    risex_testkit::replay_fixture(100)
}

/// Applies one block as a replay does.
pub fn apply_block(state: &mut risex_state::state::State, block: &rise_source::Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
    }
}
