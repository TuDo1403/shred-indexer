//! The settled state the reducer maintains: markets, positions, collateral balances and the account registry.

use crate::{
    book::Book,
    gaps::Gaps,
    ids::Side,
    oracle::{Oracle, Prices},
    position::Position,
    reduce::{Inexact, TakerFill},
};
use alloy::primitives::{Address, I256, U256};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// The contracts whose events the reducer acts on. An event from any other emitter is ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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
#[derive(Clone, PartialEq, Eq, Debug)]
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
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Funding {
    /// Accumulated funding per unit of base.
    pub accumulated: i128,
    /// Rate of the last settled interval.
    pub current_rate: i128,
    /// End of the last settled interval, seconds.
    pub last_updated_at: u32,
}

/// One side of a fee tier, as `IFeeManager.CustomFee` stores it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct CustomFee {
    /// Rate in parts per million; negative is a rebate.
    pub fee_ppm: i16,
    /// False means this side falls through to the next tier in the resolution order.
    pub is_set: bool,
}

/// A fee tier: the maker and taker overrides of one account, relayer or market.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct FeeTier {
    /// Override for resting orders.
    pub maker: CustomFee,
    /// Override for taking orders.
    pub taker: CustomFee,
}

/// Settled perps state. Mutated only through [`State::apply`] and the setters used for seeding.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct State {
    pub(crate) contracts: Contracts,
    pub(crate) markets: HashMap<u16, Market>,
    pub(crate) positions: HashMap<(u16, u32), Position>,
    pub(crate) balances: HashMap<(Address, u32), I256>,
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
    /// Resting gaps by `(market, user)`, as last written or seeded.
    pub(crate) gaps: BTreeMap<(u16, u32), Gaps>,
    /// Markets whose every non-zero gap is in `gaps`: an account with no entry there has zero gaps.
    pub(crate) gaps_complete: BTreeSet<u16>,
    /// Accounts whose gaps could not be computed. Wins over `gaps_complete`.
    pub(crate) gaps_unknown: BTreeSet<(u16, u32)>,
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
}

impl State {
    /// An empty state for these contracts.
    pub fn new(contracts: Contracts) -> Self {
        Self {
            contracts,
            markets: HashMap::new(),
            positions: HashMap::new(),
            balances: HashMap::new(),
            user_ids: HashMap::new(),
            accounts: HashMap::new(),
            fee_tiers: HashMap::new(),
            relayer_fee_tiers: HashMap::new(),
            market_fee_tiers: HashMap::new(),
            default_maker_fee: 0,
            default_taker_fee: 0,
            token_decimals: HashMap::new(),
            books: HashMap::new(),
            inexact: Vec::new(),
            oracle: Oracle::default(),
            now: 0,
            gaps: BTreeMap::new(),
            gaps_complete: BTreeSet::new(),
            gaps_unknown: BTreeSet::new(),
            own_cancels: Vec::new(),
            taker_fills: Vec::new(),
            sliced_closes: Vec::new(),
            adjust_removed: Vec::new(),
        }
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
    }
    /// A user's collateral balance of a token, WAD, signed. Zero when none is stored.
    pub fn balance(&self, token: Address, user: u32) -> I256 {
        self.balances
            .get(&(token, user))
            .copied()
            .unwrap_or_default()
    }
    /// Seeds or replaces a collateral balance.
    pub fn set_balance(&mut self, token: Address, user: u32, v: I256) {
        self.balances.insert((token, user), v);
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
        self.gaps_unknown.remove(&(market, user));
        self.gaps.insert((market, user), gaps);
    }
    /// Declares that every non-zero gap of the market has been seeded: an account with no entry has zero
    /// gaps.
    pub fn set_gaps_complete(&mut self, market: u16) {
        self.gaps_complete.insert(market);
    }
    /// The account's resting gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub fn gaps(&self, market: u16, user: u32) -> Option<Gaps> {
        if self.gaps_unknown.contains(&(market, user)) {
            return None;
        }
        self.gaps
            .get(&(market, user))
            .copied()
            .or_else(|| self.gaps_complete.contains(&market).then(Gaps::default))
    }
    /// Sets the timestamp of the block whose logs are applied next. Feed freshness is judged against it.
    pub const fn begin_block(&mut self, timestamp: u64) {
        self.now = timestamp;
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
}
