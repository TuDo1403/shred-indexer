//! The pending-thread half over the replay fixture's state: what is extracted at a block's time, and the options.
#![allow(clippy::unwrap_used, missing_docs)]

use rise_plugin::{Keys, Plugin};
use risex_dapp::Risex;
use risex_drift::{Drift, DriftRecord, Quote};
use risex_state::state::State;

fn extract(drift: &mut Drift, state: &State) -> Vec<DriftRecord> {
    let mut out = Vec::new();
    Plugin::<Risex>::extract(drift, state, &mut out);
    out
}

fn full(drift: &mut Drift, state: &State) -> Vec<DriftRecord> {
    let mut out = Vec::new();
    Plugin::<Risex>::full(drift, state, &Keys::all(), &mut out);
    out
}

/// What `State::prices` says of a market, as a record.
fn record(state: &State, market: u16) -> DriftRecord {
    DriftRecord {
        market,
        quote: state.prices(market).map(|p| Quote {
            index: p.index,
            bid: p.bid,
            ask: p.ask,
        }),
    }
}

fn sorted(mut records: Vec<DriftRecord>) -> Vec<DriftRecord> {
    records.sort_unstable_by_key(|r| r.market);
    records
}

#[test]
fn a_block_time_extracts_every_markets_prices_and_a_flush_extracts_nothing() {
    let state = risex_testkit::replay_state();
    let mut drift = Drift::from_options(None).unwrap();
    full(&mut drift, &state);
    // Mid-block: the host extracts at a flush with no time moved, and the prices are not looked at.
    assert!(extract(&mut drift, &state).is_empty());
    Plugin::<Risex>::time(&mut drift, 1, state.now());
    let got = sorted(extract(&mut drift, &state));
    let want = sorted(state.markets().map(|(m, _)| record(&state, m)).collect());
    assert_eq!(got, want);
    assert!(got.len() > 2 && got.iter().any(|r| r.quote.is_some()));
    // Once per time: the next flush is empty again.
    assert!(extract(&mut drift, &state).is_empty());
}

#[test]
fn a_market_whose_feed_expired_has_no_quote_with_no_event_to_say_so() {
    let mut state = risex_testkit::replay_state();
    let mut drift = Drift::from_options(None).unwrap();
    let market = state
        .markets()
        .find(|(m, _)| state.prices(*m).is_some())
        .unwrap()
        .0;
    // Years on, every feed is past its age: the time moved and nothing else.
    state.begin_block(4_000_000_000);
    assert!(state.prices(market).is_none());
    Plugin::<Risex>::time(&mut drift, 1, state.now());
    let got = extract(&mut drift, &state);
    assert!(got.iter().all(|r| r.quote.is_none()));
    assert!(got.iter().any(|r| r.market == market));
}

#[test]
fn the_full_set_is_every_markets_prices() {
    let state = risex_testkit::replay_state();
    let mut drift = Drift::from_options(None).unwrap();
    let got = sorted(full(&mut drift, &state));
    let want = sorted(state.markets().map(|(m, _)| record(&state, m)).collect());
    assert_eq!(got, want);
}

#[test]
fn options_default_and_are_checked_with_a_refusal_that_names_the_option() {
    assert_eq!(Drift::from_options(None).unwrap().settings(), (100, 50, 5));
    let set = |text| Drift::from_options(Some(text)).unwrap().settings();
    assert_eq!(set("raise_bps=200,clear_bps=20,blocks=2"), (200, 20, 2));
    assert_eq!(set("blocks=9"), (100, 50, 9));
    assert_eq!(set("clear_bps=10,raise_bps=10,blocks=1"), (10, 10, 1));
    assert_eq!(set("raise_bps=60"), (60, 50, 5));
    for (bad, names) in [
        ("raise_bps=abc", "raise_bps"),
        ("clear_bps=-1", "clear_bps"),
        ("blocks=", "blocks"),
        ("blocks=0", "blocks"),
        ("blocks=99999999999", "blocks"),
        // clear above raise, given or by default
        ("raise_bps=10,clear_bps=11", "clear_bps"),
        ("raise_bps=40", "clear_bps"),
        ("speed=1", "speed"),
        ("raise_bps=1,raise_bps=2", "raise_bps"),
        ("raise_bps", "raise_bps"),
        ("", "raise_bps"),
    ] {
        let why = Drift::from_options(Some(bad)).unwrap_err();
        assert!(why.contains(names), "{bad:?}: {why}");
    }
}
