//! The recorded mainnet shreds of one block agree with themselves: each frame's `startingTransactionIndex`
//! and `startingLogIndex` equal the running counts of the frames before it (from shred 0), the orderer
//! breaks nothing, and each transaction with logs gets the log index its frame's count gives it. No
//! receipts are compared: none is recorded for this block.
#![allow(clippy::unwrap_used, missing_docs)]

use rise_order::{Ordered, Orderer};
use rise_source::shred::Shred;
use serde_json::Value;

const FRAMES: &str = include_str!("../../rise-source/benches/frames/frames.jsonl");

#[test]
fn frames_carry_the_running_transaction_and_log_counts() {
    let shreds: Vec<Shred> = FRAMES
        .lines()
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            serde_json::from_value(v["params"]["result"].clone()).unwrap()
        })
        .collect();
    let (mut txs, mut logs) = (0u32, 0u32);
    // The log index each transaction should get: the logs before it, 0 for one without logs.
    let mut expected = Vec::new();
    for s in &shreds {
        assert_eq!(s.starting_tx_index, Some(txs), "shred {}", s.shred_idx);
        assert_eq!(s.starting_log_index, Some(logs), "shred {}", s.shred_idx);
        for tx in &s.transactions {
            let n = tx.receipt.logs.len() as u32;
            expected.push(if n == 0 { 0 } else { logs });
            txs += 1;
            logs += n;
        }
    }
    assert!(logs > 0);

    let mut orderer = Orderer::new(shreds[0].block_number);
    let mut out = Vec::new();
    for s in shreds {
        orderer.on_shred(s, None, &mut out);
    }
    assert_eq!(orderer.stats().broken_blocks, 0);
    let got: Vec<u32> = out
        .iter()
        .map(|item| match item {
            Ordered::Tx { tx, .. } => tx.first_log_index,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(got, expected);
}
