//! Sources of chain logs.
//!
//! Every source yields the same shape: a [`Block`] holding the logs of each transaction in chain order.
//! Consumers never see where a block came from.

use std::future::Future;

use alloy::primitives::{Address, B256, Log};

mod file;
mod record;
#[cfg(feature = "rpc")]
mod rpc;
pub mod shred;

pub use file::FileSource;
pub use record::{parse_envelope, write_envelope};
#[cfg(feature = "rpc")]
pub use rpc::{RpcSource, block_from_rpc};

/// The logs one transaction emitted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TxLogs {
    /// Position of the transaction in its block.
    pub tx_index: u32,
    /// Hash of the transaction.
    pub tx_hash: B256,
    /// The transaction's sender. Zero when the source does not carry it.
    pub from: Address,
    /// The chain's `logIndex` of the first log, so that `logs[i]` has chain log index `first_log_index + i`
    /// (a receipt's logs are consecutive). 0 when there are no logs or the source does not carry it (a shred
    /// frame without `startingLogIndex`). Not part of what the orderer compares.
    pub first_log_index: u32,
    /// Logs in emission order. Empty for a transaction that emitted none.
    pub logs: Vec<Log>,
}

/// One block's transactions and their logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Block number.
    pub number: u64,
    /// Block hash.
    pub hash: B256,
    /// The hash of the block before it, when the source knows it (a node's header does, the event log does not):
    /// the sealed side stops on a block that does not follow the last one it applied.
    pub parent_hash: Option<B256>,
    /// Block timestamp in seconds. The contracts' expiry and staleness rules read it.
    pub timestamp: u64,
    /// Every transaction of the block, ordered by `tx_index`.
    pub txs: Vec<TxLogs>,
}

/// Why a source could not produce a block.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The source does not have this block yet. Retrying later can succeed.
    #[error("block {0} is not available yet")]
    NotYetAvailable(u64),
    /// The source returned data for this block that does not parse or does not describe this block.
    #[error("block {block} is malformed: {reason}")]
    Malformed {
        /// The block that was requested.
        block: u64,
        /// What was wrong, including the offending field where known.
        reason: String,
    },
    /// The source could not be reached or failed while answering.
    #[error("transport: {0}")]
    Transport(String),
    /// The source took the request and did not answer within the caller's limit.
    #[error("block {block}: no answer within {seconds} s")]
    Timeout {
        /// The block that was requested.
        block: u64,
        /// The limit, seconds.
        seconds: u64,
    },
}

/// Anything that can produce a block by number.
pub trait BlockSource {
    /// Returns block `number` with all of its transactions' logs.
    fn block(&mut self, number: u64) -> impl Future<Output = Result<Block, SourceError>> + Send;

    /// Tells the source the newest block the caller has seen the chain produce, by another way than this
    /// source. One that reads ahead uses it to tell falling behind from waiting at the tip. Nothing by
    /// default.
    fn chain_tip(&mut self, _newest: u64) {}
}
