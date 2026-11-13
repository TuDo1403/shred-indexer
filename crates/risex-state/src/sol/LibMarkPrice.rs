//! `LibMarkPrice`: the pure part of the mark price (M§2.3).
//!
//! @sol-file src/libraries/oracles/LibMarkPrice.sol

use alloy::primitives::U256;

/// The median of three: `c` clamped between `a` and `b`.
///
/// @sol :119 median3
pub fn median3(a: U256, b: U256, c: U256) -> U256 {
    c.clamp(a.min(b), a.max(b))
}
