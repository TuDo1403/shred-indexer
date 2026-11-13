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
    isolatedFillCredit(before * tenth, after * tenth, claim, gap).unwrap()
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
        initialMargin(u(WAD), u(100 * WAD + 1), u(20 * WAD)).unwrap(),
        u(5 * WAD + 1)
    );
}
#[test]
fn initialMargin_takes_size_price_leverage() {
    assert_eq!(initialMargin(e18(2), e18(100), e18(20)), Ok(e18(10)));
    assert_eq!(
        initialMargin(e18(2), e18(20), e18(100)),
        Ok(u(4 * WAD / 10))
    );
}
#[test]
fn maintenanceMargin_takes_size_price_factor() {
    assert_eq!(maintenanceMargin(e18(3), e18(100), e18(75)), Ok(e18(4)));
    assert_eq!(
        maintenanceMargin(e18(3), e18(75), e18(100)),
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
