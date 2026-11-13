//! The contracts' pure formulas, mirrored: one module per Solidity library, one function per Solidity
//! function, with the Solidity name and argument order and this crate's integer types.
//!
//! Every item carries `@sol <file>:<line> <name>`: where the Solidity item is declared at contracts tag
//! `v0.1.30` (the file is the module's `@sol-file` when left out). `risex-audit mirror` checks every such
//! line against a contracts checkout and, after an upgrade, lists the items to read again. A deliberate
//! difference from the Solidity is on a line starting `Diverges:`.
//!
//! A case the contract reverts on is [`crate::math::MathError`] here, never a wrapped or saturated value.
#![allow(non_snake_case)]

pub mod FixedPointMathLib;
pub mod LibConstant;
pub mod LibMarginTotals;
pub mod LibMarkPrice;
pub mod LibMathHelper;
pub mod LibOrderBookQuote;
pub mod LibPerpsFee;
pub mod LibPerpsMarginMath;
pub mod LibPerpsRiskResolution;
pub mod LibStepMath;
pub mod LibTick;
