//! The pending-thread half over the replay fixture's state: what a lock or a settlement notes, what is extracted, and
//! what the options say.
#![allow(clippy::unwrap_used, missing_docs)]

use std::num::NonZeroUsize;

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::{SolEvent, SolValue},
};
use rise_plugin::{At, Effects, Frame, Keys, Plugin, TxView, Worker};
use rise_source::TxLogs;
use risex_abi::RisexEvents::{DelistedPositionSettled, SetMarketLock, SettleFundingRate, Takeover};
use risex_dapp::Risex;
use risex_delist::{Delist, DelistRecord, DelistWorker};
use risex_state::{
    book::Book,
    ids::{RestingOrderId, Side},
    position::{MarginMode, Position},
    state::State,
    touched::Touched,
};

/// A batch size, which is never 0.
const fn size(users: usize) -> NonZeroUsize {
    NonZeroUsize::new(users).unwrap()
}

/// A log of two indexed topics (`SetMarketLock`) or three (`DelistedPositionSettled`): the market is the first.
fn log(address: Address, topic0: B256, market: u16, topics: usize) -> Log {
    let mut word = [0u8; 32];
    word[30..].copy_from_slice(&market.to_be_bytes());
    let mut all = vec![topic0, word.into()];
    all.resize(topics, B256::repeat_byte(7));
    Log {
        address,
        data: LogData::new_unchecked(all, Bytes::new()),
    }
}

fn lock(perps: Address, market: u16) -> Log {
    log(perps, SetMarketLock::SIGNATURE_HASH, market, 2)
}

/// The perps manager's `Takeover` of `account` by `rlp`, naming these markets in its data.
fn takeover(address: Address, markets: &[u16]) -> Log {
    Log {
        address,
        data: Takeover {
            account: Address::repeat_byte(0xd1),
            rlp: Address::repeat_byte(0xe1),
            marketIds: markets.to_vec(),
        }
        .encode_log_data(),
    }
}

fn settled(perps: Address, market: u16) -> Log {
    log(perps, DelistedPositionSettled::SIGNATURE_HASH, market, 3)
}

/// Notes one transaction's logs, then extracts.
fn extracted(delist: &mut Delist, state: &State, logs: Vec<Log>) -> Vec<DelistRecord> {
    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs,
    };
    let view = TxView::<Risex> {
        at: At::default(),
        logs: &logs,
        touched: &Touched::default(),
        failed: false,
    };
    Plugin::<Risex>::note(delist, &view);
    let mut out = Vec::new();
    Plugin::<Risex>::extract(delist, state, &mut out);
    out
}

/// A plugin that has seen the start, as a run has, and the state: a market with no position, which is not delisted.
fn started() -> (Delist, State, Address, u16) {
    let mut state = risex_testkit::replay_state();
    let market = state.markets().map(|(id, _)| id).max().unwrap();
    flatten(&mut state, market);
    let mut delist = Delist::from_options(None).unwrap();
    Plugin::<Risex>::full(&mut delist, &state, &Keys::all(), &mut Vec::new());
    let perps = state.contracts().perps_manager;
    (delist, state, perps, market)
}

/// Every position of the market flat, as a market no one holds.
fn flatten(state: &mut State, market: u16) {
    for ((m, user), _) in state.positions().map(|(k, p)| (k, *p)).collect::<Vec<_>>() {
        if m == market {
            state.set_position(m, user, Position::default());
        }
    }
}

fn hold(state: &mut State, market: u16, users: &[u32]) {
    for &user in users {
        let size = i128::from(user) * 1_000_000_000_000_000_000;
        state.set_position(
            market,
            user,
            Position {
                size,
                ..Position::default()
            },
        );
    }
}

fn delist(state: &mut State, market: u16) {
    state.oracle_mut().market_mut(market).delisted = true;
}

#[test]
fn a_lock_or_a_settlement_of_the_perps_manager_extracts_the_users_with_a_position_in_the_market_sorted()
 {
    let (mut plugin, mut state, perps, market) = started();
    delist(&mut state, market);
    // Out of order, one flat (a settled user's position stays in the map at size 0) and one in another market.
    hold(&mut state, market, &[9, 3, 7]);
    state.set_position(market, 5, Position::default());
    let other = state
        .markets()
        .map(|(id, _)| id)
        .find(|id| *id != market)
        .unwrap();
    hold(&mut state, other, &[4]);
    let want = DelistRecord {
        perps_manager: perps,
        market,
        users: vec![3, 7, 9],
        isolated: vec![],
    };
    let by_lock = extracted(&mut plugin, &state, vec![lock(perps, market)]);
    assert_eq!(by_lock, std::slice::from_ref(&want));
    // The settlements that follow say the same market, once however many there are.
    let got = extracted(
        &mut plugin,
        &state,
        vec![
            settled(perps, market),
            settled(perps, market),
            settled(perps, market),
        ],
    );
    assert_eq!(got, [want]);
    // Drained: the next extract has nothing noted.
    assert!(extracted(&mut plugin, &state, vec![]).is_empty());
}

/// A deficit user's position goes to the RLP, in a market whose last lock and settlement logs are long past: only the
/// takeover says the market's users changed, so it is noted, and the next record names the RLP and not the old user.
#[test]
fn a_takeover_notes_its_markets_and_the_next_batch_names_the_rlp_and_not_the_old_user() {
    let (mut plugin, mut state, perps, market) = started();
    delist(&mut state, market);
    let (deficit, rlp, other) = (4, 9, 6);
    hold(&mut state, market, &[deficit, other]);
    let mut worker = DelistWorker::new(size(50));
    let mut fx = Effects::default();
    for record in extracted(&mut plugin, &state, vec![lock(perps, market)]) {
        worker.on(Frame::Record(record), &mut fx);
    }
    worker.on(Frame::Time { block: 10, ts: 0 }, &mut fx);
    assert_eq!(fx.intents.len(), 1);

    // The takeover moves the deficit user's position to the RLP, which no lock or settlement log says.
    state.set_position(market, deficit, Position::default());
    hold(&mut state, market, &[rlp]);
    assert!(extracted(&mut plugin, &state, vec![]).is_empty());
    let got = extracted(&mut plugin, &state, vec![takeover(perps, &[market, 7_000])]);
    assert_eq!(got.len(), 2);
    assert_eq!(
        (got[0].market, got[0].users.clone()),
        (market, vec![other, rlp])
    );
    // A market the takeover names that is not delisted is said with no users, as a relisted one is.
    assert_eq!((got[1].market, got[1].users.clone()), (7_000, vec![]));
    fx.intents.clear();
    for record in got {
        worker.on(Frame::Record(record), &mut fx);
    }
    worker.on(Frame::Time { block: 11, ts: 0 }, &mut fx);
    assert_eq!(fx.intents.len(), 1);
    let (named, users) = <(u16, Vec<u32>)>::abi_decode_params(&fx.intents[0].data[4..]).unwrap();
    assert_eq!((named, users), (market, vec![other, rlp]));
}

/// The record splits the market's users by margin mode, each list ascending: the worker batches them differently.
#[test]
fn a_market_with_cross_and_isolated_users_is_extracted_as_two_lists() {
    let (mut plugin, mut state, perps, market) = started();
    delist(&mut state, market);
    hold(&mut state, market, &[9, 3, 7, 5]);
    for user in [9, 5] {
        let mut position = state.position(market, user);
        position.margin_mode = MarginMode::Isolated;
        state.set_position(market, user, position);
    }
    let got = extracted(&mut plugin, &state, vec![lock(perps, market)]);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].users.clone(), got[0].isolated.clone()),
        (vec![3, 7], vec![5, 9])
    );
    // The full set says the same.
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut plugin, &state, &Keys::all(), &mut all);
    let ours = all.iter().find(|r| r.market == market).unwrap();
    assert_eq!(
        (ours.users.clone(), ours.isolated.clone()),
        (vec![3, 7], vec![5, 9])
    );
}

/// A maker whose order was matched before the lock has a fill pending, which the contract drains before it closes his
/// position: he is named though his stored position is flat, and a maker whose pending fill closes his stored position
/// is not, because the call would do nothing for him and no event would ever clear him.
#[test]
fn a_maker_whose_fill_was_pending_at_the_lock_is_named_and_one_it_closes_is_not() {
    let (mut plugin, mut state, perps, market) = started();
    delist(&mut state, market);
    let held = state.market(market).unwrap().clone();
    let steps = |n: u64| i128::from(n as u32) * i128::from(held.step_size);
    // 14 holds a long that nothing is pending for; 13 holds a long of two steps that his resting sell closes.
    for (user, size) in [(14, steps(3)), (13, steps(2))] {
        state.set_position(
            market,
            user,
            Position {
                size,
                ..Position::default()
            },
        );
    }
    let mut book = Book::new(held.step_size, held.step_price, 0);
    // 12 rests a buy of four steps and has no position; 13 rests a sell of two. Takers then take both levels.
    book.rest(
        RestingOrderId::new(Side::Buy, 12, 0),
        4,
        0,
        1_000,
        25,
        false,
    )
    .unwrap();
    book.rest(
        RestingOrderId::new(Side::Sell, 13, 0),
        2,
        0,
        1_001,
        25,
        false,
    )
    .unwrap();
    book.take(1_000, 4, 0).unwrap();
    book.take(1_001, 2, 0).unwrap();
    state.set_book(market, book);
    assert_eq!(state.position(market, 12).size, 0);
    let got = extracted(&mut plugin, &state, vec![lock(perps, market)]);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (got[0].users.clone(), got[0].isolated.clone()),
        (vec![12, 14], vec![])
    );
    // The full set says the same.
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut plugin, &state, &Keys::all(), &mut all);
    assert_eq!(
        all.iter().find(|r| r.market == market).unwrap().users,
        [12, 14]
    );
}

#[test]
fn only_the_perps_managers_lock_and_settlement_are_noted() {
    let (mut plugin, mut state, perps, market) = started();
    delist(&mut state, market);
    hold(&mut state, market, &[3]);
    let other = Address::repeat_byte(0x77);
    let got = extracted(
        &mut plugin,
        &state,
        // The events from another contract, another event from the manager, and a log with no market.
        vec![
            lock(other, market),
            settled(other, market),
            takeover(other, &[market]),
            log(perps, SettleFundingRate::SIGNATURE_HASH, market, 2),
            Log {
                address: perps,
                data: LogData::new_unchecked(vec![SetMarketLock::SIGNATURE_HASH], Bytes::new()),
            },
        ],
    );
    assert!(got.is_empty());
}

#[test]
fn a_relisted_market_is_extracted_with_no_users_and_the_worker_drops_it() {
    let (mut plugin, mut state, perps, market) = started();
    // `SetMarketLock(market, unlocked = true)` relists: the reducer clears `delisted`, so the state, not the event
    // (which the plugin does not decode), says there is nothing to settle, though positions are still held.
    hold(&mut state, market, &[3, 7]);
    delist(&mut state, market);
    let got = extracted(&mut plugin, &state, vec![lock(perps, market)]);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].users, [3, 7]);
    state.oracle_mut().market_mut(market).delisted = false;
    let relisted = extracted(&mut plugin, &state, vec![lock(perps, market)]);
    assert_eq!(
        relisted,
        [DelistRecord {
            perps_manager: perps,
            market,
            users: vec![],
            isolated: vec![]
        }]
    );
    // A worker that held the delisted market raises nothing once it hears this, however late the time is.
    let mut worker = DelistWorker::new(size(50));
    let mut fx = Effects::default();
    for record in got.into_iter().chain(relisted) {
        worker.on(Frame::Record(record), &mut fx);
    }
    worker.on(Frame::Time { block: 1, ts: 0 }, &mut fx);
    worker.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
}

#[test]
fn a_market_the_oracle_does_not_hold_has_no_users_to_settle() {
    let (mut plugin, state, perps, _) = started();
    let got = extracted(&mut plugin, &state, vec![lock(perps, 9_999)]);
    assert_eq!(got.len(), 1);
    assert!(got[0].users.is_empty());
}

#[test]
fn the_full_set_is_each_delisted_market_with_a_position_and_takes_what_was_noted_before_it() {
    let (mut plugin, mut state, perps, market) = started();
    let other = state
        .markets()
        .map(|(id, _)| id)
        .find(|id| *id != market)
        .unwrap();
    // A delisted market with positions, one with none, and a listed one with some.
    delist(&mut state, market);
    hold(&mut state, market, &[2, 1]);
    hold(&mut state, other, &[8]);
    let flat = state
        .markets()
        .map(|(id, _)| id)
        .find(|id| *id != market && *id != other)
        .unwrap();
    flatten(&mut state, flat);
    delist(&mut state, flat);

    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs: vec![lock(perps, market)],
    };
    let view = TxView::<Risex> {
        at: At::default(),
        logs: &logs,
        touched: &Touched::default(),
        failed: false,
    };
    Plugin::<Risex>::note(&mut plugin, &view);
    let mut all = Vec::new();
    Plugin::<Risex>::rolled_back(&mut plugin, &state, &mut all);
    let want = DelistRecord {
        perps_manager: perps,
        market,
        users: vec![1, 2],
        isolated: vec![],
    };
    assert!(all.contains(&want), "{all:?}");
    assert!(
        all.iter()
            .all(|r| !r.users.is_empty() && r.users.windows(2).all(|w| w[0] < w[1]))
    );
    assert!(all.iter().all(|r| r.market != other && r.market != flat));
    // What was noted before the full set is not said again.
    let mut again = Vec::new();
    Plugin::<Risex>::extract(&mut plugin, &state, &mut again);
    assert!(again.is_empty());
}

#[test]
fn the_batch_option_is_a_whole_number_of_users_from_one_and_anything_else_is_refused_naming_it() {
    assert_eq!(Delist::from_options(None).unwrap().batch(), 50);
    assert_eq!(Delist::from_options(Some("batch=3")).unwrap().batch(), 3);
    assert_eq!(Delist::from_options(Some("batch=1")).unwrap().batch(), 1);
    for (bad, names) in [
        ("batch=0", "batch"),
        ("batch=x", "batch"),
        ("batch=-1", "batch"),
        ("batch=", "batch"),
        ("batch=1,batch=2", "batch"),
        ("size=3", "size"),
        ("batch", "batch"),
        ("", "batch"),
    ] {
        let why = Delist::from_options(Some(bad)).unwrap_err();
        assert!(why.contains(names), "{bad:?}: {why}");
    }
}

#[test]
fn the_plugin_wants_the_time_and_is_not_critical() {
    const { assert!(<Delist as Plugin<Risex>>::WANTS_TIME) };
    const { assert!(!<Delist as Plugin<Risex>>::CRITICAL) };
    assert_eq!(<Delist as Plugin<Risex>>::NAME, "delist");
    // The worker it makes carries the batch size.
    let plugin = Delist::from_options(Some("batch=1")).unwrap();
    let mut worker = Plugin::<Risex>::worker(&plugin);
    let mut fx = Effects::default();
    worker.on(
        Frame::Record(DelistRecord {
            perps_manager: Address::ZERO,
            market: 1,
            users: vec![1, 2],
            isolated: vec![],
        }),
        &mut fx,
    );
    worker.on(Frame::Time { block: 1, ts: 0 }, &mut fx);
    assert_eq!(fx.intents.len(), 2);
}
