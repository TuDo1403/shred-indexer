//! Settled RISEx perps state rebuilt from events, bit for bit as contracts v0.1.30 and v0.1.31 store it.
//!
//! Pure: no I/O, no clocks, no floats. Every formula follows
//! `docs/research/2026-11-settled-state-transitions.md` (cited as R§x in the modules).

pub mod book;
#[cfg(feature = "fixture")]
pub mod fixture;
pub mod gaps;
pub mod ids;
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

/// The state's hash maps. Their keys are ids and addresses, looked up several times per transaction, and
/// `foldhash` is three to four times faster on them than the default `SipHash`. It is still seeded at random.
pub(crate) type HashMap<K, V> = std::collections::HashMap<K, V, foldhash::fast::RandomState>;
/// See [`HashMap`].
pub(crate) type HashSet<T> = std::collections::HashSet<T, foldhash::fast::RandomState>;

/// This crate's version. A snapshot records it: a state written by one reducer is not read by another.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Bumped by hand whenever the encoding or the meaning of [`state::State`] changes. A snapshot records it
/// beside [`VERSION`], which alone would not change between two commits; a test in `risex-store` pins the
/// encoding of a fixed state to it.
pub const STATE_REVISION: u32 = 5;
