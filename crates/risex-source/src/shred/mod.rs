//! The live shred stream: RISE's per-transaction mini-blocks, delivered over WebSocket before the block seals.
//!
//! `wire` and `stream` are copied from the Rust risk bot (`riskbot/src/replica/{wire,stream}.rs` at commit
//! `f151414`) with their imports changed and, in `stream`, the hold of a first shred for its later copy removed (it
//! was never turned on), so the two copies can still be diffed against each other.
//! The workspace's stricter lints are relaxed for them for that reason; do not restyle them here.

#[allow(
    missing_docs,
    missing_debug_implementations,
    unreachable_pub,
    rust_2018_idioms,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used
)]
#[cfg(feature = "shred")]
mod stream;
#[allow(
    missing_docs,
    missing_debug_implementations,
    unreachable_pub,
    rust_2018_idioms,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::unwrap_used
)]
#[doc(hidden)]
pub mod wire;

#[cfg(feature = "shred")]
pub use stream::{
    GapReason, SUBSCRIBE, StateChanges, StreamConfig, StreamItem, StreamStats,
    run_stream_with_stats,
};
pub use wire::{AccountChange, Log, RawStorage, Receipt, Shred, ShredTx, Tx};
