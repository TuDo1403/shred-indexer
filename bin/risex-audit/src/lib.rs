//! Event-completeness audit tooling.
//!
//! Verification tooling only: it calls the node's trace API and must never be linked into the indexer.

pub mod bootstrap;
pub mod chain;
pub mod collect;
pub mod ctx;
pub mod decode;
pub mod diff;
pub mod history;
pub mod import;
pub mod index;
pub mod layout;
pub mod locate;
pub mod log;
pub mod mirror;
pub mod replay;
pub mod report;
pub mod resolve;
pub mod shadow;
pub mod statediff;
pub mod stats;
pub mod trace;
pub mod verify;
pub mod views;
