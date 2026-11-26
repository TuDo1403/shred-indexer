//! Shreds and sealed blocks built from one-byte seeds, so a test reads as a sequence of `(block, index)`.
#![allow(dead_code, missing_docs, unreachable_pub)]

use std::sync::Arc;

use alloy::primitives::{Address, B256, Bytes, Log};
use rise_order::Ordered;
use rise_source::{
    Block, TxLogs,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};

/// A successful transaction with hash `seed` repeated and one log derived from the seed.
pub fn shred_tx(seed: u8) -> ShredTx {
    ShredTx {
        transaction: Tx {
            from: None,
            hash: B256::repeat_byte(seed),
        },
        receipt: Receipt {
            status: Some(1),
            logs: vec![shred::Log {
                address: Address::repeat_byte(seed),
                topics: vec![B256::repeat_byte(seed)],
                data: Bytes::from(vec![seed]),
            }],
        },
    }
}

pub fn shred_of(block: u64, idx: u32, transactions: Vec<ShredTx>) -> Shred {
    Shred {
        block_number: block,
        block_timestamp: block * 10,
        shred_idx: idx,
        transactions,
        starting_tx_index: None,
        starting_log_index: None,
        state_changes: Default::default(),
    }
}

/// A shred holding one transaction.
pub fn shred(block: u64, idx: u32, seed: u8) -> Shred {
    shred_of(block, idx, vec![shred_tx(seed)])
}

/// The sealed form of `shred_tx(seed)` at `tx_index`.
pub fn tx(tx_index: u32, seed: u8) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        from: Address::ZERO,
        first_log_index: 0,
        logs: vec![Log::new_unchecked(
            Address::repeat_byte(seed),
            vec![B256::repeat_byte(seed)],
            Bytes::from(vec![seed]),
        )],
    }
}

/// A transaction that emitted nothing.
pub const fn logless(tx_index: u32, seed: u8) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::repeat_byte(seed),
        from: Address::ZERO,
        first_log_index: 0,
        logs: Vec::new(),
    }
}

pub const fn sealed_of(block: u64, txs: Vec<TxLogs>) -> Block {
    Block {
        parent_hash: None,
        number: block,
        hash: B256::repeat_byte(0xb0),
        timestamp: block * 10,
        txs,
    }
}

/// The sealed block whose transactions are `shred_tx` of each seed, in order.
pub fn sealed(block: u64, seeds: &[u8]) -> Block {
    sealed_of(
        block,
        seeds
            .iter()
            .zip(0..)
            .map(|(seed, i)| tx(i, *seed))
            .collect(),
    )
}

/// The `Ordered::Tx` expected for `shred_tx(seed)` at `tx_index` of `block`.
pub fn tx_item(block: u64, tx_index: u32, seed: u8) -> Ordered {
    Ordered::Tx {
        block,
        timestamp: block * 10,
        tx: Arc::new(tx(tx_index, seed)),
        storage: None,
    }
}
