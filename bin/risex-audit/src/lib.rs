//! Audit tooling: checks the indexer against the chain.
//!
//! Verification tooling only: it calls the node's trace API and must never be linked into the indexer.

pub mod bootstrap;
pub mod chain;
pub mod collect;
pub mod ctx;
pub mod diff;
pub mod dropbooks;
pub mod history;
pub mod index;
pub mod log;
pub mod mirror;
pub mod replay;
pub mod resolve;
pub mod shadow;
pub mod shreds;
pub mod spot;
pub mod statediff;
mod statediff_spot;
pub mod trace;
pub mod verify;
pub mod views;
pub mod whois;
