//! The live shred stream: RISE's per-transaction mini-blocks, delivered over WebSocket before the block seals.
//!
//! `wire` and `stream` began as a copy of the Rust risk bot's replica client; they have diverged and follow the
//! workspace lints like the rest of the crate.

#[cfg(feature = "shred")]
mod stream;
mod wire;

#[cfg(feature = "shred")]
pub use stream::{
    GapReason, SUBSCRIBE, StateChanges, StreamConfig, StreamItem, StreamStats,
    run_stream_with_stats,
};
pub use wire::{AccountChange, Log, RawStorage, Receipt, Shred, ShredTx, Tx};
#[doc(hidden)]
pub use wire::{Frame, ShredNoState, ShredRaw};
