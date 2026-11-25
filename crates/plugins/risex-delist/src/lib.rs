//! The delist keeper as a plugin (`DESIGN.md`).
//!
//! [`Delist`] runs on the pending thread: it notes the markets a lock or a settlement named and extracts, for a market
//! the state holds delisted, the users who still have a position in it. [`DelistWorker`] keeps those and raises the
//! intents to settle them, in batches.

mod consume;
mod extract;

pub use consume::{DEADLINE_BLOCKS, DelistWorker, batch_key};
pub use extract::{DEFAULT_BATCH, Delist, DelistRecord};
