//! `LibPerpsFee`: the fee of a quote.
//!
//! @sol-file src/libraries/exchanges/perps/engine/LibPerpsFee.sol

use super::LibConstant::BPS_DENOMINATOR;
use crate::math::{MathError, signed};
use alloy::primitives::{I256, U256};

/// `quote * feeBps / 1e6`, signed, truncated toward zero. Negative is a rebate.
///
/// @sol :21 tradingFee
/// Diverges: `feeBps` is `i32` where Solidity's is `int16`, so a caller can pass the sum of two rates.
/// Diverges: a quote above `type(int256).max` is an error where Solidity's cast wraps.
pub fn tradingFee(quote: U256, feeBps: i32) -> Result<I256, MathError> {
    let product = signed(quote)?
        .checked_mul(I256::unchecked_from(feeBps))
        .ok_or(MathError::Overflow)?;
    Ok(product / I256::unchecked_from(BPS_DENOMINATOR))
}
