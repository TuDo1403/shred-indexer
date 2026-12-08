//! Blocks and logs built from small numbers, and a log directory to put them in.
#![allow(dead_code, missing_docs, unreachable_pub, clippy::unwrap_used)]

use std::path::Path;

use alloy::primitives::{Address, B256, Bytes};
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, OpenSegment};

pub const TRACKED: [Address; 2] = [Address::repeat_byte(0xa1), Address::repeat_byte(0xa2)];

pub fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: TRACKED.to_vec(),
    }
}

/// A log of tracked contract `which` with `topics` topics and `len` bytes of data.
pub fn log(log_index: u32, which: usize, topics: usize, len: usize) -> LoggedLog {
    LoggedLog {
        log_index,
        address: TRACKED[which],
        topics: (0..topics)
            .map(|t| B256::repeat_byte(t as u8 + 1))
            .collect(),
        data: Bytes::from(vec![log_index as u8; len]),
    }
}

pub const fn tx(tx_index: u32, logs: Vec<LoggedLog>) -> LoggedTx {
    LoggedTx {
        tx_index,
        tx_hash: B256::repeat_byte(tx_index as u8 + 0x50),
        from: Address::repeat_byte(tx_index as u8 + 0x70),
        logs,
    }
}

/// Block `number` with two transactions whose content depends on the number.
pub fn block(number: u64) -> LoggedBlock {
    LoggedBlock {
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![
            tx(0, vec![log(0, 0, 4, 300)]),
            tx(3, vec![log(1, 1, 0, 0), log(2, 0, 2, number as usize % 7)]),
        ],
    }
}

/// Appends blocks `first..=last` to the open segment of `dir`.
pub fn append(dir: &Path, first: u64, last: u64) -> OpenSegment {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for n in first..=last {
        open.append(&block(n)).unwrap();
    }
    open
}

/// A sealed segment of blocks `first..=last`.
pub fn seal(dir: &Path, first: u64, last: u64) {
    append(dir, first, last).seal(3).unwrap();
}

/// A sealed segment of blocks `first..=last` that leaves the open segment alone.
pub fn seal_to(dir: &Path, first: u64, last: u64) {
    let blocks: Vec<_> = (first..=last).map(block).collect();
    rise_log::write_segment(dir, &meta(), &blocks, 3).unwrap();
}
