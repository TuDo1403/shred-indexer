//! Cases 13 to 17 and 19: a plugin's `extract`, again and again over one state, with what it is told before it.

use std::hint::black_box;

use alloy::{
    primitives::{Address, B256, Bytes, I256, Log, LogData, U256},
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
use risex_rulewatch::RuleWatch;
use risex_stale::{Stale, StaleRecord};
use risex_state::{
    book::Book,
    ids::{RestingOrderId, Side},
    spot::{Spot, SpotMarket},
    state::State,
    touched::Touched,
};
use risex_testkit::one_market::{STEP_PRICE, STEP_SIZE};

use super::start_state;

/// Rounds in one pass of an extract case.
const ROUNDS: usize = 1_000;

/// A plugin in steady state over the start state. A round tells it one transaction (`tx`, when `NOTE`) and the
/// block's time (when `TIME`), then extracts, which is what a flush does. `setup` runs one round, which grows
/// the plugin's and the output's buffers: what the gate counts is steady state, where a flush that has nothing
/// to say allocates nothing. The two switches are constants so that a case compiles to the calls it makes and
/// no others (a branch on a field would change what the compiler inlines, and so the counts).
#[derive(Debug)]
pub struct Extract<P: Plugin<Risex>, const NOTE: bool, const TIME: bool> {
    state: State,
    plugin: P,
    /// The one transaction noted each round, with the touched set it comes with; empty when not `NOTE`.
    tx: (TxLogs, Touched),
    records: Vec<P::Record>,
}

/// Case 13: the funding plugin noting a snapshot and a settlement of every market.
pub type FundingExtract = Extract<Funding, true, false>;
/// Case 14: the staleness plugin noting a `ValueUpdate` of every feed a market reads.
pub type StaleExtract = Extract<Stale, true, false>;
/// Case 15: the drift plugin at a block's time, extracting every market's prices.
pub type DriftExtract = Extract<Drift, false, true>;
/// Case 16: the delist plugin noting a transaction with no delisting in it: the manager's logs of other events and
/// a lock from another contract, which is nearly every log it is given and which it skips.
pub type DelistExtract = Extract<Delist, true, false>;
/// Case 17: the limits plugin summing the manager's token balances at par, deriving the TVL the global bucket
/// stands on and comparing both with what it last said; nothing moved, so it says nothing.
pub type LimitsExtract = Extract<Limits, false, false>;

/// Case 19: the rule plugin noting a spot fill between two accounts, and asking the cheap protocol rules about both.
pub type RulesExtract = Extract<RuleWatch, true, false>;

impl<P: Plugin<Risex>, const NOTE: bool, const TIME: bool> Extract<P, NOTE, TIME> {
    /// One round: how many records came out.
    pub fn round(&mut self) -> usize {
        if NOTE {
            let view = TxView::<Risex> {
                at: At::default(),
                logs: &self.tx.0,
                touched: &self.tx.1,
                failed: false,
            };
            self.plugin.note(&view);
        }
        if TIME {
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
    pub const fn logs(&self) -> usize {
        self.tx.0.logs.len()
    }

    /// The case after its first round.
    fn warmed(mut self) -> Self {
        self.round();
        self
    }
}

/// A transaction of `logs`, told to the plugin each round.
fn transaction(logs: Vec<Log>) -> (TxLogs, Touched) {
    let tx = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs,
    };
    (tx, Touched::default())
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
            tx: transaction(Vec::new()),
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
            tx: transaction(Vec::new()),
            records,
        }
        .warmed()
    }

    /// The manager's TVL the case sums every round, WAD.
    pub fn tvl(&self) -> Option<U256> {
        self.state.manager_tvl()
    }
}

impl RulesExtract {
    /// The maker and the taker of the fill noted.
    pub const USERS: [u32; 2] = [1, 2];

    /// The start state's plugin, started as a run starts it. The fixture has no spot, without which the one rule asked
    /// today answers at once, so the state is given two spot markets, as mainnet has: in each the maker has an order
    /// partly filled and not settled, and one behind it.
    pub fn new() -> Self {
        let mut state = start_state();
        let quote = Address::repeat_byte(1);
        let bases = [Address::repeat_byte(2), Address::repeat_byte(3)];
        let mut spot = Spot::new([(quote, 6), (bases[0], 18), (bases[1], 18)]);
        for (id, base) in (1..).zip(bases) {
            let mut book = Book::new(STEP_SIZE, STEP_PRICE, 0);
            for (slot, tick) in [(0, 1000), (1, 1010)] {
                let order = RestingOrderId::new(Side::Sell, Self::USERS[0], slot);
                book.rest(order, 1000, 0, tick, 0, false)
                    .expect("the order rests on an empty level");
            }
            book.take(1000, 300, 0).expect("the level holds the size");
            spot.set_market(id, SpotMarket { base, quote }, book);
        }
        for user in Self::USERS {
            for token in [quote, bases[0], bases[1]] {
                spot.set_balance(token, user, I256::from_raw(U256::from(10u128.pow(24))));
            }
        }
        state.set_spot(Some(spot));

        let mut rules = RuleWatch::from_options(None).expect("no option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut rules, &state, &Keys::all(), &mut records);
        let (logs, mut touched) = transaction(Vec::new());
        touched.spot.extend(Self::USERS);
        Self {
            state,
            plugin: rules,
            tx: (logs, touched),
            records,
        }
        .warmed()
    }

    /// The state every round asks about.
    pub const fn state(&self) -> &State {
        &self.state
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
    LimitsExtract,
    RulesExtract
);
