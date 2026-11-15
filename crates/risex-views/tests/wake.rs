//! Step C: a shard that wakes only the accounts a mark move can have changed gives the units of step B, which
//! are the units of the verdicts, after every update.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, I256, U256};
use risex_state::{
    gaps::Gaps,
    position::{MarginMode, Position},
};
use risex_views::{
    Leg, LegInput, MarketRow, MarketTable, RiskRecord, Shard, Update, Verdict, verdicts,
};

const W: i128 = 1_000_000_000_000_000_000;

fn u(x: i128) -> U256 {
    U256::from(x)
}

fn leg(market: u16, size: i128, entry: i128, mode: MarginMode, orders: (i128, i128)) -> Leg {
    Leg {
        market,
        margin_mode: mode,
        input: Ok(LegInput {
            position: Position {
                size,
                // `size * entry / 1e18` does not fit an i128 at these sizes.
                quote: -i128::try_from(
                    I256::try_from(size).unwrap() * I256::try_from(entry).unwrap()
                        / I256::try_from(W).unwrap(),
                )
                .unwrap(),
                last_funding: 0,
                leverage: 10,
                margin_mode: mode,
                isolated_balance: if mode == MarginMode::Isolated {
                    (30 * W) as u128
                } else {
                    0
                },
            },
            pnl: I256::ZERO,
            buy: u(orders.0),
            sell: u(orders.1),
            order_notional: U256::ZERO,
            gaps: Gaps::default(),
        }),
    }
}

fn record(user: u32, stored: i128, legs: Vec<Leg>) -> RiskRecord {
    RiskRecord {
        user,
        address: Address::ZERO,
        active: true,
        stored: Some(I256::try_from(stored).unwrap()),
        legs,
    }
}

fn row(market: u16, mark: Option<i128>, factor: i128) -> MarketRow {
    MarketRow {
        market,
        mark: mark.map(u),
        accumulated_funding: 0,
        maintenance_margin_factor: u(factor),
        has_book: true,
    }
}

/// Steps B and C side by side over the same updates, and the verdicts they must both equal.
struct Pair {
    b: Shard,
    c: Shard,
    records: Vec<RiskRecord>,
    table: MarketTable,
    sink: Vec<risex_views::Change>,
}

impl Pair {
    fn new() -> Self {
        Self {
            b: Shard::with_wake(false),
            c: Shard::with_wake(true),
            records: Vec::new(),
            table: MarketTable::new(),
            sink: Vec::new(),
        }
    }

    fn apply(&mut self, update: Update) {
        self.b.apply(update.clone(), &mut self.sink);
        self.c.apply(update, &mut self.sink);
    }

    fn market(&mut self, row: MarketRow) {
        self.table.set(row);
        self.apply(Update::Market(row));
    }

    fn record(&mut self, record: RiskRecord) {
        self.records.retain(|held| held.user != record.user);
        self.records.push(record.clone());
        self.apply(Update::Record(record));
    }

    /// Commits, and asserts that C equals B equals the verdicts.
    fn commit(&mut self, at: &str) {
        self.apply(Update::Commit);
        let mut want = Vec::new();
        let mut out = Vec::new();
        for record in &self.records {
            out.clear();
            verdicts(record, &self.table, &mut out);
            want.extend(
                out.iter()
                    .filter(|unit| unit.verdict != Verdict::Healthy)
                    .map(|unit| (record.user, unit.market, unit.verdict)),
            );
        }
        want.sort_unstable_by_key(|&(user, market, _)| (user, market));
        assert_eq!(self.b.units(), want, "step B, {at}");
        assert_eq!(self.c.units(), want, "step C, {at}");
    }

    const fn woken(&self) -> (u64, u64) {
        (self.b.rechecks(), self.c.rechecks())
    }
}

/// Long 10 at an entry of 100, mark 100, factor 75: the margin is 13.33 and the balance is the collateral
/// plus the unrealized profit. `slack` above the margin.
fn near_the_line(slack: i128) -> RiskRecord {
    let margin = (10 * W * 100 + 75 - 1) / 75;
    record(
        1,
        margin + slack,
        vec![leg(1, 10 * W, 100 * W, MarginMode::Cross, (0, 0))],
    )
}

fn started(records: Vec<RiskRecord>, rows: Vec<MarketRow>) -> Pair {
    let mut pair = Pair::new();
    for row in rows {
        pair.market(row);
    }
    for record in records {
        pair.record(record);
    }
    pair.commit("start");
    pair
}

#[test]
fn a_small_move_wakes_fewer_accounts_than_step_b_rechecks() {
    // 200 accounts with 50 in slack each, far from the line, and one mark that ticks by 0.01 %.
    let records = (0..200)
        .map(|user| {
            let mut r = near_the_line(50 * W * 1_000);
            r.user = user;
            r
        })
        .collect();
    let mut pair = started(records, vec![row(1, Some(100 * W), 75 * W)]);
    let before = pair.woken();
    pair.market(row(1, Some(100 * W + W / 10_000), 75 * W));
    pair.commit("tick");
    let after = pair.woken();
    assert_eq!(after.0 - before.0, 200, "step B re-checks every holder");
    assert_eq!(after.1 - before.1, 0, "step C wakes none of them");
}

#[test]
fn a_move_up_and_back_still_wakes() {
    let mut pair = started(
        vec![near_the_line(3 * W)],
        vec![row(1, Some(100 * W), 75 * W)],
    );
    let mut mark = 100 * W;
    for (i, percent) in [5, -5, -5, -5, 20, -20, -20].into_iter().enumerate() {
        mark += mark * percent / 100;
        pair.market(row(1, Some(mark), 75 * W));
        pair.commit(&format!("move {i} to {mark}"));
    }
}

#[test]
fn a_zero_sensitivity_leg_registers_nothing() {
    // Market 2: no size and no orders, so the account is not exposed to its mark.
    let legs = vec![
        leg(1, 10 * W, 100 * W, MarginMode::Cross, (0, 0)),
        leg(2, 0, 100 * W, MarginMode::Cross, (0, 0)),
    ];
    let margin = (10 * W * 100 + 74) / 75;
    let mut pair = started(
        vec![record(1, margin + 500 * W, legs)],
        vec![row(1, Some(100 * W), 75 * W), row(2, Some(100 * W), 75 * W)],
    );
    let before = pair.woken().1;
    for mark in [101, 90, 150, 100] {
        pair.market(row(2, Some(mark * W), 75 * W));
        pair.commit("market 2 moves");
    }
    assert_eq!(
        pair.woken().1,
        before,
        "a market the account is not exposed to woke it"
    );
}

#[test]
fn a_zero_slack_unit_wakes_on_any_move() {
    let mut pair = started(vec![near_the_line(0)], vec![row(1, Some(100 * W), 75 * W)]);
    let before = pair.woken().1;
    pair.market(row(1, Some(100 * W - 1), 75 * W));
    pair.commit("one unit down");
    assert_eq!(pair.woken().1, before + 1);
    assert_eq!(pair.c.units().len(), pair.b.units().len());
}

#[test]
fn rounding_cannot_hide_a_crossing() {
    // One unit above the margin, and the mark falls one raw unit at a time past the line.
    let mut pair = started(vec![near_the_line(1)], vec![row(1, Some(100 * W), 75 * W)]);
    let mut mark = 100 * W;
    for step in 0..40 {
        mark -= W / 20;
        pair.market(row(1, Some(mark), 75 * W));
        pair.commit(&format!("step {step}"));
    }
    assert!(!pair.c.units().is_empty());
}

#[test]
fn an_unhealthy_unit_is_always_rechecked() {
    let mut pair = started(vec![near_the_line(-W)], vec![row(1, Some(100 * W), 75 * W)]);
    assert_eq!(pair.c.units().len(), 1);
    let before = pair.woken().1;
    pair.market(row(1, Some(100 * W + 1), 75 * W));
    pair.commit("a tick");
    assert_eq!(pair.woken().1, before + 1);
}

#[test]
fn a_stale_entry_is_skipped() {
    let mut pair = started(
        vec![near_the_line(2 * W)],
        vec![row(1, Some(100 * W), 75 * W)],
    );
    // The account is re-published far from the line: the entry registered for it before is stale.
    pair.record(near_the_line(5_000 * W));
    pair.commit("re-published");
    let before = pair.woken().1;
    pair.market(row(1, Some(99 * W), 75 * W));
    pair.commit("a move that would have woken the old entry");
    assert_eq!(pair.woken().1, before, "a stale entry woke the account");
}

#[test]
fn a_mark_that_disappears_and_comes_back_is_checked() {
    let mut pair = started(
        vec![near_the_line(2 * W)],
        vec![row(1, Some(100 * W), 75 * W)],
    );
    pair.market(row(1, None, 75 * W));
    pair.commit("no mark");
    assert_eq!(pair.c.units().len(), 1);
    pair.market(row(1, Some(100 * W), 75 * W));
    pair.commit("mark back");
    assert!(pair.c.units().is_empty());
}

#[test]
fn rounding_matters_for_a_dust_position() {
    // A size of one raw unit: a whole dollar of mark is one raw unit of balance, so the rounding of the
    // two terms is as large as the slack. Marks of every fraction of a dollar are walked down and up.
    for slack in 0..12 {
        let legs = vec![leg(1, 1, 100 * W, MarginMode::Cross, (0, 0))];
        let mut pair = started(
            vec![record(1, 2 + slack, legs)],
            vec![row(1, Some(100 * W), 75 * W)],
        );
        let mut mark = 100 * W;
        for (i, step) in std::iter::repeat_n(-W / 7, 60)
            .chain(std::iter::repeat_n(W / 5, 40))
            .chain(std::iter::repeat_n(-W / 3, 40))
            .enumerate()
        {
            mark += step;
            pair.market(row(1, Some(mark), 75 * W));
            pair.commit(&format!("slack {slack}, step {i}, mark {mark}"));
        }
    }
}

#[test]
fn the_thresholds_of_an_account_checked_again_and_again_do_not_pile_up() {
    // Far from the line, so that no mark move ever reaches an entry: only compaction can remove them.
    let mut pair = started(
        vec![near_the_line(5_000 * W)],
        vec![row(1, Some(100 * W), 75 * W)],
    );
    for _ in 0..5_000 {
        pair.record(near_the_line(5_000 * W));
        pair.commit("republished");
    }
    assert!(
        pair.c.wake_entries() < 2_200,
        "{} entries held",
        pair.c.wake_entries()
    );
}

/// A small generator, seeded: no dependency, the same cases on every run.
struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    const fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn between(&mut self, low: i128, high: i128) -> i128 {
        let span = u128::try_from(high - low + 1).unwrap();
        let random = (u128::from(self.next()) << 64) | u128::from(self.next());
        low + i128::try_from(random % span).unwrap()
    }
}

/// One random population and a random walk of marks, compared after every commit.
fn property_case(seed: u64, steps: usize) {
    let mut rng = Rng(seed | 1);
    let markets = 1 + rng.below(6) as u16;
    let mut marks: Vec<Option<i128>> = (0..markets)
        .map(|_| Some(rng.between(20, 500) * W))
        .collect();
    let factors: Vec<i128> = (0..markets).map(|_| rng.between(20, 150) * W).collect();
    let rows = |marks: &[Option<i128>]| -> Vec<MarketRow> {
        marks
            .iter()
            .enumerate()
            .map(|(i, mark)| row(i as u16 + 1, *mark, factors[i]))
            .collect()
    };
    let mut pair = Pair::new();
    for r in rows(&marks) {
        pair.market(r);
    }
    let accounts = 1 + rng.below(8) as u32;
    let make = |rng: &mut Rng, user: u32, pair: &Pair, marks: &[Option<i128>]| {
        let mut held: Vec<u16> = (1..=markets).collect();
        let count = 1 + rng.below(u64::from(markets).min(6)) as usize;
        let mut legs = Vec::new();
        for _ in 0..count {
            let market = held.swap_remove(rng.below(held.len() as u64) as usize);
            let mode = if rng.below(4) == 0 {
                MarginMode::Isolated
            } else {
                MarginMode::Cross
            };
            let size = rng.between(-20, 20) * W / 4;
            let entry = marks[usize::from(market) - 1].unwrap_or(100 * W);
            let orders = (
                rng.between(0, 5) * W / 2 * i128::from(rng.below(2) == 0),
                rng.between(0, 5) * W / 2 * i128::from(rng.below(2) == 0),
            );
            legs.push(leg(market, size, entry, mode, orders));
        }
        legs.sort_by_key(|leg| leg.market);
        // Collateral that puts the account near the line, wherever it started.
        let base = record(user, 0, legs.clone());
        let mut out = Vec::new();
        verdicts(&base, &pair.table, &mut out);
        let cross = out.iter().find(|unit| unit.market.is_none());
        let stored = cross
            .and_then(|unit| Some(I256::try_from(unit.margin?).ok()? - unit.balance?))
            .and_then(|gap| i128::try_from(gap).ok())
            .map_or(0, |gap| gap + rng.between(-W, 40 * W));
        record(user, stored, legs)
    };
    for user in 0..accounts {
        let r = make(&mut rng, user, &pair, &marks);
        pair.record(r);
    }
    pair.commit(&format!("seed {seed}: start"));
    for step in 0..steps {
        match rng.below(10) {
            0 => {
                let user = rng.below(u64::from(accounts)) as u32;
                let r = make(&mut rng, user, &pair, &marks);
                pair.record(r);
            }
            1 => {
                let market = rng.below(u64::from(markets)) as usize;
                marks[market] = if marks[market].is_some() {
                    None
                } else {
                    Some(rng.between(20, 500) * W)
                };
                pair.market(rows(&marks)[market]);
            }
            _ => {
                for _ in 0..1 + rng.below(3) {
                    let market = rng.below(u64::from(markets)) as usize;
                    if let Some(mark) = marks[market] {
                        // Mostly ticks, sometimes a jump, up and down alike.
                        let basis = if rng.below(6) == 0 { 3_000 } else { 60 };
                        let moved = mark + mark * rng.between(-basis, basis) / 10_000;
                        marks[market] = Some(moved.max(1));
                        pair.market(rows(&marks)[market]);
                    }
                }
            }
        }
        pair.commit(&format!("seed {seed}, step {step}"));
    }
}

#[test]
fn step_c_equals_step_b_and_the_verdicts_on_random_populations() {
    for seed in 0..1_500u64 {
        property_case(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), 40);
    }
}

#[test]
#[ignore = "20,000 cases: run with `cargo test --release -p risex-views --test wake -- --ignored`"]
fn step_c_equals_step_b_and_the_verdicts_on_20000_random_populations() {
    for seed in 0..20_000u64 {
        property_case(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), 60);
    }
}
