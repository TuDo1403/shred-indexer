//! Choosing the state a run starts from: the indexer's own snapshot, or the newest state the event log can
//! reach (`rise-history`: an anchor, the log replayed to its end).
//!
//! Either is exact. The state taken is the one at the newer block; the own snapshot on a tie, since it
//! costs no replay. An own snapshot the log cannot reproduce (the log does not reach it, or has a gap
//! before it) is registered as an anchor, so that history has a starting value there.

use std::{fmt, path::Path, time::Instant};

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

/// A whole state this run cannot use. It is not damage: the files are whole and a person has nothing to look at;
/// what the run needs is the state of this build under this config, which an import makes. A start that finds
/// nothing else knows it: [`locate`] for another reducer's, [`only_fitting`] for one the app's check refuses. A run
/// that has no `--import` refuses to start naming it (the error holds it for `downcast_ref`), and `serve` imports
/// again instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// Another reducer wrote it: a build with another state's meaning cannot read it.
    Reducer {
        /// The reducer that wrote the state.
        found: String,
        /// This build's.
        expected: String,
    },
    /// It was imported under another config than the one this run has.
    Config {
        /// The block of the state refused.
        block: u64,
        /// What the app's check found different.
        why: String,
    },
}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reducer { found, expected } => {
                write!(f, "snapshot of reducer {found}, this binary is {expected}")
            }
            Self::Config { why, .. } => f.write_str(why),
        }
    }
}

impl std::error::Error for Unusable {}

impl Unusable {
    /// What `error` says, when it is the refusal of another reducer's snapshot.
    fn of(error: &StoreError) -> Option<Self> {
        match error {
            StoreError::Reducer { found, expected } => Some(Self::Reducer {
                found: found.clone(),
                expected: expected.clone(),
            }),
            _ => None,
        }
    }
}

/// Whether a history that cannot give a state fails on an anchor of another reducer: the anchor is read again to
/// tell, since the error carries only its text.
fn other_reducer<D: Dapp>(error: &HistoryError) -> Option<Unusable> {
    match error {
        HistoryError::Store(error) => Unusable::of(error),
        HistoryError::Anchor { path, .. } => {
            rise_store::read_compatible::<D::State>(path, &D::reducer_version())
                .err()
                .and_then(|error| Unusable::of(&error))
        }
        _ => None,
    }
}

/// Opens the history of the log directory `log`: `Ok(None)` for a directory the writer has not opened as a log
/// ([`rise_log::is_log`]), a new log and not a problem; `Err` with why when the directory cannot be looked at, or the
/// log is there and cannot be read.
fn open_history<D: Dapp>(
    log: &Path,
    labels: &'static [&'static str],
) -> Result<Option<History<D>>, HistoryError> {
    if !rise_log::is_log(log)? {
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
/// `labels` are the contracts labels of the log's segments that carry state for `D`: a segment of another label is not
/// replayed. `import` says how the dapp's state is imported (` with ...`, or empty), for the message that says there is
/// none.
pub fn find_start<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &'static [&'static str],
    import: &str,
) -> eyre::Result<Option<Start<D::State>>> {
    locate::<D>(own, log, labels, import).map(|(start, _)| start)
}

/// What [`locate`] found: the state to start from, or why there is none beyond nothing being there.
pub type Located<S> = (Option<Start<S>>, Option<Unusable>);

/// `located` with the state it chose, when `fits` refuses it, made no state and the refusal: as a state of another
/// reducer's is, so `serve` and `run` take the one for the other. `fits` is the app's check of a state against the
/// config this process runs under, and says what differs. It is for a live start: the state `locate` chose is the one
/// to run from, and a history or an audit that spans a config change does not ask it.
pub fn only_fitting<S>(
    located: Located<S>,
    fits: impl FnOnce(&S) -> Result<(), String>,
) -> Located<S> {
    let (Some(start), _) = &located else {
        return located;
    };
    match fits(&start.state) {
        Ok(()) => located,
        Err(why) => {
            let refused = Unusable::Config {
                block: start.header.block,
                why,
            };
            warn!(block = start.header.block, %refused, "the state chosen to start from cannot be used");
            (None, Some(refused))
        }
    }
}

/// [`find_start`], and when there is no state to start from, whether a state was refused only because another
/// reducer wrote it: that is no damage, and a person has nothing to look at.
pub fn locate<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &'static [&'static str],
    import: &str,
) -> eyre::Result<Located<D::State>> {
    let began = Instant::now();
    // What refused a state because another reducer wrote it, apart from what is damaged.
    let mut other = None;
    let held = own.and_then(|path| {
        match rise_store::read::<D::State>(path, &D::reducer_version()) {
            Ok(found) => Some(found),
            // A first start has no snapshot of its own yet.
            Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                warn!(path = %path.display(), %error, "the indexer's own snapshot cannot be read");
                other = Unusable::of(&error);
                None
            }
        }
    });
    let mut failed = None;
    let history = log.and_then(|dir| {
        open_history::<D>(dir, labels).unwrap_or_else(|error| {
            warn!(dir = %dir.display(), %error, "the event log cannot be read for a start");
            match other_reducer::<D>(&error) {
                Some(found) => other = other.take().or(Some(found)),
                None => failed = Some(error.to_string()),
            }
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
            match other_reducer::<D>(&error) {
                Some(found) => other = other.take().or(Some(found)),
                None => failed = Some(error.to_string()),
            }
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
        bail!(nothing_to_start_from(&format!(" (the log: {why})"), import))
    } else {
        return Ok((None, other));
    };
    info!(
        from = ?start.from,
        block = start.header.block,
        replayed = start.replayed,
        millis = began.elapsed().as_millis(),
        "starting state chosen"
    );
    Ok((Some(start), None))
}

/// Chooses the starting state like [`find_start`], and fails when there is none. A state refused for another
/// reducer's is named, and the error holds the [`Unusable`].
pub fn choose_start<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &'static [&'static str],
    import: &str,
) -> eyre::Result<Start<D::State>> {
    match locate::<D>(own, log, labels, import)? {
        (Some(start), _) => Ok(start),
        (None, None) => Err(eyre::eyre!(nothing_to_start_from("", import))),
        (None, Some(other)) => {
            let why = nothing_to_start_from(&format!(" ({other})"), import);
            Err(eyre::Report::new(other).wrap_err(why))
        }
    }
}

/// Why a run cannot start: `why` is what the log said, when it said anything, and `import` how the dapp's state is
/// imported (see [`find_start`]).
pub fn nothing_to_start_from(why: &str, import: &str) -> String {
    format!(
        "nothing to start from: no snapshot of the indexer's own and no state the event log can \
         reach{why}; import the chain's state{import} and give it as --snapshot"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(block: u64) -> Start<u8> {
        Start {
            header: Header {
                schema: SCHEMA_VERSION,
                reducer: String::new(),
                chain_id: 1,
                block,
                block_hash: B256::ZERO,
                timestamp: 0,
                checksum: B256::ZERO,
            },
            state: 7,
            from: StartFrom::Own,
            replayed: 0,
        }
    }

    #[test]
    fn a_state_the_check_refuses_is_no_state_and_the_refusal() {
        let accepted = only_fitting((Some(at(5)), None), |_| Ok(()));
        assert!(matches!(accepted, (Some(start), None) if start.header.block == 5));

        let refused = only_fitting((Some(at(5)), None), |state| Err(format!("state {state}")));
        let unusable = Unusable::Config {
            block: 5,
            why: "state 7".into(),
        };
        assert!(
            matches!(&refused, (None, Some(why)) if *why == unusable),
            "{refused:?}"
        );
        assert_eq!(unusable.to_string(), "state 7");

        // Nothing chosen: the check is not asked, and a refusal found before it stands.
        let other = Unusable::Reducer {
            found: "a".into(),
            expected: "b".into(),
        };
        let none = only_fitting((None::<Start<u8>>, Some(other.clone())), |_| {
            panic!("asked of no state")
        });
        assert!(
            matches!(&none, (None, Some(why)) if *why == other),
            "{none:?}"
        );
    }
}
