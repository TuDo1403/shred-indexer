//! The mirror of the contracts' pure formulas: worked values, the same formulas written the long way, and
//! for every function whose arguments are not interchangeable a value that differs when two are swapped.
#![allow(clippy::unwrap_used, missing_docs, non_snake_case)]

use alloy::primitives::{I256, U256};
use proptest::prelude::*;
use risex_state::{
    gaps::Gaps,
    ids::Side,
    margin::Facts,
    math::{MathError, WAD},
    position::Position,
    sol::{
        FixedPointMathLib::*, LibConstant::*, LibMarginTotals, LibMarkPrice::median3,
        LibMathHelper::toWad, LibOrderBookQuote::quoteMakerFill, LibPerpsFee::tradingFee,
        LibPerpsMarginMath::*, LibPerpsRiskResolution::*, LibStepMath::*,
        LibTick::toPriceUnchecked,
    },
};

const W: i128 = WAD as i128;
const HALF: u128 = 500_000_000_000_000_000;

fn u(x: u128) -> U256 {
    U256::from(x)
}
fn i(x: i128) -> I256 {
    I256::try_from(x).unwrap()
}
/// Whole units in WAD.
fn e18(x: u128) -> U256 {
    U256::from(x * WAD)
}

// FixedPointMathLib

#[test]
fn mulWad_floors() {
    assert_eq!(mulWad(u(3), u(HALF)).unwrap(), u(1)); // 1.5 -> 1
}
#[test]
fn mulWadUp_ceils() {
    assert_eq!(mulWadUp(u(3), u(HALF)).unwrap(), u(2)); // 1.5 -> 2
}
#[test]
fn mulWadUp_exact() {
    assert_eq!(mulWadUp(u(2), u(WAD)).unwrap(), u(2));
}
#[test]
fn mulWad_errs_when_the_product_overflows_256_bits() {
    // Solady's mulWad reverts on a 256-bit product overflow even when the quotient would fit.
    assert_eq!(mulWad(U256::MAX, u(2)), Err(MathError::Overflow));
    assert_eq!(mulWadUp(U256::MAX, u(2)), Err(MathError::Overflow));
}
#[test]
fn sMulWad_truncates_toward_zero() {
    assert_eq!(sMulWad(i(-3), i(HALF as i128)).unwrap(), i(-1)); // -1.5 -> -1
    assert_eq!(sMulWad(i(3), i(-(HALF as i128))).unwrap(), i(-1));
    assert_eq!(sMulWad(i(3), i(HALF as i128)).unwrap(), i(1));
}
#[test]
fn sMulWad_errs_on_overflow() {
    assert_eq!(sMulWad(I256::MAX, i(2)), Err(MathError::Overflow));
}
#[test]
fn divWad_floors() {
    assert_eq!(divWad(u(1), u(3)).unwrap(), u(333_333_333_333_333_333));
}
#[test]
fn divWad_by_zero_errs() {
    assert!(divWad(u(1), u(0)).is_err());
}
#[test]
fn divWad_divides_its_first_by_its_second() {
    assert_eq!(divWad(e18(1), e18(4)).unwrap(), u(WAD / 4));
    assert_eq!(divWad(e18(4), e18(1)).unwrap(), e18(4));
}
#[test]
fn fullMulDivUp_uses_a_wide_product() {
    // (2^255 * 4) / 2^255 = 4: the product overflows 256 bits, the result does not.
    let big = U256::from(1) << 255;
    assert_eq!(fullMulDivUp(big, u(4), big).unwrap(), u(4));
    assert_eq!(fullMulDivUp(u(10), u(1), u(3)).unwrap(), u(4)); // 3.33 -> 4
}
#[test]
fn fullMulDivUp_errs_on_zero_divisor_and_wide_result() {
    assert!(fullMulDivUp(u(1), u(1), u(0)).is_err());
    assert!(fullMulDivUp(U256::MAX, u(2), u(1)).is_err());
}
#[test]
fn fullMulDivUp_divides_by_its_third_argument() {
    assert_eq!(fullMulDivUp(u(6), u(7), u(4)).unwrap(), u(11)); // 10.5 -> 11
    assert_eq!(fullMulDivUp(u(6), u(4), u(7)).unwrap(), u(4));
}
#[test]
fn zeroFloorSub_subtracts_its_second_from_its_first() {
    assert_eq!(zeroFloorSub(u(5), u(3)), u(2));
    assert_eq!(zeroFloorSub(u(3), u(5)), u(0));
}
#[test]
fn avg_floors_without_the_sum() {
    assert_eq!(avg(u(1), u(2)), u(1));
    assert_eq!(avg(U256::MAX, U256::MAX), U256::MAX);
}

// LibConstant, LibPerpsFee, LibOrderBookQuote

#[test]
fn the_constants() {
    assert_eq!(BPS_DENOMINATOR, 1_000_000);
    assert_eq!(CLOSEOUT_MARGIN_FACTOR, 666_666_666_666_666_666);
}
#[test]
fn tradingFee_truncates_toward_zero_and_is_per_million() {
    assert_eq!(tradingFee(u(1_000_001), 5).unwrap(), i(5)); // 5.000005
    assert_eq!(tradingFee(u(1_000_001), -5).unwrap(), i(-5)); // rebate
    assert_eq!(tradingFee(u(1_999_999), -1).unwrap(), i(-1)); // -1.999999 -> -1
}
#[test]
fn quoteMakerFill_rounds_up_only_when_the_maker_sells() {
    assert_eq!(quoteMakerFill(Side::Sell, u(3), u(HALF)).unwrap(), u(2));
    assert_eq!(quoteMakerFill(Side::Buy, u(3), u(HALF)).unwrap(), u(1));
}
#[test]
fn quoteMakerFill_must_fit_uint128() {
    assert!(quoteMakerFill(Side::Buy, U256::MAX >> 64, u(WAD) << 64).is_err());
    // 2^128 exactly: the product fits 256 bits, the quote does not fit uint128.
    assert!(quoteMakerFill(Side::Buy, U256::from(1) << 128, u(WAD)).is_err());
}

// LibPerpsMarginMath

#[test]
fn adverseGap_is_the_distance_on_the_wrong_side_of_the_mark() {
    assert_eq!(adverseGap(true, e18(103), e18(100)), e18(3));
    assert_eq!(adverseGap(true, e18(99), e18(100)), u(0));
    assert_eq!(adverseGap(false, e18(98), e18(100)), e18(2));
    assert_eq!(adverseGap(false, e18(101), e18(100)), u(0));
}
#[test]
fn executionLossReserve_rounds_each_side_up() {
    let half = u(HALF);
    assert_eq!(
        executionLossReserve(Gaps { bid: 3, ask: 3 }, half, half),
        Ok(u(4))
    );
}
#[test]
fn executionLossReserve_pairs_bid_with_buy_and_ask_with_sell() {
    let gaps = Gaps {
        bid: 2 * WAD,
        ask: 5 * WAD,
    };
    assert_eq!(executionLossReserve(gaps, e18(1), e18(10)), Ok(e18(52)));
    assert_eq!(executionLossReserve(gaps, e18(10), e18(1)), Ok(e18(25)));
}

/// The credit of one maker chunk with sizes in tenths of a unit and the gap in wei.
fn credit(before: i128, after: i128, claim: u128, gap: u128) -> U256 {
    let tenth = W / 10;
    let claim = U256::from(claim * (WAD / 10));
    isolatedFillCredit(before * tenth, after * tenth, claim, gap, i(0)).unwrap()
}
/// A reduce that settled its slice released the margin of what it closed: the gap has nothing left to back.
#[test]
fn a_fill_that_realized_credits_nothing_but_a_new_leg() {
    let tenth = W / 10;
    let credit = |before, after, claim, pnl| {
        isolatedFillCredit(before * tenth, after * tenth, claim, 2 * WAD, i(pnl)).unwrap()
    };
    assert_eq!(credit(20, 10, e18(1), 5), U256::ZERO);
    assert_eq!(credit(20, 10, e18(1), -5), U256::ZERO);
    assert_eq!(credit(-10, 20, e18(3), 5), e18(4));
}
#[test]
fn marginAtScale_ceils_the_share_and_reads_zero_as_the_full_margin() {
    assert_eq!(marginAtScale(e18(10), 0), Ok(e18(10)));
    assert_eq!(marginAtScale(e18(10), 1_000_000), Ok(e18(10)));
    assert_eq!(marginAtScale(e18(10), 500_000), Ok(e18(5)));
    assert_eq!(marginAtScale(u(3), 500_000), Ok(u(2)));
    assert_eq!(marginAtScale(u(1), 1), Ok(u(1)));
    assert_eq!(marginAtScale(u(0), 1), Ok(u(0)));
}
#[test]
fn increase_credits_the_chunk() {
    assert_eq!(credit(10, 15, 5, 2 * WAD), e18(1));
}
#[test]
fn credit_rounds_up() {
    assert_eq!(credit(0, 5, 5, 3), U256::from(2));
}
#[test]
fn flip_credits_the_new_leg_only() {
    assert_eq!(credit(-10, 20, 30, 2 * WAD), e18(4));
}
#[test]
fn close_credits_nothing() {
    assert_eq!(credit(10, 0, 10, 2 * WAD), U256::ZERO);
}
#[test]
fn partial_reduction_credits_the_chunk() {
    assert_eq!(credit(20, 10, 10, 2 * WAD), e18(2));
}
#[test]
fn zero_gap_credits_nothing() {
    assert_eq!(credit(10, 15, 5, 0), U256::ZERO);
}
#[test]
fn isolatedFillCredit_takes_before_after_claim_gap() {
    // A flip from -1 to +2 keeps the new leg (2); read the other way round it is a flip to -1 (1).
    assert_eq!(credit(-10, 20, 30, 2 * WAD), e18(4));
    assert_eq!(credit(20, -10, 30, 2 * WAD), e18(2));
    // Not a flip: the claim is kept, whatever the sizes.
    assert_eq!(credit(10, 40, 7, 2 * WAD), u(14 * WAD / 10));
}

fn position() -> Position {
    Position {
        size: 2 * W,
        quote: -150 * W,
        last_funding: W,
        isolated_balance: 20 * WAD,
        ..Position::default()
    }
}
#[test]
fn unsettledUsdc_is_the_value_at_the_mark_plus_the_quote() {
    assert_eq!(unsettledUsdc(&position(), e18(100)), Ok(i(50 * W)));
}
#[test]
fn calculateFundingPayment_matches_r_1_3() {
    assert_eq!(calculateFundingPayment(2 * W, W, 3 * W / 2).unwrap(), i(W)); // (1.5-1)*2 = 1
    assert_eq!(calculateFundingPayment(-3, 0, W / 2).unwrap(), i(-1)); // -1.5 -> -1
}
#[test]
fn calculateFundingPayment_checks_the_int128_subtraction() {
    assert!(calculateFundingPayment(1, i128::MIN, 1).is_err());
}
#[test]
fn calculateFundingPayment_takes_size_last_accumulated() {
    assert_eq!(calculateFundingPayment(2 * W, W, 3 * W).unwrap(), i(4 * W));
    assert_eq!(calculateFundingPayment(2 * W, 3 * W, W).unwrap(), i(-4 * W));
    assert_eq!(calculateFundingPayment(W, 2 * W, 3 * W).unwrap(), i(W));
}
#[test]
fn initialMargin_ceils() {
    // ceil(1e18 * (100e18+1) / 20e18) = 5e18 + 1
    assert_eq!(
        initialMargin(u(WAD), u(100 * WAD + 1), u(20 * WAD), 0).unwrap(),
        u(5 * WAD + 1)
    );
}
#[test]
fn initialMargin_takes_size_price_leverage() {
    assert_eq!(initialMargin(e18(2), e18(100), e18(20), 0), Ok(e18(10)));
    assert_eq!(
        initialMargin(e18(2), e18(20), e18(100), 0),
        Ok(u(4 * WAD / 10))
    );
}
#[test]
fn maintenanceMargin_takes_size_price_factor() {
    assert_eq!(maintenanceMargin(e18(3), e18(100), e18(75), 0), Ok(e18(4)));
    assert_eq!(
        maintenanceMargin(e18(3), e18(75), e18(100), 0),
        Ok(u(225 * WAD / 100))
    );
}
#[test]
fn skewSize_takes_the_worse_side() {
    assert_eq!(skewSize(2 * W, e18(1), e18(5)), Ok(e18(3)));
    assert_eq!(skewSize(-2 * W, e18(1), e18(5)), Ok(e18(7)));
}
#[test]
fn skewSize_takes_position_buy_sell() {
    assert_eq!(skewSize(10 * W, e18(3), e18(8)), Ok(e18(13)));
    assert_eq!(skewSize(10 * W, e18(8), e18(3)), Ok(e18(18)));
}
#[test]
fn isolatedMarginBalance_is_balance_plus_unsettled_minus_funding() {
    // 20 + (2 * 100 - 150) - (3 - 1) * 2
    assert_eq!(
        isolatedMarginBalance(&position(), e18(100), 3 * W),
        Ok(i(66 * W))
    );
}

// LibMarginTotals, LibPerpsRiskResolution

fn totals() -> Facts {
    Facts {
        pnl: i(5 * W),
        funding: i(2 * W),
        unsettled: i(-7 * W),
        usage: e18(11),
        im: e18(13),
        mm: e18(3),
        position_mm: e18(1),
        halted_profit: i(4 * W),
    }
}
#[test]
fn the_balances_of_the_totals() {
    let t = totals();
    assert_eq!(LibMarginTotals::collateral(&t, i(100 * W)), Ok(i(103 * W)));
    assert_eq!(LibMarginTotals::crossBalance(&t, i(100 * W)), Ok(i(85 * W)));
    assert_eq!(LibMarginTotals::freeBalance(&t, i(85 * W)), Ok(e18(72)));
    assert_eq!(LibMarginTotals::freeBalance(&t, i(12 * W)), Ok(u(0)));
}
#[test]
fn add_sums_every_field() {
    let mut t = totals();
    LibMarginTotals::add(&mut t, &totals()).unwrap();
    assert_eq!(t.pnl, i(10 * W));
    assert_eq!(t.funding, i(4 * W));
    assert_eq!(t.unsettled, i(-14 * W));
    assert_eq!(t.halted_profit, i(8 * W));
    assert_eq!(
        (t.usage, t.im, t.mm, t.position_mm),
        (e18(22), e18(26), e18(6), e18(2))
    );
    let mut wide = Facts {
        im: U256::MAX,
        ..Facts::default()
    };
    assert_eq!(
        LibMarginTotals::add(&mut wide, &totals()),
        Err(MathError::Overflow)
    );
}
#[test]
fn the_risk_thresholds() {
    let margin = e18(9);
    assert_eq!(isUnhealthy(i(9 * W), margin), Ok(false));
    assert_eq!(isUnhealthy(i(9 * W - 1), margin), Ok(true));
    // 9e18 * 0.666666666666666666 = 5_999_999_999_999_999_994
    assert_eq!(
        isInCloseout(i(5_999_999_999_999_999_995), margin),
        Ok(false)
    );
    assert_eq!(isInCloseout(i(5_999_999_999_999_999_994), margin), Ok(true));
    // `toInt256` reverts above the signed range.
    assert!(isUnhealthy(i(0), U256::MAX).is_err());
    assert!(isInCloseout(i(0), U256::MAX).is_err());
}

// LibMarkPrice, LibTick, LibMathHelper, LibStepMath

#[test]
fn median3_clamps_its_third_between_the_other_two() {
    assert_eq!(median3(u(10), u(1), u(10)), u(10));
    assert_eq!(median3(u(3), u(1), u(2)), u(2));
    assert_eq!(median3(u(1), u(2), u(3)), u(2));
}
#[test]
fn toPriceUnchecked_is_exact() {
    assert_eq!(
        toPriceUnchecked(208_490, 10_000_000_000_000),
        U256::from(2_084_900_000_000_000_000u128)
    );
}
#[test]
fn toWad_scales_six_decimals_by_1e12() {
    assert_eq!(
        toWad(U256::from(1_500_000), 6).unwrap(),
        u(1_500_000_000_000_000_000)
    );
}
#[test]
fn toWad_floors_above_18_decimals() {
    assert_eq!(toWad(U256::from(19), 19).unwrap(), U256::from(1));
}
#[test]
fn toWad_errs_when_the_scale_overflows() {
    assert!(toWad(U256::MAX, 6).is_err());
    assert!(toWad(U256::from(1), 78).is_err()); // 10^78 does not fit 256 bits
}
#[test]
fn intervalOverlap_takes_frontier_before_width() {
    assert_eq!(intervalOverlap(10, 4, 3), 3);
    assert_eq!(intervalOverlap(10, 8, 3), 2);
    assert_eq!(intervalOverlap(4, 10, 3), 0);
}
#[test]
fn saturatingSub_stops_at_zero() {
    assert_eq!(saturatingSub(5, 3), 2);
    assert_eq!(saturatingSub(3, 5), 0);
}

proptest! {
    // u128 * u128 fits 256 bits and i128 * i128 fits the signed 256, so plain wide integers are the reference.
    #[test]
    fn mulWad_matches_reference(x in any::<u128>(), y in any::<u128>()) {
        prop_assert_eq!(mulWad(u(x), u(y)).unwrap(), u(x) * u(y) / u(WAD));
    }
    #[test]
    fn mulWadUp_matches_reference(x in any::<u128>(), y in any::<u128>()) {
        let p = u(x) * u(y);
        let ceil = (p + u(WAD - 1)) / u(WAD);
        prop_assert_eq!(mulWadUp(u(x), u(y)).unwrap(), ceil);
    }
    #[test]
    fn sMulWad_matches_reference(x in any::<i128>(), y in any::<i128>()) {
        // Sign and magnitude: truncation toward zero is a floor of the magnitude.
        let mag = u(x.unsigned_abs()) * u(y.unsigned_abs()) / u(WAD);
        let mag = I256::try_from(mag).unwrap();
        let want = if (x < 0) == (y < 0) { mag } else { -mag };
        prop_assert_eq!(sMulWad(i(x), i(y)).unwrap(), want);
    }
    // The contract branches on the sign and uses `dist`; the mirror adds and subtracts signed.
    #[test]
    fn skewSize_matches_the_contracts_branches(pos in any::<i128>(), buy in any::<u128>(), sell in any::<u128>()) {
        let (size, buy, sell) = (u(pos.unsigned_abs()), u(buy), u(sell));
        let dist = |a: U256, b: U256| a.max(b) - a.min(b);
        let (long, short) = if pos >= 0 {
            (size + buy, dist(size, sell))
        } else {
            (dist(size, buy), size + sell)
        };
        prop_assert_eq!(skewSize(pos, buy, sell).unwrap(), long.max(short));
    }
}

/// Every function over its full input width, against references in 512-bit integers.
///
/// The references are written from the Solidity of `risex-contracts` at tag `v0.1.30` (the libraries named at
/// each) and from Solady 0.1.26 (`FixedPointMathLib`), not from the Rust under test: a 512-bit product cannot
/// overflow, so each reference states where the contract reverts as a comparison with 2^256 or 2^255, and
/// computes the rest exactly. Signed values are a sign and a magnitude. Inputs are weighted towards 0, 1, the
/// maximum and its neighbour, powers of two, and multiples of WAD. `PROPTEST_CASES` sets the cases (256).
#[allow(clippy::missing_const_for_fn, clippy::nonminimal_bool)]
mod full_range {
    use std::cell::Cell;

    use alloy::primitives::{Sign, aliases::U512, ruint::UintTryFrom};
    use proptest::test_runner::TestRunner;
    use risex_state::position::MarginMode;

    use super::*;

    // ---- the reference

    fn w(x: U256) -> U512 {
        U512::from(x)
    }
    fn wad() -> U512 {
        U512::from(WAD)
    }
    /// The value as 256 bits, `None` when it does not fit: where the contract reverts.
    fn narrow(x: U512) -> Option<U256> {
        U256::uint_try_from(x).ok()
    }

    type S = (bool, U512);

    fn s_of(x: I256) -> S {
        (x.is_negative(), U512::from(x.unsigned_abs()))
    }
    fn s_of_i128(x: i128) -> S {
        (x < 0, U512::from(x.unsigned_abs()))
    }
    fn s_of_u(x: U256) -> S {
        (false, w(x))
    }
    fn s_neg((n, m): S) -> S {
        (!n, m)
    }
    fn s_mul(a: S, b: S) -> S {
        (a.0 != b.0, a.1 * b.1)
    }
    fn s_add(a: S, b: S) -> S {
        if a.0 == b.0 {
            (a.0, a.1 + b.1)
        } else if a.1 >= b.1 {
            (a.0, a.1 - b.1)
        } else {
            (b.0, b.1 - a.1)
        }
    }
    fn s_sub(a: S, b: S) -> S {
        s_add(a, s_neg(b))
    }
    /// The value as a signed 256-bit integer, `None` when it does not fit: where checked arithmetic reverts.
    fn s_fit((neg, mag): S) -> Option<I256> {
        let mag = narrow(mag)?;
        let sign = if neg && mag != U256::ZERO {
            Sign::Negative
        } else {
            Sign::Positive
        };
        I256::checked_from_sign_and_abs(sign, mag)
    }
    /// `SafeCastLib.toInt256`.
    fn to_int256(x: U256) -> Option<I256> {
        s_fit(s_of_u(x))
    }
    /// A signed value fits `int128`: where a checked `int128` operation reverts.
    fn fits_i128(s: S) -> bool {
        let limit = U512::from(1u8) << 127;
        if s.0 { s.1 <= limit } else { s.1 < limit }
    }

    // FixedPointMathLib (Solady 0.1.26)

    fn ref_mul_wad(x: U256, y: U256) -> Option<U256> {
        let p = w(x) * w(y);
        narrow(p)?; // `MulWadFailed`: the 256-bit product overflows
        narrow(p / wad())
    }
    fn ref_mul_wad_up(x: U256, y: U256) -> Option<U256> {
        let p = w(x) * w(y);
        narrow(p)?;
        narrow((p + wad() - U512::from(1u8)) / wad())
    }
    fn ref_s_mul_wad(x: I256, y: I256) -> Option<I256> {
        let p = s_mul(s_of(x), s_of(y));
        s_fit(p)?; // `SMulWadFailed`: the signed 256-bit product overflows
        s_fit((p.0, p.1 / wad()))
    }
    fn ref_div_wad(x: U256, y: U256) -> Option<U256> {
        if y == U256::ZERO {
            return None; // `DivWadFailed`
        }
        let p = w(x) * wad();
        narrow(p)?;
        narrow(p / w(y))
    }
    fn ref_full_mul_div_up(x: U256, y: U256, d: U256) -> Option<U256> {
        if d == U256::ZERO {
            return None; // `FullMulDivFailed`
        }
        let p = w(x) * w(y);
        narrow((p + w(d) - U512::from(1u8)) / w(d)) // a result of 256 bits or more reverts
    }

    // ---- the inputs

    /// Mostly the edges of a 256-bit range, then anything.
    fn wide() -> impl Strategy<Value = U256> {
        let one = U256::from(1u8);
        prop_oneof![
            1 => Just(U256::ZERO),
            1 => Just(one),
            1 => Just(U256::MAX),
            1 => Just(U256::MAX - one),
            3 => (0..256usize, -1i8..=1).prop_map(move |(k, d)| {
                let p = one << k;
                match d {
                    -1 => p - one,
                    1 => p.wrapping_add(one),
                    _ => p,
                }
            }),
            3 => (any::<[u64; 4]>(), -1i8..=1).prop_map(move |(limbs, d)| {
                let multiple = (U256::from_limbs(limbs) / U256::from(WAD)) * U256::from(WAD);
                match d {
                    -1 => multiple.wrapping_sub(one),
                    1 => multiple.wrapping_add(one),
                    _ => multiple,
                }
            }),
            // Close to the limits of the signed range, of 256 bits and of 128 bits, where a sum or a
            // product of two 128-bit values starts to overflow.
            4 => (any::<u128>(), 0..4usize, any::<bool>()).prop_map(move |(d, which, up)| {
                let base = [one << 255, U256::MAX, one << 128, one << 64][which];
                if up { base.wrapping_add(U256::from(d)) } else { base.wrapping_sub(U256::from(d)) }
            }),
            6 => any::<[u64; 4]>().prop_map(U256::from_limbs),
            4 => (any::<[u64; 4]>(), 0..256usize).prop_map(|(limbs, s)| U256::from_limbs(limbs) >> s),
        ]
    }

    fn swide() -> impl Strategy<Value = I256> {
        prop_oneof![
            1 => Just(I256::MIN),
            1 => Just(I256::MAX),
            1 => Just(I256::MINUS_ONE),
            1 => Just(I256::ZERO),
            1 => Just(I256::ONE),
            1 => Just(I256::MIN + I256::ONE),
            10 => wide().prop_map(I256::from_raw),
        ]
    }

    fn edge_u128() -> impl Strategy<Value = u128> {
        prop_oneof![
            1 => Just(0u128),
            1 => Just(1u128),
            1 => Just(u128::MAX),
            2 => (0..128u32).prop_map(|k| 1u128 << k),
            6 => any::<u128>(),
            3 => (any::<u128>(), 0..128u32).prop_map(|(x, s)| x >> s),
        ]
    }

    fn edge_i128() -> impl Strategy<Value = i128> {
        prop_oneof![
            1 => Just(i128::MIN),
            1 => Just(i128::MAX),
            1 => Just(-1i128),
            1 => Just(0i128),
            1 => Just(1i128),
            8 => edge_u128().prop_map(|x| x as i128),
        ]
    }

    fn edge_u64() -> impl Strategy<Value = u64> {
        prop_oneof![
            1 => Just(0u64),
            1 => Just(1u64),
            1 => Just(u64::MAX),
            6 => any::<u64>(),
            3 => (any::<u64>(), 0..64u32).prop_map(|(x, s)| x >> s),
        ]
    }

    fn side() -> impl Strategy<Value = Side> {
        prop_oneof![Just(Side::Buy), Just(Side::Sell)]
    }

    // ---- the comparison

    /// The port gives the reference's value, and an error exactly where the contract reverts. Whether it
    /// reverted is returned, for the count of the cases that did.
    fn same<T: PartialEq + std::fmt::Debug>(
        port: Result<T, MathError>,
        reference: Option<T>,
    ) -> Result<bool, TestCaseError> {
        match (port, reference) {
            (Ok(got), Some(want)) => {
                prop_assert_eq!(got, want);
                Ok(false)
            }
            (Err(MathError::Overflow), None) => Ok(true),
            (port, reference) => {
                prop_assert!(false, "the port gave {port:?}, the contract {reference:?}");
                unreachable!()
            }
        }
    }

    /// Runs `check` over the strategy; fails on the first input it rejects, and when the run never reached
    /// a value or, if `reverts`, never reached a revert.
    fn prove<S: Strategy>(
        name: &str,
        strategy: S,
        reverts: bool,
        check: impl Fn(S::Value) -> Result<bool, TestCaseError>,
    ) {
        let (values, reverted) = (Cell::new(0u32), Cell::new(0u32));
        let mut runner = TestRunner::default();
        runner
            .run(&strategy, |input| {
                let counter = if check(input)? { &reverted } else { &values };
                counter.set(counter.get() + 1);
                Ok(())
            })
            .unwrap_or_else(|failure| panic!("{name}: {failure}"));
        assert!(values.get() > 0, "{name}: no case returned a value");
        if reverts {
            assert!(reverted.get() > 0, "{name}: no case reached a revert");
        }
    }

    // ---- FixedPointMathLib

    #[test]
    fn mulWad_full_range() {
        prove("mulWad", (wide(), wide()), true, |(x, y)| {
            same(mulWad(x, y), ref_mul_wad(x, y))
        });
    }
    #[test]
    fn mulWadUp_full_range() {
        prove("mulWadUp", (wide(), wide()), true, |(x, y)| {
            same(mulWadUp(x, y), ref_mul_wad_up(x, y))
        });
    }
    #[test]
    fn sMulWad_full_range() {
        prove("sMulWad", (swide(), swide()), true, |(x, y)| {
            same(sMulWad(x, y), ref_s_mul_wad(x, y))
        });
    }
    #[test]
    fn divWad_full_range() {
        prove("divWad", (wide(), wide()), true, |(x, y)| {
            same(divWad(x, y), ref_div_wad(x, y))
        });
    }
    #[test]
    fn fullMulDivUp_full_range() {
        prove(
            "fullMulDivUp",
            (wide(), wide(), wide()),
            true,
            |(x, y, d)| same(fullMulDivUp(x, y, d), ref_full_mul_div_up(x, y, d)),
        );
    }
    #[test]
    fn zeroFloorSub_and_avg_full_range() {
        prove("zeroFloorSub", (wide(), wide()), false, |(x, y)| {
            let want = if x > y { x - y } else { U256::ZERO };
            prop_assert_eq!(zeroFloorSub(x, y), want);
            // `avg` is the floor of the mean, whatever the sum would overflow to.
            prop_assert_eq!(avg(x, y), narrow((w(x) + w(y)) / U512::from(2u8)).unwrap());
            Ok(false)
        });
    }

    // ---- LibMathHelper, LibStepMath, LibMarkPrice, LibTick

    /// `10 ** decimals` in `uint256`: checked, so above 2^256 it reverts.
    fn ref_pow10(decimals: u8) -> Option<U512> {
        let mut scale = U512::from(1u8);
        for _ in 0..decimals {
            scale *= U512::from(10u8);
            narrow(scale)?;
        }
        Some(scale)
    }

    #[test]
    fn toWad_full_range() {
        let decimals =
            prop_oneof![8 => 0..=30u8, 2 => Just(77u8), 2 => Just(78u8), 2 => any::<u8>()];
        prove("toWad", (wide(), decimals), true, |(raw, decimals)| {
            let reference = (|| {
                let scale = ref_pow10(decimals)?;
                let p = w(raw) * wad();
                narrow(p)?;
                narrow(p / scale)
            })();
            same(toWad(raw, decimals), reference)
        });
    }

    #[test]
    fn intervalOverlap_and_saturatingSub_full_range() {
        prove(
            "intervalOverlap",
            (edge_u64(), edge_u64(), any::<u32>()),
            false,
            |(frontier, prefix, width)| {
                let behind = i128::from(frontier) - i128::from(prefix);
                let want = behind.max(0).min(i128::from(width));
                prop_assert_eq!(i128::from(intervalOverlap(frontier, prefix, width)), want);
                prop_assert_eq!(i128::from(saturatingSub(frontier, prefix)), behind.max(0));
                Ok(false)
            },
        );
    }

    #[test]
    fn median3_is_the_middle_of_three() {
        prove("median3", (wide(), wide(), wide()), false, |(a, b, c)| {
            let mut sorted = [a, b, c];
            sorted.sort();
            prop_assert_eq!(median3(a, b, c), sorted[1]);
            Ok(false)
        });
    }

    #[test]
    fn toPriceUnchecked_is_the_exact_product() {
        // The contract's tick is 24 bits; the port takes 32 and the product is exact in both.
        prove(
            "toPriceUnchecked",
            (any::<u32>(), edge_u64()),
            false,
            |(tick, step)| {
                prop_assert_eq!(
                    toPriceUnchecked(tick, step),
                    narrow(U512::from(tick) * U512::from(step)).unwrap()
                );
                Ok(false)
            },
        );
    }

    // ---- LibPerpsFee, LibOrderBookQuote

    #[test]
    fn tradingFee_full_range() {
        let fee = prop_oneof![
            1 => Just(0i32), 1 => Just(1i32), 1 => Just(-1i32),
            1 => Just(i32::from(i16::MAX)), 1 => Just(i32::from(i16::MIN)),
            4 => any::<i16>().prop_map(i32::from), 2 => any::<i32>(),
        ];
        prove("tradingFee", (wide(), fee), true, |(quote, fee)| {
            // `int256(quote)` wraps above `type(int256).max` in the contract; the port errs there instead
            // (documented), so there is no contract value to compare with.
            let Some(signed_quote) = to_int256(quote) else {
                prop_assert_eq!(tradingFee(quote, fee), Err(MathError::Overflow));
                return Ok(true);
            };
            let reference = (|| {
                let p = s_mul(s_of(signed_quote), s_of_i128(i128::from(fee)));
                s_fit(p)?;
                s_fit((p.0, p.1 / U512::from(1_000_000u32)))
            })();
            same(tradingFee(quote, fee), reference)
        });
    }

    #[test]
    fn quoteMakerFill_full_range() {
        prove(
            "quoteMakerFill",
            (side(), wide(), wide()),
            true,
            |(s, size, price)| {
                let quote = match s {
                    Side::Sell => ref_mul_wad_up(size, price),
                    Side::Buy => ref_mul_wad(size, price),
                };
                // `SafeCastLib.toUint128`.
                let reference = quote.filter(|q| *q <= U256::from(u128::MAX));
                same(quoteMakerFill(s, size, price), reference)
            },
        );
    }

    // ---- LibPerpsRiskResolution

    #[test]
    fn isUnhealthy_and_isInCloseout_full_range() {
        prove("isUnhealthy", (swide(), wide()), true, |(balance, mm)| {
            // `maintenanceMargin.toInt256()` reverts above the signed range.
            let healthy_side = to_int256(mm).map(|mm| {
                let diff = s_sub(s_of(balance), s_of(mm));
                diff.0 && diff.1 != U512::ZERO // balance - mm < 0
            });
            let a = same(isUnhealthy(balance, mm), healthy_side)?;
            let closeout = to_int256(mm)
                .and_then(|mm| ref_s_mul_wad(mm, I256::try_from(CLOSEOUT_MARGIN_FACTOR).unwrap()))
                .map(|closeout| {
                    let diff = s_sub(s_of(balance), s_of(closeout));
                    (diff.0 && diff.1 != U512::ZERO) || diff.1 == U512::ZERO // balance - closeout <= 0
                });
            let b = same(isInCloseout(balance, mm), closeout)?;
            Ok(a || b)
        });
    }

    // ---- LibPerpsMarginMath

    #[test]
    fn adverseGap_full_range() {
        prove(
            "adverseGap",
            (any::<bool>(), wide(), wide()),
            false,
            |(buy, price, mark)| {
                let (high, low) = if buy { (price, mark) } else { (mark, price) };
                let want = if high > low { high - low } else { U256::ZERO };
                prop_assert_eq!(adverseGap(buy, price, mark), want);
                Ok(false)
            },
        );
    }

    #[test]
    fn executionLossReserve_full_range() {
        prove(
            "executionLossReserve",
            (edge_u128(), edge_u128(), wide(), wide()),
            true,
            |(bid, ask, buy, sell)| {
                let reference = (|| {
                    let sum = w(ref_mul_wad_up(u(bid), buy)?) + w(ref_mul_wad_up(u(ask), sell)?);
                    narrow(sum)
                })();
                same(
                    executionLossReserve(Gaps { bid, ask }, buy, sell),
                    reference,
                )
            },
        );
    }

    #[test]
    fn isolatedFillCredit_full_range() {
        prove(
            "isolatedFillCredit",
            (edge_i128(), edge_i128(), wide(), edge_u128(), -1..=1i8),
            true,
            |(before, after, claim, gap, pnl)| {
                let pnl = I256::try_from(pnl).unwrap();
                let reference = (|| {
                    if gap == 0 || after == 0 {
                        return Some(U256::ZERO);
                    }
                    // `sizeBefore * sizeAfter < 0` in `int256`, which two 128-bit values cannot overflow.
                    let product = s_mul(s_of_i128(before), s_of_i128(after));
                    let kept = if product.0 && product.1 != U512::ZERO {
                        U256::from(after.unsigned_abs())
                    } else if pnl.is_zero() {
                        claim
                    } else {
                        U256::ZERO
                    };
                    ref_mul_wad_up(u(gap), kept)
                })();
                same(
                    isolatedFillCredit(before, after, claim, gap, pnl),
                    reference,
                )
            },
        );
    }

    /// `unsettledUsdc` of a position of `size` and `quote`: `sMulWad(size, mark.toInt256()) + quote`.
    fn ref_unsettled(size: i128, quote: i128, mark: U256) -> Option<I256> {
        let mark = to_int256(mark)?;
        let pnl = ref_s_mul_wad(I256::try_from(size).unwrap(), mark)?;
        s_fit(s_add(s_of(pnl), s_of_i128(quote)))
    }
    /// `calculateFundingPayment`: `(accumulated - last)` is a checked `int128`, then `sMulWad` with the size.
    fn ref_funding(size: i128, last: i128, accumulated: i128) -> Option<I256> {
        let delta = s_sub(s_of_i128(accumulated), s_of_i128(last));
        if !fits_i128(delta) {
            return None;
        }
        ref_s_mul_wad(s_fit(delta)?, I256::try_from(size).unwrap())
    }

    fn position(size: i128, quote: i128, last_funding: i128, isolated: u128) -> Position {
        Position {
            size,
            quote,
            last_funding,
            leverage: 10,
            margin_mode: MarginMode::Isolated,
            isolated_balance: isolated,
        }
    }

    #[test]
    fn unsettledUsdc_full_range() {
        prove(
            "unsettledUsdc",
            (edge_i128(), edge_i128(), wide()),
            true,
            |(size, quote, mark)| {
                same(
                    unsettledUsdc(&position(size, quote, 0, 0), mark),
                    ref_unsettled(size, quote, mark),
                )
            },
        );
    }

    #[test]
    fn calculateFundingPayment_full_range() {
        prove(
            "calculateFundingPayment",
            (edge_i128(), edge_i128(), edge_i128()),
            true,
            |(size, last, accumulated)| {
                same(
                    calculateFundingPayment(size, last, accumulated),
                    ref_funding(size, last, accumulated),
                )
            },
        );
    }

    #[test]
    fn initialMargin_and_maintenanceMargin_full_range() {
        prove(
            "margin",
            (wide(), wide(), wide(), 0..=1_000_000u32),
            true,
            |(size, mark, factor, scale)| {
                let full = ref_full_mul_div_up(size, mark, factor);
                let reference = match scale {
                    0 => full,
                    _ => full.and_then(|m| {
                        ref_full_mul_div_up(m, U256::from(scale), U256::from(1_000_000))
                    }),
                };
                let a = same(initialMargin(size, mark, factor, scale), reference)?;
                let b = same(maintenanceMargin(size, mark, factor, scale), reference)?;
                Ok(a || b)
            },
        );
    }

    /// `skewSize` as the contract writes it, branching on the sign of `pos`, with `uint256` sums that revert.
    fn ref_skew(pos: i128, buy: U256, sell: U256) -> Option<U256> {
        let size = U256::from(pos.unsigned_abs());
        let dist = |a: U256, b: U256| if a > b { a - b } else { b - a };
        let (long, short) = if pos >= 0 {
            (narrow(w(size) + w(buy))?, dist(size, sell))
        } else {
            (dist(size, buy), narrow(w(size) + w(sell))?)
        };
        Some(long.max(short))
    }

    #[test]
    fn skewSize_full_range() {
        prove(
            "skewSize",
            (edge_i128(), wide(), wide()),
            true,
            |(pos, buy, sell)| {
                let reference = ref_skew(pos, buy, sell);
                let port = skewSize(pos, buy, sell);
                // Documented: the port adds and subtracts as signed 256-bit integers, so where the contract
                // returns a value above 2^255 - 2^127 (an order size of 2^255 or more, which no chain
                // state reaches), the port errs. Everywhere else the two agree.
                if let (Err(_), Some(value)) = (&port, reference) {
                    let bound = (U256::from(1u8) << 255) - (U256::from(1u8) << 127);
                    prop_assert!(value >= bound, "the port errs for {value}");
                    return Ok(true);
                }
                same(port, reference)
            },
        );
    }

    #[test]
    fn isolatedMarginBalance_full_range() {
        prove(
            "isolatedMarginBalance",
            (
                edge_i128(),
                edge_i128(),
                edge_i128(),
                edge_u128(),
                wide(),
                edge_i128(),
            ),
            true,
            |(size, quote, last, isolated, mark, accumulated)| {
                let reference = (|| {
                    let funding = ref_funding(size, last, accumulated)?;
                    let unsettled = ref_unsettled(size, quote, mark)?;
                    let sum = s_fit(s_add(s_of_u(U256::from(isolated)), s_of(unsettled)))?;
                    s_fit(s_sub(s_of(sum), s_of(funding)))
                })();
                same(
                    isolatedMarginBalance(
                        &position(size, quote, last, isolated),
                        mark,
                        accumulated,
                    ),
                    reference,
                )
            },
        );
    }

    // ---- LibMarginTotals

    fn facts() -> impl Strategy<Value = Facts> {
        (
            (swide(), swide(), swide(), swide()),
            (wide(), wide(), wide(), wide()),
        )
            .prop_map(
                |((pnl, funding, unsettled, halted_profit), (usage, im, mm, position_mm))| Facts {
                    pnl,
                    funding,
                    unsettled,
                    usage,
                    im,
                    mm,
                    position_mm,
                    halted_profit,
                },
            )
    }

    fn ref_collateral(f: &Facts, stored: I256) -> Option<I256> {
        let sum = s_fit(s_add(s_of(stored), s_of(f.pnl)))?;
        s_fit(s_sub(s_of(sum), s_of(f.funding)))
    }
    fn ref_cross_balance(f: &Facts, stored: I256) -> Option<I256> {
        let collateral = ref_collateral(f, stored)?;
        let with_unsettled = s_fit(s_add(s_of(collateral), s_of(f.unsettled)))?;
        s_fit(s_sub(s_of(with_unsettled), s_of_u(f.usage)))?;
        let usage = to_int256(f.usage)?;
        s_fit(s_sub(s_of(with_unsettled), s_of(usage)))
    }

    #[test]
    fn collateral_and_crossBalance_full_range() {
        prove("collateral", (facts(), swide()), true, |(f, stored)| {
            let a = same(
                LibMarginTotals::collateral(&f, stored),
                ref_collateral(&f, stored),
            )?;
            let b = same(
                LibMarginTotals::crossBalance(&f, stored),
                ref_cross_balance(&f, stored),
            )?;
            Ok(a || b)
        });
    }

    #[test]
    fn freeBalance_full_range() {
        prove("freeBalance", (facts(), swide()), true, |(f, balance)| {
            // `max(balance - im.toInt256(), 0).toUint256()`.
            let reference = (|| {
                let im = to_int256(f.im)?;
                let free = s_fit(s_sub(s_of(balance), s_of(im)))?;
                Some(if free.is_negative() {
                    U256::ZERO
                } else {
                    free.into_raw()
                })
            })();
            same(LibMarginTotals::freeBalance(&f, balance), reference)
        });
    }

    #[test]
    fn add_sums_every_field_or_leaves_the_totals_as_they_were() {
        prove("add", (facts(), facts()), true, |(a, b)| {
            let reference = (|| {
                Some(Facts {
                    pnl: s_fit(s_add(s_of(a.pnl), s_of(b.pnl)))?,
                    funding: s_fit(s_add(s_of(a.funding), s_of(b.funding)))?,
                    unsettled: s_fit(s_add(s_of(a.unsettled), s_of(b.unsettled)))?,
                    usage: narrow(w(a.usage) + w(b.usage))?,
                    im: narrow(w(a.im) + w(b.im))?,
                    mm: narrow(w(a.mm) + w(b.mm))?,
                    position_mm: narrow(w(a.position_mm) + w(b.position_mm))?,
                    halted_profit: s_fit(s_add(s_of(a.halted_profit), s_of(b.halted_profit)))?,
                })
            })();
            let mut total = a;
            let result = LibMarginTotals::add(&mut total, &b);
            if reference.is_none() {
                prop_assert_eq!(total, a, "the contract reverts, so nothing was added");
            }
            same(result.map(|()| total), reference)
        });
    }
}
