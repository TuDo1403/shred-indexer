//! What `serve` does at a start, as a decision with no side effects, and the budget of re-imports it keeps in
//! the data directory.
//!
//! The start table (the log's stops are those `rise_history::Coverage` holds; a stop at block B means the sealed
//! state could not be carried through B, and a run that replays into it stops again):
//!
//! | state found at | data directory | stops above that state | what begins |
//! |---|---|---|---|
//! | none | empty | | [`Begin::Import`] |
//! | none | anything in it | | [`Begin::Refuse`]: never import over what is there |
//! | some | | none | [`Begin::Resume`] |
//! | some | | some, re-import off or the budget spent | [`Begin::Park`] |
//! | some | | some, re-import on and the budget has room | [`Begin::ReimportAfter`] |
//! | none, refused (no damage): another reducer's or config's | anything in it | | [`Begin::Reimport`], any policy |
//!
//! The last row is no table row of [`begin`]: `serve` makes it from what finding the state failed on or what the
//! app's check refused (a state of another reducer's or another config's is not damage, and nothing about it needs a
//! person), and it costs no budget and needs no policy, since an import of this build's reducer under this config
//! cannot meet it again.
//!
//! Damage is not a row: a damaged log with no own snapshot that reads and fits to start from instead, or an own
//! snapshot that is there and cannot be read when nothing else gives a state, finding the state fails (also beside a
//! refusal), and the failure is the start's: `serve` parks with it and imports nothing. An own snapshot that cannot
//! be read beside a log whose state fits is set aside with a warning, and the start goes on from the log's.

use std::{
    io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use eyre::WrapErr;
use rise_history::Stop;
use serde::{Deserialize, Serialize};

use crate::start::Unusable;

/// Seconds in the window the budget counts over.
const DAY: u64 = 86_400;

/// What `serve` begins with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Begin {
    /// Run from the state that was found.
    Resume,
    /// Nothing is there: import the chain's state, then run from it.
    Import,
    /// The state found would replay into `stop`: do not run. The process stays up and says why.
    Park {
        /// The first recorded stop above the state.
        stop: Stop,
    },
    /// The state found would replay into `stop`, and the setting and the budget allow importing the chain's
    /// state again: keep the stopped state aside, import, run from the import.
    ReimportAfter {
        /// The first recorded stop above the state.
        stop: Stop,
    },
    /// The state on disk was written by another reducer or imported under another config, and nothing else gives a
    /// state to start from: keep the snapshot aside, import the chain's state, run from the import.
    Reimport {
        /// Why the state is no use to this run.
        why: Unusable,
    },
    /// The directory holds something and no state to start from (a log without an anchor, say): importing
    /// would put a state beside a history it does not belong to. A person looks.
    Refuse,
}

/// What a stop on a cause does, as settings.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Import again instead of parking.
    pub reimport: bool,
    /// The most imports in any 24 hours.
    pub per_day: u32,
}

/// The imports a service has made after a stop, as the seconds since the epoch they began at. Kept in
/// `recovery.json` in the data directory, so that a process that is started again after one that spent the
/// budget finds it spent: a stop that comes back cannot loop through restarts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    reimports: Vec<u64>,
}

fn secs(at: SystemTime) -> u64 {
    // A clock before 1970 reads as the epoch: everything counts as recent, which spends the budget sooner.
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

impl Budget {
    /// A budget that holds these imports.
    pub const fn of(reimports: Vec<u64>) -> Self {
        Self { reimports }
    }

    /// Imports held.
    pub const fn len(&self) -> usize {
        self.reimports.len()
    }

    /// Whether none is held.
    pub const fn is_empty(&self) -> bool {
        self.reimports.is_empty()
    }

    /// Reads `path`. No file is an empty budget; one that does not parse is an error, because the budget it
    /// held cannot be guessed and a guess of "empty" is the loop it exists to prevent.
    pub fn load(path: &Path) -> eyre::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .wrap_err_with(|| format!("{} does not parse", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).wrap_err_with(|| format!("reading {}", path.display())),
        }
    }

    /// Whether another import fits: fewer than `per_day` began in the 24 hours before `now`.
    pub(crate) fn has_room(&self, per_day: u32, now: SystemTime) -> bool {
        let now = secs(now);
        let recent = self.reimports.iter().filter(|&&at| at + DAY > now).count();
        recent < per_day as usize
    }

    /// Counts an import that begins at `now`, forgetting those more than a day older, and writes the file
    /// whole or not at all. Called before the import starts: one that dies half way is spent.
    pub fn record(&mut self, path: &Path, now: SystemTime) -> eyre::Result<()> {
        let now = secs(now);
        self.reimports.retain(|&at| at + DAY > now);
        self.reimports.push(now);
        let json = serde_json::to_vec_pretty(self)?;
        rise_store::write_atomic(path, &json)
            .wrap_err_with(|| format!("writing {}", path.display()))
    }
}

/// The start decision: see the table above. `found` is the block of the state on disk, `empty` whether the
/// data directory is truly empty, `stops` what the log's history recorded.
pub fn begin(
    found: Option<u64>,
    empty: bool,
    stops: &[Stop],
    policy: Policy,
    budget: &Budget,
    now: SystemTime,
) -> Begin {
    let Some(block) = found else {
        return if empty { Begin::Import } else { Begin::Refuse };
    };
    // A replay from `block` reaches the first stop above it; a stop at or below it is behind the state.
    let Some(stop) = stops
        .iter()
        .filter(|stop| stop.block > block)
        .min_by_key(|stop| stop.block)
    else {
        return Begin::Resume;
    };
    let stop = stop.clone();
    if policy.reimport && budget.has_room(policy.per_day, now) {
        Begin::ReimportAfter { stop }
    } else {
        Begin::Park { stop }
    }
}
