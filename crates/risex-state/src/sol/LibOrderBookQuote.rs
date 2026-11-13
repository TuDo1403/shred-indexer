//! `LibOrderBookQuote`: the quote of a fill.
//!
//! @sol-file src/libraries/order-book/LibOrderBookQuote.sol

use super::FixedPointMathLib::{mulWad, mulWadUp};
use crate::{ids::Side, math::MathError};
use alloy::primitives::U256;

/// The quote of a fill: rounded up when the resting side sells, down when it buys, so the rounding always
/// favours the maker. Must fit `uint128`.
///
/// @sol :24 quoteMakerFill
pub fn quoteMakerFill(makerSide: Side, fillSize: U256, price: U256) -> Result<U256, MathError> {
    let quote = match makerSide {
        Side::Sell => mulWadUp(fillSize, price)?,
        Side::Buy => mulWad(fillSize, price)?,
    };
    if quote > U256::from(u128::MAX) {
        return Err(MathError::Overflow);
    }
    Ok(quote)
}
