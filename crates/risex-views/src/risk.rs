//! An account's risk record: its inputs to the margin fold with the market-wide values left out, and the
//! verdicts a record gives against a table of those values.
//!
//! The split lets what grows with accounts (re-checking, thresholds) live apart from the state: a record
//! is gathered once from the state when its account changes, a [`MarketRow`] when a market's shared values
//! change, and [`verdicts`] joins them by the same `risex_state::margin` functions the views call.

use crate::{
    Unknown,
    account::{MarketLeg, gather, stored},
};
use alloy::primitives::{Address, I256, U256};
use risex_state::{
    gaps::Gaps,
    margin::{Facts, Health, MarketInput, balances, health, isolated, market_facts},
    position::{MarginMode, Position},
    sol::LibMarginTotals,
    state::State,
};
use serde::{Deserialize, Serialize};

/// `risex_state::margin::MarketInput` without the three market-wide fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegInput {
    /// The projected position, leverage already the effective one.
    pub position: Position,
    /// What the pending chunks realize.
    pub pnl: I256,
    /// Effective resting buy size, WAD.
    pub buy: U256,
    /// Effective resting sell size, WAD.
    pub sell: U256,
    /// Sum over the ordinary open orders of `floor(open size * price / 1e18)`.
    pub order_notional: U256,
    /// The stored resting gaps.
    pub gaps: Gaps,
}

/// One active market of an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leg {
    /// The market.
    pub market: u16,
    /// The position's margin mode, known also when the inputs are not: an Isolated leg is a unit of its own.
    pub margin_mode: MarginMode,
    /// The inputs, or the first thing about them the state does not know. Never [`Unknown::NoMark`]: the mark
    /// is joined from a [`MarketTable`].
    pub input: Result<LegInput, Unknown>,
}

/// One account's inputs to the fold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskRecord {
    /// The account's user id.
    pub user: u32,
    /// Its address, `Address::ZERO` when it is not registered.
    pub address: Address,
    /// Whether the account is one a full pass lists: a leg, or a non-zero balance in some token. An account
    /// that is not has no units.
    pub active: bool,
    /// Stored collateral, WAD. `None` when the sum overflows.
    pub stored: Option<I256>,
    /// Its active markets, ascending id: the markets where it has a position with a size or an order, and the
    /// markets without a book where it has a position. A market without a book is a leg of every account, but
    /// is not listed here: the table says which markets have none.
    pub legs: Vec<Leg>,
}

/// What one market contributes to every holder's fold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketRow {
    /// The market.
    pub market: u16,
    /// Its mark at the state's block time; `None` where the contract's views revert.
    pub mark: Option<U256>,
    /// Accumulated funding.
    pub accumulated_funding: i128,
    /// The maintenance-margin divisor, WAD.
    pub maintenance_margin_factor: U256,
    /// Whether the state mirrors the market's book. Without it the order sizes and pending fills of every
    /// account in the market are unknown.
    pub has_book: bool,
}

/// The market rows by market id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MarketTable {
    rows: Vec<Option<MarketRow>>,
    /// How many rows have no book.
    bookless: usize,
}

/// Where a unit stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// `balance >= margin`.
    Healthy,
    /// Below the margin and above the closeout threshold.
    Liquidatable,
    /// At or below the closeout threshold.
    Closeout,
    /// An input is unknown: the full pass reports no health for it.
    Unknown,
}

/// One risk unit's verdict. `(None, ..)` is the Cross unit, `(Some(market), ..)` an Isolated position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitVerdict {
    /// The Isolated position's market; `None` for the Cross unit.
    pub market: Option<u16>,
    /// Where the unit stands.
    pub verdict: Verdict,
    /// The unit's balance; `None` for [`Verdict::Unknown`].
    pub balance: Option<I256>,
    /// The unit's maintenance margin; `None` for [`Verdict::Unknown`].
    pub margin: Option<U256>,
}

impl MarketTable {
    /// An empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets or replaces a market's row.
    // shortcut: a vector indexed by market id, which is small and dense on this chain; an id near 65,535
    // would cost a few megabytes, so switch to a map if ids ever become sparse.
    pub fn set(&mut self, row: MarketRow) {
        let at = usize::from(row.market);
        if self.rows.len() <= at {
            self.rows.resize(at + 1, None);
        }
        let before = self.rows[at].replace(row);
        self.bookless += usize::from(!row.has_book);
        self.bookless -= usize::from(before.is_some_and(|before| !before.has_book));
    }

    /// The row of `market`, if the table has one.
    pub fn get(&self, market: u16) -> Option<&MarketRow> {
        self.rows.get(usize::from(market))?.as_ref()
    }

    /// One past the highest market id the table holds a row for.
    pub const fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether the table holds no row.
    pub const fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// Whether any market has no book.
    pub const fn has_bookless(&self) -> bool {
        self.bookless != 0
    }

    /// The markets the table holds no book for, ascending.
    pub fn bookless(&self) -> impl Iterator<Item = u16> + '_ {
        self.rows
            .iter()
            .flatten()
            .filter(|row| !row.has_book)
            .map(|row| row.market)
    }
}

/// The record of `user`: the inputs of its fold, gathered as the view gathers them.
///
/// Its legs are the markets where it has a position with a size or an order, found from the book's index of
/// owners and one lookup of a position per market.
pub fn record(state: &State, user: u32) -> RiskRecord {
    record_with(state, user, &mut Vec::new())
}

/// [`record`] with the list of the account's markets built in `markets`, which a caller that makes many
/// records keeps between them.
pub(crate) fn record_with(state: &State, user: u32, markets: &mut Vec<u16>) -> RiskRecord {
    markets.clear();
    markets.extend(state.markets().map(|(id, _)| id).filter(|&id| {
        state.position(id, user).size != 0
            || state.book(id).is_some_and(|book| book.has_orders(user))
    }));
    markets.sort_unstable();
    let legs: Vec<Leg> = markets
        .iter()
        .map(|&market| {
            let mut leg = MarketLeg {
                market,
                position: state.position(market, user),
                buy: U256::ZERO,
                sell: U256::ZERO,
                order_notional: U256::ZERO,
                facts: None,
                isolated: None,
                isolated_health: None,
                unknown: None,
            };
            // The book's running totals of the account's orders, not the loop over them: the full pass uses
            // the loop, and the two must agree.
            let input = gather(
                &mut leg,
                state,
                user,
                &|_, book| book.projected_chunks_in(user).ok(),
                true,
            );
            Leg {
                market,
                margin_mode: leg.position.margin_mode,
                input,
            }
        })
        .collect();
    RiskRecord {
        user,
        address: state.account(user).unwrap_or(Address::ZERO),
        active: !legs.is_empty()
            || state
                .balance_tokens()
                .any(|token| !state.balance(token, user).is_zero()),
        stored: stored(state, user),
        legs,
    }
}

/// What one leg contributes to its account's units, against one row of the table: what the shard keeps
/// per leg, so that a change of one leg is not the computation of them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegUnit {
    /// The leg's share of the Cross unit's totals; `None` when an input is unknown or the facts overflow,
    /// which makes the Cross unit unknown.
    pub facts: Option<Facts>,
    /// The leg's own unit when it is an Isolated position (unknown when its inputs are); `None` when it is
    /// not one.
    pub isolated: Option<UnitVerdict>,
}

/// What `leg` contributes against `table`: the only margin arithmetic of the verdicts.
pub fn leg_unit(leg: &Leg, table: &MarketTable) -> LegUnit {
    let isolated_mode = leg.margin_mode == MarginMode::Isolated;
    let unknown = LegUnit {
        facts: None,
        isolated: isolated_mode.then_some(UnitVerdict {
            market: Some(leg.market),
            ..UNKNOWN_CROSS
        }),
    };
    let Ok(input) = joined(leg, table) else {
        return unknown;
    };
    let Ok(facts) = market_facts(&input) else {
        return unknown;
    };
    let isolated = (isolated_mode && input.position.size != 0).then(|| {
        let own = isolated(&input)
            .ok()
            .and_then(|own| Some((own, health(own.balance, own.mm).ok()?)));
        own.map_or(
            UnitVerdict {
                market: Some(leg.market),
                ..UNKNOWN_CROSS
            },
            |(own, health)| UnitVerdict {
                market: Some(leg.market),
                verdict: verdict_of(health),
                balance: Some(own.balance),
                margin: Some(own.mm),
            },
        )
    });
    LegUnit {
        facts: Some(facts),
        isolated,
    }
}

/// The verdicts of a record against a table, by the functions the views use: the Cross unit first, then each
/// Isolated unit by ascending market. An account the full pass does not list has none.
///
/// A market without a book is a leg of every account and makes its Cross unit unknown, as in the full
/// pass; the legs of the record are only the markets the account is in.
pub fn verdicts(record: &RiskRecord, table: &MarketTable, out: &mut Vec<UnitVerdict>) {
    let units: Vec<LegUnit> = record.legs.iter().map(|leg| leg_unit(leg, table)).collect();
    verdicts_from(record, table, &units, out);
}

/// The verdicts of a record from what its legs contribute (`units[i]` is the contribution of `legs[i]`
/// against `table`): the sum of the facts in leg order, then the margin of the whole.
pub fn verdicts_from(
    record: &RiskRecord,
    table: &MarketTable,
    units: &[LegUnit],
    out: &mut Vec<UnitVerdict>,
) {
    debug_assert_eq!(units.len(), record.legs.len());
    if !record.active {
        return;
    }
    let cross_at = out.len();
    out.push(UNKNOWN_CROSS);
    // A short or long list of units is the caller's mistake, which the assertion above names in a debug
    // build: no partial sum is taken, and the Cross unit stays unknown.
    if units.len() != record.legs.len() {
        return;
    }
    // The sum of the legs' facts; `None` once a leg has none, or the sum overflows.
    let mut total = (table.bookless == 0).then(Facts::default);
    for unit in units {
        total = total.zip(unit.facts).and_then(|(mut sum, facts)| {
            LibMarginTotals::add(&mut sum, &facts).ok()?;
            Some(sum)
        });
        out.extend(unit.isolated);
    }
    let cross = total
        .zip(record.stored)
        .and_then(|(total, stored)| Some((balances(stored, &total).ok()?, total)))
        .and_then(|(balances, total)| {
            Some((
                balances.cross_balance,
                total.mm,
                health(balances.cross_balance, total.mm).ok()?,
            ))
        });
    if let Some((balance, margin, health)) = cross {
        out[cross_at] = UnitVerdict {
            market: None,
            verdict: verdict_of(health),
            balance: Some(balance),
            margin: Some(margin),
        };
    }
}

/// A unit with no verdict, the Cross one: what a unit is until its inputs are all known.
const UNKNOWN_CROSS: UnitVerdict = UnitVerdict {
    market: None,
    verdict: Verdict::Unknown,
    balance: None,
    margin: None,
};

const fn verdict_of(health: Health) -> Verdict {
    match health {
        Health::Healthy => Verdict::Healthy,
        Health::Liquidatable => Verdict::Liquidatable,
        Health::Closeout => Verdict::Closeout,
    }
}

/// The leg's inputs joined with its market's row: what `fill` has for the leg, or the first thing missing.
fn joined(leg: &Leg, table: &MarketTable) -> Result<MarketInput, Unknown> {
    let input = leg.input?;
    let row = table.get(leg.market).ok_or(Unknown::NoBook)?;
    if !row.has_book {
        return Err(Unknown::NoBook);
    }
    Ok(MarketInput {
        position: input.position,
        pnl: input.pnl,
        buy: input.buy,
        sell: input.sell,
        order_notional: input.order_notional,
        gaps: input.gaps,
        mark: row.mark.ok_or(Unknown::NoMark)?,
        accumulated_funding: row.accumulated_funding,
        maintenance_margin_factor: row.maintenance_margin_factor,
    })
}

/// The row of `market`; `None` when the state has no such market.
pub fn market_row(state: &State, market: u16) -> Option<MarketRow> {
    let config = state.market(market)?;
    Some(MarketRow {
        market,
        mark: state.prices(market).map(|prices| prices.mark),
        accumulated_funding: config.funding.accumulated,
        maintenance_margin_factor: config.maintenance_margin_factor,
        has_book: state.book(market).is_some(),
    })
}
