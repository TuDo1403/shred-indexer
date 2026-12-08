//! The limit keeper as a plugin (`DESIGN.md`).
//!
//! [`Limits`] runs on the pending thread: it extracts the manager's TVL and the TVL its global bucket was derived
//! from whenever either moves. [`LimitsWorker`] keeps them and, at each block's time, raises the intent to sync the
//! limits once the first has moved more than a set share from the second.

mod consume;
mod extract;

pub use consume::{DEADLINE_BLOCKS, LimitsWorker, derived_key, moved};
pub use extract::{DEFAULT_MOVE_BPS, Limits, LimitsRecord};
