use alloy::primitives::U256;
use risex_state::state::State;
use serde::{Deserialize, Serialize};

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
    /// Whether the oracle halted trading in the market: a Cross profit there backs no new risk.
    pub trading_halted: bool,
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
        trading_halted: state.oracle().trading_halted(market),
    })
}

/// What of a market is not in its row but changes what its holders' records hold: the maximum leverage a position
/// without one takes, and the book's grid, which is also whether there is a book.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketShape {
    /// The maximum leverage of the market's config.
    pub max_leverage: u8,
    /// The book's `(step_size, step_price)`; `None` when the state has no book.
    pub grid: Option<(u64, u64)>,
}

/// The shape of `market`; `None` when the state has no such market.
#[inline]
pub fn market_shape(state: &State, market: u16) -> Option<MarketShape> {
    Some(MarketShape {
        max_leverage: state.market(market)?.max_leverage,
        grid: state
            .book(market)
            .map(|book| (book.step_size(), book.step_price())),
    })
}
