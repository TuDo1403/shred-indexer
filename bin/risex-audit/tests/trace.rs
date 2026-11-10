//! Rebuilding hash preimages from an opcode trace.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use alloy::primitives::{U256, keccak256};
use common::fixture_steps;
use risex_audit::trace::{Preimage, Preimages, Step};

/// `stack` is bottom first, as the trace prints it: the last element is the top.
fn step(op: &str, depth: u32, stack: &[U256]) -> Step {
    Step {
        op: op.to_owned(),
        depth,
        stack: stack.to_vec(),
    }
}

fn mapping_hash(key: U256, base: U256) -> U256 {
    U256::from_be_bytes(keccak256([key.to_be_bytes::<32>(), base.to_be_bytes::<32>()].concat()).0)
}

#[test]
fn rebuilds_and_verifies_every_fixture_preimage() {
    let (pre, discarded) = Preimages::from_steps(&fixture_steps());
    assert_eq!((pre.len(), discarded), (137, 0));
}

#[test]
fn mapping_preimage_from_two_mstores() {
    let (key, base) = (U256::from(0x883), U256::from(7));
    let hash = mapping_hash(key, base);
    let steps = [
        step("MSTORE", 1, &[key, U256::ZERO]),
        step("MSTORE", 1, &[base, U256::from(32)]),
        step("KECCAK256", 1, &[U256::from(64), U256::ZERO]),
        step("PUSH1", 1, &[hash]),
    ];
    let (pre, discarded) = Preimages::from_steps(&steps);
    assert_eq!(discarded, 0);
    assert!(matches!(
        pre.floor(hash + U256::from(2)),
        Some((h, Preimage::Mapping { key: k, base: b })) if h == hash && *b == base && U256::from_be_bytes(k.0) == key
    ));
}

#[test]
fn array_preimage_from_one_mstore() {
    let base = U256::from(9);
    let hash = U256::from_be_bytes(keccak256(base.to_be_bytes::<32>()).0);
    let steps = [
        step("MSTORE", 1, &[base, U256::ZERO]),
        step("KECCAK256", 1, &[U256::from(32), U256::ZERO]),
        step("PUSH1", 1, &[hash]),
    ];
    let (pre, _) = Preimages::from_steps(&steps);
    assert!(matches!(pre.floor(hash), Some((_, Preimage::Array { base: b })) if *b == base));
}

/// The hashed region was last written with other bytes (a copy opcode filled it since), so the rebuilt bytes
/// do not hash to the result on the next step.
#[test]
fn stale_memory_is_discarded_not_trusted() {
    let steps = [
        step("MSTORE", 1, &[U256::from(1), U256::ZERO]),
        step("KECCAK256", 1, &[U256::from(32), U256::ZERO]),
        step("PUSH1", 1, &[U256::from(0xdead)]),
    ];
    let (pre, discarded) = Preimages::from_steps(&steps);
    assert_eq!((pre.len(), discarded), (0, 1));
}

#[test]
fn memory_is_per_call_depth() {
    let base = U256::from(9);
    let hash = U256::from_be_bytes(keccak256(base.to_be_bytes::<32>()).0);
    let steps = [
        step("MSTORE", 2, &[base, U256::ZERO]),
        step("KECCAK256", 1, &[U256::from(32), U256::ZERO]),
        step("PUSH1", 1, &[hash]),
    ];
    let (pre, discarded) = Preimages::from_steps(&steps);
    assert_eq!((pre.len(), discarded), (0, 0));
}

#[test]
fn floor_ignores_hashes_too_far_below() {
    let (key, base) = (U256::from(1), U256::from(2));
    let hash = mapping_hash(key, base);
    let steps = [
        step("MSTORE", 1, &[key, U256::ZERO]),
        step("MSTORE", 1, &[base, U256::from(32)]),
        step("KECCAK256", 1, &[U256::from(64), U256::ZERO]),
        step("PUSH1", 1, &[hash]),
    ];
    let (pre, _) = Preimages::from_steps(&steps);
    assert!(pre.floor(hash + U256::from(1u64 << 32)).is_none());
    assert!(pre.floor(hash + U256::from((1u64 << 32) - 1)).is_some());
    assert!(pre.floor(hash - U256::from(1)).is_none());
}

#[test]
fn merge_keeps_both_sets() {
    let mk = |key: u64| {
        let (key, base) = (U256::from(key), U256::from(2));
        let steps = [
            step("MSTORE", 1, &[key, U256::ZERO]),
            step("MSTORE", 1, &[base, U256::from(32)]),
            step("KECCAK256", 1, &[U256::from(64), U256::ZERO]),
            step("PUSH1", 1, &[mapping_hash(key, base)]),
        ];
        Preimages::from_steps(&steps).0
    };
    let mut a = mk(1);
    a.merge(mk(5));
    assert_eq!(a.len(), 2);
}
