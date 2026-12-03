//! [`Set`]: what one refresh opened.

use rise_history::StateRange;
use rise_log::Reader;
use risex_dapp::history::History;
use risex_index::{
    Table,
    ranges::{merge, subtract},
};

use crate::{
    ApiError,
    source::{Shared, index_error, internal},
};

/// The sealed segments of the log and the `acct` coverage of the index at one moment ([`Set::now`]).
pub(crate) type Now = (Vec<(u64, u64)>, Vec<(u64, u64)>);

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
    /// The state ranges whose anchor this build reads: one written by another reducer has no state to answer from.
    pub(crate) state: Vec<StateRange>,
    /// The `acct` coverage `pending_entries` was counted under.
    pub(crate) pending_under: Vec<(u64, u64)>,
    pub(crate) pending_entries: u64,
}

impl Set {
    /// The log's sealed segments, from the file names alone, and the index's `acct` coverage, as they are now.
    pub(crate) fn now(shared: &Shared) -> Result<Now, ApiError> {
        let sealed = rise_log::sealed_names(&shared.dir).map_err(internal)?;
        let index = shared.index.read().map_err(internal)?;
        Ok((sealed, index.coverage(Table::Acct).map_err(index_error)?))
    }

    /// Whether `now` shows what this set does not list, the two things a request fails on when they move under
    /// it: other sealed segments (the writer seals by writing the sealed file and then removing the open one, so
    /// a set that names the open file finds it gone), or index coverage this set was loaded under and the index
    /// lost (a builder of another version drops its tables, and a request that planned under them fails its
    /// check; `txh` drops with `acct`). A failure neither explains, a damaged file, is not behind. Nor is a drop
    /// under a set loaded with empty `acct` coverage: it has none to lose, so that failure is returned, not retried.
    pub(crate) fn behind(&self, (sealed, indexed): &Now) -> bool {
        self.sealed != *sealed || !subtract(&self.pending_under, indexed).is_empty()
    }

    pub(crate) fn load(shared: &Shared, previous: Option<&Self>) -> Result<Self, ApiError> {
        // A listing again opens no sealed file the previous one opened. The history takes a copy of this listing,
        // and its stops are the ones it loaded, so the set is of one moment: not a second listing, which a segment
        // sealed or a stop recorded since could make differ from the first.
        let reader = match previous {
            Some(p) => p.reader.refresh(),
            None => Reader::open(&shared.dir),
        }
        .map_err(internal)?;
        let history =
            risex_dapp::history::open_with(&shared.dir, reader.clone()).map_err(internal)?;
        let stops = history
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
            // A header read of each anchor, at each refresh: the list is of ranges a request can be answered in.
            state: history
                .state_ranges()
                .into_iter()
                .filter(|range| history.reads_anchor(range.anchor))
                .collect(),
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
