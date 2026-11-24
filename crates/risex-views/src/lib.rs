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

pub use account::{
    AccountRecord, AccountView, LegRecord, MarketLeg, Unknown, account_record, account_view,
    fold_account, view_of,
};
pub use market::{MarketView, market_view, size_until_price};
pub use publish::{At, Publisher, Update, shard_of};
pub use risk::{
    Leg, LegInput, LegUnit, MarketRow, MarketTable, RiskRecord, UnitVerdict, Verdict, leg_unit,
    market_row, record, verdicts, verdicts_from,
};
pub use shard::{Change, Shard};
pub use sweep::{sweep, unhealthy};

/// The shard's and the wake filter's hash maps. Their keys are ids, looked up several times per transaction,
/// and `foldhash` is much faster on them than the default `SipHash`; it is still seeded at random, so nothing
/// may depend on the order of iteration (as before).
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;
/// See [`HashMap`].
pub(crate) type HashSet<T> = std::collections::HashSet<T, foldhash::fast::RandomState>;
