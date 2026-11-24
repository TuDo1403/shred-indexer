//! The liquidatable monitor as a plugin (`DESIGN.md`).
//!
//! [`Risk`] runs on the pending thread: it notes what each transaction touched and, at a flush, extracts the
//! records of the accounts and the rows of the markets that changed, which the host hands to the
//! [`RiskWorker`]s. A worker keeps the verdicts of its accounts and raises a [`RiskOut`] row for each change.
//! [`Feed`] writes every frame to the shared-memory ring for readers in other processes.

mod feed;
mod plugin;
mod worker;

pub use feed::Feed;
pub use plugin::{Risk, RiskItem, RiskReport, figures};
pub use risex_views::{Change, MarketRow, RiskRecord, Verdict};
pub use worker::{RiskOut, RiskWorker, Unit};
