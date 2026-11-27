//! The record: from a block, to a block, and its bytes.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, B256, Bytes, Log};
use common::{TRACKED, block, log, tx};
use rise_log::{LogError, LoggedBlock, decode, encode};
use rise_source::{Block, TxLogs};

#[test]
fn a_block_survives_encode_and_decode() {
    let mut b = block(7);
    // Logs with 0 to 4 topics, empty and 300-byte data.
    b.txs.push(tx(
        4,
        (0..5)
            .map(|t| log(10 + t, 1, t as usize, if t == 1 { 0 } else { 300 }))
            .collect(),
    ));
    let mut bytes = Vec::new();
    encode(&b, &TRACKED, &mut bytes).unwrap();
    assert_eq!(decode(&bytes, &TRACKED).unwrap(), b);
}

fn raw_log(address: Address, byte: u8) -> Log {
    Log::new_unchecked(
        address,
        vec![B256::repeat_byte(byte)],
        Bytes::from(vec![byte]),
    )
}

const fn raw_tx(tx_index: u32, first_log_index: u32, logs: Vec<Log>) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(tx_index as u8),
        from: Address::repeat_byte(9),
        first_log_index,
        logs,
    }
}

const fn raw_block(txs: Vec<TxLogs>) -> Block {
    Block {
        parent_hash: None,
        number: 5,
        hash: B256::repeat_byte(5),
        timestamp: 50,
        txs,
    }
}

#[test]
fn from_block_keeps_only_tracked_logs_and_their_transactions() {
    let other = Address::repeat_byte(0xee);
    let stored = LoggedBlock::from_block(
        &raw_block(vec![
            // An untracked log first: the tracked one after it keeps the chain's index, 6.
            raw_tx(0, 5, vec![raw_log(other, 1), raw_log(TRACKED[0], 2)]),
            raw_tx(1, 7, vec![raw_log(other, 3)]),
            raw_tx(2, 8, vec![]),
            raw_tx(3, 8, vec![raw_log(TRACKED[1], 4)]),
        ]),
        &TRACKED,
    );
    let shape: Vec<_> = stored
        .txs
        .iter()
        .map(|t| {
            (
                t.tx_index,
                t.logs
                    .iter()
                    .map(|l| (l.log_index, l.address))
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [(0, vec![(6, TRACKED[0])]), (3, vec![(8, TRACKED[1])])]
    );
    assert_eq!(stored.txs[0].from, Address::repeat_byte(9));
}

#[test]
fn a_block_with_no_tracked_log_is_a_block_with_no_transactions() {
    let stored = LoggedBlock::from_block(
        &raw_block(vec![raw_tx(
            0,
            0,
            vec![raw_log(Address::repeat_byte(0xee), 1)],
        )]),
        &TRACKED,
    );
    assert_eq!(
        (stored.number, stored.hash, stored.timestamp),
        (5, B256::repeat_byte(5), 50)
    );
    assert!(stored.txs.is_empty());
    let mut bytes = Vec::new();
    encode(&stored, &TRACKED, &mut bytes).unwrap();
    assert_eq!(decode(&bytes, &TRACKED).unwrap(), stored);
}

#[test]
fn to_block_gives_the_reducers_input() {
    let b = block(9).to_block();
    assert_eq!(
        (b.number, b.timestamp, b.hash),
        (9, 1_009, B256::repeat_byte(9))
    );
    let got: Vec<_> = b
        .txs
        .iter()
        .map(|t| {
            (
                t.tx_index,
                t.tx_hash,
                t.from,
                t.first_log_index,
                t.logs.len(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (0, B256::repeat_byte(0x50), Address::repeat_byte(0x70), 0, 1),
            (3, B256::repeat_byte(0x53), Address::repeat_byte(0x73), 1, 2),
        ]
    );
    assert_eq!(b.txs[1].logs[1].address, TRACKED[0]);
}

/// A token transfer between two tracked logs is not stored, so the stored indices skip one: the block does not
/// claim a first index it cannot keep for the second log.
#[test]
fn to_block_does_not_carry_a_first_log_index_over_a_skipped_log() {
    let mut b = block(9);
    b.txs = vec![
        tx(0, vec![log(5, 0, 1, 0), log(7, 0, 1, 0)]),
        tx(1, vec![log(8, 0, 1, 0), log(9, 1, 0, 0)]),
    ];
    let got: Vec<_> = b.to_block().txs.iter().map(|t| t.first_log_index).collect();
    assert_eq!(got, [0, 8]);
}

/// The replay moves the record into its block; the block is the one `to_block` copies, the skipped log included.
#[test]
fn into_block_gives_the_block_to_block_does() {
    let mut skipped = block(9);
    skipped.txs = vec![
        tx(0, vec![log(5, 0, 1, 0), log(7, 0, 1, 0)]),
        tx(1, vec![log(8, 0, 1, 0), log(9, 1, 0, 0)]),
    ];
    for b in [block(9), skipped] {
        assert_eq!(b.clone().into_block(), b.to_block());
    }
}

#[test]
fn a_record_cut_short_is_damaged_not_a_shorter_block() {
    let mut bytes = Vec::new();
    encode(&block(3), &TRACKED, &mut bytes).unwrap();
    for cut in 0..bytes.len() {
        assert!(
            matches!(
                decode(&bytes[..cut], &TRACKED),
                Err(LogError::Damaged { .. })
            ),
            "cut at {cut}"
        );
    }
    bytes.push(0);
    assert!(matches!(
        decode(&bytes, &TRACKED),
        Err(LogError::Damaged { .. })
    ));
}

#[test]
fn a_log_of_an_untracked_contract_is_refused_and_leaves_the_buffer_alone() {
    let mut b = block(3);
    b.txs[0].logs[0].address = Address::repeat_byte(0xee);
    let mut bytes = vec![1, 2, 3];
    assert!(matches!(
        encode(&b, &TRACKED, &mut bytes),
        Err(LogError::Unencodable(_))
    ));
    assert_eq!(bytes, [1, 2, 3]);
}
