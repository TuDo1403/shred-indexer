//! Read functions over the reducer state: what a consumer reads from the contract's views, computed from
//! local state. Pure: no I/O, no clock, and the state is never written.
//!
//! A number that depends on something the state does not know is `None`, with the reason in [`Unknown`].

mod account;
mod market;
mod row;
mod sweep;

pub use account::{
    AccountRecord, AccountView, LegInput, LegRecord, MarketLeg, Unknown, account_record,
    account_view, active_users, gather, join_row, spot_amounts, stored, view_of,
};
pub use market::{MarketView, best_ticks, market_view, size_until_price};
pub use row::{MarketRow, MarketShape, market_row, market_shape};
pub use sweep::{sweep, unhealthy};

/// The hash maps of ids, for the sweep and for the shard and wake filter of `risex-risk`: the aliases of
/// `risex-abi`, which owns the hasher and the `gate_fixed_hash` switch. Seeded at random in production, so nothing
/// may depend on the order of iteration.
pub use risex_state::{HashMap, HashSet};
