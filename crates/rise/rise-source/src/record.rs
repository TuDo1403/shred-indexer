//! The recording envelope: one block as a JSON file.
//!
//! `{"number": u64, "hash": "0x..", "timestamp": u64, "receipts": [<eth_getBlockReceipts result>]}`
//!
//! Receipts are kept exactly as the RPC returned them. The header fields sit beside them because a block
//! whose transactions emitted no logs carries its number, hash and timestamp nowhere in the receipts.

use alloy::primitives::{Address, B256, Bytes, Log, U64};
use serde::Deserialize;

use crate::{Block, SourceError, TxLogs};

#[derive(Deserialize)]
struct Envelope {
    number: u64,
    hash: B256,
    timestamp: u64,
    receipts: Vec<RpcReceipt>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RpcReceipt {
    /// Checked against the header's when there is one (the RPC); a recording may lack it.
    #[serde(default)]
    block_hash: Option<B256>,
    transaction_index: U64,
    transaction_hash: B256,
    from: Address,
    logs: Vec<RpcLog>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RpcLog {
    log_index: U64,
    address: Address,
    topics: Vec<B256>,
    data: Bytes,
}

pub(crate) fn malformed(block: u64, reason: impl ToString) -> SourceError {
    SourceError::Malformed {
        block,
        reason: reason.to_string(),
    }
}

/// Builds the per-transaction logs from an `eth_getBlockReceipts` result array. With `hash`, a receipt of
/// another block hash (or none) is refused.
///
/// The file and RPC sources both call this, so the two paths cannot drift.
pub(crate) fn txs_from_receipts(
    block: u64,
    receipts: Vec<RpcReceipt>,
    hash: Option<B256>,
) -> Result<Vec<TxLogs>, SourceError> {
    let mut txs = receipts
        .into_iter()
        .map(|r| {
            // The two results come from separate round trips. If the chain reorganised between them, the
            // receipts belong to a different block than the header; pairing them would attach the wrong hash
            // and timestamp.
            if let Some(want) = hash
                && r.block_hash != Some(want)
            {
                return Err(malformed(
                    block,
                    format!(
                        "receipts are for block hash {}, header is {want}",
                        r.block_hash
                            .map_or_else(|| "none".to_owned(), |h| h.to_string())
                    ),
                ));
            }
            let tx_index = u32::try_from(r.transaction_index.to::<u64>())
                .map_err(|_| malformed(block, "transactionIndex does not fit in u32"))?;
            let first = r.logs.first().map_or(0, |l| l.log_index.to::<u64>());
            // The log index is the chain's own and is stored; a gap inside one receipt would make the
            // stored position of every later log wrong.
            if let Some(i) = r
                .logs
                .iter()
                .enumerate()
                .position(|(i, l)| first.checked_add(i as u64) != Some(l.log_index.to::<u64>()))
            {
                return Err(malformed(
                    block,
                    format!("logIndex is not consecutive at log {i} of transaction {tx_index}"),
                ));
            }
            // The first is what a `TxLogs` keeps, and its readers count up from it in 32 bits: the last must
            // fit too.
            let last = r.logs.last().map_or(0, |l| l.log_index.to::<u64>());
            let first_log_index = u32::try_from(first)
                .and_then(|first| u32::try_from(last).map(|_| first))
                .map_err(|_| malformed(block, "logIndex does not fit in u32"))?;
            let logs = r
                .logs
                .into_iter()
                .map(|l| Log::new_unchecked(l.address, l.topics, l.data))
                .collect();
            Ok(TxLogs {
                tx_index,
                tx_hash: r.transaction_hash,
                from: r.from,
                first_log_index,
                logs,
            })
        })
        .collect::<Result<Vec<_>, SourceError>>()?;
    txs.sort_by_key(|t| t.tx_index);
    // A block's receipts cover every transaction exactly once, so indexes must run 0..n. Anything else means
    // a truncated or mixed-up response, which would silently shift every later transaction index.
    if let Some(t) = txs
        .iter()
        .enumerate()
        .find_map(|(i, t)| (t.tx_index as usize != i).then_some(t))
    {
        return Err(malformed(
            block,
            format!("transaction indexes are not contiguous at {}", t.tx_index),
        ));
    }
    Ok(txs)
}

/// Parses a recording envelope. `number` is the block the caller asked for; an envelope describing another
/// block is rejected.
pub fn parse_envelope(number: u64, json: &[u8]) -> Result<Block, SourceError> {
    let env: Envelope = serde_json::from_slice(json).map_err(|e| malformed(number, e))?;
    if env.number != number {
        return Err(malformed(
            number,
            format!("envelope is for block {}", env.number),
        ));
    }
    let txs = txs_from_receipts(number, env.receipts, None)?;
    Ok(Block {
        number,
        hash: env.hash,
        parent_hash: None,
        timestamp: env.timestamp,
        txs,
    })
}

/// Serializes a recording envelope from a block's header fields and its raw `eth_getBlockReceipts` result.
pub fn write_envelope(
    number: u64,
    hash: B256,
    timestamp: u64,
    receipts: &serde_json::Value,
) -> Vec<u8> {
    serde_json::json!({ "number": number, "hash": hash, "timestamp": timestamp, "receipts": receipts })
        .to_string()
        .into_bytes()
}
