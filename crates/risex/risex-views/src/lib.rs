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
    AccountView, LegInput, MarketLeg, Unknown, account_view, fold_account, gather, stored,
};
pub use market::{MarketView, market_view, size_until_price};
pub use publish::{At, Publisher, Update, shard_of};
pub use risk::{
    Leg, LegUnit, MarketRow, MarketTable, RiskRecord, UnitVerdict, Verdict, leg_unit, market_row,
    record, verdicts, verdicts_from,
};
pub use shard::{Change, Shard};
pub use sweep::{sweep, unhealthy};

/// The shard's and the wake filter's hash maps, which `risex-risk` has now: one definition of the hasher. Their keys are ids, looked up several times per transaction,
/// and `foldhash` is much faster on them than the default `SipHash`; it is still seeded at random, so nothing
/// may depend on the order of iteration (as before).
/// The hasher of the maps below. Production seeds it at random because some maps are keyed by addresses users
/// choose; the gate counts instructions and needs the same hashing on every run (`--cfg gate_fixed_hash`, set
/// only by `scripts/gate-run.sh`).
#[cfg(not(gate_fixed_hash))]
type Seed = foldhash::fast::RandomState;
#[cfg(gate_fixed_hash)]
type Seed = foldhash::fast::FixedState;
pub type HashMap<K, V> = std::collections::HashMap<K, V, Seed>;
/// See [`HashMap`].
pub type HashSet<T> = std::collections::HashSet<T, Seed>;
