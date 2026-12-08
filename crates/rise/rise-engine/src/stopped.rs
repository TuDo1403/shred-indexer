//! Why a run ended itself.

use alloy::primitives::B256;
use serde::Serialize;

/// Why a run ended itself: what made the sealed state untrustworthy, and where.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stopped {
    /// The sealed block.
    pub block: u64,
    /// Position of the transaction in it.
    pub tx_index: u32,
    /// The transaction.
    pub tx_hash: B256,
    /// The reducer error, the log that did not decode, or whatever else the dapp's `Glue::causes` named.
    pub cause: String,
}
