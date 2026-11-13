//! `LibStepMath`: step arithmetic of a price level's queue (Q§1.9).
//!
//! @sol-file src/libraries/order-book/LibStepMath.sol

/// How much of an order of `width` steps, with `prefixBefore` steps queued in front of it, lies below the
/// `frontier`: `min(sat(frontier - prefixBefore), width)`.
///
/// @sol :17 intervalOverlap
/// Diverges: `width` is `u32` where Solidity's is `uint64`, and so is the result, which `width` bounds.
pub fn intervalOverlap(frontier: u64, prefixBefore: u64, width: u32) -> u32 {
    // Bounded by `width`, so the cast cannot truncate.
    saturatingSub(frontier, prefixBefore).min(u64::from(width)) as u32
}

/// `max(a - b, 0)`.
///
/// @sol :27 saturatingSub
pub const fn saturatingSub(a: u64, b: u64) -> u64 {
    a.saturating_sub(b)
}
