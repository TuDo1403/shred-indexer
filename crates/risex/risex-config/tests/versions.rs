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

/// The reducer entries are the reducer's reduced tags, in order, and the newest is the reducer's own tag.
#[test]
fn the_reducer_entry_labels_are_the_store_tags() {
    let v = Versions::load(Path::new("../../../config/versions.toml"), &emitters()).unwrap();
    let reducer: Vec<_> = v.iter().filter(|v| v.reducer).collect();
    let labels: Vec<_> = reducer.iter().map(|v| v.contracts.as_str()).collect();
    assert_eq!(labels, risex_state::REDUCED_TAGS);
    assert_eq!(reducer[0].from, 26_616_862);
    assert_eq!(v.newest().contracts, risex_state::CONTRACTS_TAG);
}

/// An import is supported where a state exists: the reducer entries name the layout that reads them, the others none.
#[test]
fn the_reducer_entries_name_their_layout() {
    let v = Versions::load(Path::new("../../../config/versions.toml"), &emitters()).unwrap();
    for entry in v.iter() {
        let layout = entry.layout.as_deref();
        assert_eq!(layout.is_some(), entry.reducer, "{}", entry.contracts);
    }
    assert_eq!(v.newest().layout.as_deref(), Some("v0.1.33"));
}

#[test]
fn one_address_under_two_names_is_refused() {
    let twice = "chain_id = 1\n[emitters]\na = \"0x0101010101010101010101010101010101010101\"\nb = \"0x0101010101010101010101010101010101010101\"\n";
    let error = Emitters::parse(twice).unwrap_err();
    assert!(
        matches!(error, risex_config::ConfigError::DuplicateAddress { ref first, ref second, .. } if first == "a" && second == "b"),
        "{error}"
    );
}

fn mainnet() -> Versions {
    Versions::load(Path::new("../../../config/versions.toml"), &emitters()).unwrap()
}

#[test]
fn v0_1_31_starts_at_27364401() {
    let v = mainnet();
    assert_eq!(v.at(27_364_400).unwrap().contracts, "v0.1.30");
    assert_eq!(v.at(27_364_401).unwrap().contracts, "v0.1.31");
}

/// The reducer turns the release's one new fill rule on at the perps manager's `Upgraded` to the implementation it
/// names, and an import from the label: the two must be the same upgrade.
#[test]
fn v0_1_32_starts_at_30494440_with_the_implementation_the_reducer_switches_on() {
    let v = mainnet();
    assert_eq!(v.at(30_494_439).unwrap().contracts, "v0.1.31");
    let first = v.at(30_494_440).unwrap();
    assert_eq!(first.contracts, "v0.1.32");
    assert_eq!(
        first.implementations["perps_manager"],
        [risex_state::ISOLATED_RELEASE_FROM]
    );
    for entry in v.iter().filter(|entry| entry.reducer) {
        assert_eq!(
            risex_state::releases_isolated(&entry.contracts),
            entry.from >= 30_494_440,
            "{}",
            entry.contracts
        );
    }
}

/// The fee manager is the one contract the release upgrades.
#[test]
fn v0_1_33_starts_at_30581816() {
    let v = mainnet();
    let (before, after) = (v.at(30_581_815).unwrap(), v.at(30_581_816).unwrap());
    assert_eq!(
        (before.contracts.as_str(), after.contracts.as_str()),
        ("v0.1.32", "v0.1.33")
    );
    let moved: Vec<_> = after
        .implementations
        .iter()
        .filter(|(name, to)| before.implementations.get(*name) != Some(*to))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(moved, ["fee_manager"]);
}

#[test]
fn implementations_are_parsed() {
    let v = mainnet();
    let v0_1_31: Address = "0x299f9eaf750cffeac8b19b177fd68b4c90398d1e"
        .parse()
        .unwrap();
    let v0_1_30: Address = "0xee0f869403f59a4177b2c1357d70d31cd53ffac2"
        .parse()
        .unwrap();
    assert!(v.known_implementation(27_364_401, "oracle", v0_1_31));
    assert!(!v.known_implementation(27_364_401, "oracle", Address::with_last_byte(1)));
    assert!(!v.known_implementation(27_364_401, "perps_manager", v0_1_31));
    // The entry before counts: an `Upgraded` at the boundary block belongs to the new entry.
    assert!(v.known_implementation(27_364_401, "oracle", v0_1_30));
    // Only at that block: a proxy back on the previous release one block later is not expected.
    assert!(!v.known_implementation(27_364_402, "oracle", v0_1_30));
    assert!(v.known_implementation(27_364_402, "oracle", v0_1_31));
    // A proxy the file does not name has no known implementation.
    assert!(!v.known_implementation(27_364_401, "nobody", v0_1_30));
    // Stork never moved; its implementation is listed in both reduced entries.
    let stork: Address = "0x376adc2c9698e6f3a8ad7a52810c5341dc7cdef0"
        .parse()
        .unwrap();
    assert!(v.known_implementation(27_364_401, "stork", stork));
    assert!(v.known_implementation(26_616_862, "stork", stork));
}

/// Blocks spanning a boundary land in two parts, each with its own label: the backfill writes one segment
/// per part. (The live writer labels with the newest entry.)
#[test]
fn segment_is_cut_at_a_version_boundary() {
    let v = mainnet();
    let cut: Vec<_> = v
        .split(27_364_391, 27_364_410)
        .into_iter()
        .map(|(a, b, v)| (a, b, v.contracts.clone()))
        .collect();
    assert_eq!(
        cut,
        [
            (27_364_391, 27_364_400, "v0.1.30".into()),
            (27_364_401, 27_364_410, "v0.1.31".into())
        ]
    );
}

/// The live writer's `Meta` is what it was before the versions file: the contracts tag and the emitters.
#[test]
fn the_live_meta_is_unchanged() {
    let emitters = emitters();
    let v = Versions::load(Path::new("../../../config/versions.toml"), &emitters).unwrap();
    let meta = v.at(u64::MAX).unwrap().meta(emitters.chain_id());
    assert_eq!(meta.chain_id, emitters.chain_id());
    assert_eq!(meta.contracts, risex_state::CONTRACTS_TAG);
    assert_eq!(meta.tracked, emitters.addresses());
}

#[test]
fn newest_is_the_last_entry() {
    let v = two(TWO).unwrap();
    assert_eq!(v.newest().contracts, "new");
    assert_eq!(v.newest(), v.at(u64::MAX).unwrap());
}

#[test]
fn the_mainnet_config_names_all_eleven_contracts() {
    let contracts = emitters().contracts().unwrap();
    assert_eq!(
        Some(contracts.perps_manager),
        emitters().address("perps_manager")
    );
    assert_eq!(Some(contracts.stork), emitters().address("stork"));
}

/// Spot is tracked from the first reducer entry on: both proxies are contracts of ours, so each entry lists the
/// implementation they ran, and every token the spot ledger lists has its decimals.
#[test]
fn the_mainnet_config_tracks_spot() {
    let emitters = emitters();
    let contracts = emitters.contracts().unwrap();
    let versions = mainnet();
    for (name, proxy) in [
        ("spot_manager", contracts.spot_manager),
        ("token_manager", contracts.token_manager),
    ] {
        assert_eq!(emitters.ours(&proxy), Some(name));
        for entry in versions.iter().filter(|entry| entry.reducer) {
            assert!(entry.tracked.contains(&proxy), "{}", entry.contracts);
            assert_eq!(entry.implementations[name].len(), 1, "{}", entry.contracts);
        }
    }
    let mut decimals: Vec<u8> = emitters.spot_token_decimals().into_values().collect();
    decimals.sort_unstable();
    assert_eq!(decimals, [6, 6, 18]);
    // A spot token is not collateral: only USDC.e is both.
    let shared = emitters.spot_token_decimals();
    assert_eq!(
        shared
            .keys()
            .filter(|token| emitters.is_token(token))
            .count(),
        1
    );
}

#[test]
fn a_config_without_a_contract_names_it() {
    let partial = Emitters::parse("chain_id = 1\n[emitters]\nperps_manager = \"0x0101010101010101010101010101010101010101\"\n").unwrap();
    let error = partial.contracts().unwrap_err();
    assert_eq!(error.to_string(), "the config names no `orders_manager`");
}

/// The limit keeper and the collateral token are tracked, so that the log holds the keeper's events and the
/// token's transfers: the TVL the keeper derives its limits from is the manager's balance of the token.
#[test]
fn the_mainnet_config_tracks_the_limit_keeper_and_the_collateral_token() {
    let emitters = emitters();
    let keeper = emitters.address("collateral_limit_keeper").unwrap();
    assert_eq!(
        keeper,
        "0x736fa7302976b42ebc67d301779c31e828070fad"
            .parse::<Address>()
            .unwrap()
    );
    let token = emitters.address("usdc_e").unwrap();
    assert!(emitters.addresses().contains(&keeper) && emitters.addresses().contains(&token));
    // The token is told from the contracts the reducer implements by the `[tokens]` table.
    assert!(emitters.is_token(&token));
    assert!(!emitters.is_token(&keeper));
    // Only the keeper is one of ours: a log or an implementation counts for it, not for the token or a stranger.
    assert_eq!(emitters.ours(&keeper), Some("collateral_limit_keeper"));
    assert_eq!(
        (emitters.ours(&token), emitters.ours(&Address::ZERO)),
        (None, None)
    );
    // The keeper is a proxy: its upgrade to the v0.1.31 implementation is expected, an unlisted one is not.
    let versions = Versions::load(Path::new("../../../config/versions.toml"), &emitters).unwrap();
    let to = |implementation: &str| implementation.parse::<Address>().unwrap();
    assert!(versions.known_implementation(
        27_364_401,
        "collateral_limit_keeper",
        to("0x70a5d050f05dab319d77a9dad280e3a17f9468c9")
    ));
    assert!(!versions.known_implementation(
        27_364_401,
        "collateral_limit_keeper",
        to("0x0101010101010101010101010101010101010101")
    ));
}

/// Every collateral token has the slot of its balance mapping: the manager's balance of it is read there. A token
/// the config gives none has none, so that an import refuses it instead of reading zero.
#[test]
fn every_collateral_token_has_a_balance_slot() {
    let emitters = emitters();
    let tokens = emitters.token_decimals();
    assert!(!tokens.is_empty());
    for token in tokens.keys() {
        assert_eq!(emitters.token_balance_slot(token), Some(9), "{token}");
    }
    assert_eq!(emitters.token_balance_slot(&Address::ZERO), None);
}
