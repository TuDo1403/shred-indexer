//! Helpers the tests and benches of several crates would otherwise each copy. Test support: it unwraps.
#![allow(clippy::unwrap_used)]

pub mod child;
pub mod one_market;
pub mod publish;

use std::path::Path;

use alloy::primitives::{I256, U256};
use rise_source::{
    Block,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};
use risex_risk::Verdict;
use risex_rules::check_all;
use risex_state::{ids::RestingOrderId, margin::Health, state::State};
use risex_views::{sweep, unhealthy};

/// The first block of `fixtures/replay`.
pub const FIRST: u64 = 26_946_853;

fn replay_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/replay"
    ))
}

/// The replay fixture's state before its first block.
pub fn replay_state() -> State {
    anchor_state(&risex_state::reducer_version())
}

/// The fixture's anchor as a build whose reducer string is `reducer` reads it: as `History` reads any anchor.
fn anchor_state(reducer: &str) -> State {
    rise_store::read_compatible::<State>(&replay_dir().join("anchors/26946852.snap"), reducer)
        .unwrap()
        .1
}

/// The replay fixture's first `blocks` blocks (at most 100).
pub fn replay_blocks(blocks: usize) -> Vec<Block> {
    rise_log::Reader::open(replay_dir())
        .unwrap()
        .blocks(FIRST, FIRST + 99)
        .take(blocks)
        .map(|block| block.unwrap().into_block())
        .collect()
}

/// The replay fixture's state before its first block and its first `blocks` blocks.
pub fn replay_fixture(blocks: usize) -> (State, Vec<Block>) {
    (replay_state(), replay_blocks(blocks))
}

/// `state` with `times` copies of every account (the original is the first).
pub fn multiplied(state: &State, times: u32) -> State {
    let mut out = state.clone();
    let top = state.accounts().map(|(user, _)| user).max().unwrap() + 1;
    for copy in 1..times {
        let shift = top * copy;
        for ((market, user), position) in state.positions() {
            out.set_position(market, user + shift, *position);
        }
        for ((token, user), balance) in state.balances() {
            out.set_balance(token, user + shift, balance);
        }
        for ((market, user), gaps) in state.gap_book().entries() {
            out.seed_gaps(market, user + shift, gaps);
        }
        for (market, book) in state.books() {
            let mut copied = out.take_book(market).unwrap();
            for (id, order) in book.orders() {
                let own = RestingOrderId::new(id.side(), id.owner() + shift, id.slot());
                copied
                    .rest(
                        own,
                        order.size_steps,
                        order.filled_steps,
                        order.tick,
                        order.fee_ppm,
                        order.reduce_only,
                    )
                    .unwrap();
            }
            out.set_book(market, copied);
        }
    }
    out
}

/// Scales the mark of `market` in place by `num / den`: every input of the mark is.
pub fn scale_mark(state: &mut State, market: u16, num: u64, den: u64) {
    let scale = |x: U256| x * U256::from(num) / U256::from(den);
    let oracle = state.oracle_mut();
    let m = *oracle.market(market).unwrap();
    for feed in [m.index_feed, m.mark_feed].into_iter().flatten() {
        let feed = oracle.feed_mut(feed);
        feed.stork_value = I256::from_raw(scale(feed.stork_value.into_raw()));
        feed.fallback_price = scale(feed.fallback_price);
    }
    let m = oracle.market_mut(market);
    m.impact_bid = scale(m.impact_bid);
    m.impact_ask = scale(m.impact_ask);
    m.premium_ema = m.premium_ema * i128::from(num) / i128::from(den);
}

/// `block` with its transactions renumbered from 0 (the log keeps only the transactions with a tracked log,
/// and the orderer wants every index of a block).
fn renumbered(mut block: Block) -> Block {
    for (tx, index) in block.txs.iter_mut().zip(0..) {
        tx.tx_index = index;
    }
    block
}

/// The shreds of `block`, one transaction per shred. `with_sender` fills each transaction's `from` (the
/// logged sender); without it the field is `None`.
pub fn shreds_of(block: &Block, with_sender: bool) -> Vec<Shred> {
    block
        .txs
        .iter()
        .map(|tx| Shred {
            block_number: block.number,
            block_timestamp: block.timestamp,
            shred_idx: tx.tx_index,
            transactions: vec![ShredTx {
                transaction: Tx {
                    from: with_sender.then_some(tx.from),
                    hash: tx.tx_hash,
                },
                receipt: Receipt {
                    status: Some(1),
                    logs: tx
                        .logs
                        .iter()
                        .map(|log| shred::Log {
                            address: log.address,
                            topics: log.topics().to_vec(),
                            data: log.data.data.clone(),
                        })
                        .collect(),
                },
            }],
            starting_tx_index: None,
            starting_log_index: None,
        })
        .collect()
}

/// `blocks` renumbered, each with its shreds (with the sender): what the orderer takes.
pub fn sealed_shreds(blocks: Vec<Block>) -> Vec<(Vec<Shred>, Block)> {
    blocks
        .into_iter()
        .map(|block| {
            let block = renumbered(block);
            (shreds_of(&block, true), block)
        })
        .collect()
}

/// The units a full pass finds that are not healthy, as `(user, market, verdict)` sorted by user and market.
/// With `bookless`, a state that has a market without a book drops the account-wide units (`market` `None`):
/// the monitor does not say them while a book is missing.
pub fn reference_units(state: &State, bookless: bool) -> Vec<(u32, Option<u16>, Verdict)> {
    let bookless = bookless && state.markets().any(|(id, _)| state.book(id).is_none());
    let mut units: Vec<_> = unhealthy(&sweep(state))
        .into_iter()
        .filter(|(_, market, _)| !(bookless && market.is_none()))
        .map(|(user, market, health)| {
            let verdict = match health {
                Health::Healthy => Verdict::Healthy,
                Health::Liquidatable => Verdict::Liquidatable,
                Health::Closeout => Verdict::Closeout,
            };
            (user, market, verdict)
        })
        .collect();
    units.sort_unstable_by_key(|&(user, market, _)| (user, market));
    units
}

/// Panics with the first broken alarm rule of `state`. A rule that is no alarm is only counted, so it never fails a
/// test.
#[track_caller]
pub fn assert_rules(state: &State) {
    let checked = check_all(state);
    if let Some(broken) = checked.broken.iter().find(|broken| broken.rule.alarm) {
        panic!("{} {:?}: {}", broken.rule.id, broken.owner, broken.detail);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A release that changes only the crate's version leaves the fixture readable, as it leaves every anchor: the
    /// first of them must not fail the tests and benches that start from the fixture.
    #[test]
    fn a_build_of_another_crate_version_and_the_same_state_revision_reads_the_fixture() {
        let version = risex_state::reducer_version();
        let (_, encoding) = version.split_once('+').unwrap();
        assert_eq!(
            anchor_state(&format!("9.9.9+{encoding}")),
            replay_state(),
            "the same state, whoever reads it"
        );
    }
}
