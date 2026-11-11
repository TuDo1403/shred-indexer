//! Event-completeness audit tooling.
//!
//! Verification tooling only: it calls the node's trace API and must never be linked into the indexer.

pub mod collect;
pub mod import;
pub mod layout;
pub mod locate;
pub mod replay;
pub mod report;
pub mod resolve;
pub mod trace;
pub mod verify;
