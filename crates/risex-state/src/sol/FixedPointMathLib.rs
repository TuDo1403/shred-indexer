//! Solady 0.1.26 `FixedPointMathLib`: WAD arithmetic with its exact rounding and reverts (R§1.3).
//!
//! @sol-file dependencies/solady-0.1.26/src/utils/FixedPointMathLib.sol

use crate::math::{MathError, WAD, signed};
use alloy::primitives::{I256, U256, Uint, ruint::UintTryFrom};

const WAD_U: U256 = U256::from_limbs([WAD as u64, 0, 0, 0]);

/// `floor(x * y / 1e18)`. The 256-bit product must not overflow.
///
/// @sol :64 mulWad
pub fn mulWad(x: U256, y: U256) -> Result<U256, MathError> {
    Ok(x.checked_mul(y).ok_or(MathError::Overflow)? / WAD_U)
}

/// `x * y / 1e18` truncated toward zero. The signed 256-bit product must not overflow.
///
/// @sol :79 sMulWad
pub fn sMulWad(x: I256, y: I256) -> Result<I256, MathError> {
    // `I256` division truncates toward zero, as the EVM's `sdiv` does.
    Ok(x.checked_mul(y).ok_or(MathError::Overflow)? / signed(WAD_U)?)
}

/// `ceil(x * y / 1e18)`. The 256-bit product must not overflow.
///
/// @sol :109 mulWadUp
pub fn mulWadUp(x: U256, y: U256) -> Result<U256, MathError> {
    let product = x.checked_mul(y).ok_or(MathError::Overflow)?;
    // The quotient is at most 2^256 / 1e18, so adding one cannot overflow.
    Ok(product / WAD_U + U256::from(product % WAD_U != U256::ZERO))
}

/// `floor(x * 1e18 / y)`. `y == 0` and an overflowing `x * 1e18` are errors.
///
/// @sol :133 divWad
pub fn divWad(x: U256, y: U256) -> Result<U256, MathError> {
    x.checked_mul(WAD_U)
        .ok_or(MathError::Overflow)?
        .checked_div(y)
        .ok_or(MathError::Overflow)
}

/// `ceil(x * y / d)` over the full 512-bit product. `d == 0` and a result above 256 bits are errors.
///
/// @sol :548 fullMulDivUp
pub fn fullMulDivUp(x: U256, y: U256, d: U256) -> Result<U256, MathError> {
    if d == U256::ZERO {
        return Err(MathError::Overflow);
    }
    let product: Uint<512, 8> = x.widening_mul(y);
    let (quotient, remainder) = product.div_rem(Uint::<512, 8>::from(d));
    let floor = U256::uint_try_from(quotient).map_err(|_| MathError::Overflow)?;
    floor
        .checked_add(U256::from(remainder != Uint::<512, 8>::ZERO))
        .ok_or(MathError::Overflow)
}

/// `max(x - y, 0)`.
///
/// @sol :657 zeroFloorSub
pub const fn zeroFloorSub(x: U256, y: U256) -> U256 {
    x.saturating_sub(y)
}

/// `floor((x + y) / 2)` without the sum, so it cannot overflow.
///
/// @sol :1073 avg
pub fn avg(x: U256, y: U256) -> U256 {
    (x & y) + ((x ^ y) >> 1)
}
