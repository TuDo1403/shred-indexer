//! A one-market state with a book, a mark of 100 and complete gaps, shared by the view tests.
#![allow(
    clippy::unwrap_used,
    missing_docs,
    dead_code,
    unreachable_pub,
    clippy::missing_const_for_fn
)]

use alloy::primitives::{Address, B256, I256, U256, address};
use risex_state::{
    book::Book,
    gaps::Gaps,
    ids::{RestingOrderId, Side},
    position::{MarginMode, Position},
    state::{Contracts, Funding, Market, State},
};

pub const W: i128 = 1_000_000_000_000_000_000;
pub const USDC: Address = address!("00000000000000000000000000000000000000c0");
pub const M: u16 = 1;
pub const USER: u32 = 7;
pub const INDEX_FEED: B256 = B256::repeat_byte(1);
pub const MARK_FEED: B256 = B256::repeat_byte(2);
/// The block time of the state, seconds; the feeds were written at it.
pub const NOW: u64 = 1_000_000;
pub const STEP_SIZE: u64 = 1_000_000_000_000_000;
pub const STEP_PRICE: u64 = 100_000_000_000_000_000;

pub fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}
pub fn u(x: i128) -> U256 {
    U256::from(x)
}

pub fn market() -> Market {
    Market {
        step_size: STEP_SIZE,
        step_price: STEP_PRICE,
        max_leverage: 20,
        maintenance_margin_factor: u(75 * W),
        quote_token: USDC,
        open_interest: 0,
        funding: Funding::default(),
    }
}

/// Adds `market` with an empty book, a mark of 100 at [`NOW`] and complete gaps. Tick 1000 is the mark.
pub fn add_market(s: &mut State, market_id: u16) {
    s.set_market(market_id, market());
    s.set_book(market_id, Book::new(STEP_SIZE, STEP_PRICE, 0));
    s.set_gaps_complete(market_id);
    let oracle = s.oracle_mut();
    let m = oracle.market_mut(market_id);
    m.index_feed = Some(INDEX_FEED);
    m.mark_feed = Some(MARK_FEED);
    for id in [INDEX_FEED, MARK_FEED] {
        let feed = oracle.feed_mut(id);
        feed.stork_value = i(100 * W);
        feed.stork_timestamp_ns = NOW * 1_000_000_000;
    }
}

/// Market 1 as [`add_market`] makes it, at block time [`NOW`], USDC the one collateral token.
pub fn state() -> State {
    let mut s = State::new(Contracts {
        perps_manager: Address::ZERO,
        orders_manager: Address::ZERO,
        collateral_manager: Address::ZERO,
        fee_manager: Address::ZERO,
        funding: Address::ZERO,
        account_registry: Address::ZERO,
        oracle: Address::ZERO,
        stork: Address::ZERO,
    });
    add_market(&mut s, M);
    s.set_token_decimals(USDC, 6);
    s.begin_block(NOW);
    s
}

/// Rests an order of `user` in `market`.
#[allow(clippy::too_many_arguments)]
pub fn rest_in(
    s: &mut State,
    market: u16,
    user: u32,
    side: Side,
    slot: u8,
    steps: u32,
    tick: u32,
    reduce_only: bool,
) {
    let mut book = s.take_book(market).unwrap();
    book.rest(
        RestingOrderId::new(side, user, slot),
        steps,
        0,
        tick,
        0,
        reduce_only,
    )
    .unwrap();
    s.set_book(market, book);
}

pub fn rest(s: &mut State, user: u32, side: Side, steps: u32, tick: u32) {
    rest_in(s, M, user, side, 0, steps, tick, false);
}

/// A taker visit of `tick` in market 1.
pub fn take(s: &mut State, tick: u32, steps: u32) {
    let mut book = s.take_book(M).unwrap();
    book.take(tick, steps, 0).unwrap();
    s.set_book(M, book);
}

/// Plan 5's base position without its funding: Cross, long 2 at an entry of 75, leverage 10.
pub fn base_position() -> Position {
    Position {
        size: 2 * W,
        quote: -150 * W,
        last_funding: 0,
        leverage: 10,
        margin_mode: MarginMode::Cross,
        isolated_balance: 0,
    }
}

/// [`USER`] with the base position, a buy of 1 at 99 and a sell of 5 at 101 resting, gaps `(1, 0)` and
/// `collateral` stored.
pub fn base(collateral: i128) -> State {
    let mut s = state();
    s.set_position(M, USER, base_position());
    rest(&mut s, USER, Side::Buy, 1000, 990);
    rest(&mut s, USER, Side::Sell, 5000, 1010);
    s.seed_gaps(
        M,
        USER,
        Gaps {
            bid: W as u128,
            ask: 0,
        },
    );
    s.set_balance(USDC, USER, i(collateral));
    s
}

// Reference and record sides of the monitor's equality, shared by the record and monitor tests.

use risex_state::margin::Health;
use risex_views::{MarketTable, UnitVerdict, Verdict, market_row, record, sweep, verdicts};
use std::{collections::BTreeMap, path::Path};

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

/// Scales the mark of `market` in place by `num / den`: every input of the mark is.
pub fn scale_mark(state: &mut State, market: u16, num: u64, den: u64) {
    let scale = |x: U256| x * U256::from(num) / U256::from(den);
    let oracle = state.oracle_mut();
    let m = *oracle.market(market).unwrap();
    for feed in [m.index_feed, m.mark_feed].into_iter().flatten() {
        let feed = oracle.feed_mut(feed);
        feed.stork_value = I256::from_raw(scale(feed.stork_value.into_raw()));
        feed.fallback_price = scale(feed.fallback_price);
    }
    let m = oracle.market_mut(market);
    m.impact_bid = scale(m.impact_bid);
    m.impact_ask = scale(m.impact_ask);
    m.premium_ema = m.premium_ema * i128::from(num) / i128::from(den);
}

/// `state` after the mark of `market` has been scaled by `num / den`.
pub fn mark_scaled(state: &State, market: u16, num: u64, den: u64) -> State {
    let mut state = state.clone();
    scale_mark(&mut state, market, num, den);
    state
}

/// The replay fixture's state before its first block, and its blocks.
pub fn fixture() -> (State, Vec<risex_source::Block>) {
    let dir = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ));
    let (_, state) = risex_store::read(&dir.join("anchors/26946852.snap")).unwrap();
    let blocks = risex_log::Reader::open(dir)
        .unwrap()
        .blocks(26_946_853, 26_946_952)
        .map(|block| block.unwrap().to_block())
        .collect();
    (state, blocks)
}

/// Applies one block as a replay does.
pub fn apply_block(state: &mut State, block: &risex_source::Block) {
    state.begin_block(block.timestamp);
    for tx in &block.txs {
        state.apply_tx(&tx.logs);
        state.opened_markets();
        state.take_inexact();
    }
}

// A monitor in a test: one publisher and some shards called directly, in the order the loop would.

use risex_views::{At, Change, Publisher, Shard, Update};

pub struct Monitor {
    pub publisher: Publisher,
    pub shards: Vec<Shard>,
    changes: Vec<Change>,
    seq: u32,
    /// How many records [`Monitor::flush`] published.
    pub folds: usize,
}

fn route(shards: &mut [Shard], changes: &mut Vec<Change>, to: Option<usize>, update: Update) {
    match to {
        Some(shard) => shards[shard].apply(update, changes),
        None => {
            for shard in shards {
                shard.apply(update.clone(), changes);
            }
        }
    }
}

impl Monitor {
    /// Turns reporting on in `state` and publishes everything, with step B.
    pub fn start(state: &mut State, shards: usize) -> Self {
        Self::start_wake(state, shards, false)
    }

    /// [`Monitor::start`], with the thresholds of step C when `wake`.
    pub fn start_wake(state: &mut State, shards: usize, wake: bool) -> Self {
        state.report_touched(true);
        state.take_touched();
        let mut monitor = Self {
            publisher: Publisher::new(shards),
            shards: (0..shards).map(|_| Shard::with_wake(wake)).collect(),
            changes: Vec::new(),
            seq: 0,
            folds: 0,
        };
        let Self {
            publisher,
            shards,
            changes,
            ..
        } = &mut monitor;
        publisher.start(state, &mut |to, update| route(shards, changes, to, update));
        // What the start reports is the state's own, not a change.
        changes.clear();
        monitor
    }

    /// Publishes what the transaction just applied to `state` touched; the changes that came of it.
    pub fn after_tx(&mut self, state: &mut State, errors: bool) -> Vec<Change> {
        self.seq += 1;
        let at = At {
            block: 1,
            tx: self.seq,
        };
        let Self {
            publisher,
            shards,
            changes,
            ..
        } = self;
        publisher.after_tx(state, errors, at, &mut |to, update| {
            route(shards, changes, to, update)
        });
        std::mem::take(changes)
    }

    /// [`Monitor::after_tx`] for a transaction of `block`.
    pub fn after_tx_at(&mut self, state: &mut State, errors: bool, block: u64) -> Vec<Change> {
        self.seq += 1;
        let at = At {
            block,
            tx: self.seq,
        };
        let Self {
            publisher,
            shards,
            changes,
            ..
        } = self;
        publisher.after_tx(state, errors, at, &mut |to, update| {
            route(shards, changes, to, update)
        });
        std::mem::take(changes)
    }

    pub fn time_moved(&mut self, state: &State) -> Vec<Change> {
        let Self {
            publisher,
            shards,
            changes,
            ..
        } = self;
        publisher.time_moved(state, &mut |to, update| route(shards, changes, to, update));
        std::mem::take(changes)
    }

    pub fn rolled_back(&mut self, state: &State) -> Vec<Change> {
        let Self {
            publisher,
            shards,
            changes,
            ..
        } = self;
        publisher.rolled_back(state, &mut |to, update| route(shards, changes, to, update));
        std::mem::take(changes)
    }

    /// Notes what the transaction just applied to `state` touched, publishing nothing.
    pub fn note_tx(&mut self, state: &mut State, errors: bool, block: u64) {
        self.seq += 1;
        let at = At {
            block,
            tx: self.seq,
        };
        self.publisher.note_tx(state, errors, at);
    }

    /// Publishes what was noted since the last flush; the changes that came of it. `folds` counts the records
    /// it published.
    pub fn flush(&mut self, state: &State) -> Vec<Change> {
        let Self {
            publisher,
            shards,
            changes,
            folds,
            ..
        } = self;
        publisher.flush(state, &mut |to, update| {
            *folds += usize::from(matches!(update, Update::Record(_)));
            route(shards, changes, to, update);
        });
        std::mem::take(changes)
    }

    /// The units that are not healthy, over all shards, by `(user, market)`.
    pub fn units(&self) -> Vec<(u32, Option<u16>, Verdict)> {
        let mut units: Vec<_> = self.shards.iter().flat_map(Shard::units).collect();
        units.sort_unstable_by_key(|&(user, market, _)| (user, market));
        units
    }

    pub fn rechecks(&self) -> u64 {
        self.shards.iter().map(Shard::rechecks).sum()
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

/// Every market's published row equals the row of the state.
pub fn assert_rows(monitor: &Monitor, state: &State, at: &str) {
    for (market, _) in state.markets() {
        assert_eq!(
            monitor.publisher.row(market),
            risex_views::market_row(state, market).as_ref(),
            "market {market} {at}"
        );
    }
}

pub fn assert_equals_sweep(monitor: &Monitor, state: &State) {
    assert_units(&monitor.units(), &sweep_unhealthy(state), "");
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
