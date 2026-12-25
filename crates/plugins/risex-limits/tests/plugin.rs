//! The pending-thread half over the replay fixture's state: what is extracted, and when.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, U256};
use rise_plugin::{Keys, Plugin};
use risex_dapp::Risex;
use risex_limits::{DEFAULT_MOVE_BPS, Limits, LimitsRecord};
use risex_state::{
    limits::{Bucket, Policy},
    state::{Contracts, State},
};

fn extracted(limits: &mut Limits, state: &State) -> Vec<LimitsRecord> {
    let mut out = Vec::new();
    Plugin::<Risex>::extract(limits, state, &mut out);
    out
}

/// A plugin that has seen the start, as a run has, and the one record it said.
fn started() -> (Limits, State, LimitsRecord) {
    let state = risex_testkit::replay_state();
    let mut limits = Limits::from_options(None).unwrap();
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut limits, &state, &Keys::all(), &mut all);
    let [record] = all[..] else { panic!("{all:?}") };
    (limits, state, record)
}

#[test]
fn the_full_set_is_the_tvl_and_what_the_global_bucket_stands_on() {
    let (_, state, record) = started();
    assert_eq!(record.keeper, state.contracts().collateral_limit_keeper);
    assert_eq!(Some(record.tvl), state.manager_tvl());
    assert!(record.tvl > U256::ZERO);
    // The fixture holds the keeper's policy (15 % for the global bucket) and the bucket a sync left: the capacity
    // is a share of the TVL it was derived from, which is what the TVL was then.
    let policy = state.limit_policy();
    let bucket = state.global_bucket().unwrap();
    assert_eq!(policy.global_cap_bps, 1_500);
    assert_eq!(
        record.derived,
        Some(U256::from(bucket.capacity) * U256::from(10_000) / U256::from(1_500))
    );
    // The derived TVL is the TVL of an hour before, near the one now.
    let derived = record.derived.unwrap();
    assert!(
        !risex_limits::moved(record.tvl, derived, DEFAULT_MOVE_BPS),
        "{record:?}"
    );
}

#[test]
fn a_flush_says_what_moved_and_nothing_when_nothing_did() {
    let (mut limits, mut state, record) = started();
    let token = state.manager_tokens().next().unwrap();
    // Nothing moved since the full set: nothing is said, however often it is asked.
    for _ in 0..3 {
        assert!(extracted(&mut limits, &state).is_empty());
    }
    // A deposit: the TVL moved, the derived one did not.
    let balance = state.manager_balance(&token).unwrap();
    assert!(state.set_manager_balance(token, balance + U256::from(5_000_000)));
    let [moved] = extracted(&mut limits, &state)[..] else {
        panic!("one record")
    };
    assert_eq!(moved.derived, record.derived);
    assert_eq!(
        moved.tvl,
        record.tvl + U256::from(5_000_000_000_000_000_000_u64)
    );
    assert!(extracted(&mut limits, &state).is_empty());
    // A sync: the bucket is derived from the TVL again.
    let policy = state.limit_policy();
    state.set_global_bucket(Bucket {
        capacity: u128::try_from(
            moved.tvl * U256::from(policy.global_cap_bps) / U256::from(10_000),
        )
        .unwrap(),
        ..state.global_bucket().unwrap()
    });
    let [synced] = extracted(&mut limits, &state)[..] else {
        panic!("one record")
    };
    assert_ne!(synced.derived, moved.derived);
    assert!(synced.derived.unwrap().abs_diff(moved.tvl) < U256::from(10_000));
    assert!(extracted(&mut limits, &state).is_empty());
}

#[test]
fn without_a_policy_or_a_known_bucket_there_is_no_derived_tvl() {
    let (mut limits, mut state, _) = started();
    state.set_limit_policy(Policy::default());
    let [record] = extracted(&mut limits, &state)[..] else {
        panic!("one record")
    };
    assert_eq!(record.derived, None);
    // No bucket is held (never seeded, or left unknown by a configuration outside a sync): nothing to derive from.
    let (mut limits, state, _) = started();
    let mut unknown = State::new(state.contracts());
    unknown.set_limit_policy(state.limit_policy());
    assert_eq!(unknown.global_bucket(), None);
    let [record] = extracted(&mut limits, &unknown)[..] else {
        panic!("one record")
    };
    assert_eq!(record.derived, None);
    let (mut limits, mut state, _) = started();
    let _ = extracted(&mut limits, &state);
    // A bucket that is configured empty stands on a TVL of nothing, which is a TVL.
    state.set_global_bucket(Bucket::default());
    assert_eq!(
        extracted(&mut limits, &state)[0].derived,
        Some(U256::ZERO),
        "an empty bucket stands on a TVL of nothing"
    );
}

#[test]
fn a_tvl_that_cannot_be_summed_is_not_said() {
    let contracts = Contracts {
        perps_manager: Address::repeat_byte(1),
        orders_manager: Address::repeat_byte(2),
        collateral_manager: Address::repeat_byte(3),
        collateral_limit_keeper: Address::repeat_byte(9),
        fee_manager: Address::repeat_byte(4),
        funding: Address::repeat_byte(5),
        account_registry: Address::repeat_byte(6),
        oracle: Address::repeat_byte(7),
        stork: Address::repeat_byte(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    };
    let mut state = State::new(contracts);
    let mut limits = Limits::from_options(None).unwrap();
    for token in [Address::repeat_byte(0x70), Address::repeat_byte(0x71)] {
        state.set_token_decimals(token, 18);
        assert!(state.set_manager_balance(token, U256::MAX));
    }
    assert!(extracted(&mut limits, &state).is_empty());
    let mut all = Vec::new();
    Plugin::<Risex>::full(&mut limits, &state, &Keys::all(), &mut all);
    assert!(all.is_empty());
}

#[test]
fn the_option_is_move_bps_at_least_1_and_anything_else_is_refused_naming_it() {
    assert_eq!(
        Limits::from_options(None).unwrap().move_bps(),
        DEFAULT_MOVE_BPS
    );
    assert_eq!(DEFAULT_MOVE_BPS, 500);
    for (text, want) in [
        ("move_bps=1", 1),
        ("move_bps=500", 500),
        ("move_bps=4294967295", u32::MAX),
    ] {
        assert_eq!(
            Limits::from_options(Some(text)).unwrap().move_bps(),
            want,
            "{text}"
        );
    }
    for (text, named) in [
        ("move_bps=0", "move_bps"),
        ("move_bps=-1", "move_bps"),
        ("move_bps=x", "move_bps"),
        ("move_bps=4294967296", "move_bps"),
        ("move_bps=", "move_bps"),
        ("move_bps=5,move_bps=6", "move_bps"),
        ("speed=5", "speed"),
        ("move_bps", "move_bps"),
        ("", "move_bps"),
    ] {
        let error = Limits::from_options(Some(text)).unwrap_err();
        assert!(error.contains(named), "{text:?}: {error}");
    }
}
