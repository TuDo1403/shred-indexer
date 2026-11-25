//! The pending-thread half: which markets were settled, and where each one's last interval ended.

use alloy::{
    primitives::{Address, Log},
    sol_types::SolEvent,
};
use rise_plugin::{Dapp, Keys, Plugin, Route, TxView};
use risex_abi::RisexEvents::{SetMarketLock, SettleFundingRate, SnapshotPremiumIndex};
use risex_state::{state::State, touched::Touched};

use crate::consume::FundingWorker;

/// What `extract` produces: where the last settled interval of a market ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FundingRecord {
    /// The contract to call. Every record carries it because the worker holds no state to read it from and a
    /// replay has no configuration to take it from; the state it is read from names it once for the whole run.
    pub funding: Address,
    /// The market.
    pub market: u16,
    /// The end of its last settled interval, seconds: `Funding::last_updated_at`. 0 when nothing is due: the market
    /// has no cursor yet, or it is locked (delisted), and the contract refuses to settle a locked market.
    pub last_updated_at: u32,
}

/// The funding keeper's plugin. It reads the state only at `extract` and `full`.
#[derive(Debug, Default)]
pub struct Funding {
    /// The funding contract and the perps manager, as the state last named them: the first `full` of a run,
    /// before any transaction.
    funding: Address,
    perps_manager: Address,
    /// The markets whose cursor an event may have moved, noted since the last extract, repeats included.
    noted: Vec<u16>,
}

impl Funding {
    /// A plugin that knows no contract until the state names it.
    pub const fn new() -> Self {
        Self {
            funding: Address::ZERO,
            perps_manager: Address::ZERO,
            noted: Vec::new(),
        }
    }
}

/// A market's record; `None` for a market the state does not hold.
fn record(s: &State, market: u16) -> Option<FundingRecord> {
    let held = s.market(market)?;
    let locked = s
        .oracle()
        .market(market)
        .is_some_and(|oracle| oracle.delisted);
    Some(FundingRecord {
        funding: s.contracts().funding,
        market,
        last_updated_at: if locked {
            0
        } else {
            held.funding.last_updated_at
        },
    })
}

impl Funding {
    /// The market whose `Funding::last_updated_at` the log may have moved, as the reducer moves it: a settlement
    /// sets it to the interval's end, a market's first premium snapshot sets it from unset, and unlocking a market
    /// restarts it at the block's time. The market is the log's first indexed topic, a `uint16` in a word.
    /// `touched` is what the transaction touched: a snapshot comes every few seconds for each market and moves the
    /// cursor only the once, which is the only time the reducer touches the market on that path.
    fn moved(&self, log: &Log, touched: &Touched) -> Option<u16> {
        let [signature, market] = log.topics() else {
            return None;
        };
        let market = u16::from_be_bytes([market[30], market[31]]);
        let writes = if log.address == self.funding {
            *signature == SettleFundingRate::SIGNATURE_HASH
                || (*signature == SnapshotPremiumIndex::SIGNATURE_HASH
                    && touched.markets.contains(&market))
        } else {
            log.address == self.perps_manager && *signature == SetMarketLock::SIGNATURE_HASH
        };
        writes.then_some(market)
    }
}

impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for Funding {
    type Record = FundingRecord;
    type Worker = FundingWorker;
    const NAME: &'static str = "funding";
    // The worker is told the time of each block, which is when an interval can have passed.
    const WANTS_TIME: bool = true;

    fn note(&mut self, tx: &TxView<'_, D>) {
        for log in &tx.logs.logs {
            if let Some(market) = self.moved(log, tx.touched) {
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
        // The full set says everything: what was noted before it is not said again.
        self.noted.clear();
        let contracts = s.contracts();
        (self.funding, self.perps_manager) = (contracts.funding, contracts.perps_manager);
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
