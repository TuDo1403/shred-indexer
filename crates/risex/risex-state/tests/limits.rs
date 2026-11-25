//! The collateral manager's limits: the keeper's policy, the global bucket, and the manager's balance of each
//! collateral token, which `LimitsSynced` states the sum of.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::primitives::{Address, U256};
use common::*;
use risex_abi::{Event, RisexEvents as E, RisexEventsEvents as Ev, Transfer};
use risex_state::{
    limits::{Bucket, Policy},
    math::MathError,
    reduce::{Applied, ReduceError},
    state::State,
};

/// A second collateral token, with 18 decimals.
const DAI: Address = address_of(0xd1);

const fn address_of(byte: u8) -> Address {
    Address::repeat_byte(byte)
}

fn transfer(from: Address, to: Address, value: u64) -> Event {
    Event::Transfer(Transfer {
        from,
        to,
        value: U256::from(value),
    })
}

fn config(capacity: u128, refill: u128) -> Event {
    let mut e = E::ConfigUpdated::default();
    e.config.enabled = true;
    e.config.capacity = capacity;
    e.config.refillPerBlock = refill;
    Event::Risex(Ev::ConfigUpdated(e))
}

fn synced(tvl: u128) -> Event {
    Event::Risex(Ev::LimitsSynced(E::LimitsSynced {
        tvl: U256::from(tvl),
    }))
}

fn policy_event() -> Event {
    let mut e = E::PolicyUpdated::default();
    e.policy.tokenCapBps = 1_000;
    e.policy.globalCapBps = 1_500;
    e.policy.tokenWindowBlocks = 7_200;
    e.policy.globalWindowBlocks = 14_400;
    Event::Risex(Ev::PolicyUpdated(e))
}

/// The test state, with the manager holding 5 USDC (6 decimals) and 2 DAI (18 decimals).
fn held() -> State {
    let mut s = state();
    s.set_token_decimals(DAI, 18);
    s.set_manager_balance(USDC, U256::from(5_000_000));
    s.set_manager_balance(DAI, U256::from(2_000_000_000_000_000_000u64));
    s
}

#[test]
fn the_tvl_is_each_balance_at_par_in_wad() {
    let s = held();
    // 5 + 2, in WAD.
    assert_eq!(
        s.manager_tvl(),
        Some(U256::from(7_000_000_000_000_000_000u64))
    );
    // A token whose decimals are seeded is followed from zero.
    assert_eq!(state().manager_tvl(), Some(U256::ZERO));
    assert_eq!(state().manager_balance(&USDC), Some(U256::ZERO));
    assert_eq!(state().manager_balance(&DAI), None);
    // A balance without decimals is worth nothing: it is not seeded.
    assert!(!state().set_manager_balance(DAI, U256::from(1)));
}

#[test]
fn a_transfer_to_or_from_the_manager_moves_its_balance_of_that_token() {
    let mut s = held();
    assert_eq!(
        s.apply(&USDC, &transfer(ALICE, CM, 3_000_000)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.manager_balance(&USDC), Some(U256::from(8_000_000)));
    assert_eq!(
        s.apply(&USDC, &transfer(CM, BOB, 1_000_000)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.manager_balance(&USDC), Some(U256::from(7_000_000)));
    // Another token's balance is its own.
    assert_eq!(
        s.manager_balance(&DAI),
        Some(U256::from(2_000_000_000_000_000_000u64))
    );
    // To itself, the manager keeps what it had.
    assert_eq!(
        s.apply(&USDC, &transfer(CM, CM, 7_000_000)),
        Ok(Applied::Changed)
    );
    assert_eq!(s.manager_balance(&USDC), Some(U256::from(7_000_000)));
}

#[test]
fn a_transfer_that_does_not_touch_the_manager_or_a_token_not_followed_changes_nothing() {
    let mut s = held();
    let before = s.clone();
    // Between two others.
    assert_eq!(
        s.apply(&USDC, &transfer(ALICE, BOB, 1)),
        Ok(Applied::Ignored)
    );
    // A token that is not collateral, to the manager.
    assert_eq!(
        s.apply(&STRANGER, &transfer(ALICE, CM, 1)),
        Ok(Applied::Ignored)
    );
    assert_eq!(s, before);
}

#[test]
fn a_transfer_of_more_than_the_manager_holds_is_an_error() {
    let mut s = held();
    let error = s.apply(&USDC, &transfer(CM, BOB, 5_000_001)).unwrap_err();
    assert_eq!(
        error,
        ReduceError::ManagerBalanceBelowTransfer {
            token: USDC,
            balance: U256::from(5_000_000),
            value: U256::from(5_000_001),
        }
    );
    let mut s = held();
    s.set_manager_balance(USDC, U256::MAX);
    assert_eq!(
        s.apply(&USDC, &transfer(ALICE, CM, 1)),
        Err(ReduceError::Math(MathError::Overflow))
    );
}

#[test]
fn a_sync_sets_the_global_bucket_from_the_first_config_and_checks_the_tvl() {
    let mut s = held();
    let tvl = 7_000_000_000_000_000_000u128;
    // The keeper configures the global bucket, then each token's, then states the TVL.
    assert_eq!(s.apply(&CM, &config(1_050, 7)), Ok(Applied::Changed));
    assert_eq!(s.apply(&CM, &config(700, 3)), Ok(Applied::Changed));
    assert_eq!(s.apply(&KEEPER, &synced(tvl)), Ok(Applied::Changed));
    assert_eq!(
        s.global_bucket(),
        Some(Bucket {
            enabled: true,
            capacity: 1_050,
            refill_per_block: 7
        })
    );
    assert_eq!(s.end_tx(), Ok(()));
    // A second sync of the same transaction ends in its own global bucket.
    assert_eq!(s.apply(&CM, &config(1, 1)), Ok(Applied::Changed));
    assert_eq!(s.apply(&CM, &config(9, 9)), Ok(Applied::Changed));
    assert_eq!(s.apply(&KEEPER, &synced(tvl)), Ok(Applied::Changed));
    assert_eq!(s.global_bucket().unwrap().capacity, 1);
    assert_eq!(s.end_tx(), Ok(()));
}

#[test]
fn a_sync_at_another_tvl_than_the_mirror_holds_is_an_error() {
    let mut s = held();
    s.apply(&CM, &config(1, 1)).unwrap();
    let error = s
        .apply(&KEEPER, &synced(6_999_999_999_999_999_999))
        .unwrap_err();
    assert_eq!(
        error,
        ReduceError::LimitsTvl {
            mirrored: Some(U256::from(7_000_000_000_000_000_000u64)),
            event: U256::from(6_999_999_999_999_999_999u64),
        }
    );
}

#[test]
fn a_bucket_configured_outside_a_sync_leaves_the_global_bucket_unknown_until_the_next_sync() {
    let mut s = held();
    s.set_global_bucket(Bucket {
        enabled: true,
        capacity: 4,
        refill_per_block: 4,
    });
    // The event does not say which bucket it is of, and no `LimitsSynced` follows it.
    assert_eq!(s.apply(&CM, &config(5, 5)), Ok(Applied::Changed));
    assert_eq!(s.end_tx(), Ok(()));
    assert_eq!(s.global_bucket(), None);
    // It does not carry into the next transaction, which ends as it began.
    assert_eq!(s.end_tx(), Ok(()));
    assert_eq!(s.global_bucket(), None);
    // A sync makes it known again.
    s.apply(&CM, &config(8, 2)).unwrap();
    s.apply(&KEEPER, &synced(7_000_000_000_000_000_000))
        .unwrap();
    s.end_tx().unwrap();
    assert_eq!(s.global_bucket().unwrap().capacity, 8);
    // A sync with no bucket before it is an error: the keeper emits the buckets first.
    assert_eq!(
        s.apply(&KEEPER, &synced(7_000_000_000_000_000_000)),
        Err(ReduceError::SyncWithoutBucket)
    );
}

#[test]
fn the_policy_is_the_keepers_and_only_the_keepers() {
    let mut s = state();
    assert_eq!(s.limit_policy(), Policy::default());
    assert_eq!(s.apply(&STRANGER, &policy_event()), Ok(Applied::Ignored));
    assert_eq!(s.limit_policy(), Policy::default());
    assert_eq!(s.apply(&KEEPER, &policy_event()), Ok(Applied::Changed));
    assert_eq!(
        s.limit_policy(),
        Policy {
            token_cap_bps: 1_000,
            global_cap_bps: 1_500,
            token_window_blocks: 7_200,
            global_window_blocks: 14_400,
        }
    );
    // A bucket event from anyone but the manager is not a bucket.
    assert_eq!(s.apply(&STRANGER, &config(1, 1)), Ok(Applied::Ignored));
    assert_eq!(s.end_tx(), Ok(()));
}

fn listed(token: Address, supported: bool) -> Event {
    Event::Risex(Ev::SupportedCollateralToken(E::SupportedCollateralToken {
        sender: STRANGER,
        token,
        isSupported: supported,
    }))
}

/// The keeper sums the manager's supported tokens: one the manager drops leaves the TVL and keeps its decimals, its
/// balance and its transfers (it can still be withdrawn), and a sync then states the TVL without it.
#[test]
fn a_token_the_manager_drops_leaves_the_tvl_and_a_sync_without_it_is_the_one_the_mirror_holds() {
    let mut s = held();
    assert_eq!(s.apply(&CM, &listed(DAI, false)), Ok(Applied::Changed));
    assert_eq!(s.token_supported(&DAI), Some(false));
    // 5 of the bridged USDC; the 2 DAI are not summed.
    assert_eq!(
        s.manager_tvl(),
        Some(U256::from(5_000_000_000_000_000_000_u64))
    );
    // A withdrawal of the dropped token still works and still moves its balance.
    assert_eq!(
        s.apply(&DAI, &transfer(CM, BOB, 1_000_000_000_000_000_000)),
        Ok(Applied::Changed)
    );
    assert_eq!(
        s.manager_balance(&DAI),
        Some(U256::from(1_000_000_000_000_000_000_u64))
    );
    s.apply(&CM, &config(1, 1)).unwrap();
    let error = s
        .apply(&KEEPER, &synced(7_000_000_000_000_000_000))
        .unwrap_err();
    assert!(matches!(error, ReduceError::LimitsTvl { .. }), "{error}");
    s.apply(&CM, &config(1, 1)).unwrap();
    assert_eq!(
        s.apply(&KEEPER, &synced(5_000_000_000_000_000_000)),
        Ok(Applied::Changed)
    );
    s.end_tx().unwrap();
    // Listed again: it is summed again, at what it holds now.
    assert_eq!(s.apply(&CM, &listed(DAI, true)), Ok(Applied::Changed));
    assert_eq!(
        s.manager_tvl(),
        Some(U256::from(6_000_000_000_000_000_000_u64))
    );
}

#[test]
fn listing_a_token_the_state_does_not_follow_is_an_error_and_dropping_one_is_not() {
    let mut s = state();
    let stranger = address_of(0xee);
    assert_eq!(
        s.apply(&CM, &listed(stranger, true)),
        Err(ReduceError::UnknownTokenDecimals(stranger))
    );
    assert_eq!(s.apply(&CM, &listed(stranger, false)), Ok(Applied::Ignored));
    // Only the manager lists collateral.
    assert_eq!(
        s.apply(&STRANGER, &listed(USDC, false)),
        Ok(Applied::Ignored)
    );
    assert_eq!(s.token_supported(&USDC), Some(true));
    assert!(!s.set_token_supported(stranger, true));
}
