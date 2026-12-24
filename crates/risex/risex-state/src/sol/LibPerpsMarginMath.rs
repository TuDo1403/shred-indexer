//! `LibPerpsMarginMath`: the margin formulas of one position and its orders (M§4, M§5).
//!
//! @sol-file src/libraries/exchanges/perps/engine/LibPerpsMarginMath.sol

use super::{
    FixedPointMathLib::{fullMulDivUp, mulWadUp, sMulWad, zeroFloorSub},
    LibConstant::BPS_DENOMINATOR,
};
use crate::{
    gaps::Gaps,
    math::{MathError, signed},
    position::Position,
};
use alloy::primitives::{I256, U256};

/// How far a resting order's limit price is on the losing side of the mark: above it for a buy, below it
/// for a sell, else 0.
///
/// @sol :52 adverseGap
pub const fn adverseGap(isBuy: bool, price: U256, markPrice: U256) -> U256 {
    if isBuy {
        zeroFloorSub(price, markPrice)
    } else {
        zeroFloorSub(markPrice, price)
    }
}

/// The execution-loss reserve: `ceil(gaps.bid * buySize / 1e18) + ceil(gaps.ask * sellSize / 1e18)`.
///
/// @sol :64 executionLossReserve
pub fn executionLossReserve(gaps: Gaps, buySize: U256, sellSize: U256) -> Result<U256, MathError> {
    mulWadUp(U256::from(gaps.bid), buySize)?
        .checked_add(mulWadUp(U256::from(gaps.ask), sellSize)?)
        .ok_or(MathError::Overflow)
}

/// The quote a maker chunk adds to an Isolated position's margin balance (M§4.8): `ceil(gap * kept / 1e18)`,
/// where `kept` is the new leg on a flip and the chunk's size otherwise. A close keeps nothing, and neither does a
/// partial reduce that realized its slice. `gap` is the stored gap of the maker's side, `pnl` what the chunk's fill
/// realized.
///
/// Contracts before v0.1.32 have no `pnl`: a fill there realizes nothing unless it closes or flips, so this gives
/// their credit too.
///
/// @sol :85 isolatedFillCredit
pub fn isolatedFillCredit(
    sizeBefore: i128,
    sizeAfter: i128,
    claimSize: U256,
    gap: u128,
    pnl: I256,
) -> Result<U256, MathError> {
    if gap == 0 || sizeAfter == 0 {
        return Ok(U256::ZERO);
    }
    // `sizeBefore * sizeAfter < 0` without the product, which would not fit `i128`.
    let flipped = sizeBefore != 0 && (sizeBefore < 0) != (sizeAfter < 0);
    let kept = if flipped {
        U256::from(sizeAfter.unsigned_abs())
    } else if pnl.is_zero() {
        claimSize
    } else {
        return Ok(U256::ZERO);
    };
    mulWadUp(U256::from(gap), kept)
}

/// Unrealized profit at the mark: `sMulWad(size, markPrice) + quoteAmount`.
///
/// @sol :134 unsettledUsdc
pub fn unsettledUsdc(position: &Position, markPrice: U256) -> Result<I256, MathError> {
    sMulWad(I256::unchecked_from(position.size), signed(markPrice)?)?
        .checked_add(I256::unchecked_from(position.quote))
        .ok_or(MathError::Overflow)
}

/// Funding a position owes since its snapshot: `sMulWad(accumulated - last, size)`. Positive means it pays.
/// The subtraction is a checked `int128` operation in the contract.
///
/// @sol :150 calculateFundingPayment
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

/// A trusted maker's share of `margin`: `ceil(margin * scale / 1e6)`. A scale of 0 is the full margin.
///
/// @sol :165 marginAtScale
pub fn marginAtScale(margin: U256, scale: u32) -> Result<U256, MathError> {
    if scale == 0 {
        Ok(margin)
    } else {
        fullMulDivUp(margin, U256::from(scale), U256::from(BPS_DENOMINATOR))
    }
}

/// `ceil(size * markPrice / leverage)`, the leverage in WAD, at the margin `scale` ([`marginAtScale`]).
///
/// @sol :181 initialMargin
pub fn initialMargin(
    size: U256,
    markPrice: U256,
    leverage: U256,
    scale: u32,
) -> Result<U256, MathError> {
    marginAtScale(fullMulDivUp(size, markPrice, leverage)?, scale)
}

/// `ceil(size * markPrice / maintenanceMarginFactor)`, at the margin `scale` ([`marginAtScale`]).
///
/// @sol :201 maintenanceMargin
pub fn maintenanceMargin(
    size: U256,
    markPrice: U256,
    maintenanceMarginFactor: U256,
    scale: u32,
) -> Result<U256, MathError> {
    marginAtScale(
        fullMulDivUp(size, markPrice, maintenanceMarginFactor)?,
        scale,
    )
}

/// `max(|pos + buy|, |pos - sell|)`, the larger exposure if one side's orders all fill.
///
/// @sol :213 skewSize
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
/// @sol :242 isolatedMarginBalance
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
