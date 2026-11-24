//! `LibPerpsMarginMath`: the margin formulas of one position and its orders (M§4, M§5).
//!
//! @sol-file src/libraries/exchanges/perps/engine/LibPerpsMarginMath.sol

use super::FixedPointMathLib::{fullMulDivUp, mulWadUp, sMulWad, zeroFloorSub};
use crate::{
    gaps::Gaps,
    math::{MathError, signed},
    position::Position,
};
use alloy::primitives::{I256, U256};

/// How far a resting order's limit price is on the losing side of the mark: above it for a buy, below it
/// for a sell, else 0.
///
/// @sol :47 adverseGap
pub const fn adverseGap(isBuy: bool, price: U256, markPrice: U256) -> U256 {
    if isBuy {
        zeroFloorSub(price, markPrice)
    } else {
        zeroFloorSub(markPrice, price)
    }
}

/// The execution-loss reserve: `ceil(gaps.bid * buySize / 1e18) + ceil(gaps.ask * sellSize / 1e18)`.
///
/// @sol :59 executionLossReserve
pub fn executionLossReserve(gaps: Gaps, buySize: U256, sellSize: U256) -> Result<U256, MathError> {
    mulWadUp(U256::from(gaps.bid), buySize)?
        .checked_add(mulWadUp(U256::from(gaps.ask), sellSize)?)
        .ok_or(MathError::Overflow)
}

/// The quote a maker chunk adds to an Isolated position's margin balance (M§4.8): `ceil(gap * kept / 1e18)`,
/// where `kept` is the new leg on a flip and the chunk's size otherwise. A close keeps nothing. `gap` is the
/// stored gap of the maker's side.
///
/// @sol :73 isolatedFillCredit
pub fn isolatedFillCredit(
    sizeBefore: i128,
    sizeAfter: i128,
    claimSize: U256,
    gap: u128,
) -> Result<U256, MathError> {
    if gap == 0 || sizeAfter == 0 {
        return Ok(U256::ZERO);
    }
    // `sizeBefore * sizeAfter < 0` without the product, which would not fit `i128`.
    let flipped = sizeBefore != 0 && (sizeBefore < 0) != (sizeAfter < 0);
    let kept = if flipped {
        U256::from(sizeAfter.unsigned_abs())
    } else {
        claimSize
    };
    mulWadUp(U256::from(gap), kept)
}

/// Unrealized profit at the mark: `sMulWad(size, markPrice) + quoteAmount`.
///
/// @sol :114 unsettledUsdc
pub fn unsettledUsdc(position: &Position, markPrice: U256) -> Result<I256, MathError> {
    sMulWad(I256::unchecked_from(position.size), signed(markPrice)?)?
        .checked_add(I256::unchecked_from(position.quote))
        .ok_or(MathError::Overflow)
}

/// Funding a position owes since its snapshot: `sMulWad(accumulated - last, size)`. Positive means it pays.
/// The subtraction is a checked `int128` operation in the contract.
///
/// @sol :130 calculateFundingPayment
pub fn calculateFundingPayment(
    positionSize: i128,
    lastFundingPayment: i128,
    accumulatedFundingPayment: i128,
) -> Result<I256, MathError> {
    let delta = accumulatedFundingPayment
        .checked_sub(lastFundingPayment)
        .ok_or(MathError::Overflow)?;
    sMulWad(
        I256::unchecked_from(delta),
        I256::unchecked_from(positionSize),
    )
}

/// `ceil(size * markPrice / leverage)`, the leverage in WAD.
///
/// @sol :145 initialMargin
pub fn initialMargin(size: U256, markPrice: U256, leverage: U256) -> Result<U256, MathError> {
    fullMulDivUp(size, markPrice, leverage)
}

/// `ceil(size * markPrice / maintenanceMarginFactor)`.
///
/// @sol :162 maintenanceMargin
pub fn maintenanceMargin(
    size: U256,
    markPrice: U256,
    maintenanceMarginFactor: U256,
) -> Result<U256, MathError> {
    fullMulDivUp(size, markPrice, maintenanceMarginFactor)
}

/// `max(|pos + buy|, |pos - sell|)`, the larger exposure if one side's orders all fill.
///
/// @sol :173 skewSize
/// Diverges: adds and subtracts signed where Solidity branches on the sign of `pos` and uses `dist`; the
/// results are equal (`tests/sol.rs`), but an order size above `type(int256).max` is an error here.
pub fn skewSize(pos: i128, buy: U256, sell: U256) -> Result<U256, MathError> {
    let pos = I256::unchecked_from(pos);
    let long = pos.checked_add(signed(buy)?).ok_or(MathError::Overflow)?;
    let short = pos.checked_sub(signed(sell)?).ok_or(MathError::Overflow)?;
    Ok(long.unsigned_abs().max(short.unsigned_abs()))
}

/// An Isolated position's margin balance: `isolatedUsdcBalance + unsettledUsdc - funding owed`.
///
/// @sol :202 isolatedMarginBalance
pub fn isolatedMarginBalance(
    position: &Position,
    markPrice: U256,
    accumulatedFundingPayment: i128,
) -> Result<I256, MathError> {
    let fundingPayment = calculateFundingPayment(
        position.size,
        position.last_funding,
        accumulatedFundingPayment,
    )?;
    I256::unchecked_from(position.isolated_balance)
        .checked_add(unsettledUsdc(position, markPrice)?)
        .and_then(|balance| balance.checked_sub(fundingPayment))
        .ok_or(MathError::Overflow)
}
