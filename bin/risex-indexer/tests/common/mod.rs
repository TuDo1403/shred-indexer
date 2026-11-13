//! Shreds and a sealed-block source built from the same blocks, shared by the follow and run tests.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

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

/// Serves the blocks up to the number in `open` at once, and `NotYetAvailable` past it.
pub struct GatedSource {
    pub blocks: Vec<Block>,
    pub open: Arc<AtomicU64>,
}

impl BlockSource for GatedSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        self.blocks
            .iter()
            .find(|b| b.number == number && number <= self.open.load(Ordering::Relaxed))
            .cloned()
            .ok_or(SourceError::NotYetAvailable(number))
    }
}

/// Collects what the tracing subscriber writes.
#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    pub fn log(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Captures this thread's log until the guard is dropped.
pub fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (captured, tracing::subscriber::set_default(subscriber))
}
