//! Resting gaps: per side, the largest adverse distance between a resting order's limit price and the mark
//! at its placement, since the side last had no resting size (M§4).

use crate::{ids::Side, math::MathError};
use alloy::primitives::U256;

/// `RestingGaps` of one trading account, WAD price per unit size.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Gaps {
    /// Gap of the resting buys.
    pub bid: u128,
    /// Gap of the resting sells.
    pub ask: u128,
}

impl Gaps {
    /// The gap of one side's resting orders.
    pub const fn side(&self, side: Side) -> u128 {
        match side {
            Side::Buy => self.bid,
            Side::Sell => self.ask,
        }
    }
}

/// The struct a resting placement stores (M§4.3). `has_buy` / `has_sell`: whether the account had resting
/// size on that side before the order. A side without any restarts from zero, the order's own side is then
/// raised to its adverse gap against the placement `mark`. Both sides are written.
pub fn staged_gaps(
    stored: Gaps,
    has_buy: bool,
    has_sell: bool,
    side: Side,
    price: U256,
    mark: U256,
) -> Result<Gaps, MathError> {
    let mut staged = Gaps {
        bid: if has_buy { stored.bid } else { 0 },
        ask: if has_sell { stored.ask } else { 0 },
    };
    let adverse = match side {
        Side::Buy => price.saturating_sub(mark),
        Side::Sell => mark.saturating_sub(price),
    };
    let adverse = u128::try_from(adverse).map_err(|_| MathError::Overflow)?;
    match side {
        Side::Buy => staged.bid = staged.bid.max(adverse),
        Side::Sell => staged.ask = staged.ask.max(adverse),
    }
    Ok(staged)
}
