//! Blocks from a JSON-RPC node, for backfill and for catching up from a snapshot.
//!
//! One block costs two requests, sent together: `eth_getBlockReceipts` for the logs and
//! `eth_getBlockByNumber` for the hash and timestamp, which receipts of a log-less block do not carry.

use alloy::{
    primitives::{B256, U64},
    providers::{Provider, RootProvider},
};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use crate::{Block, BlockSource, SourceError, record::txs_from_receipts};

/// Reads blocks from a JSON-RPC endpoint.
#[derive(Debug, Clone)]
pub struct RpcSource {
    provider: RootProvider,
}

impl RpcSource {
    /// A source over the HTTP JSON-RPC endpoint at `url`.
    pub fn new(url: Url) -> Self {
        Self {
            provider: RootProvider::new_http(url),
        }
    }
}

#[derive(Deserialize)]
struct Header {
    hash: B256,
    #[serde(rename = "parentHash")]
    parent_hash: B256,
    timestamp: U64,
    number: U64,
    // Only the length is read; the entries are hashes or full objects depending on the request.
    transactions: Vec<serde::de::IgnoredAny>,
}

fn malformed(block: u64, reason: impl ToString) -> SourceError {
    SourceError::Malformed {
        block,
        reason: reason.to_string(),
    }
}

/// Builds a block from the raw results of `eth_getBlockReceipts` and `eth_getBlockByNumber`.
///
/// A `null` for either result means the node does not have the block yet.
pub fn block_from_rpc(number: u64, receipts: &Value, header: &Value) -> Result<Block, SourceError> {
    if receipts.is_null() || header.is_null() {
        return Err(SourceError::NotYetAvailable(number));
    }
    let header = Header::deserialize(header).map_err(|e| malformed(number, e))?;
    if header.number.to::<u64>() != number {
        return Err(malformed(
            number,
            format!("header is for block {}", header.number),
        ));
    }
    // The two results come from separate round trips. If the chain reorganised between them, the receipts
    // belong to a different block than the header; pairing them would attach the wrong hash and timestamp.
    for receipt in receipts.as_array().into_iter().flatten() {
        let hash = B256::deserialize(&receipt["blockHash"])
            .map_err(|e| malformed(number, format!("receipt blockHash: {e}")))?;
        if hash != header.hash {
            return Err(malformed(
                number,
                format!(
                    "receipts are for block hash {hash}, header is {}",
                    header.hash
                ),
            ));
        }
    }
    let txs = txs_from_receipts(number, receipts)?;
    // Contiguous indexes do not catch a response cut short at the end; the header's count does.
    if txs.len() != header.transactions.len() {
        return Err(malformed(
            number,
            format!(
                "{} receipts for {} transactions",
                txs.len(),
                header.transactions.len()
            ),
        ));
    }
    Ok(Block {
        number,
        hash: header.hash,
        parent_hash: Some(header.parent_hash),
        timestamp: header.timestamp.to(),
        txs,
    })
}

impl BlockSource for RpcSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        self.block_and_receipts(number)
            .await
            .map(|(block, _)| block)
    }
}

impl RpcSource {
    /// Like [`BlockSource::block`], and also returns the raw `eth_getBlockReceipts` result the block was
    /// built from, so a caller can record it with [`crate::write_envelope`].
    pub async fn block_and_receipts(&mut self, number: u64) -> Result<(Block, Value), SourceError> {
        let tag = format!("0x{number:x}");
        let (receipts, header) = tokio::join!(
            self.provider
                .raw_request::<_, Value>("eth_getBlockReceipts".into(), (tag.clone(),)),
            self.provider
                .raw_request::<_, Value>("eth_getBlockByNumber".into(), (tag.clone(), false)),
        );
        let transport =
            |e: alloy::transports::TransportError| SourceError::Transport(e.to_string());
        let receipts = receipts.map_err(transport)?;
        let block = block_from_rpc(number, &receipts, &header.map_err(transport)?)?;
        Ok((block, receipts))
    }
}
