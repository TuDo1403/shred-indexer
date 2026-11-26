//! Cases 13 to 17: a plugin's `extract`, again and again over one state, with what it is told before it.

use std::hint::black_box;

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData, U256},
    sol_types::SolEvent,
};
use rise_plugin::{At, Keys, Plugin, TxView};
use rise_source::TxLogs;
use risex_abi::{
    RisexEvents::{SetMarketLock, SettleFundingRate, SnapshotPremiumIndex},
    ValueUpdate,
};
use risex_dapp::Risex;
use risex_delist::Delist;
use risex_drift::Drift;
use risex_funding::Funding;
use risex_limits::Limits;
use risex_stale::{Stale, StaleRecord};
use risex_state::{state::State, touched::Touched};

use super::start_state;

/// Rounds in one pass of an extract case.
const ROUNDS: usize = 1_000;

/// A plugin in steady state over the start state. A round tells it one transaction (`tx`, when the case has one)
/// and the block's time (`timed`), then extracts, which is what a flush does. `setup` runs one round, which grows
/// the plugin's and the output's buffers: what the gate counts is steady state, where a flush that has nothing
/// to say allocates nothing.
#[derive(Debug)]
pub struct Extract<P: Plugin<Risex>> {
    state: State,
    plugin: P,
    /// The one transaction noted each round, with the touched set it comes with.
    tx: Option<(TxLogs, Touched)>,
    /// Whether each round moves the plugin's clock to the state's.
    timed: bool,
    records: Vec<P::Record>,
}

/// Case 13: the funding plugin noting a snapshot and a settlement of every market.
pub type FundingExtract = Extract<Funding>;
/// Case 14: the staleness plugin noting a `ValueUpdate` of every feed a market reads.
pub type StaleExtract = Extract<Stale>;
/// Case 15: the drift plugin at a block's time, extracting every market's prices.
pub type DriftExtract = Extract<Drift>;
/// Case 16: the delist plugin noting a transaction with no delisting in it: the manager's logs of other events and
/// a lock from another contract, which is nearly every log it is given and which it skips.
pub type DelistExtract = Extract<Delist>;
/// Case 17: the limits plugin summing the manager's token balances at par, deriving the TVL the global bucket
/// stands on and comparing both with what it last said; nothing moved, so it says nothing.
pub type LimitsExtract = Extract<Limits>;

impl<P: Plugin<Risex>> Extract<P> {
    /// One round: how many records came out.
    pub fn round(&mut self) -> usize {
        if let Some((tx, touched)) = &self.tx {
            let view = TxView::<Risex> {
                at: At::default(),
                logs: tx,
                touched,
                failed: false,
            };
            self.plugin.note(&view);
        }
        if self.timed {
            self.plugin.time(1, self.state.now());
        }
        self.records.clear();
        self.plugin.extract(&self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..ROUNDS {
            self.round();
        }
    }

    /// How many logs the transaction holds.
    pub fn logs(&self) -> usize {
        self.tx.as_ref().map_or(0, |(tx, _)| tx.logs.len())
    }

    /// The case after its first round.
    fn warmed(mut self) -> Self {
        self.round();
        self
    }
}

/// A transaction of `logs`, told to the plugin each round.
fn transaction(logs: Vec<Log>) -> Option<(TxLogs, Touched)> {
    let tx = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs,
    };
    Some((tx, Touched::default()))
}

/// A log of `signature` at `address` whose one topic after it is the market id.
fn market_log(address: Address, signature: B256, market: u16) -> Log {
    let mut word = [0u8; 32];
    word[30..].copy_from_slice(&market.to_be_bytes());
    Log {
        address,
        data: LogData::new_unchecked(vec![signature, B256::from(word)], Bytes::new()),
    }
}

impl FundingExtract {
    /// The start state's plugin, started as a run starts it, with a snapshot and a settlement of each market to
    /// note: the snapshot touches nothing (the common case: one every few seconds for each), the settlement is
    /// noted.
    pub fn new() -> Self {
        let state = start_state();
        let mut funding = Funding::default();
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut funding, &state, &Keys::all(), &mut records);
        let contract = state.contracts().funding;
        let logs = state
            .markets()
            .flat_map(|(market, _)| {
                [
                    market_log(contract, SnapshotPremiumIndex::SIGNATURE_HASH, market),
                    market_log(contract, SettleFundingRate::SIGNATURE_HASH, market),
                ]
            })
            .collect();
        Self {
            state,
            plugin: funding,
            tx: transaction(logs),
            timed: false,
            records,
        }
        .warmed()
    }
}

impl StaleExtract {
    /// The start state's plugin, started as a run starts it, with an update of each feed to note.
    pub fn new() -> Self {
        let state = start_state();
        let mut stale = Stale::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut stale, &state, &Keys::all(), &mut records);
        let logs = records
            .iter()
            .filter_map(|record| match record {
                StaleRecord::Feed { id, .. } => Some(Log {
                    address: state.contracts().stork,
                    data: LogData::new_unchecked(
                        vec![ValueUpdate::SIGNATURE_HASH, *id],
                        Bytes::new(),
                    ),
                }),
                StaleRecord::Now(_) | StaleRecord::Unwatched(_) => None,
            })
            .collect();
        Self {
            state,
            plugin: stale,
            tx: transaction(logs),
            timed: false,
            records,
        }
        .warmed()
    }
}

impl DriftExtract {
    /// The start state's plugin, with the buffers grown by one round.
    pub fn new() -> Self {
        Self {
            state: start_state(),
            plugin: Drift::from_options(None).expect("the default options are valid"),
            tx: None,
            timed: true,
            records: Vec::new(),
        }
        .warmed()
    }
}

impl DelistExtract {
    /// The start state's plugin, started as a run starts it.
    pub fn new() -> Self {
        let state = start_state();
        let mut delist = Delist::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut delist, &state, &Keys::all(), &mut records);
        let contracts = state.contracts();
        let logs = state
            .markets()
            .flat_map(|(market, _)| {
                [
                    market_log(
                        contracts.perps_manager,
                        SettleFundingRate::SIGNATURE_HASH,
                        market,
                    ),
                    market_log(contracts.funding, SetMarketLock::SIGNATURE_HASH, market),
                ]
            })
            .collect();
        Self {
            state,
            plugin: delist,
            tx: transaction(logs),
            timed: false,
            records,
        }
        .warmed()
    }
}

impl LimitsExtract {
    /// The start state's plugin, started as a run starts it.
    pub fn new() -> Self {
        let state = start_state();
        let mut limits = Limits::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut limits, &state, &Keys::all(), &mut records);
        Self {
            state,
            plugin: limits,
            tx: None,
            timed: false,
            records,
        }
        .warmed()
    }

    /// The manager's TVL the case sums every round, WAD.
    pub fn tvl(&self) -> Option<U256> {
        self.state.manager_tvl()
    }
}

macro_rules! default_is_new {
    ($($case:ty),*) => {$(
        impl Default for $case {
            fn default() -> Self {
                Self::new()
            }
        }
    )*};
}
default_is_new!(
    FundingExtract,
    StaleExtract,
    DriftExtract,
    DelistExtract,
    LimitsExtract
);
