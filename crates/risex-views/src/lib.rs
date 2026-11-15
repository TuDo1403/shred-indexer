//! Read functions over the reducer state: what a consumer reads from the contract's views, computed from
//! local state. Pure: no I/O, no clock, and the state is never written.
//!
//! A number that depends on something the state does not know is `None`, with the reason in [`Unknown`].

mod account;
mod market;
mod publish;
mod risk;
mod shard;
mod sweep;
mod wake;

pub use account::{AccountView, MarketLeg, Unknown, account_view, fold_account};
pub use market::{MarketView, market_view, size_until_price};
pub use publish::{At, Publisher, Update, shard_of};
pub use risk::{
    Leg, LegInput, MarketRow, MarketTable, RiskRecord, UnitVerdict, Verdict, market_row, record,
    verdicts,
};
pub use shard::{Change, Shard};
pub use sweep::{sweep, unhealthy};
