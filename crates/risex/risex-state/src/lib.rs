//! Settled RISEx state, perps and spot, rebuilt from events, bit for bit as contracts v0.1.30 to v0.1.33 store it.
//!
//! Pure: no I/O, no clocks, no floats. Every formula follows
//! `docs/research/2026-11-settled-state-transitions.md` (cited as R§x in the modules).

mod accounts;
pub mod book;
mod collateral;
mod derived;
#[cfg(feature = "fixture")]
pub mod fixture;
pub mod ids;
pub mod limits;
pub mod math;
pub mod oracle;
mod perps;
pub mod reduce;
mod shared;
pub mod sol;
pub mod spot;
pub mod state;
pub mod touched;
mod wire;

pub use perps::{ISOLATED_RELEASE_FROM, gaps, margin, position, projection, taker};
pub use risex_abi::{HashMap, HashSet};

/// This crate's version. A snapshot records it: a state written by one reducer is not read by another.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Bumped by hand whenever the encoding or the meaning of [`state::State`] changes. A snapshot records it
/// beside the crate's version, which alone would not change between two commits; a test of this crate
/// (`tests/snapshot.rs`) pins the encoding of a fixed state to it.
pub const STATE_REVISION: u32 = 9;

/// The contracts tag the reducer implements: the newest of [`REDUCED_TAGS`].
pub const CONTRACTS_TAG: &str = "v0.1.33";

/// Every contracts label the reducer reduces, oldest first. v0.1.31 adds events and changes no event v0.1.30
/// emits (`docs/audit/2026-11-release-v0.1.31.md`). v0.1.32 changes one rule of a fill, which the state switches at
/// the upgrade ([`releases_isolated`], `docs/audit/2026-12-release-v0.1.32.md`). v0.1.33 adds the growth discount,
/// which scales the fee rates the order events carry and changes no rule (`docs/audit/2026-12-release-v0.1.33.md`).
pub const REDUCED_TAGS: [&str; 4] = ["v0.1.30", "v0.1.31", "v0.1.32", "v0.1.33"];

/// Whether contracts `label` settle the closed slice of a voluntary partial reduce of an Isolated position: every
/// release since v0.1.32. What an import seeds [`state::State::set_isolated_release`] with.
pub fn releases_isolated(label: &str) -> bool {
    !["v0.1.30", "v0.1.31"].contains(&label)
}

/// Whether an import at contracts `label` seeds spot ([`state::State::set_spot`]): every release since v0.1.32, the
/// first whose spot storage and events were checked against this reducer.
pub fn follows_spot(label: &str) -> bool {
    !["v0.1.30", "v0.1.31"].contains(&label)
}

/// The reducer this build links, as a snapshot records it: the crate version, the contracts tag and the
/// revision of the state.
pub fn reducer_version() -> String {
    format!("{VERSION}+contracts-{CONTRACTS_TAG}+state-{STATE_REVISION}")
}
