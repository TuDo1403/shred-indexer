//! `LibConstant`: the protocol's constants.
//!
//! @sol-file src/libraries/misc/LibConstant.sol

/// Fee rates named "bps" in the contracts are parts per million.
///
/// @sol :49 `BPS_DENOMINATOR`
pub const BPS_DENOMINATOR: i64 = 1_000_000;

/// The share of a maintenance margin at or below which a balance is in closeout: not exactly two thirds.
///
/// @sol :58 `CLOSEOUT_MARGIN_FACTOR`
pub const CLOSEOUT_MARGIN_FACTOR: u128 = 666_666_666_666_666_666;
