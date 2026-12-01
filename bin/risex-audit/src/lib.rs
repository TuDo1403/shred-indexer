//! Audit tooling: checks the indexer against the chain.
//!
//! Verification tooling only: it calls the node's trace API and must never be linked into the indexer.

use std::path::Path;

use rise_log::LOCK;
use rise_store::{FileLock, LockError};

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
pub mod statediff;
pub mod trace;
pub mod verify;
pub mod views;
pub mod whois;

/// The live run's lock on the log directory. `history anchor`, `history snapshots` and `log pack` write files the
/// live run writes too (history files, the open segment), so they are refused while it is held rather than
/// being a second writer of one directory.
fn live_lock(log: &Path) -> eyre::Result<FileLock> {
    FileLock::acquire(&log.join(LOCK)).map_err(|error| {
        let held = matches!(error, LockError::Held(_));
        let report = eyre::Report::new(error);
        if held {
            report.wrap_err("another process holds the log directory: stop it, or wait for it, before writing to it")
        } else {
            report
        }
    })
}
