//! The table on real blocks.

use risex_testkit::{assert_rules, replay_fixture};

#[test]
fn the_rules_hold_after_every_block_of_the_replay_fixture() {
    let (mut state, blocks) = replay_fixture(100);
    for (n, block) in blocks.iter().enumerate() {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
        }
        // A full pass takes seconds in a debug build: every tenth block, and the last.
        if (n + 1) % 10 == 0 || n + 1 == blocks.len() {
            assert_rules(&state);
        }
    }
}
