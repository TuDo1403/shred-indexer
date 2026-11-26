//! The settled state the reducer maintains: markets, positions, collateral balances and the account registry.

use crate::{
    book::Book,
    gaps::{GapBook, Gaps},
    ids::Side,
    limits::{Limits, Token},
    oracle::{Feed, MarketOracle, Oracle, Prices},
    perps::TakerFill,
    position::Position,
    reduce::Inexact,
    touched::{Report, Touched},
};
use alloy::primitives::{Address, B256, I256, U256};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::{HashMap, book::derived::Derived};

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
    /// The collateral tokens followed: each one's decimals, and the manager's balance of it.
    pub(crate) tokens: HashMap<Address, Token>,
    /// The manager's withdrawal limits and the policy they are derived from.
    pub(crate) limits: Limits,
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
    /// What the transactions applied since the last [`State::take_touched`] touched, while a caller asked
    /// for it. Not state: not encoded, not compared, not cloned.
    #[serde(skip)]
    pub(crate) touch: Report<Touched>,
    /// The gaps [`State::forget_gaps`] discarded, `(market, user, gaps)`, while a caller asked: what a settling
    /// of the account from storage falls back on when the slot was not written. Not state, like `touch`.
    #[serde(skip)]
    pub(crate) forgotten: Report<Vec<(u16, u32, Gaps)>>,
    /// Each user's candidate markets, built when first asked (see [`State::user_markets`]). Derived: not
    /// encoded, not compared, and a clone starts without it.
    #[serde(skip)]
    pub(crate) user_markets: Derived<HashMap<u32, Vec<u16>>>,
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
            tokens: HashMap::default(),
            limits: Limits::default(),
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
            touch: Report::default(),
            forgotten: Report::default(),
            user_markets: Derived::default(),
        }
    }

    /// The contracts this state reduces events of.
    pub const fn contracts(&self) -> Contracts {
        self.contracts
    }

    /// Turns reporting of touched accounts and markets on or off. Off by default, and off costs a branch per
    /// write. Turning it off drops what was collected.
    pub fn report_touched(&mut self, on: bool) {
        self.touch = Report {
            on,
            lists: Touched::default(),
        };
    }

    /// Turns on or off keeping the gaps that are forgotten (see [`State::take_forgotten`]). Off by default.
    pub fn report_forgotten(&mut self, on: bool) {
        self.forgotten = Report {
            on,
            lists: Vec::new(),
        };
    }

    /// Removes and returns the gaps that were known and then forgotten since the last call, as `(market, user,
    /// gaps)`. An account is listed once: after the first time its gaps are unknown, there is nothing to keep.
    pub fn take_forgotten(&mut self) -> Vec<(u16, u32, Gaps)> {
        std::mem::take(&mut self.forgotten.lists)
    }

    /// Whether the gaps that are forgotten are being kept (see [`State::report_forgotten`]).
    pub const fn forgetting(&self) -> bool {
        self.forgotten.on
    }

    /// Whether reporting is on.
    pub const fn reporting(&self) -> bool {
        self.touch.on
    }

    /// Removes and returns what was touched since the last call. Empty when reporting is off.
    pub fn take_touched(&mut self) -> Touched {
        std::mem::take(&mut self.touch.lists)
    }

    /// [`State::take_touched`] without allocating: `out` is emptied, then swapped with what was collected, so
    /// that the two buffers go back and forth between the caller and the state.
    pub fn take_touched_into(&mut self, out: &mut Touched) {
        out.users.clear();
        out.markets.clear();
        out.oracle = false;
        std::mem::swap(&mut self.touch.lists, out);
    }

    /// Replaces this state by a copy of `other` and keeps this state's reporting setting, with nothing
    /// collected: a copy never reports (see `Report`), and a rollback that copied the sealed state over
    /// the pending one must not turn the pending one's reporting off.
    pub fn restore_from(&mut self, other: &Self) {
        let (on, keep) = (self.touch.on, self.forgotten.on);
        self.clone_from(other);
        self.touch.on = on;
        self.forgotten.on = keep;
    }

    /// As [`State::restore_from`], taking `other` by value: no second copy.
    pub fn restore(&mut self, other: Self) {
        let (on, keep) = (self.touch.on, self.forgotten.on);
        *self = other;
        self.report_touched(on);
        self.report_forgotten(keep);
    }

    pub(crate) fn touch_user(&mut self, user: u32) {
        if self.touch.on {
            self.touch.lists.users.push(user);
        }
    }

    pub(crate) fn touch_market(&mut self, market: u16) {
        if self.touch.on {
            self.touch.lists.markets.push(market);
        }
    }

    /// The feed an event names, reported as touching the markets bound to it.
    pub(crate) fn feed_event(&mut self, id: B256) -> &mut Feed {
        self.touch_feed(&id);
        self.oracle.feed_event(id)
    }

    /// The feed, for seeding, reported as touching the markets bound to it.
    pub(crate) fn seed_feed(&mut self, id: B256) -> &mut Feed {
        self.touch_feed(&id);
        self.oracle.feed_mut(id)
    }

    /// The market's oracle inputs an event names, reported as touching the market.
    pub(crate) fn market_oracle_event(&mut self, market: u16) -> &mut MarketOracle {
        self.touch_market(market);
        self.oracle.market_event(market)
    }

    /// The market's oracle inputs, for seeding, reported as touching the market.
    pub(crate) fn seed_market_oracle(&mut self, market: u16) -> &mut MarketOracle {
        self.touch_market(market);
        self.oracle.market_mut(market)
    }

    fn touch_feed(&mut self, id: &B256) {
        if self.touch.on {
            self.touch.lists.markets.extend(self.oracle.markets_of(id));
        }
    }

    pub(crate) const fn touch_oracle(&mut self) {
        if self.touch.on {
            self.touch.lists.oracle = true;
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
        self.touch_market(id);
        self.markets.insert(id, m);
    }
    /// Gives a market an order-book mirror, seeded as of the state's block. A book it replaces is dropped as
    /// `State::drop_book` drops one: its owners are reported.
    pub fn set_book(&mut self, market: u16, book: Book) {
        self.touch_market(market);
        if let Some(by_user) = self.user_markets.built_mut() {
            for owner in book.owners() {
                note(by_user, owner, market);
            }
        }
        if let Some(old) = self.books.insert(market, book)
            && self.touch.on
        {
            self.touch.lists.users.extend(old.owners());
        }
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
    /// Keeps [`State::user_markets`] right for an order that rested.
    pub(crate) fn note_user_market(&mut self, market: u16, user: u32) {
        if let Some(by_user) = self.user_markets.built_mut() {
            note(by_user, user, market);
        }
    }
    /// The market's order-book mirror. `None` if it was never set, or was dropped after an error.
    pub fn book(&self, market: u16) -> Option<&Book> {
        self.books.get(&market)
    }
    /// Removes and returns the market's order-book mirror, to carry it into another state.
    pub fn take_book(&mut self, market: u16) -> Option<Book> {
        self.drop_book(market)
    }
    /// Removes the market's book. Every holder's legs in the market change with it: the market is reported, and
    /// so is each owner of an order in it, since the orders are gone from a fresh record (for one whose leg was
    /// only that order, the whole leg).
    pub(crate) fn drop_book(&mut self, market: u16) -> Option<Book> {
        self.touch_market(market);
        let book = self.books.remove(&market)?;
        if self.touch.on {
            self.touch.lists.users.extend(book.owners());
        }
        Some(book)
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
        self.write_position(market, user, p);
        self.inexact.retain(|(m, u, _)| (*m, *u) != (market, user));
        self.set_isolated_unknown(market, user, false);
    }
    /// Every position write goes through here or [`State::position_mut`], so that it is reported.
    pub(crate) fn write_position(&mut self, market: u16, user: u32, p: Position) {
        self.touch_user(user);
        self.note_user_market(market, user);
        self.positions.insert((market, user), p);
    }
    /// The position to change in place, stored flat if there is none.
    pub(crate) fn position_mut(&mut self, market: u16, user: u32) -> &mut Position {
        self.touch_user(user);
        self.note_user_market(market, user);
        self.positions.entry((market, user)).or_default()
    }
    /// Marks the Isolated position's margin balance unknown, or known again.
    pub(crate) fn set_isolated_unknown(&mut self, market: u16, user: u32, unknown: bool) {
        self.touch_user(user);
        if unknown {
            self.isolated_unknown.insert((market, user));
        } else {
            self.isolated_unknown.remove(&(market, user));
        }
    }
    /// Whether the position's isolated margin balance is unknown: a maker credit was not added to it, and
    /// nothing has set the balance since.
    pub fn isolated_unknown(&self, market: u16, user: u32) -> bool {
        self.isolated_unknown.contains(&(market, user))
    }
    /// Every `(market, user)` whose Isolated margin balance is unknown (see [`State::isolated_unknown`]), ascending.
    pub fn isolated_unknowns(&self) -> impl Iterator<Item = (u16, u32)> + '_ {
        self.isolated_unknown.iter().copied()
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
        self.touch_user(user);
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
        self.touch_user(user);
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
    /// The token is followed from here, and the manager's balance of it is zero until seeded.
    pub fn set_token_decimals(&mut self, token: Address, decimals: u8) {
        // Supported until the manager says otherwise: the config lists the tokens it lists.
        self.tokens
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
        &self.inexact
    }
    /// Seeds one account's resting gaps, read from storage.
    pub fn seed_gaps(&mut self, market: u16, user: u32, gaps: Gaps) {
        self.touch_user(user);
        self.gaps.seed(market, user, gaps);
    }
    /// Forgets one account's gaps: a write to them could not be computed.
    pub(crate) fn forget_gaps(&mut self, market: u16, user: u32) {
        self.touch_user(user);
        if self.forgotten.on
            && let Some(known) = self.gaps.get(market, user)
        {
            self.forgotten.lists.push((market, user, known));
        }
        self.gaps.set_unknown(market, user);
    }
    /// Declares that every non-zero gap of the market has been seeded: an account with no entry has zero
    /// gaps.
    pub fn set_gaps_complete(&mut self, market: u16) {
        // Every holder's gaps with no entry turn from unknown to zero.
        self.touch_market(market);
        self.gaps.set_complete(market);
    }
    /// The account's resting gaps. `None` = unknown: never seeded, or a write could not be computed.
    pub fn gaps(&self, market: u16, user: u32) -> Option<Gaps> {
        self.gaps.get(market, user)
    }
    /// Everything known of the resting gaps, to carry into another state. Seeding only: a write through this
    /// reference is not reported.
    pub const fn gap_book_mut(&mut self) -> &mut GapBook {
        &mut self.gaps
    }
    /// Sets the timestamp of the block whose logs are applied next. Feed freshness is judged against it.
    pub const fn begin_block(&mut self, timestamp: u64) {
        // The time is an input of every market's mark (a feed that is too old gives none).
        if timestamp != self.now {
            self.touch_oracle();
        }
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
    /// The mirrored oracle, to write: every write to it goes through here, so that it is reported.
    pub const fn oracle_mut(&mut self) -> &mut Oracle {
        self.touch_oracle();
        &mut self.oracle
    }
    /// Index, mark and impact prices of a market at the current block's timestamp. `None` = no mark.
    pub fn prices(&self, market: u16) -> Option<Prices> {
        self.oracle.prices(market, self.now)
    }

    /// The price of the market's mark feed at the current block's timestamp (see [`Oracle::external_mark`]).
    pub fn external_mark(&self, market: u16) -> Option<U256> {
        self.oracle.external_mark(market, self.now)
    }
}

/// Adds `market` to `user`'s ascending list in `by_user`, once.
fn note(by_user: &mut HashMap<u32, Vec<u16>>, user: u32, market: u16) {
    let markets = by_user.entry(user).or_default();
    if let Err(at) = markets.binary_search(&market) {
        markets.insert(at, market);
    }
}
