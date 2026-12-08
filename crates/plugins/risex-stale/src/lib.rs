//! The Stork staleness alert as a plugin (`DESIGN.md`).

mod consume;
mod extract;

pub use consume::{StaleWorker, subject};
pub use extract::{DEFAULT_MAX_AGE_S, Stale, StaleRecord};
