//! The pending-thread half over the replay fixture's state: what a `ValueUpdate` notes and extracts, and the options.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::SolEvent,
};
use rise_plugin::{At, Keys, Plugin, TxView};
use rise_source::TxLogs;
use risex_abi::{
    RisexEvents::{PerpsFeedsConfigured, SetMarketLock, SettleFundingRate},
    ValueUpdate,
};
use risex_dapp::Risex;
use risex_stale::{DEFAULT_MAX_AGE_S, Stale, StaleRecord};
use risex_state::{state::State, touched::Touched};

fn value_update(emitter: Address, id: B256) -> Log {
    Log {
        address: emitter,
        data: LogData::new_unchecked(vec![ValueUpdate::SIGNATURE_HASH, id], Bytes::new()),
    }
}

/// Notes one transaction's logs, then extracts.
fn extracted(stale: &mut Stale, state: &State, logs: Vec<Log>) -> Vec<StaleRecord> {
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
    Plugin::<Risex>::note(stale, &view);
    let mut out = Vec::new();
    Plugin::<Risex>::extract(stale, state, &mut out);
    out
}

fn full(stale: &mut Stale, state: &State) -> Vec<StaleRecord> {
    let mut out = Vec::new();
    Plugin::<Risex>::full(stale, state, &Keys::all(), &mut out);
    out
}

/// The feeds the state's markets read, once each, in id order.
fn bound(state: &State) -> Vec<B256> {
    let mut ids: Vec<B256> = state
        .markets()
        .filter_map(|(market, _)| state.oracle().market(market))
        .flat_map(|m| [m.index_feed, m.mark_feed])
        .flatten()
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn started() -> (Stale, State) {
    let state = risex_testkit::replay_state();
    let mut stale = Stale::from_options(None).unwrap();
    full(&mut stale, &state);
    (stale, state)
}

#[test]
fn a_value_update_is_extracted_with_the_states_timestamp_once_per_feed() {
    let (mut stale, state) = started();
    let ids = bound(&state);
    assert!(ids.len() > 2, "the fixture's markets read feeds");
    let other = Address::repeat_byte(0x55);
    // Any emitter: the state says what is true, and an event it did not take changes nothing in the record.
    let got = extracted(
        &mut stale,
        &state,
        vec![
            value_update(other, ids[1]),
            value_update(other, ids[0]),
            value_update(other, ids[1]),
        ],
    );
    let want = |id: B256| StaleRecord::Feed {
        id,
        timestamp_ns: state.oracle().feed(&id).unwrap().stork_timestamp_ns,
    };
    assert_eq!(got, [want(ids[0]), want(ids[1])]);
    // Drained.
    assert!(extracted(&mut stale, &state, vec![]).is_empty());
}

#[test]
fn only_a_value_update_of_a_feed_a_market_reads_is_extracted() {
    let (mut stale, mut state) = started();
    let stray = B256::repeat_byte(0xee);
    state.oracle_mut().feed_mut(stray).stork_timestamp_ns = 7;
    let ids = bound(&state);
    let settle = Log {
        address: Address::ZERO,
        data: LogData::new_unchecked(
            vec![SettleFundingRate::SIGNATURE_HASH, ids[0]],
            Bytes::new(),
        ),
    };
    assert!(
        extracted(
            &mut stale,
            &state,
            vec![value_update(Address::ZERO, stray), settle]
        )
        .is_empty()
    );
}

#[test]
fn the_full_set_is_every_feed_a_market_reads_once_and_takes_what_was_noted() {
    let (mut stale, state) = started();
    let ids = bound(&state);
    let all = full(&mut stale, &state);
    // The feeds, then the time.
    let (now, feeds) = all.split_last().unwrap();
    assert_eq!(*now, StaleRecord::Now(state.now()));
    let want: Vec<StaleRecord> = ids
        .iter()
        .map(|id| StaleRecord::Feed {
            id: *id,
            timestamp_ns: state.oracle().feed(id).unwrap().stork_timestamp_ns,
        })
        .collect();
    assert_eq!(feeds, want);
    // What was noted before a full set is not said again after it.
    let logs = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs: vec![value_update(Address::ZERO, ids[0])],
    };
    let view = TxView::<Risex> {
        at: At::default(),
        logs: &logs,
        touched: &Touched::default(),
        failed: false,
    };
    Plugin::<Risex>::note(&mut stale, &view);
    Plugin::<Risex>::rolled_back(&mut stale, &state, &mut Vec::new());
    let mut out = Vec::new();
    Plugin::<Risex>::extract(&mut stale, &state, &mut out);
    assert!(out.is_empty());
}

#[test]
fn options_are_checked_and_a_refusal_names_the_option() {
    assert_eq!(
        Stale::from_options(None).unwrap().max_age_s(),
        DEFAULT_MAX_AGE_S
    );
    assert_eq!(DEFAULT_MAX_AGE_S, 60);
    assert_eq!(
        Stale::from_options(Some("max_age_s=5"))
            .unwrap()
            .max_age_s(),
        5
    );
    assert_eq!(
        Stale::from_options(Some("max_age_s=0"))
            .unwrap()
            .max_age_s(),
        0
    );
    for (bad, names) in [
        ("max_age_s=abc", "max_age_s"),
        ("max_age_s=-1", "max_age_s"),
        ("max_age_s=", "max_age_s"),
        ("age=5", "age"),
        ("max_age_s=5,max_age_s=6", "max_age_s"),
        ("max_age_s=5,x=1", "x"),
        ("5", "5"),
        ("", "max_age_s"),
    ] {
        let why = Stale::from_options(Some(bad)).unwrap_err();
        assert!(why.contains(names), "{bad:?}: {why}");
    }
}

#[test]
fn the_full_set_ends_with_the_states_time_only_before_a_time_was_told() {
    let mut state = risex_testkit::replay_state();
    state.begin_block(1_700_000_000);
    let mut stale = Stale::from_options(None).unwrap();
    let last = |stale: &mut Stale, state: &State| *full(stale, state).last().unwrap();
    // The start of a run: no time has been told, the state's is the one.
    assert_eq!(last(&mut stale, &state), StaleRecord::Now(1_700_000_000));
    // After a time was told the host ends a rebuild with it, so the set says none, whatever time the state is at.
    Plugin::<Risex>::time(&mut stale, 7, 1_700_000_005);
    state.begin_block(1_700_000_009);
    assert!(
        !full(&mut stale, &state)
            .iter()
            .any(|r| matches!(r, StaleRecord::Now(_)))
    );
    // The steady-state extract says nothing of the time.
    Plugin::<Risex>::time(&mut stale, 8, 1_700_000_006);
    assert!(extracted(&mut stale, &state, vec![]).is_empty());
}

/// The state with a second feed, named by a market too, whose id shares the first six bytes of another watched feed.
fn with_shared_subject() -> (State, u16) {
    let mut state = risex_testkit::replay_state();
    let market = state
        .markets()
        .map(|(market, _)| market)
        .find(|&market| {
            state
                .oracle()
                .market(market)
                .is_some_and(|m| m.index_feed.is_some())
        })
        .unwrap();
    let first = state.oracle().market(market).unwrap().index_feed.unwrap();
    let mut twin = first;
    twin.0[31] ^= 1;
    state.oracle_mut().feed_mut(twin).stork_timestamp_ns = 7;
    state.oracle_mut().market_mut(market).mark_feed = Some(twin);
    (state, market)
}

#[test]
#[should_panic(expected = "share the alert subject")]
fn two_watched_feeds_with_one_subject_end_the_start() {
    let mut stale = Stale::from_options(None).unwrap();
    full(&mut stale, &with_shared_subject().0);
}

#[test]
fn the_refusal_names_both_feeds_and_is_made_at_the_start_only() {
    let (state, market) = with_shared_subject();
    let caught = std::panic::catch_unwind(|| {
        full(&mut Stale::from_options(None).unwrap(), &state);
    })
    .unwrap_err();
    let text = caught.downcast_ref::<String>().unwrap();
    let m = state.oracle().market(market).unwrap();
    let (a, b) = (m.index_feed.unwrap(), m.mark_feed.unwrap());
    assert!(
        text.contains(&a.to_string()) && text.contains(&b.to_string()),
        "{text}"
    );
    // A rebuild in mid-run is not worth ending the run for: only the first full set is checked.
    let mut stale = Stale::from_options(None).unwrap();
    full(&mut stale, &risex_testkit::replay_state());
    assert!(!full(&mut stale, &state).is_empty());
}

/// A state with a feed that Stork stopped long ago (observed at 1 s), named as both feeds of the market `bound`.
fn with_dead_feed(delisted: bool) -> (State, B256, u16) {
    let mut state = risex_testkit::replay_state();
    let dead = B256::repeat_byte(0xdd);
    let market = state
        .markets()
        .map(|(market, _)| market)
        .find(|&market| state.oracle().market(market).is_some())
        .unwrap();
    state.oracle_mut().feed_mut(dead).stork_timestamp_ns = 1_000_000_000;
    let m = state.oracle_mut().market_mut(market);
    (m.index_feed, m.mark_feed, m.delisted) = (Some(dead), Some(dead), delisted);
    (state, dead, market)
}

#[test]
fn a_dead_feed_that_only_a_delisted_market_names_is_not_watched_and_never_pages() {
    use risex_stale::StaleWorker;
    for (delisted, pages) in [(true, false), (false, true)] {
        let (state, dead, _) = with_dead_feed(delisted);
        let mut stale = Stale::from_options(None).unwrap();
        // The start's full set, and a `ValueUpdate` of the feed that Stork still serves for it.
        let mut records = full(&mut stale, &state);
        records.extend(extracted(
            &mut stale,
            &state,
            vec![value_update(Address::ZERO, dead)],
        ));
        assert_eq!(
            records
                .iter()
                .any(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == dead)),
            pages,
            "delisted {delisted}"
        );
        // A worker told of everything the plugin said, a day after the feed's last observation.
        let mut worker = StaleWorker::new(60);
        let mut fx = rise_plugin::Effects::default();
        for record in records {
            rise_plugin::Worker::on(&mut worker, rise_plugin::Frame::Record(record), &mut fx);
        }
        rise_plugin::Worker::on(
            &mut worker,
            rise_plugin::Frame::Time {
                block: 1,
                ts: 86_400,
            },
            &mut fx,
        );
        assert_eq!(
            fx.alerts
                .iter()
                .any(|a| a.active && a.subject == risex_stale::subject(&dead)),
            pages,
            "delisted {delisted}"
        );
    }
}

/// A `SetMarketLock` of `market`, which delists it or relists it.
fn lock(state: &State, market: u16) -> Log {
    let mut word = [0u8; 32];
    word[30..].copy_from_slice(&market.to_be_bytes());
    Log {
        address: state.contracts().perps_manager,
        data: LogData::new_unchecked(
            vec![SetMarketLock::SIGNATURE_HASH, B256::from(word)],
            Bytes::new(),
        ),
    }
}

/// The alerts of a worker given `records` and then the time `ts`.
fn told(
    worker: &mut risex_stale::StaleWorker,
    records: Vec<StaleRecord>,
    ts: u64,
) -> Vec<rise_plugin::Alert> {
    let mut fx = rise_plugin::Effects::default();
    for record in records {
        rise_plugin::Worker::on(worker, rise_plugin::Frame::Record(record), &mut fx);
    }
    rise_plugin::Worker::on(worker, rise_plugin::Frame::Time { block: ts, ts }, &mut fx);
    fx.alerts
}

fn on_alerts(worker: &risex_stale::StaleWorker) -> Vec<rise_plugin::Alert> {
    let mut fx = rise_plugin::Effects::default();
    rise_plugin::Worker::full_output(worker, At::default(), &mut fx);
    fx.alerts
}

#[test]
fn a_feed_whose_only_market_is_delisted_mid_run_is_dropped_its_page_cleared_and_a_later_silence_never_pages()
 {
    let (mut state, dead, market) = with_dead_feed(false);
    let mut stale = Stale::from_options(None).unwrap();
    let mut worker = risex_stale::StaleWorker::new(60);
    // The feed is watched and Stork stopped it long ago: a page.
    let raised = told(&mut worker, full(&mut stale, &state), 86_400);
    let mine = |alerts: &[rise_plugin::Alert]| {
        alerts
            .iter()
            .filter(|a| a.subject == risex_stale::subject(&dead))
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(mine(&raised).iter().all(|a| a.active) && mine(&raised).len() == 1);

    // The market is delisted in a transaction: the plugin says its feed is no longer watched.
    state.oracle_mut().market_mut(market).delisted = true;
    let records = extracted(&mut stale, &state, vec![lock(&state, market)]);
    assert!(!records.is_empty());
    assert!(
        records.iter().all(|r| *r == StaleRecord::Unwatched(dead)),
        "{records:?}"
    );
    // The page is cleared at the block's time, once, with the age at it; and nothing follows.
    let cleared = mine(&told(&mut worker, records, 86_401));
    assert_eq!(cleared.len(), 1);
    assert!(!cleared[0].active);
    assert_eq!(cleared[0].value, 86_400);
    assert!(on_alerts(&worker).is_empty());
    assert!(told(&mut worker, vec![], 86_402).is_empty());

    // Stork's silence goes on, and an update of the feed says nothing: it is not watched.
    assert!(extracted(&mut stale, &state, vec![value_update(Address::ZERO, dead)]).is_empty());
    assert!(told(&mut worker, vec![], 500_000).is_empty());
    assert!(on_alerts(&worker).is_empty());

    // The market is relisted: its feed is watched again by the same path, and it is stale.
    state.oracle_mut().market_mut(market).delisted = false;
    let records = extracted(&mut stale, &state, vec![lock(&state, market)]);
    assert!(
        records
            .iter()
            .all(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == dead))
    );
    let again = mine(&told(&mut worker, records, 500_001));
    assert_eq!(again.len(), 1);
    assert!(again[0].active);
}

#[test]
fn a_feed_dropped_with_no_page_on_says_nothing_and_a_feed_another_live_market_names_is_kept() {
    // Fresh when delisted: nothing was on, nothing is cleared, and a later silence does not page.
    let (mut state, _, market) = with_dead_feed(false);
    let mut stale = Stale::from_options(None).unwrap();
    let mut worker = risex_stale::StaleWorker::new(60);
    assert!(told(&mut worker, full(&mut stale, &state), 30).is_empty());
    state.oracle_mut().market_mut(market).delisted = true;
    let records = extracted(&mut stale, &state, vec![lock(&state, market)]);
    assert!(told(&mut worker, records, 31).is_empty());
    assert!(told(&mut worker, vec![], 86_400).is_empty());

    // A feed a second market that is not delisted names stays watched when the first is delisted.
    let (mut state, dead2, market) = with_dead_feed(false);
    let other = state
        .markets()
        .map(|(m, _)| m)
        .find(|&m| m != market && state.oracle().market(m).is_some_and(|o| !o.delisted))
        .unwrap();
    state.oracle_mut().market_mut(other).mark_feed = Some(dead2);
    state.oracle_mut().market_mut(market).delisted = true;
    let mut stale = Stale::from_options(None).unwrap();
    let records = extracted(&mut stale, &state, vec![lock(&state, market)]);
    assert!(
        records
            .iter()
            .all(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == dead2)),
        "{records:?}"
    );
}

/// A `PerpsFeedsConfigured` of the oracle, which binds a market to its feeds: only its first topic is looked at.
fn configured(state: &State) -> Log {
    Log {
        address: state.contracts().oracle,
        data: LogData::new_unchecked(vec![PerpsFeedsConfigured::SIGNATURE_HASH], Bytes::new()),
    }
}

#[test]
fn a_market_rebound_from_feed_a_to_feed_b_stops_watching_a_clears_its_page_and_watches_b() {
    let (mut state, a, market) = with_dead_feed(false);
    let b = B256::repeat_byte(0xbb);
    let mut stale = Stale::from_options(None).unwrap();
    let mut worker = risex_stale::StaleWorker::new(60);
    let subject = |id: &B256| risex_stale::subject(id);
    // A, which Stork stopped, is watched and paged.
    let raised = told(&mut worker, full(&mut stale, &state), 86_400);
    assert_eq!(
        raised
            .iter()
            .filter(|x| x.active && x.subject == subject(&a))
            .count(),
        1
    );

    // The market is rebound to B, which is fresh at the time of the block.
    state.oracle_mut().feed_mut(b).stork_timestamp_ns = 86_400 * 1_000_000_000;
    let m = state.oracle_mut().market_mut(market);
    (m.index_feed, m.mark_feed) = (Some(b), Some(b));
    let records = extracted(&mut stale, &state, vec![configured(&state)]);
    assert!(records.contains(&StaleRecord::Unwatched(a)), "{records:?}");
    assert!(
        records
            .iter()
            .any(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == b))
    );
    assert!(
        !records
            .iter()
            .any(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == a))
    );
    // At the block's time A's page is cleared, once, and B says nothing: it is fresh.
    let alerts = told(&mut worker, records, 86_401);
    assert_eq!(alerts.len(), 1);
    assert!(!alerts[0].active && alerts[0].subject == subject(&a) && alerts[0].value == 86_400);
    assert!(on_alerts(&worker).is_empty());
    // A's silence goes on and says nothing; B, watched, pages once Stork stops it.
    assert!(extracted(&mut stale, &state, vec![value_update(Address::ZERO, a)]).is_empty());
    assert!(
        told(&mut worker, vec![], 90_000)
            .iter()
            .all(|x| x.subject == subject(&b))
    );
    let b_alerts = on_alerts(&worker);
    assert_eq!(b_alerts.len(), 1);
    assert_eq!(b_alerts[0].subject, subject(&b));
    // Other transactions' logs cost the plugin nothing: no rebinding, no re-deciding.
    assert!(
        extracted(
            &mut stale,
            &state,
            vec![value_update(Address::ZERO, B256::repeat_byte(0x11))]
        )
        .is_empty()
    );
}

#[test]
fn a_rebinding_keeps_a_feed_another_live_market_still_names() {
    let (mut state, a, market) = with_dead_feed(false);
    let other = state
        .markets()
        .map(|(m, _)| m)
        .find(|&m| m != market && state.oracle().market(m).is_some_and(|o| !o.delisted))
        .unwrap();
    state.oracle_mut().market_mut(other).mark_feed = Some(a);
    let mut stale = Stale::from_options(None).unwrap();
    full(&mut stale, &state);
    let b = B256::repeat_byte(0xbb);
    state.oracle_mut().feed_mut(b).stork_timestamp_ns = 5;
    let m = state.oracle_mut().market_mut(market);
    (m.index_feed, m.mark_feed) = (Some(b), Some(b));
    let records = extracted(&mut stale, &state, vec![configured(&state)]);
    assert!(
        !records
            .iter()
            .any(|r| matches!(r, StaleRecord::Unwatched(_))),
        "{records:?}"
    );
    assert!(
        records
            .iter()
            .any(|r| matches!(r, StaleRecord::Feed { id, .. } if *id == a))
    );
}
