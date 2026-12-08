//! Walking a written slot back to its storage root.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path;

use alloy::primitives::{U256, keccak256};
use common::{ROOTS_TOML, fixture_preimages, fixture_slots};
use risex_audit::{
    resolve::resolve,
    trace::{Preimages, Step},
};
use risex_layout::roots::Roots;

const ROOT: &str = "0cab9e2c0131755d595e7f6770fa22ba663e09f43158205a28470c72573da800";

fn one_root() -> Roots {
    Roots::parse(&format!(r#""a.b" = "0x{ROOT}""#)).unwrap()
}

fn root_slot() -> U256 {
    U256::from_str_radix(ROOT, 16).unwrap()
}

/// Preimages for the given mapping hashes, built the way a trace would show them.
fn mappings(entries: &[(U256, U256)]) -> Preimages {
    let mut steps = Vec::new();
    for &(key, base) in entries {
        let hash = U256::from_be_bytes(
            keccak256([key.to_be_bytes::<32>(), base.to_be_bytes::<32>()].concat()).0,
        );
        let step = |op: &str, stack: &[U256]| Step {
            op: op.to_owned(),
            depth: 1,
            stack: stack.to_vec(),
        };
        steps.extend([
            step("MSTORE", &[key, U256::ZERO]),
            step("MSTORE", &[base, U256::from(32)]),
            step("KECCAK256", &[U256::from(64), U256::ZERO]),
            step("PUSH1", &[hash]),
        ]);
    }
    Preimages::from_steps(&steps).0
}

fn mapping_slot(key: U256, base: U256) -> U256 {
    U256::from_be_bytes(keccak256([key.to_be_bytes::<32>(), base.to_be_bytes::<32>()].concat()).0)
}

#[test]
fn every_fixture_slot_resolves() {
    let pre = fixture_preimages();
    let roots = Roots::load(Path::new(ROOTS_TOML)).unwrap();
    let paths: Vec<String> = fixture_slots()
        .iter()
        .map(|(_, s)| resolve(*s, &pre, &roots).unwrap().to_string())
        .collect();
    for want in [
        "risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2",
        "risex.storage.perps.market.TradingAccount+1[0x883]",
        "risex.storage.oracles.Perps+4",
        "plain+51[0x883]",
        "risex.storage.orderbook.MarketBook+0[0x53f10facfc8965750494e6965f5d6da39b41d852][0x2]+2[0x32e6a]+1",
        "risex.storage.orderbook.MarketBook+0[0x53f10facfc8965750494e6965f5d6da39b41d852][0x2]+2[0x32e6a][]",
    ] {
        assert!(
            paths.iter().any(|p| p == want),
            "missing {want} in {paths:#?}"
        );
    }
}

#[test]
fn root_plus_offset_needs_no_preimage() {
    let path = resolve(
        root_slot() + U256::from(4),
        &Preimages::default(),
        &one_root(),
    )
    .unwrap();
    assert_eq!(path.to_string(), "a.b+4");
}

#[test]
fn nested_mapping_under_a_root() {
    let outer = mapping_slot(U256::from(2), root_slot() + U256::from(1));
    let inner = mapping_slot(U256::from(0x883), outer);
    let pre = mappings(&[
        (U256::from(2), root_slot() + U256::from(1)),
        (U256::from(0x883), outer),
    ]);
    assert_eq!(
        resolve(inner + U256::from(3), &pre, &one_root())
            .unwrap()
            .to_string(),
        "a.b+1[0x2][0x883]+3"
    );
}

#[test]
fn small_slot_is_plain_layout() {
    assert_eq!(
        resolve(U256::from(51), &Preimages::default(), &one_root())
            .unwrap()
            .to_string(),
        "plain+51"
    );
}

#[test]
fn unknown_hash_does_not_resolve() {
    let slot = U256::from_be_bytes(keccak256(b"nothing known hashes to this").0);
    assert!(resolve(slot, &Preimages::default(), &one_root()).is_none());
}

/// A base that is itself an unknown hash: the chain cannot be followed to a root.
#[test]
fn chain_ending_at_an_unknown_base_does_not_resolve() {
    let unknown = U256::from_be_bytes(keccak256(b"an unknown base").0);
    let pre = mappings(&[(U256::from(1), unknown)]);
    assert!(resolve(mapping_slot(U256::from(1), unknown), &pre, &one_root()).is_none());
}

#[test]
fn duplicate_root_is_rejected() {
    assert!(Roots::parse(&format!("\"a\" = \"0x{ROOT}\"\n\"b\" = \"0x{ROOT}\"")).is_err());
}
