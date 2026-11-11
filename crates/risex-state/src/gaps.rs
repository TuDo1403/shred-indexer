//! Resting gaps: per side, the largest adverse distance between a resting order's limit price and the mark
//! at its placement, since the side last had no resting size (M§4).

use crate::{
    ids::Side,
    math::{MathError, mul_wad_up},
    position::{MarginMode, Position, to_uint112},
};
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

/// The quote a maker chunk adds to an Isolated position's margin balance (M§4.8):
/// `ceil(gap * kept / 1e18)`, where `kept` is the new leg on a flip and the chunk's size otherwise. A
/// close keeps nothing. `gap` is the stored gap of the maker's side.
pub fn isolated_fill_credit(
    size_before: i128,
    size_after: i128,
    claim_size: U256,
    gap: u128,
) -> Result<U256, MathError> {
    if size_after == 0 || gap == 0 {
        return Ok(U256::ZERO);
    }
    let flipped = size_before != 0 && (size_before < 0) != (size_after < 0);
    let kept = if flipped {
        U256::from(size_after.unsigned_abs())
    } else {
        claim_size
    };
    mul_wad_up(U256::from(gap), kept)
}

/// Adds that credit to `position`, which already holds the chunk's fill. Nothing for a Cross position.
pub(crate) fn credit_maker_chunk(
    position: &mut Position,
    size_before: i128,
    claim_size: U256,
    maker_side: Side,
    gaps: Gaps,
) -> Result<(), MathError> {
    if position.margin_mode != MarginMode::Isolated {
        return Ok(());
    }
    let credit = isolated_fill_credit(
        size_before,
        position.size,
        claim_size,
        gaps.side(maker_side),
    )?;
    position.isolated_balance = to_uint112(U256::from(position.isolated_balance) + credit)?;
    Ok(())
}
