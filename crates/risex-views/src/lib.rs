//! Read functions over the reducer state: what a consumer reads from the contract's views, computed from
//! local state. Pure: no I/O, no clock, and the state is never written.
//!
//! A number that depends on something the state does not know is `None`, with the reason in [`Unknown`].

mod account;
mod sweep;

pub use account::{AccountView, MarketLeg, Unknown, account_view, fold_account};
pub use sweep::{sweep, unhealthy};
