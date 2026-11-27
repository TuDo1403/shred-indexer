//! [`Set`]: what one refresh opened.

use rise_history::{Coverage, StateRange};
use rise_log::Reader;
use risex_dapp::history::History;
use risex_index::{Table, ranges::merge};

use crate::{
    ApiError,
    source::{Shared, index_error, internal},
};

/// What one refresh opened.
#[derive(Debug)]
pub(crate) struct Set {
    pub(crate) reader: Reader,
    pub(crate) history: History,
    pub(crate) stops: Vec<(u64, String)>,
    pub(crate) log: Vec<(u64, u64)>,
    /// The sealed segments as listed, ascending by first block: may overlap.
    pub(crate) sealed: Vec<(u64, u64)>,
    /// `sealed` with the ranges that touch merged, which a request plans with.
    pub(crate) sealed_ranges: Vec<(u64, u64)>,
    pub(crate) open: Option<(u64, u64)>,
    pub(crate) state: Vec<StateRange>,
    /// The `acct` coverage `pending_entries` was counted under.
    pub(crate) pending_under: Vec<(u64, u64)>,
    pub(crate) pending_entries: u64,
}

impl Set {
    /// Whether the log's sealed segments are no longer the ones this set listed. The writer seals the open
    /// segment by writing the sealed file and then removing the open one, so a set that names the open file
    /// and finds it gone is moved by a listing that has the new sealed segment. The file names say it: no file
    /// is opened.
    pub(crate) fn moved(&self, shared: &Shared) -> bool {
        rise_log::sealed_names(&shared.dir).is_ok_and(|now| now != self.sealed)
    }

    pub(crate) fn load(shared: &Shared, previous: Option<&Self>) -> Result<Self, ApiError> {
        // A listing again opens no sealed file the previous one opened; the history takes a listing of its own.
        let reader = match previous {
            Some(p) => p.reader.refresh(),
            None => Reader::open(&shared.dir),
        }
        .map_err(internal)?;
        let own = reader.refresh().map_err(internal)?;
        let history = risex_dapp::history::open_with(&shared.dir, own).map_err(internal)?;
        let stops = Coverage::load(&shared.dir)
            .map_err(internal)?
            .stops()
            .iter()
            .map(|s| (s.block, s.cause.clone()))
            .collect();
        let (log, sealed) = (reader.coverage(), reader.sealed());
        let open = log.last().and_then(|&(first, end)| {
            let from = sealed
                .iter()
                .map(|s| s.1 + 1)
                .max()
                .map_or(first, |s| s.max(first));
            (from <= end).then_some((from, end))
        });
        let index = shared.index.read().map_err(internal)?;
        let under = index.coverage(Table::Acct).map_err(index_error)?;
        // Counting the pending entries walks a table: once per change of what the index covers.
        let pending_entries = match previous {
            Some(p) if p.pending_under == under => p.pending_entries,
            _ => {
                let mut n = 0;
                index.visit("pend", |_, _| n += 1).map_err(index_error)?;
                n
            }
        };
        Ok(Self {
            state: history.state_ranges(),
            reader,
            history,
            stops,
            log,
            sealed_ranges: merge(sealed.clone()),
            sealed,
            open,
            pending_under: under,
            pending_entries,
        })
    }
}
