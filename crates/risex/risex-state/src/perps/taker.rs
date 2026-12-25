//! One taker placement, replayed level by level as `LibPerpsTradeSettlement` settles it (R§2.1).
//!
//! A level that does not take the position through zero only adds to an accumulator, applied as one fill at
//! the placement's end. A level that does is split in three runs around one maker order (Q§3) and each run
//! is settled as a slice: the slice that crosses zero applies the accumulator and then itself.
//!
//! @sol-file src/libraries/exchanges/perps/engine/trade/LibPerpsTradeSettlement.sol

use crate::{
    ids::Side,
    math::MathError,
    position::Position,
    sol::{LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee},
};
use alloy::primitives::{I256, U256};
use serde::{Deserialize, Serialize};

/// One level of a taker placement as the events and the book give it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct TakenLevel {
    /// The level's price, WAD.
    pub price: U256,
    /// Base taken at the level, WAD.
    pub size: U256,
    /// Its quote.
    pub quote: U256,
    /// What the taker pays for the level: trading fee plus, in a liquidation, the surcharge.
    pub fees: I256,
    /// The sizes of the runs `[before, maker, after]`, set when the level flips the position.
    pub runs: Option<[U256; 3]>,
    /// Side of the maker the runs are quoted for: the boundary maker of a flipping level.
    pub maker_side: Side,
}

/// The contract's transient accumulator of one placement.
#[derive(Default)]
struct Accumulated {
    size: U256,
    quote: U256,
    fees: I256,
}

impl Accumulated {
    fn add(&mut self, size: U256, quote: U256, fees: I256) -> Result<(), MathError> {
        self.size = self.size.checked_add(size).ok_or(MathError::Overflow)?;
        self.quote = self.quote.checked_add(quote).ok_or(MathError::Overflow)?;
        self.fees = self.fees.checked_add(fees).ok_or(MathError::Overflow)?;
        Ok(())
    }

    /// One fill of everything accumulated, if anything.
    ///
    /// @sol :359 `_settleAccumulated`
    fn settle(
        &mut self,
        position: &mut Position,
        funding: i128,
        side: Side,
        max_leverage: u8,
        release: bool,
    ) -> Result<I256, MathError> {
        let Self { size, quote, fees } = std::mem::take(self);
        if size.is_zero() {
            return Ok(I256::ZERO);
        }
        Ok(position
            .apply_fill(funding, size, quote, fees, side, max_leverage, release)?
            .pnl)
    }
}

/// Whether a fill of `size` takes the effective size (stored plus pending) through
/// zero, and that effective size. Zero counts as non-negative, so a short bought exactly to zero flips and
/// a long sold exactly to zero does not.
///
/// @sol :465 `_takerFlipState`
/// Diverges: a size above `type(int256).max` is an error where Solidity's cast wraps.
fn flip_state(
    stored: i128,
    pending: U256,
    size: U256,
    side: Side,
) -> Result<(bool, I256), MathError> {
    let toward = |from: I256, by: U256| {
        let by = I256::try_from(by).map_err(|_| MathError::Overflow)?;
        match side {
            Side::Buy => from.checked_add(by),
            Side::Sell => from.checked_sub(by),
        }
        .ok_or(MathError::Overflow)
    };
    let effective = toward(I256::unchecked_from(stored), pending)?;
    if effective.is_zero() {
        return Ok((!pending.is_zero(), effective));
    }
    let after = toward(effective, size)?;
    Ok((effective.is_negative() != after.is_negative(), effective))
}

/// The trigger step of a level that flips, 1-based within the level's segment, or `None` when it does not
/// flip. A short's closing step is rounded up; a long's is the step after its last closing one.
///
/// @sol :515 `_loadFlipBoundary`
/// Diverges: a step above `type(uint32).max` saturates to it where Solidity reverts; such a step is
/// outside every segment, so the caller finds no boundary there.
pub fn trigger_step(
    stored_size: i128,
    pending: U256,
    level_size: U256,
    side: Side,
    step_size: u64,
) -> Option<u32> {
    let (flips, effective) = flip_state(stored_size, pending, level_size, side).ok()?;
    if !flips {
        return None;
    }
    let step = U256::from(step_size);
    let close = effective.unsigned_abs();
    // `close` is at most 2^255 and `step` below 2^64: neither sum can wrap.
    let trigger = if effective.is_negative() {
        (close + step - U256::ONE).checked_div(step)?
    } else {
        close.checked_div(step)? + U256::ONE
    };
    // The contract reverts above `uint32`; such a step is outside every segment.
    Some(u32::try_from(trigger).unwrap_or(u32::MAX))
}

/// The non-empty runs of a flipping level as `(size, quote, fees)`. Each run is quoted on its own for the
/// boundary maker's side; its trading fee is the difference of the cumulative fee of the quote so far, so
/// the fees telescope to the level's. Whatever else the level charged goes to its last slice.
///
/// @sol :532 `_settleSlices`
/// @sol :558 `_settleNextSlice`
/// Diverges: each run's quote is recomputed where Solidity takes the three quotes of the fill boundary.
/// Diverges: in a liquidation the level's surcharge goes on the last slice where Solidity charges each
/// slice its share of the raw surcharge and refunds the excess at the flush (R§2.1).
fn slices(
    level: &TakenLevel,
    runs: &[U256; 3],
    taker_fee_ppm: i32,
) -> Result<Vec<(U256, U256, I256)>, MathError> {
    let overflow = || MathError::Overflow;
    let mut out = Vec::with_capacity(3);
    let (mut quote_so_far, mut fee_so_far) = (U256::ZERO, I256::ZERO);
    for run in runs.iter().filter(|run| !run.is_zero()) {
        let quote = quoteMakerFill(level.maker_side, *run, level.price)?;
        quote_so_far = quote_so_far.checked_add(quote).ok_or_else(overflow)?;
        let fee_after = tradingFee(quote_so_far, taker_fee_ppm)?;
        // A trading fee is a signed 256-bit product divided by 1e6, so below 2^236 in magnitude: the
        // difference of two cannot wrap.
        out.push((*run, quote, fee_after - fee_so_far));
        fee_so_far = fee_after;
    }
    if let Some(last) = out.last_mut() {
        // Zero outside a liquidation. In one it is the level's capped surcharge, where the contract charges
        // the raw one per slice and refunds at the flush: that is why a sliced liquidation is reported.
        last.2 = last
            .2
            .checked_add(level.fees.checked_sub(fee_so_far).ok_or_else(overflow)?)
            .ok_or_else(overflow)?;
    }
    Ok(out)
}

/// The trading fee the slices of a flipping level sum to, for the caller to check against the event's.
/// `None` for a level with no runs.
///
/// @sol :558 `_settleNextSlice`
pub(crate) fn sliced_taker_fee(
    level: &TakenLevel,
    taker_fee_ppm: i32,
) -> Result<Option<I256>, MathError> {
    let Some(runs) = &level.runs else {
        return Ok(None);
    };
    let mut quote = U256::ZERO;
    for run in runs.iter().filter(|run| !run.is_zero()) {
        quote = quote
            .checked_add(quoteMakerFill(level.maker_side, *run, level.price)?)
            .ok_or(MathError::Overflow)?;
    }
    tradingFee(quote, taker_fee_ppm).map(Some)
}

/// The levels in order, up to but not including the final flush. Returns the profit realized so far and
/// what is still accumulated.
///
/// @sol :74 onTakeLevel
/// @sol :491 `_replayFlip`
/// @sol :579 `_settleSlice`
fn replay(
    position: &mut Position,
    levels: &[TakenLevel],
    funding: i128,
    side: Side,
    taker_fee_ppm: i32,
    max_leverage: u8,
    release: bool,
) -> Result<(I256, Accumulated), MathError> {
    let mut acc = Accumulated::default();
    let mut pnl = I256::ZERO;
    for level in levels {
        let (flips, _) = flip_state(position.size, acc.size, level.size, side)?;
        let Some(runs) = level.runs.as_ref().filter(|_| flips) else {
            acc.add(level.size, level.quote, level.fees)?;
            continue;
        };
        for (size, quote, fees) in slices(level, runs, taker_fee_ppm)? {
            if flip_state(position.size, acc.size, size, side)?.0 {
                let realized = acc.settle(position, funding, side, max_leverage, release)?
                    + position
                        .apply_fill(funding, size, quote, fees, side, max_leverage, release)?
                        .pnl;
                pnl = pnl.checked_add(realized).ok_or(MathError::Overflow)?;
            } else {
                acc.add(size, quote, fees)?;
            }
        }
    }
    Ok((pnl, acc))
}

/// The stored size and the accumulated size the contract has after these levels of a placement: the inputs
/// of the next level's flip test. Sizes depend neither on fees nor on what a reduce releases, so neither is needed.
pub(crate) fn pending(
    mut position: Position,
    levels: &[TakenLevel],
    funding: i128,
    side: Side,
    max_leverage: u8,
) -> Result<(i128, U256), MathError> {
    let (_, acc) = replay(&mut position, levels, funding, side, 0, max_leverage, false)?;
    Ok((position.size, acc.size))
}

/// `LibPerpsTradeSettlement` for one placement: accumulate, settle a flipping level as slices, flush.
/// Returns the realized profit to credit to the taker. `taker_fee_ppm` is the taker's composite rate, which
/// prices the slices, `release` what [`Position::apply_fill`] takes. On error `position` may hold the fills applied
/// before it: pass a copy.
///
/// @sol :261 flushPlacement
pub fn settle_placement(
    position: &mut Position,
    levels: &[TakenLevel],
    funding: i128,
    side: Side,
    taker_fee_ppm: i32,
    max_leverage: u8,
    release: bool,
) -> Result<I256, MathError> {
    let (pnl, mut acc) = replay(
        position,
        levels,
        funding,
        side,
        taker_fee_ppm,
        max_leverage,
        release,
    )?;
    pnl.checked_add(acc.settle(position, funding, side, max_leverage, release)?)
        .ok_or(MathError::Overflow)
}
