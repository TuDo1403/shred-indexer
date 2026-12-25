//! The perps protocol's part of the state: markets, positions, order-book mirrors, fee tiers, resting gaps and
//! the transaction-scoped accumulators of a placement, with the writes to them that are reported.
//!
//! Its handlers are methods of [`Perps`], one file for each family of events: `orders`, `fills`, `markets`. A
//! handler gets the shared part as `&mut Shared` beside `self`, and reaches the registry, the balances, the oracle
//! and the touched report only through it. `State::apply` is the one `match` that says which part owns an event.

pub mod gaps;
pub mod margin;
pub mod position;
pub mod projection;
pub mod taker;

mod fills;
mod markets;
mod orders;

pub use markets::ISOLATED_RELEASE_FROM;
pub(crate) use orders::TakerFill;

use crate::{
    HashMap,
    book::Book,
    derived::Derived,
    gaps::{GapBook, Gaps},
    ids::{Side, WideOrderId},
    position::Position,
    reduce::{Inexact, ReduceError},
    shared::Shared,
    state::{FeeTier, Market},
    touched::Report,
    wire::ordered_map,
};
use alloy::primitives::{Address, I256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// What one fill realized and released from an Isolated position it partly reduced ([`Perps::take_back`]).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct Release {
    pub(crate) market: u16,
    pub(crate) user: u32,
    /// The taker placement that filled; `None` for the maker of an OTC match.
    pub(crate) order: Option<WideOrderId>,
    pub(crate) pnl: I256,
    pub(crate) margin: u128,
}

/// What the perps protocol holds, and the writes to it that are reported (see the module header).
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Perps {
    #[serde(serialize_with = "ordered_map")]
    pub(crate) markets: HashMap<u16, Market>,
    #[serde(serialize_with = "ordered_map")]
    pub(crate) positions: HashMap<(u16, u32), Position>,
    // Fee tiers of the perps protocol. No fill formula reads them: the fees charged are in the fill events.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) fee_tiers: HashMap<u32, FeeTier>,
    #[serde(serialize_with = "ordered_map")]
    pub(crate) relayer_fee_tiers: HashMap<Address, FeeTier>,
    #[serde(serialize_with = "ordered_map")]
    pub(crate) market_fee_tiers: HashMap<u16, FeeTier>,
    pub(crate) default_maker_fee: i16,
    pub(crate) default_taker_fee: i16,
    /// The growth discount of each market that has one, parts per million (contracts v0.1.33): it scales the tier
    /// rates of a new order, whose events carry the scaled rates. The taker side also has a floor, the fee
    /// envelope's, which is not held: the tiers and this do not give a new order's taker rate by themselves.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) growth_discounts: HashMap<u16, u32>,
    /// Order-book mirrors, for the markets that have one. A market without one is reduced from the fill
    /// events alone.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) books: HashMap<u16, Book>,
    pub(crate) inexact: Vec<(u16, u32, Inexact)>,
    /// What is known of the accounts' resting gaps.
    pub(crate) gaps: GapBook,
    /// `(market, user)` of the Isolated positions whose margin balance missed a maker credit
    /// ([`Inexact::IsolatedMakerCredit`]): unknown until an event or a seed sets it. Unlike `inexact`, not
    /// cleared by reading. Ordered, so that its encoding is the same on every run.
    pub(crate) isolated_unknown: BTreeSet<(u16, u32)>,
    /// Sides on which a `CancelOrder` of this transaction took open steps from an account's own order,
    /// `(market, user, side)`: the sizes a later placement of that account was admitted with may have
    /// included them (M§4.5). Transaction-scoped.
    pub(crate) own_cancels: Vec<(u16, u32, Side)>,
    /// Taker placements whose levels have been seen but whose `PlaceOrder` has not. Transaction-scoped.
    pub(crate) taker_fills: Vec<TakerFill>,
    /// Shorts a taker placement of this transaction bought exactly to zero, `(market, user)`: the contract
    /// settled those in slices. Transaction-scoped; read by `Liquidate`.
    pub(crate) sliced_closes: Vec<(u16, u32)>,
    /// Orders a reduce-only adjustment of this transaction removed, `(market, raw resting id)`: the one
    /// case where the contract then emits a `CancelOrder` for an order that is already gone.
    /// Transaction-scoped.
    pub(crate) adjust_removed: Vec<(u16, u64)>,
    /// Markets an `OpenMarket` event created, until `State::opened_markets` reads them: their grid is
    /// the event's and has not been confirmed against the order book's.
    pub(crate) opened_markets: Vec<u16>,
    /// Whether a voluntary fill that partly reduces an Isolated position settles the closed slice: false until the
    /// perps manager runs contracts v0.1.32 ([`Perps::upgraded`]), true from there on.
    pub(crate) isolated_release: bool,
    /// The margin scales of the trusted makers by user id, parts per million: only those below the full margin
    /// (contracts v0.1.32).
    #[serde(serialize_with = "ordered_map")]
    pub(crate) maker_scales: HashMap<u32, u32>,
    /// What the fills of this transaction released from partly reduced Isolated positions, in log order.
    /// Transaction-scoped; read by `Liquidate` and `ADL`, whose fills release nothing.
    pub(crate) releases: Vec<Release>,
    /// The gaps [`Perps::forget_gaps`] discarded, `(market, user, gaps)`, while a caller asked: what a settling
    /// of the account from storage falls back on when the slot was not written. Not state, like `touch`.
    #[serde(skip)]
    pub(crate) forgotten: Report<Vec<(u16, u32, Gaps)>>,
    /// Each user's candidate markets, built when first asked (see `State::user_markets`). Derived: not
    /// encoded, not compared, and a clone starts without it.
    #[serde(skip)]
    pub(crate) user_markets: Derived<HashMap<u32, Vec<u16>>>,
}

impl Perps {
    /// A user's position in a market; the default (flat) position when none is stored.
    pub(crate) fn position(&self, market: u16, user: u32) -> Position {
        self.positions
            .get(&(market, user))
            .copied()
            .unwrap_or_default()
    }

    /// The account's resting gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub(crate) fn gaps(&self, market: u16, user: u32) -> Option<Gaps> {
        self.gaps.get(market, user)
    }

    /// Seeds or replaces a market.
    pub(crate) fn set_market(&mut self, shared: &mut Shared, id: u16, m: Market) {
        shared.touch_market(id);
        self.markets.insert(id, m);
    }

    /// Gives a market an order-book mirror, seeded as of the state's block. A book it replaces is dropped as
    /// [`Perps::drop_book`] drops one: its owners are reported.
    pub(crate) fn set_book(&mut self, shared: &mut Shared, market: u16, book: Book) {
        shared.touch_market(market);
        if let Some(by_user) = self.user_markets.built_mut() {
            for owner in book.owners() {
                note(by_user, owner, market);
            }
        }
        if let Some(old) = self.books.insert(market, book) {
            shared.touch_users(old.owners());
        }
    }

    /// Removes the market's book. Every holder's legs in the market change with it: the market is reported, and
    /// so is each owner of an order in it, since the orders are gone from a fresh record (for one whose leg was
    /// only that order, the whole leg).
    pub(crate) fn drop_book(&mut self, shared: &mut Shared, market: u16) -> Option<Book> {
        shared.touch_market(market);
        let book = self.books.remove(&market)?;
        shared.touch_users(book.owners());
        Some(book)
    }

    /// Seeds or replaces a position, which makes it exact again.
    pub(crate) fn set_position(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        p: Position,
    ) {
        self.write_position(shared, market, user, p);
        self.inexact.retain(|(m, u, _)| (*m, *u) != (market, user));
        self.set_isolated_unknown(shared, market, user, false);
    }

    /// Every position write goes through here or [`Perps::position_mut`], so that it is reported.
    pub(crate) fn write_position(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        p: Position,
    ) {
        shared.touch_user(user);
        self.note_user_market(market, user);
        self.positions.insert((market, user), p);
    }

    /// The position to change in place, stored flat if there is none.
    pub(crate) fn position_mut(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
    ) -> &mut Position {
        shared.touch_user(user);
        self.note_user_market(market, user);
        self.positions.entry((market, user)).or_default()
    }

    /// Marks the Isolated position's margin balance unknown, or known again.
    pub(crate) fn set_isolated_unknown(
        &mut self,
        shared: &mut Shared,
        market: u16,
        user: u32,
        unknown: bool,
    ) {
        shared.touch_user(user);
        if unknown {
            self.isolated_unknown.insert((market, user));
        } else {
            self.isolated_unknown.remove(&(market, user));
        }
    }

    /// Seeds one account's resting gaps, read from storage.
    pub(crate) fn seed_gaps(&mut self, shared: &mut Shared, market: u16, user: u32, gaps: Gaps) {
        shared.touch_user(user);
        self.gaps.seed(market, user, gaps);
    }

    /// Forgets one account's gaps: a write to them could not be computed.
    pub(crate) fn forget_gaps(&mut self, shared: &mut Shared, market: u16, user: u32) {
        shared.touch_user(user);
        if self.forgotten.on
            && let Some(known) = self.gaps.get(market, user)
        {
            self.forgotten.lists.push((market, user, known));
        }
        self.gaps.set_unknown(market, user);
    }

    /// Declares that every non-zero gap of the market has been seeded: an account with no entry has zero
    /// gaps.
    pub(crate) fn set_gaps_complete(&mut self, shared: &mut Shared, market: u16) {
        // Every holder's gaps with no entry turn from unknown to zero.
        shared.touch_market(market);
        self.gaps.set_complete(market);
    }

    /// The markets where `user` may have a position or a resting order (see `State::user_markets`).
    pub(crate) fn user_markets(&self, user: u32) -> &[u16] {
        self.user_markets
            .get_or_build(|| {
                let mut by_user: HashMap<u32, Vec<u16>> = HashMap::default();
                for &(market, user) in self.positions.keys() {
                    note(&mut by_user, user, market);
                }
                for (&market, book) in &self.books {
                    for owner in book.owners() {
                        note(&mut by_user, owner, market);
                    }
                }
                by_user
            })
            .get(&user)
            .map_or(&[][..], Vec::as_slice)
    }

    /// Keeps [`Perps::user_markets`] right for an order that rested.
    pub(crate) fn note_user_market(&mut self, market: u16, user: u32) {
        if let Some(by_user) = self.user_markets.built_mut() {
            note(by_user, user, market);
        }
    }

    /// The end of a transaction: a taker accumulator still open is a `DanglingTakerFill`; the transaction-scoped
    /// fields are cleared either way, so one bad transaction does not poison the next.
    pub(crate) fn end_tx(&mut self) -> Option<ReduceError> {
        let dangling = self
            .taker_fills
            .first()
            .map(|f| ReduceError::DanglingTakerFill {
                market: f.market,
                user: f.user,
            });
        self.taker_fills.clear();
        self.sliced_closes.clear();
        self.adjust_removed.clear();
        self.own_cancels.clear();
        self.releases.clear();
        dangling
    }
}

/// Adds `market` to `user`'s ascending list in `by_user`, once.
fn note(by_user: &mut HashMap<u32, Vec<u16>>, user: u32, market: u16) {
    let markets = by_user.entry(user).or_default();
    if let Err(at) = markets.binary_search(&market) {
        markets.insert(at, market);
    }
}
