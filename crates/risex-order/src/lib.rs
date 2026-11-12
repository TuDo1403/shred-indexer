//! Orders live shreds and sealed blocks into one stream of transactions, seals and rollbacks.
//!
//! Shreds make a block's transactions available before the block seals; the sealed receipts are the truth.
//! [`Orderer`] emits shred transactions in chain order and checks every block against its sealed receipts;
//! [`Follower`] keeps a sealed and a pending state in step with what it emits.
//! Pure: no I/O, no async, no clock.

mod follower;
mod orderer;

pub use follower::{Apply, Follower};
pub use orderer::{Cause, MAX_AHEAD, OrderError, Ordered, Orderer, Stats, tx_logs};
