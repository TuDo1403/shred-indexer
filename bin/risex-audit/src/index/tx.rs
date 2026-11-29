use std::fmt::Debug;

use alloy::primitives::Address;
use rise_log::Reader;
use risex_index::Table;
use serde::Serialize;

use super::{TxArgs, open};

/// A transaction found.
#[derive(Debug, Serialize)]
pub struct TxFound {
    /// Block.
    pub block: u32,
    /// Transaction index.
    pub tx: u16,
    /// Block timestamp.
    pub timestamp: u64,
    /// Sender.
    pub from: Address,
    /// Logs of tracked contracts.
    pub logs: usize,
}

/// Result of `index tx`.
#[derive(Debug, Serialize)]
pub struct TxReport {
    /// Positions whose hash starts like the one asked for.
    pub candidates: usize,
    /// The one whose full hash matches, read from the log.
    pub found: Option<TxFound>,
    /// The range the index answers for: absence means absence inside it only.
    pub coverage: Vec<(u64, u64)>,
}

/// `index tx`.
pub fn tx(args: &TxArgs) -> eyre::Result<TxReport> {
    let index = open(&args.log)?;
    let candidates = index.tx_candidates(args.hash)?;
    let reader = Reader::open(&args.log)?;
    rise_log::warn_misnamed(reader.misnamed());
    let mut found = None;
    for pos in &candidates {
        let block = u64::from(pos.block);
        for b in reader.blocks(block, block) {
            let b = b?;
            if let Some(t) = b
                .txs
                .iter()
                .find(|t| u16::try_from(t.tx_index) == Ok(pos.tx) && t.tx_hash == args.hash)
            {
                found = Some(TxFound {
                    block: pos.block,
                    tx: pos.tx,
                    timestamp: b.timestamp,
                    from: t.from,
                    logs: t.logs.len(),
                });
            }
        }
    }
    Ok(TxReport {
        candidates: candidates.len(),
        found,
        coverage: index.coverage(Table::Txh)?,
    })
}
