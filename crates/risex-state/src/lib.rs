//! Settled RISEx perps state rebuilt from events, bit for bit as contracts v0.1.30 store it.
//!
//! Pure: no I/O, no clocks, no floats. Every formula follows
//! `docs/research/2026-11-settled-state-transitions.md` (cited as R§x in the modules).

pub mod book;
pub mod gaps;
pub mod ids;
pub mod margin;
pub mod math;
pub mod oracle;
pub mod position;
pub mod projection;
pub mod reduce;
pub mod state;
pub mod taker;

/// This crate's version. A snapshot records it: a state written by one reducer is not read by another.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
