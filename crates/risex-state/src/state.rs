//! The settled state the reducer maintains: markets, positions, collateral balances and the account registry.

use crate::{
    book::Book,
    gaps::{GapBook, Gaps},
    ids::Side,
    oracle::{Oracle, Prices},
    position::Position,
    reduce::{Inexact, TakerFill},
};
use alloy::primitives::{Address, I256, U256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::HashMap;

/// The contracts whose events the reducer acts on. An event from any other emitter is ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Contracts {
    /// Emits the fill hooks, OTC matches, leverage, margin and market-config events.
    pub perps_manager: Address,
    /// Emits `PlaceOrder`.
    pub orders_manager: Address,
    /// Emits deposits and withdrawals.
    pub collateral_manager: Address,
    /// Emits fee-tier updates and liquidation-fee collection.
    pub fee_manager: Address,
    /// Emits funding settlement and dividends.
    pub funding: Address,
    /// Emits `AccountRegistered`.
    pub account_registry: Address,
    /// The RISEx oracle: emits the impact-price, premium-EMA, feed and `OracleData` events.
    pub oracle: Address,
    /// Stork, a third-party contract: emits `ValueUpdate`.
    pub stork: Address,
}

/// One perps market: the config the formulas read, and its running totals.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Market {
    /// Base WAD per size step.
    pub step_size: u64,
    /// Quote WAD per price tick.
    pub step_price: u64,
    /// Leverage a position uses when it has none set.
    pub max_leverage: u8,
    /// Divisor of the maintenance margin, WAD (`uint80` on chain).
    pub maintenance_margin_factor: U256,
    /// The collateral token realized profit is credited in.
    pub quote_token: Address,
    /// Sum of `abs(size)` over all positions, WAD.
    pub open_interest: u128,
    /// Funding state.
    pub funding: Funding,
}

/// A market's funding state. Values are plain WAD, not Q128.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Funding {
    /// Accumulated funding per unit of base.
    pub accumulated: i128,
    /// Rate of the last settled interval.
    pub current_rate: i128,
    /// End of the last settled interval, seconds.
    pub last_updated_at: u32,
}

/// One side of a fee tier, as `IFeeManager.CustomFee` stores it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct CustomFee {
    /// Rate in parts per million; negative is a rebate.
    pub fee_ppm: i16,
    /// False means this side falls through to the next tier in the resolution order.
    pub is_set: bool,
}

/// A fee tier: the maker and taker overrides of one account, relayer or market.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct FeeTier {
    /// Override for resting orders.
    pub maker: CustomFee,
    /// Override for taking orders.
    pub taker: CustomFee,
}

/// Settled perps state. Mutated only through [`State::apply`] and the setters used for seeding.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct State {
    pub(crate) contracts: Contracts,
    pub(crate) markets: HashMap<u16, Market>,
    pub(crate) positions: HashMap<(u16, u32), Position>,
    pub(crate) balances: HashMap<(Address, u32), I256>,
    /// Every token a balance was ever written in: what an account's collateral is summed over, without
    /// a pass over all balances. Ordered, so that its encoding is the same on every run.
    pub(crate) balance_tokens: BTreeSet<Address>,
    pub(crate) user_ids: HashMap<Address, u32>,
    /// The registry's other direction, to reject a second address for one id.
    pub(crate) accounts: HashMap<u32, Address>,
    // Fee tiers of the perps protocol. No fill formula reads them: the fees charged are in the fill events.
    pub(crate) fee_tiers: HashMap<u32, FeeTier>,
    pub(crate) relayer_fee_tiers: HashMap<Address, FeeTier>,
    pub(crate) market_fee_tiers: HashMap<u16, FeeTier>,
    pub(crate) default_maker_fee: i16,
    pub(crate) default_taker_fee: i16,
    pub(crate) token_decimals: HashMap<Address, u8>,
    /// Order-book mirrors, for the markets that have one. A market without one is reduced from the fill
    /// events alone.
    pub(crate) books: HashMap<u16, Book>,
    pub(crate) inexact: Vec<(u16, u32, Inexact)>,
    /// The mirrored oracle inputs of the mark.
    pub(crate) oracle: Oracle,
    /// Timestamp of the block being reduced, seconds: the one input of the mark no event carries.
    pub(crate) now: u64,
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
    /// Markets an `OpenMarket` event created, until [`State::opened_markets`] reads them: their grid is
    /// the event's and has not been confirmed against the order book's.
    pub(crate) opened_markets: Vec<u16>,
}

impl State {
    /// An empty state for these contracts.
    pub fn new(contracts: Contracts) -> Self {
        Self {
            contracts,
            markets: HashMap::default(),
            positions: HashMap::default(),
            balances: HashMap::default(),
            balance_tokens: BTreeSet::new(),
            user_ids: HashMap::default(),
            accounts: HashMap::default(),
            fee_tiers: HashMap::default(),
            relayer_fee_tiers: HashMap::default(),
            market_fee_tiers: HashMap::default(),
            default_maker_fee: 0,
            default_taker_fee: 0,
            token_decimals: HashMap::default(),
            books: HashMap::default(),
            inexact: Vec::new(),
            oracle: Oracle::default(),
            now: 0,
            gaps: GapBook::default(),
            isolated_unknown: BTreeSet::new(),
            own_cancels: Vec::new(),
            taker_fills: Vec::new(),
            sliced_closes: Vec::new(),
            adjust_removed: Vec::new(),
            opened_markets: Vec::new(),
        }
    }

    /// Removes and returns the markets created by an `OpenMarket` event since the last call, in event
    /// order. The caller confirms each one's grid against the order book (`getBookConfig`).
    pub fn opened_markets(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.opened_markets)
    }

    /// The market with this id.
    pub fn market(&self, id: u16) -> Option<&Market> {
        self.markets.get(&id)
    }
    /// Seeds or replaces a market.
    pub fn set_market(&mut self, id: u16, m: Market) {
        self.markets.insert(id, m);
    }
    /// Gives a market an order-book mirror, seeded as of the state's block.
    pub fn set_book(&mut self, market: u16, book: Book) {
        self.books.insert(market, book);
    }
    /// The market's order-book mirror. `None` if it was never set, or was dropped after an error.
    pub fn book(&self, market: u16) -> Option<&Book> {
        self.books.get(&market)
    }
    /// Removes and returns the market's order-book mirror, to carry it into another state.
    pub fn take_book(&mut self, market: u16) -> Option<Book> {
        self.books.remove(&market)
    }
    /// `(market, user)` of the taker placements of the current transaction that the contract settled in
    /// slices. Cleared by [`State::end_tx`].
    pub fn sliced_placements(&self) -> &[(u16, u32)] {
        &self.sliced_closes
    }
    /// A user's position in a market; the default (flat) position when none is stored.
    pub fn position(&self, market: u16, user: u32) -> Position {
        self.positions
            .get(&(market, user))
            .copied()
            .unwrap_or_default()
    }
    /// Seeds or replaces a position, which makes it exact again.
    pub fn set_position(&mut self, market: u16, user: u32, p: Position) {
        self.positions.insert((market, user), p);
        self.inexact.retain(|(m, u, _)| (*m, *u) != (market, user));
        self.isolated_unknown.remove(&(market, user));
    }
    /// Whether the position's isolated margin balance is unknown: a maker credit was not added to it, and
    /// nothing has set the balance since.
    pub fn isolated_unknown(&self, market: u16, user: u32) -> bool {
        self.isolated_unknown.contains(&(market, user))
    }
    /// A user's collateral balance of a token, WAD, signed. Zero when none is stored.
    pub fn balance(&self, token: Address, user: u32) -> I256 {
        self.balances
            .get(&(token, user))
            .copied()
            .unwrap_or_default()
    }
    /// Seeds or replaces a collateral balance. Every balance write goes through here.
    pub fn set_balance(&mut self, token: Address, user: u32, v: I256) {
        self.balance_tokens.insert(token);
        self.balances.insert((token, user), v);
    }
    /// Every token a balance was ever written in, ascending.
    pub fn balance_tokens(&self) -> impl Iterator<Item = Address> + '_ {
        self.balance_tokens.iter().copied()
    }
    /// The user id registered for an account.
    pub fn user_id(&self, account: &Address) -> Option<u32> {
        self.user_ids.get(account).copied()
    }
    /// Seeds an account's user id.
    pub fn register(&mut self, account: Address, user: u32) {
        self.user_ids.insert(account, user);
        self.accounts.insert(user, account);
    }
    /// A user's fee tier in the perps protocol; unset when none is stored.
    pub fn fee_tier(&self, user: u32) -> FeeTier {
        self.fee_tiers.get(&user).copied().unwrap_or_default()
    }
    /// A relayer's fee tier in the perps protocol.
    pub fn relayer_fee_tier(&self, relayer: &Address) -> FeeTier {
        self.relayer_fee_tiers
            .get(relayer)
            .copied()
            .unwrap_or_default()
    }
    /// A market's fee tier in the perps protocol.
    pub fn market_fee_tier(&self, market: u16) -> FeeTier {
        self.market_fee_tiers
            .get(&market)
            .copied()
            .unwrap_or_default()
    }
    /// The perps protocol's default `(maker, taker)` rates, parts per million.
    pub const fn default_fees(&self) -> (i16, i16) {
        (self.default_maker_fee, self.default_taker_fee)
    }

    /// Seeds a user's fee tier.
    pub fn set_fee_tier(&mut self, user: u32, tier: FeeTier) {
        self.fee_tiers.insert(user, tier);
    }
    /// Seeds a relayer's fee tier.
    pub fn set_relayer_fee_tier(&mut self, relayer: Address, tier: FeeTier) {
        self.relayer_fee_tiers.insert(relayer, tier);
    }
    /// Seeds a market's fee tier.
    pub fn set_market_fee_tier(&mut self, market: u16, tier: FeeTier) {
        self.market_fee_tiers.insert(market, tier);
    }
    /// Seeds the default `(maker, taker)` rates, parts per million.
    pub const fn set_default_fees(&mut self, maker: i16, taker: i16) {
        self.default_maker_fee = maker;
        self.default_taker_fee = taker;
    }
    /// The account registered for a user id.
    pub fn account(&self, user: u32) -> Option<Address> {
        self.accounts.get(&user).copied()
    }
    /// Every market held, in no particular order.
    pub fn markets(&self) -> impl Iterator<Item = (u16, &Market)> {
        self.markets.iter().map(|(id, market)| (*id, market))
    }
    /// Every position held, by `(market, user)`, in no particular order.
    pub fn positions(&self) -> impl Iterator<Item = ((u16, u32), &Position)> {
        self.positions
            .iter()
            .map(|(key, position)| (*key, position))
    }
    /// Every collateral balance held, by `(token, user)`, in no particular order.
    pub fn balances(&self) -> impl Iterator<Item = ((Address, u32), I256)> + '_ {
        self.balances.iter().map(|(key, balance)| (*key, *balance))
    }

    /// Every registered account, by user id, in no particular order.
    pub fn accounts(&self) -> impl Iterator<Item = (u32, Address)> + '_ {
        self.accounts
            .iter()
            .map(|(user, account)| (*user, *account))
    }
    /// Every order-book mirror held, by market, in no particular order.
    pub fn books(&self) -> impl Iterator<Item = (u16, &Book)> {
        self.books.iter().map(|(market, book)| (*market, book))
    }
    /// Every user fee tier held, in no particular order.
    pub fn fee_tiers(&self) -> impl Iterator<Item = (u32, FeeTier)> + '_ {
        self.fee_tiers.iter().map(|(user, tier)| (*user, *tier))
    }
    /// Every relayer fee tier held, in no particular order.
    pub fn relayer_fee_tiers(&self) -> impl Iterator<Item = (Address, FeeTier)> + '_ {
        self.relayer_fee_tiers
            .iter()
            .map(|(relayer, tier)| (*relayer, *tier))
    }
    /// Every market fee tier held, in no particular order.
    pub fn market_fee_tiers(&self) -> impl Iterator<Item = (u16, FeeTier)> + '_ {
        self.market_fee_tiers
            .iter()
            .map(|(market, tier)| (*market, *tier))
    }
    /// Everything known of the resting gaps.
    pub const fn gap_book(&self) -> &GapBook {
        &self.gaps
    }
    /// Seeds a token's ERC-20 decimals, needed to scale deposit and withdrawal amounts.
    pub fn set_token_decimals(&mut self, token: Address, decimals: u8) {
        self.token_decimals.insert(token, decimals);
    }

    /// Positions the reducer could not compute exactly, with why. Cleared by [`State::set_position`].
    pub fn inexact(&self) -> &[(u16, u32, Inexact)] {
        &self.inexact
    }
    /// Seeds one account's resting gaps, read from storage.
    pub fn seed_gaps(&mut self, market: u16, user: u32, gaps: Gaps) {
        self.gaps.seed(market, user, gaps);
    }
    /// Declares that every non-zero gap of the market has been seeded: an account with no entry has zero
    /// gaps.
    pub fn set_gaps_complete(&mut self, market: u16) {
        self.gaps.set_complete(market);
    }
    /// The account's resting gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub fn gaps(&self, market: u16, user: u32) -> Option<Gaps> {
        self.gaps.get(market, user)
    }
    /// Everything known of the resting gaps, to carry into another state.
    pub const fn gap_book_mut(&mut self) -> &mut GapBook {
        &mut self.gaps
    }
    /// Sets the timestamp of the block whose logs are applied next. Feed freshness is judged against it.
    pub const fn begin_block(&mut self, timestamp: u64) {
        self.now = timestamp;
    }
    /// The timestamp of the block being reduced, as last set by [`State::begin_block`].
    pub const fn now(&self) -> u64 {
        self.now
    }
    /// The mirrored oracle.
    pub const fn oracle(&self) -> &Oracle {
        &self.oracle
    }
    /// The mirrored oracle, for seeding.
    pub const fn oracle_mut(&mut self) -> &mut Oracle {
        &mut self.oracle
    }
    /// Index, mark and impact prices of a market at the current block's timestamp. `None` = no mark.
    pub fn prices(&self, market: u16) -> Option<Prices> {
        self.oracle.prices(market, self.now)
    }

    /// The price of the market's mark feed at the current block's timestamp (`getPerpsExternalMarkPrice`).
    /// `None` when the market's oracle is not seeded or the feed has no price.
    pub fn external_mark(&self, market: u16) -> Option<U256> {
        if !self.oracle.is_seeded(market) {
            return None;
        }
        let feed = self.oracle.market(market)?.mark_feed?;
        self.oracle.feed(&feed)?.price(self.now)
    }
}
