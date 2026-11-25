use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::SolEvent,
};
use rise_plugin::{Keys, Plugin, TxView};
use rise_source::TxLogs;
use risex_abi::RisexEvents::{SetMarketLock, SettleFundingRate};
use risex_dapp::Risex;
use risex_delist::{Delist, DelistRecord};
use risex_state::{state::State, touched::Touched};
use risex_views::At;
use std::hint::black_box;

use super::{FUNDING_ROUNDS, start_state};

/// Case 16: the delist plugin noting a transaction with no delisting in it and extracting, again and again over one
/// state. The transaction holds, for every market, the manager's logs of other events and a lock from another
/// contract: what the plugin skips, which is nearly every log it is given. `setup` runs one round, as for
/// [`crate::FundingExtract`]; a transaction with no lock and no settlement of the manager allocates nothing.
#[derive(Debug)]
pub struct DelistExtract {
    state: State,
    delist: Delist,
    tx: TxLogs,
    touched: Touched,
    records: Vec<DelistRecord>,
}

impl DelistExtract {
    /// The start state's plugin, started as a run starts it.
    pub fn new() -> Self {
        let state = start_state();
        let mut delist = Delist::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut delist, &state, &Keys::all(), &mut records);
        let contracts = state.contracts();
        let log_of = |address: Address, signature: B256, market: u16| {
            let mut word = [0u8; 32];
            word[30..].copy_from_slice(&market.to_be_bytes());
            Log {
                address,
                data: LogData::new_unchecked(vec![signature, B256::from(word)], Bytes::new()),
            }
        };
        let logs = state
            .markets()
            .flat_map(|(market, _)| {
                [
                    log_of(
                        contracts.perps_manager,
                        SettleFundingRate::SIGNATURE_HASH,
                        market,
                    ),
                    log_of(contracts.funding, SetMarketLock::SIGNATURE_HASH, market),
                ]
            })
            .collect();
        let mut case = Self {
            state,
            delist,
            tx: TxLogs {
                tx_index: 0,
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                first_log_index: 0,
                logs,
            },
            touched: Touched::default(),
            records,
        };
        case.round();
        case
    }

    /// One transaction noted and extracted: how many records came out.
    pub fn round(&mut self) -> usize {
        let view = TxView::<Risex> {
            at: At::default(),
            logs: &self.tx,
            touched: &self.touched,
            failed: false,
        };
        Plugin::<Risex>::note(&mut self.delist, &view);
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.delist, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// How many logs the transaction holds.
    pub const fn logs(&self) -> usize {
        self.tx.logs.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for DelistExtract {
    fn default() -> Self {
        Self::new()
    }
}
