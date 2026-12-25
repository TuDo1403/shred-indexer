//! One account's margin, balances and health: the contract's portfolio fold (M§5.1, M§5.2) over the
//! mirrored positions, pending chunks, orders, gaps, marks and funding. The arithmetic is
//! `risex_state::margin`'s; this module only gathers its inputs.

use crate::row::{MarketRow, market_row};
use alloy::primitives::{Address, I256, U256};
use risex_state::{
    book::{Book, ProjectedChunk},
    gaps::Gaps,
    margin::{
        Balances, Facts, Health, Isolated, MarketInput, balances, health, isolated, market_facts,
    },
    math::MathError,
    position::{MarginMode, Position},
    projection::project,
    sol::LibMarginTotals,
    spot::SpotAmounts,
    state::State,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Why a number of a view is `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unknown {
    /// The market has no mark at the state's block time: the contract's views revert there.
    NoMark,
    /// The market has no order-book mirror, so the account's order sizes and pending fills are unknown.
    NoBook,
    /// The account's resting gaps are unknown and it has resting size, which the reserve multiplies.
    NoGaps,
    /// The pending chunks could not be projected onto the position, an Isolated position's credit is
    /// unknown, or the fold's arithmetic failed where the contract's would revert.
    Projection,
    /// An Isolated position's margin balance missed a maker credit the reducer could not compute, and
    /// nothing has set it since (`State::isolated_unknown`).
    Credit,
}

/// `risex_state::margin::MarketInput` without the four market-wide fields and the account's margin scale.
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
pub struct MarketLeg {
    /// The market.
    pub market: u16,
    /// The projected position with its effective leverage; the stored one when the projection is unknown.
    pub position: Position,
    /// Effective resting buy size, WAD, reduce-only orders included; 0 when the market has no book.
    pub buy: U256,
    /// Effective resting sell size, WAD.
    pub sell: U256,
    /// Sum over the ordinary open orders of `floor(open size * price / 1e18)` (M§5.7).
    pub order_notional: U256,
    /// What the market adds to the fold. `None` when an input is unknown.
    pub facts: Option<Facts>,
    /// The position's own balance and margins: only for an Isolated position with a size and a mark.
    pub isolated: Option<Isolated>,
    /// That balance against that maintenance margin.
    pub isolated_health: Option<Health>,
    /// The first input that is unknown, if any.
    pub unknown: Option<Unknown>,
}

impl MarketLeg {
    /// A leg of `market` with the stored position and nothing gathered yet.
    #[inline]
    pub fn new(state: &State, user: u32, market: u16) -> Self {
        leg_with(market, state.position(market, user))
    }
}

/// An account's margin numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountView {
    /// The account's user id.
    pub user: u32,
    /// Its active markets, ascending id.
    pub markets: Vec<MarketLeg>,
    /// Stored collateral, WAD. `None` when the sum overflows, where the contract's reverts.
    pub stored: Option<I256>,
    /// The fold's sums. `None` when any leg's facts are unknown.
    pub total: Option<Facts>,
    /// Total collateral, Cross balance and free Cross margin.
    pub balances: Option<Balances>,
    /// The Cross balance against the Cross maintenance margin.
    pub cross_health: Option<Health>,
}

/// The view of `user`, its active markets found by probing every market: those where its stored position
/// has a size or it holds an order. A pending chunk belongs to an order the book still holds, so it needs
/// no probe of its own. A market without a book is always a leg: the account's orders there cannot be
/// ruled out, and they would count in its margin.
///
/// Probes up to 256 order slots in every market and projects a copy of each active market's book; for
/// many accounts use [`crate::sweep`].
pub fn account_view(state: &State, user: u32) -> AccountView {
    view_of(&account_record(state, user), |market| {
        market_row(state, market)
    })
}

/// What an account's view needs from the state, apart from the markets' prices: the same legs `account_view`
/// lists, with what `gather` left in each. It is the part of a view that a stored history can keep per
/// account, and [`view_of`] joins it with the market rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    /// The account's user id.
    pub user: u32,
    /// Its address, if the state knows it.
    pub address: Option<Address>,
    /// Stored collateral, WAD. `None` when the sum overflows.
    pub stored: Option<I256>,
    /// Its margin scale (`State::maker_scale`); 0 = the full margin.
    pub margin_scale: u32,
    /// Its active markets and every market without a book, ascending id.
    pub legs: Vec<LegRecord>,
    /// Its spot tokens ([`spot_amounts`]).
    pub spot: Option<BTreeMap<Address, SpotAmounts>>,
}

/// One leg of an [`AccountRecord`]. A known leg holds only its [`LegInput`]: `gather` returns the same position,
/// buy, sell and order notional that it leaves in the [`MarketLeg`], so a second copy would only be bytes. A leg
/// with an unknown input holds what `gather` left in the leg before it failed, which the view still shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LegRecord {
    /// Every input is known.
    Known {
        /// The market.
        market: u16,
        /// The leg's inputs.
        input: LegInput,
    },
    /// The first input the state does not know is `why`.
    Unknown {
        /// The market.
        market: u16,
        /// The projected position, or the stored one when the projection is unknown.
        position: Position,
        /// Effective resting buy size, WAD.
        buy: U256,
        /// Effective resting sell size, WAD.
        sell: U256,
        /// Sum over the ordinary open orders of `floor(open size * price / 1e18)`.
        order_notional: U256,
        /// The unknown input.
        why: Unknown,
    },
}

impl LegRecord {
    /// The market.
    pub const fn market(&self) -> u16 {
        match self {
            Self::Known { market, .. } | Self::Unknown { market, .. } => *market,
        }
    }
}

/// The record of `user`: its markets chosen as [`account_view`] documents, gathered without the book's
/// running totals (the reference loop, as the view does).
pub fn account_record(state: &State, user: u32) -> AccountRecord {
    let mut markets: Vec<u16> = state
        .markets()
        .map(|(id, _)| id)
        .filter(|&id| {
            state.position(id, user).size != 0
                || state
                    .book(id)
                    .is_none_or(|book| book.user_orders(user).next().is_some())
        })
        .collect();
    markets.sort_unstable();
    let legs = markets
        .into_iter()
        .map(|market| {
            let mut leg = MarketLeg::new(state, user, market);
            let input = gather(
                &mut leg,
                state,
                user,
                &|_, book| book.projected_chunks_in(user).ok(),
                false,
            );
            match input {
                Ok(input) => LegRecord::Known { market, input },
                Err(why) => LegRecord::Unknown {
                    market,
                    position: leg.position,
                    buy: leg.buy,
                    sell: leg.sell,
                    order_notional: leg.order_notional,
                    why,
                },
            }
        })
        .collect();
    AccountRecord {
        user,
        address: state.account(user),
        stored: stored(state, user),
        margin_scale: state.maker_scale(user),
        legs,
        spot: spot_amounts(state, user),
    }
}

/// What the account holds and locks in spot, by token: empty when nothing. `None` when the state does not follow spot
/// or an error dropped one of its books.
pub fn spot_amounts(state: &State, user: u32) -> Option<BTreeMap<Address, SpotAmounts>> {
    state.spot()?.amounts(user).ok()
}

/// The accounts a full pass lists: with a non-zero balance, a position with a size, or an order. Ascending.
pub fn active_users(state: &State) -> Vec<u32> {
    let mut users: Vec<u32> = state
        .balances()
        .filter(|(_, balance)| !balance.is_zero())
        .map(|((_, user), _)| user)
        .collect();
    users.extend(
        state
            .positions()
            .filter(|(_, position)| position.size != 0)
            .map(|((_, user), _)| user),
    );
    for (_, book) in state.books() {
        users.extend(book.orders().map(|(id, _)| id.owner()));
    }
    users.sort_unstable();
    users.dedup();
    users
}

/// The view of a record against the market rows of its point in time: `row` gives a market's row, `None`
/// for a market the state does not have. The same arithmetic as [`account_view`] over the state.
pub fn view_of(record: &AccountRecord, row: impl Fn(u16) -> Option<MarketRow>) -> AccountView {
    let legs = record
        .legs
        .iter()
        .map(|leg| {
            let mut out = new_leg_of(leg.market());
            match leg {
                LegRecord::Known { input, .. } => {
                    (out.position, out.buy, out.sell, out.order_notional) =
                        (input.position, input.buy, input.sell, input.order_notional);
                    let row = row(leg.market());
                    out.unknown =
                        finish_leg(&mut out, input, record.margin_scale, row.as_ref()).err();
                }
                LegRecord::Unknown {
                    position,
                    buy,
                    sell,
                    order_notional,
                    why,
                    ..
                } => {
                    (out.position, out.buy, out.sell, out.order_notional) =
                        (*position, *buy, *sell, *order_notional);
                    out.unknown = Some(*why);
                }
            }
            out
        })
        .collect();
    assemble(record.user, legs, record.stored)
}

/// The view of `user` over `markets`, its active markets and every market without a book in ascending order, with
/// the source of the user's pending chunks in a market given: `None` when they cannot be projected. The sweep passes
/// chunks it projected once per book.
pub(crate) fn fold_with<'s>(
    state: &'s State,
    user: u32,
    markets: &[u16],
    chunks: impl Fn(u16, &'s Book) -> Option<&'s [ProjectedChunk]>,
    running_totals: bool,
) -> AccountView {
    let scale = state.maker_scale(user);
    let legs: Vec<MarketLeg> = markets
        .iter()
        .map(|&market| {
            let mut leg = MarketLeg::new(state, user, market);
            leg.unknown = fill(&mut leg, state, user, scale, &chunks, running_totals).err();
            leg
        })
        .collect();
    assemble(user, legs, stored(state, user))
}

/// A leg of `market` with nothing in it.
fn new_leg_of(market: u16) -> MarketLeg {
    leg_with(market, Position::default())
}

/// A leg of `market` holding `position`, with nothing else in it.
#[inline]
const fn leg_with(market: u16, position: Position) -> MarketLeg {
    MarketLeg {
        market,
        position,
        buy: U256::ZERO,
        sell: U256::ZERO,
        order_notional: U256::ZERO,
        facts: None,
        isolated: None,
        isolated_health: None,
        unknown: None,
    }
}

/// The fold's sums over the legs, and the balances and health they give with `stored`.
fn assemble(user: u32, legs: Vec<MarketLeg>, stored: Option<I256>) -> AccountView {
    let total = legs.iter().try_fold(Facts::default(), |mut total, leg| {
        LibMarginTotals::add(&mut total, &leg.facts?).ok()?;
        Some(total)
    });
    let balances = stored
        .zip(total.as_ref())
        .and_then(|(stored, total)| balances(stored, total).ok());
    AccountView {
        user,
        markets: legs,
        stored,
        total,
        balances,
        cross_health: balances
            .zip(total)
            .and_then(|(balances, total)| health(balances.cross_balance, total.mm).ok()),
    }
}

/// The account's stored collateral: the sum of its WAD balances over the tokens, at par.
///
/// @sol src/protocols/collateral/extensions/CollateralPerps.sol:89 getStoredTotalTokenBalanceInUSDCByUserId
/// Diverges: sums every token with a balance where the contract reads USDC's alone (before v0.1.32 it walked its
/// supported tokens). The two differ only for a balance in another token, and no other was ever collateral on
/// mainnet.
pub fn stored(state: &State, user: u32) -> Option<I256> {
    state.balance_tokens().try_fold(I256::ZERO, |sum, token| {
        sum.checked_add(state.balance(token, user))
    })
}

/// The leg's inputs that do not depend on a market-wide value (the mark, the accumulated funding, the
/// maintenance factor): filled into `leg` as far as the state knows them, and returned when it knows them
/// all. The error is the first input it does not know. A record is gathered by this too, so that a record
/// and a view cannot disagree about a leg.
pub fn gather<'s>(
    leg: &mut MarketLeg,
    state: &'s State,
    user: u32,
    chunks: &impl Fn(u16, &'s Book) -> Option<&'s [ProjectedChunk]>,
    running_totals: bool,
) -> Result<LegInput, Unknown> {
    let math = |_: MathError| Unknown::Projection;
    let stored = leg.position;
    let market = state.market(leg.market).ok_or(Unknown::NoBook)?;
    if leg.position.leverage == 0 {
        leg.position.leverage = market.max_leverage;
    }
    let book = state.book(leg.market).ok_or(Unknown::NoBook)?;

    let step = U256::from(book.step_size());
    // The user's resting steps by side and the notional of its ordinary orders: the book's running totals
    // where the caller asks for them and they are exact, else the loop over the user's orders, which stays
    // the reference (the views and the full pass use it, so that the monitor's records are compared with it).
    let resting = running_totals
        .then(|| book.resting_totals(user))
        .flatten()
        .map_or_else(|| book.resting_totals_from_scratch(user), Ok)
        .map_err(math)?;
    leg.order_notional = resting.notional;
    leg.buy = U256::from(resting.buy_steps) * step;
    leg.sell = U256::from(resting.sell_steps) * step;

    let gaps = state.gaps(leg.market, user);
    let chunks = chunks(leg.market, book).ok_or(Unknown::Projection)?;
    let projected = project(
        stored,
        chunks,
        book.step_size(),
        book.step_price(),
        market.max_leverage,
        gaps,
        state.isolated_release(),
    )
    .map_err(math)?;
    if projected.credit_unknown {
        return Err(Unknown::Projection);
    }
    leg.position = projected.position;
    // The size is right and the margin balance is not: nothing that reads it is given.
    if stored.margin_mode == MarginMode::Isolated && state.isolated_unknown(leg.market, user) {
        return Err(Unknown::Credit);
    }

    let gaps = match gaps {
        Some(gaps) => gaps,
        // The reserve multiplies each gap by the resting size on its side.
        None if leg.buy.is_zero() && leg.sell.is_zero() => Gaps::default(),
        None => return Err(Unknown::NoGaps),
    };
    Ok(LegInput {
        position: leg.position,
        pnl: projected.pnl,
        buy: leg.buy,
        sell: leg.sell,
        order_notional: leg.order_notional,
        gaps,
    })
}

/// Fills `leg` as far as the state knows its inputs; the error is the first input it does not know.
fn fill<'s>(
    leg: &mut MarketLeg,
    state: &'s State,
    user: u32,
    margin_scale: u32,
    chunks: &impl Fn(u16, &'s Book) -> Option<&'s [ProjectedChunk]>,
    running_totals: bool,
) -> Result<(), Unknown> {
    let input = gather(leg, state, user, chunks, running_totals)?;
    let market = state.market(leg.market).ok_or(Unknown::NoBook)?;
    // `gather` found the book, so the row has one: and `market_row` would look it up again, for each leg of a sweep.
    let row = MarketRow {
        market: leg.market,
        mark: state.prices(leg.market).map(|prices| prices.mark),
        accumulated_funding: market.funding.accumulated,
        maintenance_margin_factor: market.maintenance_margin_factor,
        has_book: true,
        trading_halted: state.oracle().trading_halted(leg.market),
    };
    finish_leg(leg, &input, margin_scale, Some(&row))
}

/// The leg's inputs joined with its account's margin scale and its market's row, in the order the contract's views
/// would fail: no row, or a row without a book, is `NoBook`; no mark is `NoMark`. The views, the records and the
/// monitor's shards all join here, so that the order of the unknowns exists once.
#[inline]
pub fn join_row(
    input: &LegInput,
    margin_scale: u32,
    row: Option<&MarketRow>,
) -> Result<MarketInput, Unknown> {
    let row = row.filter(|row| row.has_book).ok_or(Unknown::NoBook)?;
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
        margin_scale,
        trading_halted: row.trading_halted,
    })
}

/// The rest of a leg once its inputs are gathered: the market's row joined with them ([`join_row`]). The view
/// over the state and the view over a record both end here, so the leg's arithmetic exists once.
fn finish_leg(
    leg: &mut MarketLeg,
    input: &LegInput,
    margin_scale: u32,
    row: Option<&MarketRow>,
) -> Result<(), Unknown> {
    let math = |_: MathError| Unknown::Projection;
    let input = join_row(input, margin_scale, row)?;
    leg.facts = Some(market_facts(&input).map_err(math)?);
    if leg.position.margin_mode == MarginMode::Isolated && leg.position.size != 0 {
        let own = isolated(&input).map_err(math)?;
        leg.isolated_health = Some(health(own.balance, own.mm).map_err(math)?);
        leg.isolated = Some(own);
    }
    Ok(())
}
