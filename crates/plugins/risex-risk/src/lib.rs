//! The liquidatable monitor as a plugin (`DESIGN.md`).
//!
//! [`Risk`] runs on the pending thread: it notes what each transaction touched and, at a flush, extracts the
//! records of the accounts and the rows of the markets that changed, which the host hands to the
//! [`RiskWorker`]s. A worker keeps the verdicts of its accounts and raises a [`RiskOut`] row for each change.
//! A [`RiskItem`] is also what `rise-feed`'s ring carries (its bytes are `codec.rs`'s), for readers in other
//! processes, which run the same worker over a `rise_feed::Mirror`.

mod codec;
mod consume;
mod extract;
mod publish;
mod risk;
mod wake;
mod worker;

pub use codec::MAX_LEGS;
pub use consume::{RiskOut, RiskWorker, Unit};
pub use extract::{Risk, RiskItem, RiskReport, figures};
pub use publish::Publisher;
pub use risk::{
    Leg, LegUnit, MarketTable, RiskRecord, UnitVerdict, Verdict, leg_unit, record, verdicts,
    verdicts_from,
};
pub use worker::{Change, Shard};

/// This plugin's id in the header of a frame: the first plugin's, 0, so that its ring's bytes are what the format
/// was before frames had one.
pub const RING_ID: u8 = 0;

/// Makes the empty worker a mirror of the risk ring starts or joins with: a single worker, with the wake filter
/// when `wake`. Its shard keeps what each commit rechecked, which is what `feed-watch` reads.
pub fn mirror_worker(wake: bool) -> impl Fn() -> RiskWorker + Send + 'static {
    move || RiskWorker::new(0, wake).keep_rechecked()
}
