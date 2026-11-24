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
    /// The reducer error, the log that did not decode, or the grid that was not confirmed.
    pub cause: String,
}
