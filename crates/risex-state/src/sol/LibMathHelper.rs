//! `LibMathHelper`: unit conversions (R§1.4).
//!
//! @sol-file src/libraries/misc/LibMathHelper.sol

use crate::math::{MathError, WAD};
use alloy::primitives::U256;

/// A token amount in its native decimals as WAD: `floor(rawAmount * 1e18 / 10^decimals)`.
///
/// @sol :20 toWad
/// Diverges: takes the decimals where Solidity takes the token and reads them.
pub fn toWad(rawAmount: U256, decimals: u8) -> Result<U256, MathError> {
    let scale = U256::from(10)
        .checked_pow(U256::from(decimals))
        .ok_or(MathError::Overflow)?;
    Ok(rawAmount
        .checked_mul(U256::from(WAD))
        .ok_or(MathError::Overflow)?
        / scale)
}
