//! The settled state the reducer maintains: markets, positions, collateral balances and the account registry.

use crate::{
    book::Book,
    gaps::{GapBook, Gaps},
    limits::Token,
    oracle::{Oracle, Prices},
    perps::Perps,
    position::Position,
    reduce::Inexact,
    shared::Shared,
    spot::Spot,
    touched::{Collected, Report, Touched},
};
use alloy::primitives::{Address, I256, U256};
use serde::{Deserialize, Serialize};

/// The contracts whose events the reducer acts on. An event from any other emitter is ignored.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Contracts {
    /// Emits the fill hooks, OTC matches, leverage, margin and market-config events.
    pub perps_manager: Address,
    /// Emits `PlaceOrder`.
    pub orders_manager: Address,
    /// Emits deposits and withdrawals.
    pub collateral_manager: Address,
    /// Re-derives the manager's withdrawal limits from its TVL: emits `PolicyUpdated` and `LimitsSynced`.
    pub collateral_limit_keeper: Address,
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
    /// Emits the spot fill hooks and market-config events.
    pub spot_manager: Address,
    /// The ledger of spot balances: emits `BalanceUpdated`, spot deposits and withdrawals.
    pub token_manager: Address,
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

impl Funding {
    /// A relist's fresh funding window: the cursor at `now`, `accumulated` and the rate kept. The contract also
    /// zeroes its active weighted premium sum and moves its snapshot cursor, neither of which is held here.
    ///
    /// @sol src/protocols/exchanges/perps/funding-rate/FundingRateV2.sol:84 restartFunding
    /// @sol src/libraries/exchanges/perps/funding-rate/LibFundingRateV2.sol:146 seed
    pub(crate) const fn restart(&mut self, now: u32) {
        self.last_updated_at = now;
    }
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

/// Settled state. Mutated only through [`State::apply`] and the setters used for seeding.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct State {
    /// What the registry, the balances, the oracle and the touched report are, for every protocol's part.
    pub(crate) shared: Shared,
    /// What the perps protocol holds.
    pub(crate) perps: Perps,
    /// What the spot protocol holds; `None` = this state does not follow spot. Only an import seeds it: a balance
    /// before the first event followed is in no event, so a replay cannot start following on its own.
    pub(crate) spot: Option<Spot>,
}

impl State {
    /// An empty state for these contracts.
    pub fn new(contracts: Contracts) -> Self {
        Self {
            shared: Shared::new(contracts),
            perps: Perps::default(),
            spot: None,
        }
    }

    /// The spot part, or `None` for a state that does not follow spot: its spot events are ignored.
    pub const fn spot(&self) -> Option<&Spot> {
        self.spot.as_ref()
    }

    /// Seeds the spot part, read from storage.
    pub fn set_spot(&mut self, spot: Option<Spot>) {
        self.spot = spot;
    }

    /// The contracts this state reduces events of.
    pub const fn contracts(&self) -> Contracts {
        self.shared.contracts
    }

    /// Turns reporting of touched accounts and markets on or off. Off by default, and off costs a branch per
    /// write. Turning it off drops what was collected.
    pub fn report_touched(&mut self, on: bool) {
        self.shared.touch = Report {
            on,
            lists: Collected::default(),
        };
    }

    /// Turns on or off keeping the gaps that are forgotten (see [`State::take_forgotten`]). Off by default.
    pub fn report_forgotten(&mut self, on: bool) {
        self.perps.forgotten = Report {
            on,
            lists: Vec::new(),
        };
    }

    /// Removes and returns the gaps that were known and then forgotten since the last call, as `(market, user,
    /// gaps)`. An account is listed once: after the first time its gaps are unknown, there is nothing to keep.
    pub fn take_forgotten(&mut self) -> Vec<(u16, u32, Gaps)> {
        std::mem::take(&mut self.perps.forgotten.lists)
    }

    /// Whether the gaps that are forgotten are being kept (see [`State::report_forgotten`]).
    pub const fn forgetting(&self) -> bool {
        self.perps.forgotten.on
    }

    /// Whether reporting is on.
    pub const fn reporting(&self) -> bool {
        self.shared.touch.on
    }

    /// Removes and returns what was touched since the last call. Empty when reporting is off.
    pub fn take_touched(&mut self) -> Touched {
        self.shared.resolve_feeds();
        std::mem::take(&mut self.shared.touch.lists.touched)
    }

    /// [`State::take_touched`] without allocating: `out` is emptied, then swapped with what was collected, so
    /// that the two buffers go back and forth between the caller and the state.
    pub fn take_touched_into(&mut self, out: &mut Touched) {
        self.shared.resolve_feeds();
        out.users.clear();
        out.markets.clear();
        out.oracle = false;
        out.spot.clear();
        std::mem::swap(&mut self.shared.touch.lists.touched, out);
    }

    /// Replaces this state by a copy of `other` and keeps this state's reporting setting, with nothing
    /// collected: a copy never reports (see `Report`), and a rollback that copied the sealed state over
    /// the pending one must not turn the pending one's reporting off.
    pub fn restore_from(&mut self, other: &Self) {
        let (on, keep) = (self.shared.touch.on, self.perps.forgotten.on);
        self.clone_from(other);
        self.shared.touch.on = on;
        self.perps.forgotten.on = keep;
    }

    /// As [`State::restore_from`], taking `other` by value: no second copy.
    pub fn restore(&mut self, other: Self) {
        let (on, keep) = (self.shared.touch.on, self.perps.forgotten.on);
        *self = other;
        self.report_touched(on);
        self.report_forgotten(keep);
    }

    /// Removes and returns the markets created by an `OpenMarket` event since the last call, in event
    /// order. The caller confirms each one's grid against the order book (`getBookConfig`).
    pub fn opened_markets(&mut self) -> Vec<u16> {
        std::mem::take(&mut self.perps.opened_markets)
    }

    /// The market with this id.
    pub fn market(&self, id: u16) -> Option<&Market> {
        self.perps.markets.get(&id)
    }
    /// Seeds or replaces a market.
    pub fn set_market(&mut self, id: u16, m: Market) {
        self.perps.set_market(&mut self.shared, id, m);
    }
    /// Gives a market an order-book mirror, seeded as of the state's block. A book it replaces is dropped as
    /// `Perps::drop_book` drops one: its owners are reported.
    pub fn set_book(&mut self, market: u16, book: Book) {
        self.perps.set_book(&mut self.shared, market, book);
    }
    /// The markets where `user` may have a position with a size or a resting order, ascending: a candidate
    /// list for a caller that would otherwise ask every market. It is a superset. A market is added when a
    /// position of the user is written there or an order of the user rests there, and is not removed when the
    /// position closes, the order is gone or the book is dropped, so a market in it may hold neither: the
    /// caller checks [`State::position`] and the book, for these few markets and not for all of them. A
    /// market the user never had anything in is never in it.
    ///
    /// Built from the positions and the books when first asked (one pass), then kept by the writes that add a
    /// market. Derived: not encoded or compared, and a clone starts without it.
    pub fn user_markets(&self, user: u32) -> &[u16] {
        self.perps.user_markets(user)
    }
    /// The market's order-book mirror. `None` if it was never set, or was dropped after an error.
    pub fn book(&self, market: u16) -> Option<&Book> {
        self.perps.books.get(&market)
    }
    /// Removes and returns the market's order-book mirror, to carry it into another state.
    pub fn take_book(&mut self, market: u16) -> Option<Book> {
        self.perps.drop_book(&mut self.shared, market)
    }
    /// `(market, user)` of the taker placements of the current transaction that the contract settled in
    /// slices. Cleared by [`State::end_tx`].
    pub fn sliced_placements(&self) -> &[(u16, u32)] {
        &self.perps.sliced_closes
    }
    /// A user's position in a market; the default (flat) position when none is stored.
    pub fn position(&self, market: u16, user: u32) -> Position {
        self.perps.position(market, user)
    }
    /// Seeds or replaces a position, which makes it exact again.
    pub fn set_position(&mut self, market: u16, user: u32, p: Position) {
        self.perps.set_position(&mut self.shared, market, user, p);
    }
    /// Whether the position's isolated margin balance is unknown: a maker credit was not added to it, and
    /// nothing has set the balance since.
    pub fn isolated_unknown(&self, market: u16, user: u32) -> bool {
        self.perps.isolated_unknown.contains(&(market, user))
    }
    /// Every `(market, user)` whose Isolated margin balance is unknown (see [`State::isolated_unknown`]), ascending.
    pub fn isolated_unknowns(&self) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.perps.isolated_unknown.iter().copied()
    }
    /// A user's collateral balance of a token, WAD, signed. Zero when none is stored.
    pub fn balance(&self, token: Address, user: u32) -> I256 {
        self.shared.balance(token, user)
    }
    /// Seeds or replaces a collateral balance. Every balance write goes through here.
    pub fn set_balance(&mut self, token: Address, user: u32, v: I256) {
        self.shared.set_balance(token, user, v);
    }
    /// Every token a balance was ever written in, ascending.
    pub fn balance_tokens(&self) -> impl Iterator<Item = Address> + '_ {
        self.shared.balance_tokens.iter().copied()
    }
    /// The user id registered for an account.
    pub fn user_id(&self, account: &Address) -> Option<u32> {
        self.shared.user_id(account)
    }
    /// Seeds an account's user id.
    pub fn register(&mut self, account: Address, user: u32) {
        self.shared.register(account, user);
    }
    /// A user's fee tier in the perps protocol; unset when none is stored.
    pub fn fee_tier(&self, user: u32) -> FeeTier {
        self.perps.fee_tiers.get(&user).copied().unwrap_or_default()
    }
    /// A relayer's fee tier in the perps protocol.
    pub fn relayer_fee_tier(&self, relayer: &Address) -> FeeTier {
        self.perps
            .relayer_fee_tiers
            .get(relayer)
            .copied()
            .unwrap_or_default()
    }
    /// A market's fee tier in the perps protocol.
    pub fn market_fee_tier(&self, market: u16) -> FeeTier {
        self.perps
            .market_fee_tiers
            .get(&market)
            .copied()
            .unwrap_or_default()
    }
    /// The perps protocol's default `(maker, taker)` rates, parts per million.
    pub const fn default_fees(&self) -> (i16, i16) {
        (self.perps.default_maker_fee, self.perps.default_taker_fee)
    }

    /// Seeds a user's fee tier.
    pub fn set_fee_tier(&mut self, user: u32, tier: FeeTier) {
        self.perps.fee_tiers.insert(user, tier);
    }
    /// Seeds a relayer's fee tier.
    pub fn set_relayer_fee_tier(&mut self, relayer: Address, tier: FeeTier) {
        self.perps.relayer_fee_tiers.insert(relayer, tier);
    }
    /// Seeds a market's fee tier.
    pub fn set_market_fee_tier(&mut self, market: u16, tier: FeeTier) {
        self.perps.market_fee_tiers.insert(market, tier);
    }
    /// Seeds the default `(maker, taker)` rates, parts per million.
    pub const fn set_default_fees(&mut self, maker: i16, taker: i16) {
        self.perps.default_maker_fee = maker;
        self.perps.default_taker_fee = taker;
    }

    /// A market's growth discount in the perps protocol, parts per million; 0 = off (contracts v0.1.33).
    pub fn growth_discount(&self, market: u16) -> u32 {
        self.perps
            .growth_discounts
            .get(&market)
            .copied()
            .unwrap_or_default()
    }
    /// Seeds or replaces a market's growth discount, as the contract stores it: 0 = off.
    pub fn set_growth_discount(&mut self, market: u16, discount: u32) {
        self.perps.set_growth_discount(market, discount);
    }
    /// Every growth discount that is on, by market, in no particular order.
    pub fn growth_discounts(&self) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.perps
            .growth_discounts
            .iter()
            .map(|(market, discount)| (*market, *discount))
    }
    /// The share of the full margin a trusted maker's Cross positions need, parts per million; 0 = the full margin.
    pub fn maker_scale(&self, user: u32) -> u32 {
        self.perps.maker_scale(user)
    }
    /// Seeds or replaces a trusted maker's margin scale, as the contract stores it: 0 = the full margin.
    pub fn set_maker_scale(&mut self, user: u32, scale: u32) {
        self.perps.set_maker_scale(&mut self.shared, user, scale);
    }
    /// Every margin scale below the full margin, by user id, in no particular order.
    pub fn maker_scales(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.perps.maker_scales.iter().map(|(user, s)| (*user, *s))
    }
    /// Whether a voluntary fill that partly reduces an Isolated position settles the closed slice (contracts
    /// v0.1.32): what [`crate::projection::project`] takes as `release`.
    pub const fn isolated_release(&self) -> bool {
        self.perps.isolated_release
    }
    /// Seeds [`State::isolated_release`], from the contracts the state's block ran ([`crate::releases_isolated`]).
    pub const fn set_isolated_release(&mut self, on: bool) {
        self.perps.isolated_release = on;
    }
    /// The account registered for a user id.
    pub fn account(&self, user: u32) -> Option<Address> {
        self.shared.accounts.get(&user).copied()
    }
    /// Every market held, in no particular order.
    pub fn markets(&self) -> impl Iterator<Item = (u16, &Market)> {
        self.perps.markets.iter().map(|(id, market)| (*id, market))
    }
    /// Every position held, by `(market, user)`, in no particular order.
    pub fn positions(&self) -> impl Iterator<Item = ((u16, u32), &Position)> {
        self.perps
            .positions
            .iter()
            .map(|(key, position)| (*key, position))
    }
    /// Every collateral balance held, by `(token, user)`, in no particular order.
    pub fn balances(&self) -> impl Iterator<Item = ((Address, u32), I256)> + '_ {
        self.shared
            .balances
            .iter()
            .map(|(key, balance)| (*key, *balance))
    }

    /// Every registered account, by user id, in no particular order.
    pub fn accounts(&self) -> impl Iterator<Item = (u32, Address)> + '_ {
        self.shared
            .accounts
            .iter()
            .map(|(user, account)| (*user, *account))
    }
    /// Every order-book mirror held, by market, in no particular order.
    pub fn books(&self) -> impl Iterator<Item = (u16, &Book)> {
        self.perps
            .books
            .iter()
            .map(|(market, book)| (*market, book))
    }
    /// Every user fee tier held, in no particular order.
    pub fn fee_tiers(&self) -> impl Iterator<Item = (u32, FeeTier)> + '_ {
        self.perps
            .fee_tiers
            .iter()
            .map(|(user, tier)| (*user, *tier))
    }
    /// Every relayer fee tier held, in no particular order.
    pub fn relayer_fee_tiers(&self) -> impl Iterator<Item = (Address, FeeTier)> + '_ {
        self.perps
            .relayer_fee_tiers
            .iter()
            .map(|(relayer, tier)| (*relayer, *tier))
    }
    /// Every market fee tier held, in no particular order.
    pub fn market_fee_tiers(&self) -> impl Iterator<Item = (u16, FeeTier)> + '_ {
        self.perps
            .market_fee_tiers
            .iter()
            .map(|(market, tier)| (*market, *tier))
    }
    /// Everything known of the resting gaps.
    pub const fn gap_book(&self) -> &GapBook {
        &self.perps.gaps
    }
    /// Seeds a token's ERC-20 decimals, needed to scale deposit and withdrawal amounts.
    /// The token is followed from here, and the manager's balance of it is zero until seeded.
    pub fn set_token_decimals(&mut self, token: Address, decimals: u8) {
        // Supported until the manager says otherwise: the config lists the tokens it lists.
        self.shared
            .tokens
            .entry(token)
            .and_modify(|t| t.decimals = decimals)
            .or_insert(Token {
                decimals,
                manager_balance: U256::ZERO,
                supported: true,
            });
    }

    /// Positions the reducer could not compute exactly, with why. Cleared by [`State::set_position`].
    pub fn inexact(&self) -> &[(u16, u32, Inexact)] {
        &self.perps.inexact
    }
    /// Seeds one account's resting gaps, read from storage.
    pub fn seed_gaps(&mut self, market: u16, user: u32, gaps: Gaps) {
        self.perps.seed_gaps(&mut self.shared, market, user, gaps);
    }
    /// Declares that every non-zero gap of the market has been seeded: an account with no entry has zero
    /// gaps.
    pub fn set_gaps_complete(&mut self, market: u16) {
        self.perps.set_gaps_complete(&mut self.shared, market);
    }
    /// The account's resting gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub fn gaps(&self, market: u16, user: u32) -> Option<Gaps> {
        self.perps.gaps(market, user)
    }
    /// Everything known of the resting gaps, to carry into another state. Seeding only: a write through this
    /// reference is not reported.
    pub const fn gap_book_mut(&mut self) -> &mut GapBook {
        &mut self.perps.gaps
    }
    /// Sets the timestamp of the block whose logs are applied next. Feed freshness is judged against it.
    pub const fn begin_block(&mut self, timestamp: u64) {
        self.shared.begin_block(timestamp);
    }
    /// The timestamp of the block being reduced, as last set by [`State::begin_block`].
    pub const fn now(&self) -> u64 {
        self.shared.now
    }
    /// The mirrored oracle.
    pub const fn oracle(&self) -> &Oracle {
        &self.shared.oracle
    }
    /// The mirrored oracle, to write: every write to it goes through here, so that it is reported.
    pub const fn oracle_mut(&mut self) -> &mut Oracle {
        self.shared.oracle_mut()
    }
    /// Index, mark and impact prices of a market at the current block's timestamp. `None` = no mark.
    pub fn prices(&self, market: u16) -> Option<Prices> {
        self.shared.prices(market)
    }

    /// The price of the market's mark feed at the current block's timestamp (see [`Oracle::external_mark`]).
    pub fn external_mark(&self, market: u16) -> Option<U256> {
        self.shared.external_mark(market)
    }
}
