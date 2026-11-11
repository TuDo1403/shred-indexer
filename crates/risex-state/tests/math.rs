//! The arithmetic helpers against worked values and against the same formulas written the long way.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{I256, U256};
use proptest::prelude::*;
use risex_state::{ids::Side, math::*};

const W: i128 = WAD as i128;
const HALF: u128 = 500_000_000_000_000_000;

fn u(x: u128) -> U256 {
    U256::from(x)
}
fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}

#[test]
fn mul_wad_floors() {
    assert_eq!(mul_wad(u(3), u(HALF)).unwrap(), u(1)); // 1.5 -> 1
}
#[test]
fn mul_wad_up_ceils() {
    assert_eq!(mul_wad_up(u(3), u(HALF)).unwrap(), u(2)); // 1.5 -> 2
}
#[test]
fn mul_wad_up_exact() {
    assert_eq!(mul_wad_up(u(2), u(WAD)).unwrap(), u(2));
}
#[test]
fn mul_wad_errs_when_the_product_overflows_256_bits() {
    // Solady's mulWad reverts on a 256-bit product overflow even when the quotient would fit.
    assert_eq!(mul_wad(U256::MAX, u(2)), Err(MathError::Overflow));
    assert_eq!(mul_wad_up(U256::MAX, u(2)), Err(MathError::Overflow));
}
#[test]
fn s_mul_wad_truncates_toward_zero() {
    assert_eq!(s_mul_wad(i(-3), i(HALF as i128)).unwrap(), i(-1)); // -1.5 -> -1
    assert_eq!(s_mul_wad(i(3), i(-(HALF as i128))).unwrap(), i(-1));
    assert_eq!(s_mul_wad(i(3), i(HALF as i128)).unwrap(), i(1));
}
#[test]
fn s_mul_wad_errs_on_overflow() {
    assert_eq!(s_mul_wad(I256::MAX, i(2)), Err(MathError::Overflow));
}
#[test]
fn div_wad_floors() {
    assert_eq!(div_wad(u(1), u(3)).unwrap(), u(333_333_333_333_333_333));
}
#[test]
fn div_wad_by_zero_errs() {
    assert!(div_wad(u(1), u(0)).is_err());
}
#[test]
fn full_mul_div_up_uses_a_wide_product() {
    // (2^255 * 4) / 2^255 = 4: the product overflows 256 bits, the result does not.
    let big = U256::from(1) << 255;
    assert_eq!(full_mul_div_up(big, u(4), big).unwrap(), u(4));
    assert_eq!(full_mul_div_up(u(10), u(1), u(3)).unwrap(), u(4)); // 3.33 -> 4
}
#[test]
fn full_mul_div_up_errs_on_zero_divisor_and_wide_result() {
    assert!(full_mul_div_up(u(1), u(1), u(0)).is_err());
    assert!(full_mul_div_up(U256::MAX, u(2), u(1)).is_err());
}
#[test]
fn trading_fee_truncates_toward_zero_and_is_per_million() {
    assert_eq!(trading_fee(u(1_000_001), 5).unwrap(), i(5)); // 5.000005
    assert_eq!(trading_fee(u(1_000_001), -5).unwrap(), i(-5)); // rebate
    assert_eq!(trading_fee(u(1_999_999), -1).unwrap(), i(-1)); // -1.999999 -> -1
}
#[test]
fn raw_liquidation_fee_is_one_percent_floored() {
    assert_eq!(raw_liquidation_fee(u(199)).unwrap(), u(1));
}
#[test]
fn funding_payment_matches_r_1_3() {
    assert_eq!(funding_payment(2 * W, W, 3 * W / 2).unwrap(), i(W)); // (1.5-1)*2 = 1
    assert_eq!(funding_payment(-3, 0, W / 2).unwrap(), i(-1)); // -1.5 -> -1
}
#[test]
fn funding_payment_checks_the_int128_subtraction() {
    assert!(funding_payment(1, i128::MIN, 1).is_err());
}
#[test]
fn initial_margin_ceils() {
    // ceil(1e18 * (100e18+1) / 20e18) = 5e18 + 1
    assert_eq!(
        initial_margin(u(WAD), u(100 * WAD + 1), u(20 * WAD)).unwrap(),
        u(5 * WAD + 1)
    );
}
#[test]
fn fill_quote_rounds_by_maker_side() {
    assert_eq!(fill_quote(Side::Sell, u(3), u(HALF)).unwrap(), u(2));
    assert_eq!(fill_quote(Side::Buy, u(3), u(HALF)).unwrap(), u(1));
}
#[test]
fn fill_quote_must_fit_uint128() {
    assert!(fill_quote(Side::Buy, U256::MAX >> 64, u(WAD) << 64).is_err());
    // 2^128 exactly: the product fits 256 bits, the quote does not fit uint128.
    assert!(fill_quote(Side::Buy, U256::from(1) << 128, u(WAD)).is_err());
}

proptest! {
    // u128 * u128 fits 256 bits and i128 * i128 fits the signed 256, so plain wide integers are the reference.
    #[test]
    fn mul_wad_matches_reference(x in any::<u128>(), y in any::<u128>()) {
        prop_assert_eq!(mul_wad(u(x), u(y)).unwrap(), u(x) * u(y) / u(WAD));
    }
    #[test]
    fn mul_wad_up_matches_reference(x in any::<u128>(), y in any::<u128>()) {
        let p = u(x) * u(y);
        let ceil = (p + u(WAD - 1)) / u(WAD);
        prop_assert_eq!(mul_wad_up(u(x), u(y)).unwrap(), ceil);
    }
    #[test]
    fn s_mul_wad_matches_reference(x in any::<i128>(), y in any::<i128>()) {
        // Sign and magnitude: truncation toward zero is a floor of the magnitude.
        let mag = u(x.unsigned_abs()) * u(y.unsigned_abs()) / u(WAD);
        let mag = I256::try_from(mag).unwrap();
        let want = if (x < 0) == (y < 0) { mag } else { -mag };
        prop_assert_eq!(s_mul_wad(i(x), i(y)).unwrap(), want);
    }
}
