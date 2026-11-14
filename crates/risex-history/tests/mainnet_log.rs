//! Mid-block states on a real log: the state after a transaction, plus the rest of its block, is the state
//! after the block. Ignored: it needs a log directory with an anchor of recorded mainnet blocks.
//!
//! `RISEX_HISTORY_DIR=<log dir> RISEX_HISTORY_BLOCKS=<n,n,..> cargo test -p risex-history --release \
//!  --test mainnet_log -- --ignored --nocapture`
#![allow(missing_docs, clippy::unwrap_used)]

use risex_history::History;
use risex_log::Reader;

#[test]
#[ignore = "needs RISEX_HISTORY_DIR and RISEX_HISTORY_BLOCKS"]
fn a_state_after_a_transaction_plus_the_rest_of_the_block_is_the_state_after_the_block() {
    let dir = std::env::var("RISEX_HISTORY_DIR").unwrap();
    let blocks: Vec<u64> = std::env::var("RISEX_HISTORY_BLOCKS")
        .unwrap()
        .split(',')
        .map(|n| n.trim().parse().unwrap())
        .collect();
    let dir = std::path::Path::new(&dir);
    let history = History::open(dir).unwrap();
    let reader = Reader::open(dir).unwrap();
    for number in blocks {
        let block = reader
            .blocks(number, number)
            .next()
            .unwrap()
            .unwrap()
            .to_block();
        assert!(
            block.txs.len() >= 2,
            "block {number} has one stored transaction"
        );
        let middle = block.txs[block.txs.len() / 2 - 1].tx_index;
        let whole = history.state_at(number, None).unwrap();
        let part = history.state_at(number, Some(middle)).unwrap();
        assert_ne!(
            part.state, whole.state,
            "block {number}: the part equals the whole"
        );
        let mut rest = part.state;
        for tx in block.txs.iter().filter(|tx| tx.tx_index > middle) {
            rest.apply_tx(&tx.logs);
            rest.opened_markets();
            rest.take_inexact();
        }
        assert_eq!(
            rest, whole.state,
            "block {number}, after transaction {middle}"
        );
        println!(
            "block {number}: {} stored transactions, split after {middle}: equal",
            block.txs.len()
        );
    }
}
