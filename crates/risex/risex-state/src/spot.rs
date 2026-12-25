//! The spot protocol's part of the state: markets, order-book mirrors, the token manager's balances and the trading
//! fees collected. Its handlers are in `reduce`.
//!
//! What an account's resting orders lock is not held: it is a function of the books (`amounts`), and a second copy
//! could only disagree with them. Not held either: order size limits, the price band, the market lock and
//! spot fee tiers, which no formula here reads; builder fees and the deferred reserve, which the events do not give
//! (`CollectedBuilderFees` names no protocol, the reserve emits nothing).

mod amounts;
mod reduce;

pub use amounts::SpotAmounts;

use crate::{HashMap, book::Book, ids::Side, wire::ordered_map};
use alloy::primitives::{Address, I256, U256};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// One spot market. Its grid is its book's: the contract copies the book config's steps into the market's.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct SpotMarket {
    /// The token bought and sold.
    pub base: Address,
    /// The token it is priced and the fees are paid in.
    pub quote: Address,
}

/// One taker placement's levels until its `PlaceOrder`: a spot taker settles level by level, so only what the book
/// needs at the placement is kept.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub(crate) struct Take {
    pub(crate) market: u16,
    pub(crate) user: u32,
    pub(crate) side: Side,
    /// Steps taken so far: `filledSteps` of the order if it then rests.
    pub(crate) steps: u32,
    /// `(tick, match sequence)` of the segments it appended to the book.
    pub(crate) segments: Vec<(u32, u32)>,
}

/// What the spot protocol holds. An account id is the registry's, the same as in perps.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Spot {
    pub(crate) markets: BTreeMap<u16, SpotMarket>,
    /// Every market has one until an event contradicts it: the error drops the book, so it is reported once.
    pub(crate) books: BTreeMap<u16, Book>,
    /// The ERC-20 decimals of each token the ledger may hold.
    pub(crate) tokens: BTreeMap<Address, u8>,
    /// The token manager's balances, WAD, signed, by `(token, user)`.
    #[serde(serialize_with = "ordered_map")]
    pub(crate) balances: HashMap<(Address, u32), I256>,
    /// The trading fees collected and not withdrawn, WAD, by token.
    pub(crate) fees: BTreeMap<Address, U256>,
    /// Taker placements whose levels have been seen but whose `PlaceOrder` has not. Transaction-scoped.
    pub(crate) takes: Vec<Take>,
}

impl Spot {
    /// An empty ledger of these tokens, each with its decimals.
    pub fn new(tokens: impl IntoIterator<Item = (Address, u8)>) -> Self {
        Self {
            tokens: tokens.into_iter().collect(),
            ..Self::default()
        }
    }

    /// Seeds a market with its book.
    pub fn set_market(&mut self, id: u16, market: SpotMarket, book: Book) {
        self.markets.insert(id, market);
        self.books.insert(id, book);
    }

    /// Seeds or replaces an account's balance of a token.
    pub fn set_balance(&mut self, token: Address, user: u32, balance: I256) {
        self.balances.insert((token, user), balance);
    }

    /// Seeds or replaces the fees collected in a token.
    pub fn set_fees(&mut self, token: Address, collected: U256) {
        self.fees.insert(token, collected);
    }

    /// Every market, ascending id.
    pub fn markets(&self) -> impl Iterator<Item = (u16, SpotMarket)> + '_ {
        self.markets.iter().map(|(id, market)| (*id, *market))
    }

    /// The market's order-book mirror. `None` after an error of it, or for no market.
    pub fn book(&self, market: u16) -> Option<&Book> {
        self.books.get(&market)
    }

    /// Every token the ledger may hold with its decimals, ascending address.
    pub fn tokens(&self) -> impl Iterator<Item = (Address, u8)> + '_ {
        self.tokens
            .iter()
            .map(|(token, decimals)| (*token, *decimals))
    }

    /// The stored balance of an account, WAD, without its pending maker fills. Zero when none is stored.
    pub fn balance(&self, token: Address, user: u32) -> I256 {
        self.balances
            .get(&(token, user))
            .copied()
            .unwrap_or_default()
    }

    /// Every balance held, by `(token, user)`, in no particular order.
    pub fn balances(&self) -> impl Iterator<Item = ((Address, u32), I256)> + '_ {
        self.balances.iter().map(|(key, balance)| (*key, *balance))
    }

    /// Every account with a balance or a resting order, ascending.
    pub fn users(&self) -> BTreeSet<u32> {
        let held = self.balances.iter().filter(|(_, held)| !held.is_zero());
        let orders = self.books.values().flat_map(Book::orders);
        held.map(|((_, user), _)| *user)
            .chain(orders.map(|(id, _)| id.owner()))
            .collect()
    }

    /// The trading fees collected in a token and not withdrawn, WAD.
    pub fn fees(&self, token: Address) -> U256 {
        self.fees.get(&token).copied().unwrap_or_default()
    }
}
