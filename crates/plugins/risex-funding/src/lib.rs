//! The funding keeper as a plugin (`DESIGN.md`).
//!
//! [`Funding`] runs on the pending thread: it notes the markets whose funding cursor an event moved and extracts the end
//! of each one's last settled interval. [`FundingWorker`] keeps those and, at each block's time, raises the intent to
//! settle a market whose interval has passed.

mod consume;
mod extract;

pub use consume::{DEADLINE_BLOCKS, FundingWorker, INTERVAL, interval_key};
pub use extract::{Funding, FundingRecord};
