//! The pending-thread half over the replay fixture's state: what a settlement notes, and what is extracted.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::SolEvent,
};
use rise_plugin::{At, Effects, Frame, Keys, Plugin, TxView, Worker};
use rise_source::TxLogs;
use risex_abi::RisexEvents::{SetMarketLock, SettleFundingRate, SnapshotPremiumIndex};
use risex_dapp::Risex;
use risex_funding::{Funding, FundingRecord, FundingWorker, interval_key};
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
    let snapshot = SnapshotPremiumIndex::SIGNATURE_HASH;
    let lock = SetMarketLock::SIGNATURE_HASH;
    let got = extracted(
        &mut funding,
        &state,
        // The right events from another contract, another event from the right one, and a lock from the funding
        // contract (the perps manager's event).
        vec![
            log(other, settle, a),
            log(other, snapshot, a),
            log(other, lock, a),
            log(contract, B256::repeat_byte(1), a),
            log(contract, lock, a),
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

/// The state's market with its cursor set, as the reducer sets it.
fn with_cursor(state: &mut State, market: u16, last_updated_at: u32) {
    let mut changed = state.market(market).unwrap().clone();
    changed.funding.last_updated_at = last_updated_at;
    state.set_market(market, changed);
}

#[test]
fn a_markets_first_premium_snapshot_mid_run_gets_its_intent_once_its_interval_passes() {
    let (mut funding, mut state, contract, [market, _]) = started();
    // A newly listed market has no cursor at the start, so the start's full set has no record of it.
    with_cursor(&mut state, market, 0);
    let mut start = Vec::new();
    Plugin::<Risex>::full(&mut funding, &state, &Keys::all(), &mut start);
    assert!(start.iter().all(|r| r.market != market));
    let mut worker = FundingWorker::default();
    let mut fx = Effects::default();
    for record in start {
        worker.on(Frame::Record(record), &mut fx);
    }

    // Its first snapshot sets the cursor, which only the snapshot says: the record comes with it.
    let first = 1_700_000_000;
    with_cursor(&mut state, market, first);
    let got = extracted(
        &mut funding,
        &state,
        vec![log(contract, SnapshotPremiumIndex::SIGNATURE_HASH, market)],
    );
    assert_eq!(
        got,
        [FundingRecord {
            funding: contract,
            market,
            last_updated_at: first
        }]
    );
    for record in got {
        worker.on(Frame::Record(record), &mut fx);
    }
    // The cursor is off the grid, 800 s after an hour (1,700,000,000 = 472,222 h + 800 s), so the interval ends at
    // the next hour of the grid, 1,700,002,800, as the contract's: not an hour after the cursor. The intent comes a
    // second short of it, and not two.
    let end = 1_700_002_800;
    let raised = |worker: &mut FundingWorker, ts: u64| {
        let mut fx = Effects::default();
        worker.on(Frame::Time { block: 1, ts }, &mut fx);
        fx.intents
            .iter()
            .any(|intent| intent.key == interval_key(market, end))
    };
    assert!(!raised(&mut worker, end - 2));
    assert!(raised(&mut worker, end - 1));
}

#[test]
fn unlocking_a_market_restarts_its_cursor_and_the_record_follows() {
    let (mut funding, mut state, _, [market, _]) = started();
    let perps = state.contracts().perps_manager;
    let restarted = 1_800_000_000;
    with_cursor(&mut state, market, restarted);
    let got = extracted(
        &mut funding,
        &state,
        vec![log(perps, SetMarketLock::SIGNATURE_HASH, market)],
    );
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].market, got[0].last_updated_at), (market, restarted));
}
