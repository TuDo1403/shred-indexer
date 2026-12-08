//! Choosing the state a run starts from: the indexer's own snapshot, or the newest state the event log can
//! reach (`rise-history`: an anchor, the log replayed to its end).
//!
//! Either is exact. The state taken is the one at the newer block; the own snapshot on a tie, since it
//! costs no replay. An own snapshot the log cannot reproduce (the log does not reach it, or has a gap
//! before it) is registered as an anchor, so that history has a starting value there.

use std::{fmt, path::Path, time::Instant};

use alloy::primitives::B256;
use eyre::bail;
use rise_history::{History, HistoryError, StateAt, StateRange};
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

impl fmt::Display for StartFrom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Own => "the indexer's own snapshot",
            Self::History => "the log's state",
            Self::Import => "the state imported from the chain",
        })
    }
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

/// A whole state this run cannot use. It is not damage: the files are whole and a person has nothing to look at; what
/// the run needs is the state of this build under this config, which an import makes. [`locate`] knows it: another
/// reducer's state when it reads the own snapshot or an anchor of the log, and one the app's check refuses when it
/// reads the own snapshot or chooses the log's state; and an own snapshot inside a state range whose anchor is not both
/// this reducer's and this config's, which is not the log's state. A run that has no `--import` refuses to start naming
/// it (the error holds it for `downcast_ref`), and `serve` imports again instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// Another reducer wrote it: a build with another state's meaning cannot read it.
    Reducer {
        /// Whether it is the indexer's own snapshot; otherwise it is the log's.
        own: bool,
        /// The reducer that wrote the state.
        found: String,
        /// This build's.
        expected: String,
    },
    /// It was imported under another config than the one this run has. Or, for an own snapshot inside a state range of
    /// the log, the anchor that starts that range was imported under another config or written by another reducer (at
    /// the snapshot's own block, say): the snapshot is refused for the range it lies in, though it may be this
    /// config's, and `why` says which anchor and why. `serve` keeps such a file as `config-changed-<block>` as it
    /// keeps any file refused by the config check: the name labels the check that refused it, not a change of config.
    Config {
        /// Whether it is the indexer's own snapshot; otherwise it is the state the log gives.
        own: bool,
        /// The block of the state refused.
        block: u64,
        /// What the app's check found different, or why the anchor of the range cannot be used.
        why: String,
    },
}

impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reducer {
                found, expected, ..
            } => write!(f, "snapshot of reducer {found}, this binary is {expected}"),
            Self::Config { why, .. } => f.write_str(why),
        }
    }
}

impl std::error::Error for Unusable {}

impl Unusable {
    /// What `error` says, when it is the refusal of another reducer's snapshot: the indexer's own when `own`.
    fn of(error: &StoreError, own: bool) -> Option<Self> {
        match error {
            StoreError::Reducer { found, expected } => Some(Self::Reducer {
                own,
                found: found.clone(),
                expected: expected.clone(),
            }),
            _ => None,
        }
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

/// The last block the log in `log` gives a state at, which [`locate`] starts from when nothing newer is on disk
/// ([`History::last_state_block`]). `None` for a directory that is no log, or a log with no state range.
pub fn reach<D: Dapp>(
    log: &Path,
    labels: &'static [&'static str],
) -> Result<Option<u64>, HistoryError> {
    Ok(open_history::<D>(log, labels)?.and_then(|history| history.last_state_block()))
}

/// The state on disk to start from, or `None` when there is none: `own` is the indexer's own snapshot,
/// `log` the event log directory. Either may be absent; an own snapshot that does not read is set aside with
/// a warning. A log that cannot give a state (it is damaged), with no own snapshot to start from instead, is
/// an error naming why, not `None`: a start must not go on to import over a log that is only broken. So is an own
/// snapshot that is there and does not read, when nothing else gives a state: the error leads with its path and why.
///
/// With both, history is taken when it reaches a later block than the own snapshot, replaying the log
/// from the own snapshot when that lies in the same state range. An own snapshot taken that no state range
/// holds is registered as an anchor before the run starts, when the log was listed: one that cannot be listed
/// registers nothing. Failing to register it is logged and does not stop the run, since the run's own state is as
/// exact as before and only history lacks a starting value. Nothing replays through a stop.
///
/// `labels` are the contracts labels of the log's segments that carry state for `D`: a segment of another label is not
/// replayed. `remedy` says what a person does when there is no state to start from and the log cannot give one, as the
/// end of the message that says so; it is given the log's last state block (the end of its last range) when the log
/// opened, and is asked only for that message.
///
/// No state is refused for the config it was imported under: that is [`locate`]'s check, which a live start passes.
/// This is for a caller that has made the state itself, or means to take whatever is there.
pub fn find_start<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &'static [&'static str],
    remedy: impl Fn(Option<u64>) -> String,
) -> eyre::Result<Option<Start<D::State>>> {
    locate::<D>(own, log, labels, remedy, |_| Ok(())).map(|located| located.found)
}

/// What [`locate`] found.
#[derive(Debug)]
pub struct Located<S> {
    /// The state to start from.
    pub found: Option<Start<S>>,
    /// Why there is none beyond nothing being there: a state that was refused.
    pub refused: Option<Unusable>,
    /// The last block the log gives a state at ([`History::last_state_block`]) when it was read, which a refusal names
    /// as the block to import after, so that nothing lists the log again for it.
    pub reach: Option<u64>,
}

/// `why` as the refusal of a state by the app's check, said once where it is made.
fn refused_by_config(own: bool, block: u64, why: String) -> Unusable {
    let refused = Unusable::Config { own, block, why };
    warn!(own, block, %refused, "a state cannot be started from under this run's config and log");
    refused
}

/// What reading the indexer's own snapshot found.
enum Own<S> {
    /// It reads and `fits` accepts it.
    Held(Header, S),
    /// Nothing is at the path: a first start, not a refusal.
    Absent,
    /// Another reducer wrote it, or `fits` refuses it.
    Refused(Unusable),
    /// It is there and cannot be read (another schema, a checksum, a cut file, a permission): what the start says.
    Unreadable(String),
}

/// The indexer's own snapshot at `path`. One that does not read is set aside with a warning, which `Own` says why:
/// whole but of another reducer or config, it is a refusal, and otherwise it is damage the start names.
fn read_own<D: Dapp>(
    path: &Path,
    fits: &impl Fn(&D::State) -> Result<(), String>,
) -> Own<D::State> {
    match rise_store::read::<D::State>(path, &D::reducer_version()) {
        Ok((header, state)) => match fits(&state) {
            Ok(()) => Own::Held(header, state),
            Err(why) => Own::Refused(refused_by_config(true, header.block, why)),
        },
        Err(StoreError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Own::Absent,
        Err(error) => {
            warn!(path = %path.display(), %error, "the indexer's own snapshot cannot be read");
            Unusable::of(&error, true).map_or_else(
                || {
                    Own::Unreadable(format!(
                        "the indexer's own snapshot {} cannot be read ({error})",
                        path.display()
                    ))
                },
                Own::Refused,
            )
        }
    }
}

/// Checks the own snapshot `snapshot` when it is inside a state range, offers it to `history` when it is below the
/// log's end (where `latest()` replays from it), and gives `Err` with the refusal when it is not the log's. History
/// takes the caller's word that an offered state is the one the log gives, and replays the log from it; so the anchor
/// of the range that holds it, which the log was recorded from, must be this config's too: one read of that anchor's
/// state and one `fits`. Another reducer's anchor is no state of this build's, and an anchor that `fits` refuses is
/// another config's: a snapshot imported under this one, below the log's end, would be replayed over blocks the log
/// recorded under the old list. An anchor that cannot be read says nothing: the snapshot is neither offered nor
/// refused, and competes by its block alone, as one outside every range does.
fn offer_to_history<D: Dapp>(
    history: &History<D>,
    ranges: &[StateRange],
    reach: u64,
    (header, state): &(Header, D::State),
    fits: &impl Fn(&D::State) -> Result<(), String>,
) -> Result<(), Unusable> {
    let Some(range) = ranges
        .iter()
        .find(|r| r.anchor <= header.block && header.block <= r.last)
    else {
        return Ok(());
    };
    let reason = match history.state_at_in(*range, range.anchor, None) {
        Ok(at) => match fits(&at.state) {
            Ok(()) => {
                // Offered only below the log's end: at it the snapshot wins by its block and nothing reads the cache.
                if header.block < reach {
                    history.offer(header, state);
                }
                return Ok(());
            }
            Err(why) => why,
        },
        Err(error) if error.other_reducer().is_some() => error.to_string(),
        Err(error) => {
            warn!(anchor = range.anchor, %error, "the anchor of the range holding the own snapshot cannot be read");
            return Ok(());
        }
    };
    let why = format!(
        "its block {} lies in the range of the log that starts at the anchor at block {}, which cannot be used \
         ({reason}); the log reaches block {reach}, and its blocks up to there were recorded under that anchor, so \
         they are not replayed over this state",
        header.block, range.anchor
    );
    Err(refused_by_config(true, header.block, why))
}

/// [`find_start`] with the app's check, and when there is no state to start from, whether a state was refused: that
/// is no damage, and a person has nothing to look at. `fits` is the app's check of a state against the config this
/// process runs under, and says what differs. It is for a live start: a history or an audit that spans a config change
/// does not ask it.
///
/// The two refusals differ in where they are made. Another reducer's state is set aside when it is read: the own
/// snapshot, and the log's state when history cannot read an anchor. What `fits` refuses is the own snapshot when it is
/// read, and the state history gives when it is chosen. A snapshot set aside is not held: history is not offered it, it
/// is not registered as an anchor, and the choice is made without it. So a log that cannot give a state still fails the
/// start (naming the snapshot set aside and the log), and a history that fits is taken though the snapshot was newer.
///
/// An own snapshot inside a state range is the log's state only when the anchor of that range is this config's
/// (`offer_to_history`): history is offered it then, and it is refused naming its block, the log's reach and the anchor
/// when not, as an import behind the log is. Another reducer's log state leaves an older own snapshot that fits,
/// outside every range, to be taken. A history state that `fits` refuses is no state and the refusal, and such a
/// snapshot is not taken in its place: a run from it re-applies blocks the log already holds, recorded under the config
/// the state is refused for, and the writer keeps the log's copy of them. So the start refuses rather than guess, and
/// `serve` imports at the tip. Of several refusals the first is kept.
pub fn locate<D: Dapp>(
    own: Option<&Path>,
    log: Option<&Path>,
    labels: &'static [&'static str],
    remedy: impl Fn(Option<u64>) -> String,
    fits: impl Fn(&D::State) -> Result<(), String>,
) -> eyre::Result<Located<D::State>> {
    let began = Instant::now();
    // What refused a state (another reducer wrote it, or the config check), apart from what is damaged.
    let mut other = None;
    let (mut held, mut unreadable) = (None, None);
    match own.map(|path| read_own::<D>(path, &fits)) {
        Some(Own::Held(header, state)) => held = Some((header, state)),
        Some(Own::Refused(refused)) => other = Some(refused),
        Some(Own::Unreadable(why)) => unreadable = Some(why),
        Some(Own::Absent) | None => {}
    }
    let mut failed = None;
    // A history that cannot give a state: another reducer's anchor is a refusal (the first is kept), anything else is
    // damage. `HistoryError::other_reducer` is the one rule that tells them apart.
    let mut cannot_give = |error: &HistoryError| match error
        .other_reducer()
        .and_then(|error| Unusable::of(error, false))
    {
        Some(found) => other = other.take().or(Some(found)),
        None => failed = Some(error.to_string()),
    };
    // Whether the log was listed: one that was not can say no range, which is not the same as holding none.
    let mut listed = true;
    let history = log.and_then(|dir| {
        open_history::<D>(dir, labels).unwrap_or_else(|error| {
            warn!(dir = %dir.display(), %error, "the event log cannot be read for a start");
            cannot_give(&error);
            listed = false;
            None
        })
    });
    let ranges = history
        .as_ref()
        .map(History::<D>::state_ranges)
        .unwrap_or_default();
    let reach = history.as_ref().and_then(History::<D>::last_state_block);
    let in_a_range = |block: u64| ranges.iter().any(|r| r.anchor <= block && block <= r.last);
    // An own snapshot inside a range, the log's last block included, counts only if the range's anchor fits: a snapshot
    // that does not is not the log's, and the choice is made without it.
    let mut own_refused = None;
    if let (Some(history), Some(snapshot), Some(reach)) = (&history, &held, reach)
        && let Err(refused) = offer_to_history(history, &ranges, reach, snapshot, &fits)
    {
        own_refused = Some(refused);
        held = None;
    }
    // The own snapshot wins a tie and anything newer than the log's state, which ends the last range: its block says
    // so, and the log is not asked for a state (a replay of its tail).
    let own_ahead = held
        .as_ref()
        .is_some_and(|(header, _)| reach.is_none_or(|last| header.block >= last));
    let reached =
        history
            .as_ref()
            .filter(|_| !own_ahead)
            .and_then(|history| match history.latest() {
                Ok(at) => Some(at),
                Err(HistoryError::NoState { .. }) => None,
                Err(error) => {
                    warn!(%error, "the event log cannot give a state to start from");
                    cannot_give(&error);
                    None
                }
            });

    other = own_refused.or(other);
    // With no state from history (it was not asked, or gave none) the own snapshot is the one there is.
    let own_wins = held
        .as_ref()
        .is_some_and(|(header, _)| reached.as_ref().is_none_or(|at| header.block >= at.block));
    let start = if own_wins && let Some((header, state)) = held {
        // Registered only when the log was listed and no range holds the block: a log that could not be listed may
        // hold a range that does, and an anchor made inside one cuts it. The run goes on from the snapshot with no
        // state range for the blocks it writes: a later start registers its own snapshot at its own block (the same one
        // if it comes before the snapshot is rewritten), so the gap stays until the state is anchored at this block.
        if let (Some(log), Some(path)) = (log, own)
            && listed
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
        if let Err(why) = fits(&at.state) {
            let refused = refused_by_config(false, at.block, why);
            return without_a_state(other.or(Some(refused)), unreadable, failed, reach, &remedy);
        }
        from_history::<D>(at)
    } else {
        return without_a_state(other, unreadable, failed, reach, &remedy);
    };
    info!(
        from = %start.from,
        block = start.header.block,
        replayed = start.replayed,
        millis = began.elapsed().as_millis(),
        "starting state chosen"
    );
    Ok(Located {
        found: Some(start),
        refused: None,
        reach,
    })
}

/// What a start that found no state to start from is. A refusal is for the caller to act on (it is no damage, and a
/// person has nothing to look at); damage, the log that cannot give a state or an own snapshot that does not read, is
/// an error naming it, leading with the snapshot when it is that, whatever refusal the log gives beside it: a start
/// must not go on to import over what is only broken.
fn without_a_state<S>(
    other: Option<Unusable>,
    unreadable: Option<String>,
    failed: Option<String>,
    reach: Option<u64>,
    remedy: &impl Fn(Option<u64>) -> String,
) -> eyre::Result<Located<S>> {
    let log = failed.map(|why| format!(" (the log: {why})"));
    let remedy = remedy(reach);
    match (other, unreadable, log) {
        (other, None, None) => Ok(Located {
            found: None,
            refused: other,
            reach,
        }),
        (None, None, Some(log)) => bail!(nothing_to_start_from(&log, &remedy)),
        (Some(refused), None, Some(log)) => bail!(
            "{} cannot be used ({refused}) and the event log cannot give a state{log}; {remedy}",
            which(&refused)
        ),
        (other, Some(lead), log) => {
            let refused = other.map(|r| format!(" and {} cannot be used ({r})", which(&r)));
            let log = log.map(|log| format!(" and the event log cannot give a state{log}"));
            bail!(
                "{lead}{}{}; {remedy}",
                refused.unwrap_or_default(),
                log.unwrap_or_default()
            )
        }
    }
}

/// The start from the state `at` that history gave. The header's other fields are this build's own: nothing reads them.
fn from_history<D: Dapp>(at: StateAt<D::State>) -> Start<D::State> {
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
}

/// Which state `refused` was.
const fn which(refused: &Unusable) -> &'static str {
    let (Unusable::Reducer { own, .. } | Unusable::Config { own, .. }) = refused;
    if *own {
        "the indexer's own snapshot"
    } else {
        "the state the event log reaches"
    }
}

/// The error of a run that cannot start from the state it refused, in the order a person reads it: which state cannot
/// be used, why (the `Unusable`, which the error holds for `downcast_ref`), and `remedy`, what the dapp says to do.
pub fn refused_to_start_from(refused: Unusable, remedy: &str) -> eyre::Report {
    let state = format!("{} cannot be used", which(&refused));
    eyre::Report::msg(remedy.to_owned())
        .wrap_err(refused)
        .wrap_err(state)
}

/// Why a run cannot start: `why` is what the log said, when it said anything, and `remedy` what a person does (see
/// [`find_start`]).
pub fn nothing_to_start_from(why: &str, remedy: &str) -> String {
    format!(
        "nothing to start from: no snapshot of the indexer's own and no state the event log can \
         reach{why}; {remedy}"
    )
}
