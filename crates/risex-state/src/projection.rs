//! The contract's projected position: the stored one after the maker chunks still pending for it (Q§4.2).
//! This, not the stored position, is what `PerpsManager.getPosition` returns.

use crate::{
    book::ProjectedChunk,
    ids::tick_price,
    math::{MathError, fill_quote, trading_fee},
    position::{MarginMode, Position},
};
use alloy::primitives::{I256, U256};

/// A projected position.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Projected {
    /// The stored position, its leverage defaulted, after each chunk in order.
    pub position: Position,
    /// What the chunks would realize. The contract adds it to no stored balance.
    pub pnl: I256,
    /// False for an Isolated position with at least one chunk: the resting-gap credit to its margin
    /// balance is not added (R§5.2).
    pub exact: bool,
}

/// `LibDeferredMarketProjection`: each chunk is one `applyFill` on a copy of the stored position, with the
/// chunk's own quote and the order's fee rate.
pub fn project(
    stored: Position,
    chunks: &[ProjectedChunk],
    step_size: u64,
    step_price: u64,
    max_leverage: u8,
) -> Result<Projected, MathError> {
    let mut position = stored;
    // The view reports the effective leverage, also with nothing pending.
    if position.leverage == 0 {
        position.leverage = max_leverage;
    }
    let mut pnl = I256::ZERO;
    for chunk in chunks {
        let size = U256::from(chunk.steps) * U256::from(step_size);
        let quote = fill_quote(chunk.side, size, tick_price(chunk.tick, step_price))?;
        let fees = trading_fee(quote, i32::from(chunk.fee_ppm))?;
        let outcome =
            position.apply_fill(chunk.funding, size, quote, fees, chunk.side, max_leverage)?;
        pnl = pnl.checked_add(outcome.pnl).ok_or(MathError::Overflow)?;
    }
    Ok(Projected {
        position,
        pnl,
        exact: chunks.is_empty() || stored.margin_mode != MarginMode::Isolated,
    })
}
