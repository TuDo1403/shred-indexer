//! The pending-thread half: which markets were settled, and where each one's last interval ended.

use alloy::{
    primitives::{Address, Log},
    sol_types::SolEvent,
};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_abi::RisexEvents::SettleFundingRate;
use risex_state::state::State;

use crate::consume::FundingWorker;

/// What `extract` produces: where the last settled interval of a market ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FundingRecord {
    /// The contract to call. Every record carries it because the worker holds no state to read it from and a
    /// replay has no configuration to take it from; the state it is read from names it once for the whole run.
    pub funding: Address,
    /// The market.
    pub market: u16,
    /// The end of its last settled interval, seconds: `Funding::last_updated_at`.
    pub last_updated_at: u32,
}

/// The funding keeper's plugin. It reads the state only at `extract` and `full`.
#[derive(Debug, Default)]
pub struct Funding {
    /// The funding contract, as the state last named it: the first `full` of a run, before any transaction.
    funding: Address,
    /// The markets whose `SettleFundingRate` was noted since the last extract, repeats included.
    noted: Vec<u16>,
}

impl Funding {
    /// A plugin that knows no contract until the state names it.
    pub const fn new() -> Self {
        Self {
            funding: Address::ZERO,
            noted: Vec::new(),
        }
    }
}

/// The market a log settled, if it is a `SettleFundingRate`: its first indexed topic, a `uint16` in a word.
fn settled(log: &Log) -> Option<u16> {
    let [signature, market] = log.topics() else {
        return None;
    };
    (*signature == SettleFundingRate::SIGNATURE_HASH)
        .then(|| u16::from_be_bytes([market[30], market[31]]))
}

/// A market's record; `None` while its cursor is unset (0): no interval is known to have ended.
fn record(s: &State, market: u16) -> Option<FundingRecord> {
    let last_updated_at = s.market(market)?.funding.last_updated_at;
    (last_updated_at != 0).then(|| FundingRecord {
        funding: s.contracts().funding,
        market,
        last_updated_at,
    })
}

impl<D: Dapp<State = State>> Plugin<D> for Funding {
    type Record = FundingRecord;
    type Worker = FundingWorker;
    const NAME: &'static str = "funding";
    // The worker is told the time of each block, which is when an interval can have passed.
    const WANTS_TIME: bool = true;

    fn note(&mut self, tx: &TxView<'_, D>) {
        for log in &tx.logs.logs {
            if log.address == self.funding
                && let Some(market) = settled(log)
            {
                self.noted.push(market);
            }
        }
    }

    fn extract(&mut self, s: &State, out: &mut Vec<FundingRecord>) {
        self.noted.sort_unstable();
        self.noted.dedup();
        out.extend(self.noted.drain(..).filter_map(|market| record(s, market)));
    }

    fn full(&mut self, s: &State, _keys: &Keys, out: &mut Vec<FundingRecord>) {
        self.funding = s.contracts().funding;
        out.extend(s.markets().filter_map(|(market, _)| record(s, market)));
    }

    // A single worker takes every record, so the host's routing has nothing to choose.
    fn route(_: &FundingRecord) -> Route {
        Route::All
    }

    fn worker(&self) -> FundingWorker {
        FundingWorker::default()
    }
}
