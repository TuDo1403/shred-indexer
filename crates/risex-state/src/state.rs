//! The settled state the reducer maintains: markets, positions, collateral balances and the account registry.

use crate::{
    position::Position,
    reduce::{Inexact, TakerFill},
};
use alloy::primitives::{Address, I256};
use std::collections::HashMap;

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

/// Settled perps state. Mutated only through [`State::apply`] and the setters used for seeding.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct State {
    pub(crate) contracts: Contracts,
    pub(crate) markets: HashMap<u16, Market>,
    pub(crate) positions: HashMap<(u16, u32), Position>,
    pub(crate) balances: HashMap<(Address, u32), I256>,
    pub(crate) user_ids: HashMap<Address, u32>,
    pub(crate) token_decimals: HashMap<Address, u8>,
    pub(crate) inexact: Vec<(u16, u32, Inexact)>,
    /// Taker placements whose levels have been seen but whose `PlaceOrder` has not. Transaction-scoped.
    pub(crate) taker_fills: Vec<TakerFill>,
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
            token_decimals: HashMap::new(),
            inexact: Vec::new(),
            taker_fills: Vec::new(),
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
    }
    /// Seeds a token's ERC-20 decimals, needed to scale deposit and withdrawal amounts.
    pub fn set_token_decimals(&mut self, token: Address, decimals: u8) {
        self.token_decimals.insert(token, decimals);
    }
    /// Positions the reducer could not compute exactly, with why. Cleared by [`State::set_position`].
    pub fn inexact(&self) -> &[(u16, u32, Inexact)] {
        &self.inexact
    }
}
