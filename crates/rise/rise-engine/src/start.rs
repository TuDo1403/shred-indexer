//! Choosing the state a run starts from: the indexer's own snapshot, or the newest state the event log can
//! reach (`rise-history`: an anchor, the log replayed to its end).
//!
//! Either is exact. The state taken is the one at the newer block; the own snapshot on a tie, since it
//! costs no replay. An own snapshot the log cannot reproduce (the log does not reach it, or has a gap
//! before it) is registered as an anchor, so that history has a starting value there.

use std::{path::Path, time::Instant};

use alloy::primitives::B256;
use eyre::bail;
use rise_history::{History, HistoryError};
use rise_plugin::Dapp;
use rise_store::{Header, SCHEMA_VERSION, StoreError};
use tracing::{error, info, warn};

/// Where the starting state came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartFrom {
    /// The indexer's own snapshot.
    Own,
    /// The event log's newest state.
    History,
    /// The chain's storage, imported at the start of this run (`import.rs`).
    Import,
}

/// The state a run starts from, as of the end of `header.block`.
#[derive(Debug)]
pub struct Start<S> {
    /// Chain, block, hash and timestamp of the state. For a state from history the other fields are this
    /// build's own: nothing reads them.
    pub header: Header,
    /// The state.
    pub state: S,
    /// Where it came from.
    pub from: StartFrom,
    /// Blocks of the log applied to reach it; 0 for the own snapshot.
    pub replayed: u64,
}

/// Opens the history of the log directory `log`: `Ok(None)` for a directory with no segments yet, a new log
/// and not a problem; `Err` with why when the log is there and cannot be read.
fn open_history<D: Dapp>(
    log: &Path,
    labels: &[&str],
) -> Result<Option<History<D>>, HistoryError> {
    if !log.join(rise_log::SEGMENTS_DIR).exists() {
        return Ok(None);
    }
    History::open(log, labels).map(Some)
}

/// The state on disk to start from, or `None` when there is none: `own` is the indexer's own snapshot,
/// `log` the event log directory. Either may be absent; an own snapshot that does not read is set aside with
/// a warning. A log that cannot give a state (it is damaged), with no own snapshot to start from instead, is
/// an error naming why, not `None`: a start must not go on to import over a log that is only broken.
///
/// With both, history is taken when it reaches a later block than the own snapshot, replaying the log
/// from the own snapshot when that lies in the same state range. An own snapshot taken that no state range
/// holds is registered as an anchor before the run starts; failing to register it is logged and does not
/// stop the run, since the run's own state is as exact as before and only history lacks a starting value.
/// Nothing replays through a stop.
///
/// `labels` are the contracts labels of the log's segments that carry state for `D`: a segment of another
/// label is not replayed.
pub fn find_start<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &[&str],
) -> eyre::Result<Option<Start<D::State>>> {
    let began = Instant::now();
    let held = own.and_then(|path| {
        match rise_store::read::<D::State>(path, &D::reducer_version()) {
            Ok(found) => Some(found),
            // A first start has no snapshot of its own yet.
            Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                warn!(path = %path.display(), %error, "the indexer's own snapshot cannot be read");
                None
            }
        }
    });
    let mut failed = None;
    let history = log.and_then(|dir| {
        open_history::<D>(dir, labels).unwrap_or_else(|error| {
            warn!(dir = %dir.display(), %error, "the event log cannot be read for a start");
            failed = Some(error.to_string());
            None
        })
    });
    let ranges = history
        .as_ref()
        .map(History::<D>::state_ranges)
        .unwrap_or_default();
    let in_a_range = |block: u64| ranges.iter().any(|r| r.anchor <= block && block <= r.last);
    if let (Some(history), Some((header, state))) = (&history, &held)
        && in_a_range(header.block)
    {
        history.offer(header, state);
    }
    let reached = history.as_ref().and_then(|history| match history.latest() {
        Ok(at) => Some(at),
        Err(HistoryError::NoState { .. }) => None,
        Err(error) => {
            warn!(%error, "the event log cannot give a state to start from");
            failed = Some(error.to_string());
            None
        }
    });

    // The own snapshot wins a tie and anything newer than history.
    let own_wins = held
        .as_ref()
        .is_some_and(|(header, _)| reached.as_ref().is_none_or(|at| header.block >= at.block));
    let start = if own_wins && let Some((header, state)) = held {
        if let (Some(log), Some(path)) = (log, own)
            && !in_a_range(header.block)
        {
            match rise_history::add_anchor::<D>(log, path) {
                Ok(block) => info!(block, "the own snapshot is registered as an anchor"),
                Err(error) => {
                    error!(%error, "the own snapshot could not be registered as an anchor")
                }
            }
        }
        Start {
            header,
            state,
            from: StartFrom::Own,
            replayed: 0,
        }
    } else if let Some(at) = reached {
        Start {
            header: Header {
                schema: SCHEMA_VERSION,
                reducer: D::reducer_version(),
                chain_id: at.chain_id,
                block: at.block,
                block_hash: at.hash,
                timestamp: at.timestamp,
                checksum: B256::ZERO,
            },
            state: at.state,
            from: StartFrom::History,
            replayed: at.replayed,
        }
    } else if let Some(why) = failed {
        bail!(nothing_to_start_from(&format!(" (the log: {why})")))
    } else {
        return Ok(None);
    };
    info!(
        from = ?start.from,
        block = start.header.block,
        replayed = start.replayed,
        millis = began.elapsed().as_millis(),
        "starting state chosen"
    );
    Ok(Some(start))
}

/// Chooses the starting state like [`find_start`], and fails when there is none.
pub fn choose_start<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &[&str],
) -> eyre::Result<Start<D::State>> {
    find_start::<D>(own, log, labels)?.ok_or_else(|| eyre::eyre!(nothing_to_start_from("")))
}

/// Why a run cannot start: `why` is what the log said, when it said anything.
pub fn nothing_to_start_from(why: &str) -> String {
    format!(
        "nothing to start from: no snapshot of the indexer's own and no state the event log can \
         reach{why}; import the chain's state with `risex-audit bootstrap` and give it as --snapshot"
    )
}
