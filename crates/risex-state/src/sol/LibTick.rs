//! `LibTick`: ticks and prices (R§1.2).
//!
//! @sol-file src/libraries/order-book/price-level-queue/LibTick.sol

use alloy::primitives::U256;

/// Price of a tick in WAD: `tick * stepPrice`, exact.
///
/// @sol :38 toPriceUnchecked
/// Diverges: `stepPrice` is `u64` where Solidity's is `uint256`.
pub fn toPriceUnchecked(tick: u32, stepPrice: u64) -> U256 {
    // A `u32` times a `u64` is below 2^96: the contract's checked multiplication cannot revert here.
    U256::from(tick) * U256::from(stepPrice)
}
