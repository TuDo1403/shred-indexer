//! The fixtures of the risk tests: the testkit's one-market state, and the reference and record sides of the
//! monitor's equality.
#![allow(
    clippy::unwrap_used,
    missing_docs,
    dead_code,
    unreachable_pub,
    clippy::missing_const_for_fn
)]

use alloy::primitives::B256;
use risex_state::{position::MarginMode, state::State};
pub use risex_testkit::one_market::*;

// Reference and record sides of the monitor's equality, shared by the record and monitor tests.

use risex_risk::{MarketTable, UnitVerdict, Verdict, record, verdicts};
use risex_state::margin::Health;
use risex_views::{market_row, sweep};
use std::collections::BTreeMap;

pub type Units = BTreeMap<(u32, Option<u16>), UnitVerdict>;

fn verdict_of(health: Health) -> Verdict {
    match health {
        Health::Healthy => Verdict::Healthy,
        Health::Liquidatable => Verdict::Liquidatable,
        Health::Closeout => Verdict::Closeout,
    }
}

/// Every unit of the full pass: the Cross unit of each account it lists, and each Isolated leg that has a
/// position with a size or whose inputs are unknown.
pub fn sweep_units(state: &State) -> Units {
    let mut units = Units::new();
    for view in sweep(state) {
        let cross = UnitVerdict {
            market: None,
            verdict: view.cross_health.map_or(Verdict::Unknown, verdict_of),
            balance: view
                .cross_health
                .and(view.balances)
                .map(|b| b.cross_balance),
            margin: view.cross_health.and(view.total).map(|t| t.mm),
        };
        units.insert((view.user, None), cross);
        for leg in &view.markets {
            if leg.position.margin_mode != MarginMode::Isolated {
                continue;
            }
            let unit = if leg.unknown.is_some() {
                UnitVerdict {
                    market: Some(leg.market),
                    verdict: Verdict::Unknown,
                    balance: None,
                    margin: None,
                }
            } else if let (Some(own), Some(health)) = (leg.isolated, leg.isolated_health) {
                UnitVerdict {
                    market: Some(leg.market),
                    verdict: verdict_of(health),
                    balance: Some(own.balance),
                    margin: Some(own.mm),
                }
            } else {
                continue;
            };
            units.insert((view.user, Some(leg.market)), unit);
        }
    }
    units
}

/// The market table of a state.
pub fn table_of(state: &State) -> MarketTable {
    let mut table = MarketTable::new();
    for (id, _) in state.markets() {
        table.set(market_row(state, id).unwrap());
    }
    table
}

/// The units of `users` from their records and `table`.
pub fn record_units(
    state: &State,
    users: impl IntoIterator<Item = u32>,
    table: &MarketTable,
) -> Units {
    let mut units = Units::new();
    let mut out = Vec::new();
    for user in users {
        out.clear();
        verdicts(&record(state, user), table, &mut out);
        for unit in &out {
            units.insert((user, unit.market), *unit);
        }
    }
    units
}

/// Every user a full pass lists, ascending.
pub fn users_of(state: &State) -> Vec<u32> {
    sweep(state).iter().map(|view| view.user).collect()
}

pub use risex_testkit::scale_mark;

/// A publisher that has published `state`: its market rows and the record of every active account, as a full set
/// holds them, and what it sent.
pub fn started(state: &State) -> (risex_risk::Publisher, Vec<risex_risk::RiskItem>) {
    let mut publisher = risex_risk::Publisher::new();
    publisher.prime(state);
    let mut sent = Vec::new();
    publisher.republish(state, |_| true, &mut sent);
    (publisher, sent)
}

/// What `state` touched since it was last asked, noted by `publisher` as a transaction of `block`.
pub fn note(publisher: &mut risex_risk::Publisher, state: &mut State, block: u64) {
    publisher.note_touched(&state.take_touched(), block);
}

/// What `f` appends to a vector it is given.
pub fn items(f: impl FnOnce(&mut Vec<risex_risk::RiskItem>)) -> Vec<risex_risk::RiskItem> {
    let mut out = Vec::new();
    f(&mut out);
    out
}

/// The accounts a set of items holds a record of, ascending.
pub fn record_users(sent: &[risex_risk::RiskItem]) -> Vec<u32> {
    let mut users: Vec<u32> = sent.iter().filter_map(risex_risk::RiskItem::user).collect();
    users.sort_unstable();
    users
}

/// `state` after the mark of `market` has been scaled by `num / den`.
pub fn mark_scaled(state: &State, market: u16, num: u64, den: u64) -> State {
    let mut state = state.clone();
    scale_mark(&mut state, market, num, den);
    state
}

/// The replay fixture's state before its first block, and its blocks.
pub fn fixture() -> (State, Vec<rise_source::Block>) {
    risex_testkit::replay_fixture(100)
}

/// Applies one block as a replay does.
pub fn apply_block(state: &mut State, block: &rise_source::Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
    }
}

/// The units that are not healthy in the full pass, in the monitor's terms: none of the Cross units while a
/// market has no book (the monitor reports that set instead).
pub fn sweep_unhealthy(state: &State) -> Vec<(u32, Option<u16>, Verdict)> {
    let bookless = state.markets().any(|(id, _)| state.book(id).is_none());
    sweep_units(state)
        .into_iter()
        .filter(|((_, market), unit)| {
            unit.verdict != Verdict::Healthy && !(bookless && market.is_none())
        })
        .map(|((user, market), unit)| (user, market, unit.verdict))
        .collect()
}

/// Equal, or a panic naming the first units that differ.
pub fn assert_units(
    got: &[(u32, Option<u16>, Verdict)],
    want: &[(u32, Option<u16>, Verdict)],
    at: &str,
) {
    if got == want {
        return;
    }
    let missing: Vec<_> = want
        .iter()
        .filter(|unit| !got.contains(unit))
        .take(5)
        .collect();
    let extra: Vec<_> = got
        .iter()
        .filter(|unit| !want.contains(unit))
        .take(5)
        .collect();
    panic!(
        "{at}: the monitor lacks {missing:?} and has {extra:?} that the full pass does not ({} against {} units)",
        got.len(),
        want.len()
    );
}

/// [`add_market`] with feeds of its own, so that its mark moves alone.
pub fn add_market_apart(s: &mut State, market_id: u16) {
    add_market(s, market_id);
    let (index, mark) = (
        B256::repeat_byte(10 + market_id as u8),
        B256::repeat_byte(40 + market_id as u8),
    );
    let oracle = s.oracle_mut();
    let m = oracle.market_mut(market_id);
    m.index_feed = Some(index);
    m.mark_feed = Some(mark);
    for id in [index, mark] {
        let feed = oracle.feed_mut(id);
        feed.stork_value = i(100 * W);
        feed.stork_timestamp_ns = NOW * 1_000_000_000;
    }
}
