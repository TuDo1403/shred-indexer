//! The book-drift alert as a plugin (`DESIGN.md`).
//!
//! [`Drift`] runs on the pending thread: at each block's time it extracts every market's index and impact prices.
//! [`DriftWorker`] keeps those and raises `book_drift` once a market's mid has been far from its index for enough
//! blocks, and clears it when the mid is near again.

mod consume;
mod extract;

pub use consume::DriftWorker;
pub use extract::{
    DEFAULT_BLOCKS, DEFAULT_CLEAR_BPS, DEFAULT_RAISE_BPS, Drift, DriftRecord, Quote,
};
