//! The contract versions file.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::primitives::Address;
use risex_config::{Emitters, Versions};

fn emitters() -> Emitters {
    Emitters::load(Path::new("../../../config/mainnet.toml")).unwrap()
}

fn two(text: &str) -> Result<Versions, risex_config::ConfigError> {
    Versions::parse(text, &emitters())
}

const TWO: &str = r#"
[[version]]
from = 100
contracts = "old"
reducer = false
tracked = ["0x00000000000000000000000000000000000000a1"]

[[version]]
from = 200
contracts = "new"
reducer = true
"#;

#[test]
fn split_cuts_at_a_boundary() {
    let v = two(TWO).unwrap();
    let cut: Vec<_> = v
        .split(150, 250)
        .into_iter()
        .map(|(a, b, v)| (a, b, v.contracts.clone()))
        .collect();
    assert_eq!(cut, [(150, 199, "old".into()), (200, 250, "new".into())]);
    let cut: Vec<_> = v
        .split(50, 120)
        .into_iter()
        .map(|(a, b, v)| (a, b, v.contracts.clone()))
        .collect();
    assert_eq!(cut, [(100, 120, "old".into())]);
    assert!(v.split(10, 99).is_empty());
    assert_eq!(v.at(99).map(|v| v.contracts.as_str()), None);
    assert_eq!(v.at(199).unwrap().contracts, "old");
    assert_eq!(v.at(200).unwrap().contracts, "new");
}

#[test]
fn an_omitted_tracked_list_is_the_emitters() {
    let v = two(TWO).unwrap();
    let a1: Address = "0x00000000000000000000000000000000000000a1"
        .parse()
        .unwrap();
    assert_eq!(v.at(100).unwrap().tracked, [a1]);
    assert_eq!(v.at(200).unwrap().tracked, emitters().addresses());
}

#[test]
fn load_refuses_unsorted_entries() {
    let text = TWO.replace("from = 100", "from = 300");
    assert!(two(&text).is_err());
    let same = TWO.replace("from = 100", "from = 200");
    assert!(two(&same).is_err());
}

#[test]
fn load_refuses_an_empty_file() {
    assert!(two("").is_err());
}

#[test]
fn the_reducer_entry_label_is_the_store_tag() {
    let v = Versions::load(Path::new("../../../config/versions.toml"), &emitters()).unwrap();
    let reducer: Vec<_> = v.iter().filter(|v| v.reducer).collect();
    assert_eq!(reducer.len(), 1);
    assert_eq!(reducer[0].contracts, risex_store::CONTRACTS_TAG);
    assert_eq!(reducer[0].from, 26_616_862);
}

/// The live writer's `Meta` is what it was before the versions file: the contracts tag and the emitters.
#[test]
fn the_live_meta_is_unchanged() {
    let emitters = emitters();
    let v = Versions::load(Path::new("../../../config/versions.toml"), &emitters).unwrap();
    let meta = v.meta(v.at(u64::MAX).unwrap(), emitters.chain_id());
    assert_eq!(meta.chain_id, emitters.chain_id());
    assert_eq!(meta.contracts, risex_store::CONTRACTS_TAG);
    assert_eq!(meta.tracked, emitters.addresses());
}

#[test]
fn newest_is_the_last_entry() {
    let v = two(TWO).unwrap();
    assert_eq!(v.newest().contracts, "new");
    assert_eq!(v.newest(), v.at(u64::MAX).unwrap());
}

#[test]
fn the_mainnet_config_names_all_eight_contracts() {
    let contracts = emitters().contracts().unwrap();
    assert_eq!(
        Some(contracts.perps_manager),
        emitters().address("perps_manager")
    );
    assert_eq!(Some(contracts.stork), emitters().address("stork"));
}

#[test]
fn a_config_without_a_contract_names_it() {
    let partial = Emitters::parse("chain_id = 1\n[emitters]\nperps_manager = \"0x0101010101010101010101010101010101010101\"\n").unwrap();
    let error = partial.contracts().unwrap_err();
    assert_eq!(error.to_string(), "the config names no `orders_manager`");
}
