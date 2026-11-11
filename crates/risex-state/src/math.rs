//! WAD arithmetic with the contracts' exact widths and rounding (R§1.3).
//!
//! Each helper mirrors one Solady 0.1.26 or project function, including where it reverts: a case the contract
//! reverts on is `MathError::Overflow` here, never a wrapped or saturated value.

use crate::ids::Side;
use alloy::primitives::{I256, U256, Uint, ruint::UintTryFrom};

/// 1e18, the fixed-point scale of sizes, prices, quotes and funding.
pub const WAD: u128 = 1_000_000_000_000_000_000;
/// Fee rates named "bps" in the contracts are parts per million (`LibConstant.BPS_DENOMINATOR`).
pub const BPS_DENOMINATOR: i64 = 1_000_000;
/// `LibConstant.LIQUIDATION_FEE_BPS`: 1% in parts per million.
const LIQUIDATION_FEE_PPM: u64 = 10_000;

const WAD_U: U256 = U256::from_limbs([WAD as u64, 0, 0, 0]);

/// Where the contract's checked arithmetic would revert.
#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
pub enum MathError {
    /// A result or intermediate does not fit the width the contract computes it in, or a division by zero.
    #[error("arithmetic overflow or division by zero where the contract reverts")]
    Overflow,
}

fn signed(x: U256) -> Result<I256, MathError> {
    I256::try_from(x).map_err(|_| MathError::Overflow)
}

/// `mulWad`: `floor(x * y / 1e18)`. The 256-bit product must not overflow.
pub fn mul_wad(x: U256, y: U256) -> Result<U256, MathError> {
    Ok(x.checked_mul(y).ok_or(MathError::Overflow)? / WAD_U)
}

/// `mulWadUp`: `ceil(x * y / 1e18)`. The 256-bit product must not overflow.
pub fn mul_wad_up(x: U256, y: U256) -> Result<U256, MathError> {
    let product = x.checked_mul(y).ok_or(MathError::Overflow)?;
    // The quotient is at most 2^256 / 1e18, so adding one cannot overflow.
    Ok(product / WAD_U + U256::from(product % WAD_U != U256::ZERO))
}

/// `sMulWad`: `x * y / 1e18` truncated toward zero. The signed 256-bit product must not overflow.
pub fn s_mul_wad(x: I256, y: I256) -> Result<I256, MathError> {
    // `I256` division truncates toward zero, as the EVM's `sdiv` does.
    Ok(x.checked_mul(y).ok_or(MathError::Overflow)? / signed(WAD_U)?)
}

/// `divWad`: `floor(x * 1e18 / y)`. `y == 0` and an overflowing `x * 1e18` are errors.
pub fn div_wad(x: U256, y: U256) -> Result<U256, MathError> {
    x.checked_mul(WAD_U)
        .ok_or(MathError::Overflow)?
        .checked_div(y)
        .ok_or(MathError::Overflow)
}

/// `fullMulDivUp`: `ceil(x * y / d)` over the full 512-bit product. `d == 0` and a result above 256 bits are
/// errors.
pub fn full_mul_div_up(x: U256, y: U256, d: U256) -> Result<U256, MathError> {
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

/// `LibPerpsFee` trading fee: `quote * fee_ppm / 1e6`, signed, truncated toward zero. Negative is a rebate.
pub fn trading_fee(quote: U256, fee_ppm: i32) -> Result<I256, MathError> {
    let product = signed(quote)?
        .checked_mul(I256::unchecked_from(fee_ppm))
        .ok_or(MathError::Overflow)?;
    Ok(product / I256::unchecked_from(BPS_DENOMINATOR))
}

/// `LibPerpsFee` raw liquidation surcharge: `mulDiv(quote, 10_000, 1_000_000)`, floored.
pub fn raw_liquidation_fee(quote: U256) -> Result<U256, MathError> {
    let product = quote
        .checked_mul(U256::from(LIQUIDATION_FEE_PPM))
        .ok_or(MathError::Overflow)?;
    Ok(product / U256::from(BPS_DENOMINATOR))
}

/// Funding a position owes since its snapshot: `sMulWad(accumulated - last, size)`. Positive means it pays.
/// The subtraction is a checked `int128` operation in the contract.
pub fn funding_payment(size: i128, last: i128, accumulated: i128) -> Result<I256, MathError> {
    let delta = accumulated.checked_sub(last).ok_or(MathError::Overflow)?;
    s_mul_wad(I256::unchecked_from(delta), I256::unchecked_from(size))
}

/// Initial margin: `ceil(size * price / leverage_wad)`.
pub fn initial_margin(size: U256, price: U256, leverage_wad: U256) -> Result<U256, MathError> {
    full_mul_div_up(size, price, leverage_wad)
}

/// Quote of a fill (`LibOrderBookQuote`): rounded up when the resting side sells, down when it buys, so the
/// rounding always favours the maker. Must fit `uint128`.
pub fn fill_quote(maker_side: Side, size: U256, price: U256) -> Result<U256, MathError> {
    let quote = match maker_side {
        Side::Sell => mul_wad_up(size, price)?,
        Side::Buy => mul_wad(size, price)?,
    };
    if quote > U256::from(u128::MAX) {
        return Err(MathError::Overflow);
    }
    Ok(quote)
}
