//! The causes a block shows from its own logs, decided by the tracked contracts and the versions file: an
//! undecodable log of a tracked contract and an upgrade to an implementation the versions file does not list.
//! The live run (`RisexGlue::causes`) and the replay of the log (`backfill::replay`) both call these, so that they
//! stop at the same block. A block with several causes is recorded by the earliest transaction's in both, among
//! these two; a reducer error is the replay's own (`History::fill_snapshots_with` records it first) and the grid is
//! checked after them, so the cause recorded for such a block can still differ. The other two causes (a reducer
//! error, an unconfirmed grid) are not here: they need the state or the node.

use alloy::{
    primitives::{Address, B256},
    sol_types::SolEvent,
};
use rise_engine::stopped::Stopped;
use rise_source::Block;
use risex_abi::{Event, RisexEvents::Upgraded, RisexEventsEvents};
use risex_config::{Emitters, Versions};

/// What `block` shows by itself, in the order the live run finds it: undecodable logs of tracked contracts, then
/// upgrades to an implementation the versions file does not list. What the replay of the log reads a block for.
pub(crate) fn of_block(tracked: &Emitters, versions: &Versions, block: &Block) -> Vec<Stopped> {
    let mut causes = Vec::new();
    push_tracked_undecodable(tracked, undecodable_logs(block), &mut causes);
    push_unknown_upgrades(tracked, versions, block, &mut causes);
    causes
}

/// A log that did not decode: its block, its transaction's index and hash, its emitter and the decoder's
/// complaint.
pub(crate) type UndecodableLog = (u64, u32, B256, Address, String);

/// The logs of `block`, of any emitter, that do not decode.
pub(crate) fn undecodable_logs(block: &Block) -> Vec<UndecodableLog> {
    let mut undecodable = Vec::new();
    for tx in &block.txs {
        for log in &tx.logs {
            if let Err(error) = risex_abi::decode(log) {
                undecodable.push((
                    block.number,
                    tx.tx_index,
                    tx.tx_hash,
                    log.address,
                    error.to_string(),
                ));
            }
        }
    }
    undecodable
}

/// Pushes a cause for each of `undecodable` that a tracked contract emitted, and returns how many.
pub(crate) fn push_tracked_undecodable(
    tracked: &Emitters,
    undecodable: Vec<UndecodableLog>,
    causes: &mut Vec<Stopped>,
) -> u64 {
    let mut found = 0;
    for (block, tx_index, tx_hash, address, error) in undecodable {
        // A token emits events the reducer has no use for (a mint, a burn); only its transfers matter.
        if tracked.is_token(&address) {
            continue;
        }
        let Some(name) = tracked.name(&address) else {
            continue;
        };
        found += 1;
        causes.push(Stopped {
            block,
            tx_index,
            tx_hash,
            cause: format!("a log of {name} ({address}) does not decode: {error}"),
        });
    }
    found
}

/// Pushes the `Upgraded` logs in `block` of tracked proxies to an implementation the versions file does not list
/// for that block, as causes: the new code may emit what the reducer does not know. Checked on the sealed
/// side only; the pending side never looks.
pub(crate) fn push_unknown_upgrades(
    tracked: &Emitters,
    versions: &Versions,
    block: &Block,
    causes: &mut Vec<Stopped>,
) {
    for tx in &block.txs {
        for log in &tx.logs {
            if log.topics().first() != Some(&Upgraded::SIGNATURE_HASH) {
                continue;
            }
            let Some(name) = tracked.name(&log.address) else {
                continue;
            };
            // One that does not decode is already a cause in `causes`.
            let Ok(Event::Risex(RisexEventsEvents::Upgraded(e))) = risex_abi::decode(log) else {
                continue;
            };
            if !versions.known_implementation(block.number, name, e.implementation) {
                causes.push(Stopped {
                    block: block.number,
                    tx_index: tx.tx_index,
                    tx_hash: tx.tx_hash,
                    cause: format!(
                        "contracts upgraded at block {}: {name} now runs {}, which config/versions.toml does \
                         not list",
                        block.number, e.implementation
                    ),
                });
            }
        }
    }
}
