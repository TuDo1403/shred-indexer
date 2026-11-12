//! Shreds and a sealed-block source built from the same blocks, shared by the follow and run tests.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::time::Duration;

use alloy::primitives::Bytes;
use risex_source::{
    Block, BlockSource, SourceError,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};

/// The shreds of `blocks`, one transaction per shred.
pub fn shreds(blocks: &[Block]) -> Vec<Shred> {
    blocks
        .iter()
        .flat_map(|block| {
            block.txs.iter().map(|tx| Shred {
                block_number: block.number,
                block_timestamp: block.timestamp,
                shred_idx: tx.tx_index,
                transactions: vec![ShredTx {
                    transaction: Tx {
                        from: None,
                        to: None,
                        input: Bytes::new(),
                        hash: tx.tx_hash,
                    },
                    receipt: Receipt {
                        status: Some(1),
                        logs: tx
                            .logs
                            .iter()
                            .map(|l| shred::Log {
                                address: l.address,
                                topics: l.data.topics().to_vec(),
                                data: l.data.data.clone(),
                            })
                            .collect(),
                    },
                }],
                state_changes: Default::default(),
            })
        })
        .collect()
}

/// Serves `blocks` after `latency`, and `NotYetAvailable` past their end.
pub struct VecSource {
    pub blocks: Vec<Block>,
    pub latency: Duration,
}

impl BlockSource for VecSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        tokio::time::sleep(self.latency).await;
        self.blocks
            .iter()
            .find(|b| b.number == number)
            .cloned()
            .ok_or(SourceError::NotYetAvailable(number))
    }
}
