//! What an event of the orders manager or of a fill hook means to a [`Book`], the same for every protocol that trades
//! on it: sizes in steps, the rate an order is stored with, and the book step of a placement.

use super::{Book, BookError};
use crate::ids::{RestingOrderId, WideOrderId};
use alloy::primitives::U256;
use risex_abi::RisexEvents;

/// A fill size in steps. The contract only ever fills whole steps.
///
/// @sol src/libraries/order-book/LibMatchingEngine.sol:332 `_settleTakeLevel`
pub(crate) fn whole_steps(size: U256, step_size: u64) -> Result<u32, BookError> {
    let broken = BookError::Inconsistent("fill size is not a whole number of steps");
    if step_size == 0 {
        return Err(broken);
    }
    let (steps, rest) = size.div_rem(U256::from(step_size));
    if !rest.is_zero() {
        return Err(broken);
    }
    u32::try_from(steps).map_err(|_| broken)
}

/// A base rate plus the builder's, as the contract stores it in an `int16`: above that it reverts.
///
/// @sol src/protocols/fee/FeeManager.sol:888 `_addBuilderFeeBps`
/// @sol src/protocols/order-book/OrdersManager.sol:664 `_emitPlaceOrder`
pub(crate) fn composite_rate(base: i16, builder: u16) -> Result<i16, BookError> {
    i16::try_from(i32::from(base) + i32::from(builder))
        .map_err(|_| BookError::Inconsistent("composite fee rate does not fit int16"))
}

/// The book step of a `PlaceOrder` (Q§2.1): the taker rate of the `segments` the placement took, `(tick, match
/// sequence)`, and the order it rests, of whose size it took `filled` steps first. Whether the book changed.
pub(crate) fn place(
    book: &mut Book,
    e: &RisexEvents::PlaceOrder,
    filled: u32,
    segments: &[(u32, u32)],
) -> Result<bool, BookError> {
    let id = WideOrderId(e.orderId.to());
    for (tick, match_seq) in segments {
        let rate = composite_rate(e.fee.takerFeeBps, e.fee.builderFeeBps)?;
        book.set_taker_fee(*tick, *match_seq, rate)?;
    }
    if id.is_resting() {
        // The event's size is the request; what the placement took first is not queued (Q§2.1).
        book.rest(
            RestingOrderId(id.0 >> 1),
            e.orderParams.sizeSteps,
            filled,
            e.orderParams.priceTicks.to(),
            composite_rate(e.fee.makerFeeBps, e.fee.builderFeeBps)?,
            e.orderParams.reduceOnly,
        )?;
    }
    Ok(id.is_resting() || !segments.is_empty())
}
