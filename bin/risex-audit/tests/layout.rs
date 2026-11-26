//! Naming a resolved slot from forge's storage layout.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path as FsPath;

use alloy::primitives::{B256, U256};
use common::{LAYOUT_JSON, ROOTS_TOML, fixture_preimages, fixture_slots};
use risex_audit::resolve::resolve;
use risex_layout::layout::{Layout, changed_members, name};
use risex_layout::roots::Roots;
use risex_layout::roots::{Hop, HopKind, Path};

// struct S { uint128 a; uint128 b; mapping(uint16 => mapping(uint32 => T)) m; uint256[3] arr; uint64[] dyn; }
// struct T { int128 size; int128 quote; uint8 lev; uint112 bal; }
// contract Harness { S x_y; }      namespace "x.y"
const TOY: &str = r#"{
  "storage": [{ "label": "x_y", "offset": 0, "slot": "0", "type": "t_struct(S)1_storage" }],
  "types": {
    "t_struct(S)1_storage": { "encoding": "inplace", "label": "struct S", "numberOfBytes": "192", "members": [
      { "label": "a",   "offset": 0,  "slot": "0", "type": "t_uint128" },
      { "label": "b",   "offset": 16, "slot": "0", "type": "t_uint128" },
      { "label": "m",   "offset": 0,  "slot": "1", "type": "t_mapping(t_uint16,t_mapping(t_uint32,t_struct(T)2_storage))" },
      { "label": "arr", "offset": 0,  "slot": "2", "type": "t_array(t_uint256)3_storage" },
      { "label": "dyn", "offset": 0,  "slot": "5", "type": "t_array(t_uint64)dyn_storage" } ] },
    "t_struct(T)2_storage": { "encoding": "inplace", "label": "struct T", "numberOfBytes": "64", "members": [
      { "label": "size",  "offset": 0,  "slot": "0", "type": "t_int128" },
      { "label": "quote", "offset": 16, "slot": "0", "type": "t_int128" },
      { "label": "lev",   "offset": 0,  "slot": "1", "type": "t_uint8" },
      { "label": "bal",   "offset": 1,  "slot": "1", "type": "t_uint112" } ] },
    "t_mapping(t_uint16,t_mapping(t_uint32,t_struct(T)2_storage))": { "encoding": "mapping", "label": "m", "numberOfBytes": "32", "key": "t_uint16", "value": "t_mapping(t_uint32,t_struct(T)2_storage)" },
    "t_mapping(t_uint32,t_struct(T)2_storage)": { "encoding": "mapping", "label": "m2", "numberOfBytes": "32", "key": "t_uint32", "value": "t_struct(T)2_storage" },
    "t_array(t_uint256)3_storage": { "encoding": "inplace", "label": "uint256[3]", "numberOfBytes": "96", "base": "t_uint256" },
    "t_array(t_uint64)dyn_storage": { "encoding": "dynamic_array", "label": "uint64[]", "numberOfBytes": "32", "base": "t_uint64" },
    "t_uint128": { "encoding": "inplace", "label": "uint128", "numberOfBytes": "16" },
    "t_int128":  { "encoding": "inplace", "label": "int128",  "numberOfBytes": "16" },
    "t_uint112": { "encoding": "inplace", "label": "uint112", "numberOfBytes": "14" },
    "t_uint256": { "encoding": "inplace", "label": "uint256", "numberOfBytes": "32" },
    "t_uint64":  { "encoding": "inplace", "label": "uint64",  "numberOfBytes": "8" },
    "t_uint8":   { "encoding": "inplace", "label": "uint8",   "numberOfBytes": "1" },
    "t_uint16":  { "encoding": "inplace", "label": "uint16",  "numberOfBytes": "2" },
    "t_uint32":  { "encoding": "inplace", "label": "uint32",  "numberOfBytes": "4" }
  }
}"#;

fn toy() -> Layout {
    Layout::parse(TOY).unwrap()
}

fn key(offset: u64) -> Hop {
    Hop {
        kind: HopKind::Key(B256::ZERO),
        offset,
    }
}

fn path(offset: u64, hops: Vec<Hop>) -> Path {
    Path {
        namespace: "x.y".to_owned(),
        offset,
        hops,
    }
}

/// `(label, byte offset, bytes)` of each member.
fn members(p: &Path) -> (String, Vec<(String, u8, u8)>) {
    let named = name(p, &toy()).unwrap();
    (
        named.label,
        named
            .members
            .into_iter()
            .map(|m| (m.label, m.byte_offset, m.bytes))
            .collect(),
    )
}

#[test]
fn packed_slot_lists_both_members() {
    assert_eq!(
        members(&path(0, vec![])),
        (
            "x.y".into(),
            vec![("a".into(), 0, 16), ("b".into(), 16, 16)]
        )
    );
}

#[test]
fn mapping_value_struct_second_slot() {
    assert_eq!(
        members(&path(1, vec![key(0), key(1)])),
        (
            "x.y.m[·][·]".into(),
            vec![("lev".into(), 0, 1), ("bal".into(), 1, 14)]
        )
    );
}

#[test]
fn fixed_array_element() {
    assert_eq!(
        members(&path(3, vec![])),
        ("x.y".into(), vec![("arr[1]".into(), 0, 32)])
    );
}

#[test]
fn dynamic_array_length() {
    assert_eq!(
        members(&path(5, vec![])),
        ("x.y".into(), vec![("dyn.length".into(), 0, 32)])
    );
}

#[test]
fn dynamic_array_packed_elements() {
    let hop = Hop {
        kind: HopKind::Index,
        offset: 0,
    };
    assert_eq!(
        members(&path(5, vec![hop])),
        (
            "x.y.dyn[·]".into(),
            vec![
                ("#0".into(), 0, 8),
                ("#1".into(), 8, 8),
                ("#2".into(), 16, 8),
                ("#3".into(), 24, 8)
            ]
        )
    );
}

#[test]
fn only_the_changed_member_is_reported() {
    let named = name(&path(0, vec![]), &toy()).unwrap();
    let post = U256::from(1) << 128; // lowest byte of `b`, which starts 16 bytes up
    assert_eq!(
        changed_members(&named, U256::ZERO, post),
        vec!["b".to_owned()]
    );
    assert_eq!(
        changed_members(&named, U256::from(7), U256::from(8)),
        vec!["a".to_owned()]
    );
    assert!(changed_members(&named, post, post).is_empty());
}

#[test]
fn unknown_namespace_is_none() {
    let p = Path {
        namespace: "z".to_owned(),
        offset: 0,
        hops: vec![],
    };
    assert!(name(&p, &toy()).is_none());
}

#[test]
fn offset_past_the_struct_is_none() {
    assert!(name(&path(99, vec![]), &toy()).is_none());
}

#[test]
fn key_hop_on_a_value_slot_is_none() {
    assert!(name(&path(0, vec![key(0)]), &toy()).is_none());
}

#[test]
fn generated_layout_names_the_fixture_order_risk_slot() {
    let layout = Layout::load(FsPath::new(LAYOUT_JSON)).unwrap();
    let roots = Roots::load(FsPath::new(ROOTS_TOML)).unwrap();
    let pre = fixture_preimages();
    let want = "risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2";
    let p = fixture_slots()
        .iter()
        .filter_map(|(_, s)| resolve(*s, &pre, &roots))
        .find(|p| p.to_string() == want)
        .unwrap();
    let named = name(&p, &layout).unwrap();
    assert!(named.label.ends_with(".orderRisk"), "{}", named.label);
    let labels: Vec<&str> = named.members.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "notional",
            "buyOpenSteps",
            "sellOpenSteps",
            "reserved",
            "flags"
        ]
    );
}

fn wide_key(offset: u64) -> Hop {
    // A 20-byte address: too wide for the toy's uint16 and uint32 mapping keys.
    Hop {
        kind: HopKind::Key(B256::left_padding_from(&[0x53; 20])),
        offset,
    }
}

/// A key wider than the mapping's key type cannot be a lookup in that mapping.
#[test]
fn key_wider_than_the_mapping_key_type_is_rejected() {
    assert!(name(&path(1, vec![wide_key(0), key(0)]), &toy()).is_none());
}

/// Some namespaces are instantiated once per protocol at `keccak(protocol ‖ root)`: the path then starts with
/// an address key at the root that the struct's own layout knows nothing about.
#[test]
fn namespace_scoped_by_a_leading_key() {
    assert_eq!(
        members(&path(0, vec![wide_key(1), key(0), key(1)])),
        (
            "x.y{·}.m[·][·]".into(),
            vec![("lev".into(), 0, 1), ("bal".into(), 1, 14)]
        )
    );
    assert_eq!(
        members(&path(0, vec![wide_key(0)])),
        (
            "x.y{·}".into(),
            vec![("a".into(), 0, 16), ("b".into(), 16, 16)]
        )
    );
}

#[test]
fn generated_layout_names_a_scoped_order_book_slot() {
    let layout = Layout::load(FsPath::new(LAYOUT_JSON)).unwrap();
    let roots = Roots::load(FsPath::new(ROOTS_TOML)).unwrap();
    let pre = fixture_preimages();
    let want = "risex.storage.orderbook.MarketBook+0[0x53f10facfc8965750494e6965f5d6da39b41d852][0x2]+2[0x32e6a]+1";
    let p = fixture_slots()
        .iter()
        .filter_map(|(_, s)| resolve(*s, &pre, &roots))
        .find(|p| p.to_string() == want)
        .unwrap();
    let named = name(&p, &layout).unwrap();
    assert!(
        named
            .label
            .starts_with("risex.storage.orderbook.MarketBook{·}.bookByMarketId[·]."),
        "{}",
        named.label
    );
    assert!(!named.members.is_empty());
}
