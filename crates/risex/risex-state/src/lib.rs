//! Settled RISEx perps state rebuilt from events, bit for bit as contracts v0.1.30 and v0.1.31 store it.
//!
//! Pure: no I/O, no clocks, no floats. Every formula follows
//! `docs/research/2026-11-settled-state-transitions.md` (cited as R§x in the modules).

pub mod book;
#[cfg(feature = "fixture")]
pub mod fixture;
pub mod gaps;
pub mod ids;
pub mod limits;
pub mod margin;
pub mod math;
pub mod oracle;
pub mod position;
pub mod projection;
pub mod reduce;
pub mod sol;
pub mod state;
pub mod taker;
pub mod touched;

/// The hasher of the maps below. Production seeds it at random because some maps are keyed by addresses users
/// choose; the gate counts instructions and needs the same hashing on every run (`--cfg gate_fixed_hash`, set
/// only by `scripts/gate-run.sh`).
#[cfg(not(gate_fixed_hash))]
type Seed = foldhash::fast::RandomState;
#[cfg(gate_fixed_hash)]
type Seed = foldhash::fast::FixedState;
/// The state's hash maps. Their keys are ids and addresses, looked up several times per transaction, and
/// `foldhash` is three to four times faster on them than the default `SipHash`. It is still seeded at random.
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, Seed>;
/// A set on the same hasher as [`HashMap`].
pub(crate) type HashSet<T> = std::collections::HashSet<T, Seed>;

/// This crate's version. A snapshot records it: a state written by one reducer is not read by another.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Bumped by hand whenever the encoding or the meaning of [`state::State`] changes. A snapshot records it
/// beside [`VERSION`], which alone would not change between two commits; a test of this crate
/// (`tests/snapshot.rs`) pins the encoding of a fixed state to it.
pub const STATE_REVISION: u32 = 6;

/// The contracts tag the reducer implements: the newest of [`REDUCED_TAGS`].
pub const CONTRACTS_TAG: &str = "v0.1.31";

/// Every contracts label the reducer reduces, oldest first. v0.1.31 adds events and changes no event v0.1.30
/// emits, so one reducer covers both with no per-block rule switch (`docs/audit/2026-11-release-v0.1.31.md`).
pub const REDUCED_TAGS: [&str; 2] = ["v0.1.30", "v0.1.31"];

/// The reducer this build links, as a snapshot records it: the crate version, the contracts tag and the
/// revision of the state.
pub fn reducer_version() -> String {
    format!("{VERSION}+contracts-{CONTRACTS_TAG}+state-{STATE_REVISION}")
}
