//! The recorded mainnet shreds of one block: what the orderer gives each transaction from them is what the
//! block's receipts give for it.
#![allow(clippy::unwrap_used, missing_docs)]

use rise_order::{Ordered, Orderer};
use rise_source::{parse_envelope, shred::Shred};
use serde_json::{Value, json};

const FRAMES: &str = include_str!("../../rise-source/benches/frames/frames.jsonl");

#[test]
fn shred_transactions_carry_the_log_index_receipts_give() {
    let shreds: Vec<Shred> = FRAMES
        .lines()
        .map(|line| {
            let v: Value = serde_json::from_str(line).unwrap();
            serde_json::from_value(v["params"]["result"].clone()).unwrap()
        })
        .collect();
    let number = shreds[0].block_number;
    // The block's receipts, as a node would give them: every log numbered from 0 across the block.
    let mut log_index = 0u64;
    let mut receipts = Vec::new();
    for (i, tx) in shreds.iter().flat_map(|s| &s.transactions).enumerate() {
        let logs: Vec<Value> = tx
            .receipt
            .logs
            .iter()
            .map(|l| {
                log_index += 1;
                json!({"logIndex": log_index - 1, "address": l.address, "topics": l.topics, "data": l.data})
            })
            .collect();
        receipts.push(
            json!({"transactionIndex": i, "transactionHash": tx.transaction.hash,
            "from": tx.transaction.from.unwrap_or_default(), "logs": logs}),
        );
    }
    assert!(log_index > 0);
    let envelope = json!({"number": number, "hash": format!("0x{}", "ab".repeat(32)),
        "timestamp": shreds[0].block_timestamp, "receipts": receipts});
    let sealed = parse_envelope(number, envelope.to_string().as_bytes()).unwrap();

    let mut orderer = Orderer::new(number);
    let mut out = Vec::new();
    for s in shreds {
        orderer.on_shred(s, None, &mut out);
    }
    assert_eq!(orderer.stats().broken_blocks, 0);
    assert_eq!(out.len(), sealed.txs.len());
    for (item, tx) in out.iter().zip(&sealed.txs) {
        let Ordered::Tx { tx: shred_tx, .. } = item else {
            panic!("{item:?}");
        };
        assert_eq!(
            shred_tx.first_log_index, tx.first_log_index,
            "tx {}",
            tx.tx_index
        );
    }
}
