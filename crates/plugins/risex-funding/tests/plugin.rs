//! The pending-thread half over the replay fixture's state: what a settlement notes, and what is extracted.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::SolEvent,
};
use rise_plugin::{At, Keys, Plugin, TxView};
use rise_source::TxLogs;
use risex_abi::RisexEvents::SettleFundingRate;
use risex_dapp::Risex;
use risex_funding::{Funding, FundingRecord};
use risex_state::{state::State, touched::Touched};

fn log(address: Address, topic0: B256, market: u16) -> Log {
    let mut word = [0u8; 32];
    word[30..].copy_from_slice(&market.to_be_bytes());
    Log {
        address,
        data: LogData::new_unchecked(vec![topic0, word.into()], Bytes::new()),
    }
}

const fn tx(logs: Vec<Log>) -> TxLogs {
    TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs,
    }
}

/// Notes one transaction's logs, then extracts.
fn extracted(funding: &mut Funding, state: &State, logs: Vec<Log>) -> Vec<FundingRecord> {
    let logs = tx(logs);
    let view = TxView::<Risex> {
        at: At::default(),
        logs: &logs,
        touched: &Touched::default(),
        failed: false,
    };
    Plugin::<Risex>::note(funding, &view);
    let mut out = Vec::new();
    Plugin::<Risex>::extract(funding, state, &mut out);
    out
}

/// A plugin that has seen the start, as a run has, and two markets of the state with a cursor.
fn started() -> (Funding, State, Address, [u16; 2]) {
    let state = risex_testkit::replay_state();
    let mut funding = Funding::new();
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut funding, &state, &Keys::all(), &mut all);
    assert!(all.len() > 2, "the fixture has markets with a cursor");
    let contract = state.contracts().funding;
    assert!(all.iter().all(|r| r.funding == contract));
    (funding, state, contract, [all[0].market, all[1].market])
}

#[test]
fn a_settlement_of_the_funding_contract_is_extracted_with_the_states_cursor() {
    let (mut funding, state, contract, [a, b]) = started();
    let settle = SettleFundingRate::SIGNATURE_HASH;
    // Two settlements of one market and one of another: each market once.
    let got = extracted(
        &mut funding,
        &state,
        vec![
            log(contract, settle, a),
            log(contract, settle, b),
            log(contract, settle, a),
        ],
    );
    let want = |market: u16| FundingRecord {
        funding: contract,
        market,
        last_updated_at: state.market(market).unwrap().funding.last_updated_at,
    };
    let mut markets = [a, b];
    markets.sort_unstable();
    assert_eq!(got, markets.map(want));
    // Drained: the next extract has nothing noted.
    let mut again = Vec::new();
    Plugin::<Risex>::extract(&mut funding, &state, &mut again);
    assert!(again.is_empty());
}

#[test]
fn only_a_settlement_of_the_funding_contract_is_noted() {
    let (mut funding, state, contract, [a, _]) = started();
    let other = Address::repeat_byte(0x77);
    let settle = SettleFundingRate::SIGNATURE_HASH;
    let got = extracted(
        &mut funding,
        &state,
        // The right event from another contract, and another event from the right one.
        vec![
            log(other, settle, a),
            log(contract, B256::repeat_byte(1), a),
        ],
    );
    assert!(got.is_empty());
}

#[test]
fn the_full_set_is_every_market_with_a_cursor() {
    let (mut funding, state, contract, _) = started();
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut funding, &state, &Keys::all(), &mut all);
    let with_cursor = state
        .markets()
        .filter(|(_, market)| market.funding.last_updated_at != 0)
        .count();
    assert_eq!(all.len(), with_cursor);
    assert!(
        all.iter()
            .all(|r| r.funding == contract && r.last_updated_at != 0)
    );
}
