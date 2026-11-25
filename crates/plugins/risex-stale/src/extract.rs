//! The pending-thread half: which feeds Stork updated, and the time of each one's last observation.

use std::collections::BTreeSet;

use alloy::{primitives::B256, sol_types::SolEvent};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_abi::ValueUpdate;
use risex_state::{state::State, touched::Touched};

use crate::consume::{StaleWorker, subject};

/// How old a feed may be before it is stale, when no option says: seconds.
pub const DEFAULT_MAX_AGE_S: u64 = 60;

/// What the plugin produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaleRecord {
    /// A feed and the time Stork last observed it: what `extract` produces.
    Feed {
        /// The feed's price id.
        id: B256,
        /// `Feed::stork_timestamp_ns`, Unix nanoseconds. 0 when no observation was ever seen.
        timestamp_ns: u64,
    },
    /// The block time, seconds, that `full` ends with. A worker that was rebuilt has seen no `Time`, and without it
    /// could not say which feeds are stale: it would clear the alerts it held, and raise them again a block later.
    Now(u64),
}

/// The staleness alert's plugin. It keeps only the option and the feeds noted since the last extract.
#[derive(Debug)]
pub struct Stale {
    max_age_s: u64,
    /// The time of the last block `time` was told of, seconds; 0 before the first.
    now: u64,
    /// The feeds a `ValueUpdate` named since the last extract, repeats included.
    noted: Vec<B256>,
    /// The first `full` of the run was made, and its feeds were found to have subjects of their own.
    started: bool,
}

impl Stale {
    /// The plugin for `--plugin stale[:max_age_s=<seconds>]`: `options` is what followed `stale:`, as typed. The
    /// message that refuses them names the option.
    pub fn from_options(options: Option<&str>) -> Result<Self, String> {
        Ok(Self {
            max_age_s: options.map_or(Ok(DEFAULT_MAX_AGE_S), max_age_s)?,
            now: 0,
            noted: Vec::new(),
            started: false,
        })
    }

    /// How old a feed may be before it is stale, seconds.
    pub const fn max_age_s(&self) -> u64 {
        self.max_age_s
    }
}

/// `max_age_s=<seconds>`, the only option.
fn max_age_s(options: &str) -> Result<u64, String> {
    let mut found = None;
    for pair in options.split(',') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err(format!("{pair:?} is not max_age_s=<seconds>"));
        };
        if key != "max_age_s" {
            return Err(format!("unknown option {key:?}: stale takes max_age_s"));
        }
        let seconds = value
            .parse()
            .map_err(|_| format!("max_age_s={value:?} is not a whole number of seconds"))?;
        if found.replace(seconds).is_some() {
            return Err("max_age_s is given twice".to_owned());
        }
    }
    found.ok_or_else(|| "max_age_s is not given".to_owned())
}

/// The record of a feed that a market reads; `None` for any other. A feed no market reads stalls nothing, and Stork
/// may serve feeds the markets do not use. A delisted market reads no feed (its price is the settlement price), so
/// a feed only delisted markets name is not read either: if Stork stopped it, nothing is stalled.
fn record(s: &State, id: B256) -> Option<StaleRecord> {
    let oracle = s.oracle();
    oracle
        .markets_of(&id)
        .any(|market| oracle.market(market).is_some_and(|m| !m.delisted))
        .then_some(())?;
    Some(StaleRecord::Feed {
        id,
        timestamp_ns: oracle.feed(&id)?.stork_timestamp_ns,
    })
}

/// Ends the run at its start when two watched feeds share a subject (see `subject`): they would be one alert. The plugin
/// is built before the state is read and has no way to say no after it, so the refusal is a panic with both ids. Only
/// the first full set of a run is checked: a feed that comes later is not worth ending a run for.
///
/// # Panics
/// When two of the feeds, which are in ascending order of id, have the same subject.
fn refuse_shared_subjects(feeds: &[StaleRecord]) {
    let ids = feeds.iter().filter_map(|record| match record {
        StaleRecord::Feed { id, .. } => Some(id),
        StaleRecord::Now(_) => None,
    });
    // Ascending ids are ascending subjects, so a pair that shares one is adjacent.
    for (a, b) in ids.clone().zip(ids.skip(1)) {
        assert!(
            subject(a) != subject(b),
            "stale: the feeds {a} and {b} share the alert subject {}, the first six bytes of their ids: one alert would stand for both",
            subject(a)
        );
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Stale {
    type Record = StaleRecord;
    type Worker = StaleWorker;
    const NAME: &'static str = "stale";
    // A feed goes stale as time passes, with no event: the worker is told the time of each block.
    const WANTS_TIME: bool = true;

    fn time(&mut self, _block: u64, ts: u64) {
        self.now = ts;
    }

    // The emitter is not checked: `extract` reads the state, which took the event only from Stork, so a log from
    // anywhere else only makes a record that says what the state holds.
    fn note(&mut self, tx: &TxView<'_, D>) {
        for log in &tx.logs.logs {
            if let [signature, id] = log.topics()
                && *signature == ValueUpdate::SIGNATURE_HASH
            {
                self.noted.push(*id);
            }
        }
    }

    fn extract(&mut self, s: &State, out: &mut Vec<StaleRecord>) {
        self.noted.sort_unstable();
        self.noted.dedup();
        out.extend(self.noted.drain(..).filter_map(|id| record(s, id)));
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<StaleRecord>) {
        // The full set says everything: what was noted before it is not said again.
        self.noted.clear();
        let oracle = s.oracle();
        // Ascending by id, each once: the order does not depend on the state's hash seed.
        let ids: BTreeSet<B256> = s
            .markets()
            .filter_map(|(market, _)| oracle.market(market))
            .flat_map(|m| [m.index_feed, m.mark_feed])
            .flatten()
            .collect();
        let feeds: Vec<StaleRecord> = ids.into_iter().filter_map(|id| record(s, id)).collect();
        if !std::mem::replace(&mut self.started, true) {
            refuse_shared_subjects(&feeds);
        }
        out.extend(feeds);
        // The time the worker was last told, or at the start of a run the time the state knows.
        out.push(StaleRecord::Now(if self.now == 0 {
            s.now()
        } else {
            self.now
        }));
    }

    // A single worker takes every record, so the host's routing has nothing to choose.
    fn route(_: &StaleRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> StaleWorker {
        StaleWorker::new(self.max_age_s)
    }
}
