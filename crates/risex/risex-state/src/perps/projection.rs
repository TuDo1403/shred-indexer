//! The contract's projected position: the stored one after the maker chunks still pending for it (Q§4.2).
//! This, not the stored position, is what `PerpsManager.getPosition` returns.

use crate::{
    book::ProjectedChunk,
    gaps::{Gaps, credit_maker_chunk},
    math::MathError,
    position::{MarginMode, Position},
    sol::{LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee, LibTick::toPriceUnchecked},
};
use alloy::primitives::{I256, U256};

/// A projected position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Projected {
    /// The stored position, its leverage defaulted, after each chunk in order.
    pub position: Position,
    /// What the chunks would realize. The contract adds it to no stored balance.
    pub pnl: I256,
    /// True for an Isolated position with at least one chunk whose resting gaps are not known: the
    /// credit to its margin balance is not added (M§4.8).
    pub credit_unknown: bool,
}

/// `LibDeferredMarketProjection`: each chunk is one `applyFill` on a copy of the stored position, with the
/// chunk's own quote and the order's fee rate, followed for an Isolated position by the resting-gap credit
/// from `gaps`, the account's stored gaps in the market (`None` = unknown). `release` is the state's
/// [`crate::state::State::isolated_release`]: a maker fill is voluntary.
///
/// @sol src/libraries/exchanges/perps/engine/projection/LibDeferredMarketProjection.sol:176 `_replay`
/// @sol src/libraries/exchanges/perps/engine/projection/LibDeferredMarketProjection.sol:246 `_applyChunk`
/// @sol src/libraries/exchanges/perps/engine/projection/LibDeferredMarketProjection.sol:237 `_isolatedGaps`
pub fn project(
    stored: Position,
    chunks: &[ProjectedChunk],
    step_size: u64,
    step_price: u64,
    max_leverage: u8,
    gaps: Option<Gaps>,
    release: bool,
) -> Result<Projected, MathError> {
    let mut position = stored;
    // The view reports the effective leverage, also with nothing pending.
    if position.leverage == 0 {
        position.leverage = max_leverage;
    }
    let mut pnl = I256::ZERO;
    for chunk in chunks {
        // A `u32` times a `u64` is below 2^96: it cannot wrap.
        let size = U256::from(chunk.steps) * U256::from(step_size);
        let quote = quoteMakerFill(chunk.side, size, toPriceUnchecked(chunk.tick, step_price))?;
        let fees = tradingFee(quote, i32::from(chunk.fee_ppm))?;
        let before = position.size;
        let outcome = position.apply_fill(
            chunk.funding,
            size,
            quote,
            fees,
            chunk.side,
            max_leverage,
            release,
        )?;
        pnl = pnl.checked_add(outcome.pnl).ok_or(MathError::Overflow)?;
        if let Some(gaps) = gaps {
            credit_maker_chunk(&mut position, before, size, chunk.side, gaps, outcome.pnl)?;
        }
    }
    Ok(Projected {
        position,
        pnl,
        credit_unknown: gaps.is_none()
            && !chunks.is_empty()
            && stored.margin_mode == MarginMode::Isolated,
    })
}
