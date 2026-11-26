//! What an import refuses before it reads a word: a block no reducer covers, a layout generated from another
//! release, and a proxy that runs an implementation the versions file does not list.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::path::Path;

use alloy::primitives::{Address, U256};
use common::{LAYOUT_JSON, MAINNET_TOML};
use risex_config::{Emitters, Versions};
use risex_import::{guard::check_import_block, import::MapStorage};
use risex_layout::layout::Layout;

const VERSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../config/versions.toml");
/// The EIP-1967 slot of a proxy's implementation.
const IMPLEMENTATION: &str = "0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc";
/// In the v0.1.31 range, and past its first block.
const BLOCK: u64 = 27_922_370;

fn inputs() -> (Emitters, Versions, Layout) {
    let emitters = Emitters::load(Path::new(MAINNET_TOML)).unwrap();
    let versions = Versions::load(Path::new(VERSIONS), &emitters).unwrap();
    (
        emitters,
        versions,
        Layout::load(Path::new(LAYOUT_JSON)).unwrap(),
    )
}

/// A node whose tracked proxies run the implementation `versions` lists for `block`.
fn proxies(emitters: &Emitters, versions: &Versions, block: u64) -> MapStorage {
    let slot: U256 = IMPLEMENTATION.parse().unwrap();
    let listed = &versions.at(block).unwrap().implementations;
    let mut map = MapStorage::default();
    for proxy in emitters
        .addresses()
        .into_iter()
        .filter(|p| !emitters.is_token(p))
    {
        let name = emitters.name(&proxy).unwrap();
        map.0.insert(
            (proxy, slot),
            U256::from_be_slice(listed[name][0].as_slice()),
        );
    }
    map
}

fn refusal(
    storage: &mut MapStorage,
    (emitters, versions, layout): (&Emitters, &Versions, &Layout),
    block: u64,
) -> String {
    let error = check_import_block(storage, (emitters, versions, layout), block).unwrap_err();
    format!("{error:#}")
}

#[test]
fn the_shipped_layout_reads_both_reducer_ranges() {
    let (emitters, versions, layout) = inputs();
    assert_eq!(layout.source(), Some("v0.1.31"));
    for block in [27_000_000, BLOCK] {
        let mut storage = proxies(&emitters, &versions, block);
        check_import_block(&mut storage, (&emitters, &versions, &layout), block).unwrap();
    }
}

#[test]
fn a_block_no_reducer_covers_is_refused_naming_its_version() {
    let (emitters, versions, layout) = inputs();
    let mut storage = MapStorage::default();
    let all = (&emitters, &versions, &layout);
    let error = refusal(&mut storage, all, 20_000_000);
    assert!(
        error.contains("`pre-v0.1.30`") && error.contains("no reducer"),
        "{error}"
    );
    let error = refusal(&mut storage, all, 1);
    assert!(error.contains("before the first entry"), "{error}");
}

#[test]
fn a_layout_of_another_release_is_refused_naming_both() {
    let (emitters, versions, _) = inputs();
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(LAYOUT_JSON, dir.path().join("layout.json")).unwrap();
    std::fs::write(dir.path().join("SOURCE"), "v0.1.99 (abcdef)\n").unwrap();
    let layout = Layout::load(&dir.path().join("layout.json")).unwrap();
    let mut storage = proxies(&emitters, &versions, BLOCK);
    let error = refusal(&mut storage, (&emitters, &versions, &layout), BLOCK);
    assert!(
        error.contains("`v0.1.31`") && error.contains("`v0.1.99`"),
        "{error}"
    );
    // No SOURCE beside the layout is a layout of no known release.
    let layout = Layout::parse(&std::fs::read_to_string(LAYOUT_JSON).unwrap()).unwrap();
    let error = refusal(&mut storage, (&emitters, &versions, &layout), BLOCK);
    assert!(error.contains("no SOURCE"), "{error}");
}

#[test]
fn a_reducer_entry_that_names_no_layout_is_refused() {
    let (emitters, _, layout) = inputs();
    let versions = Versions::parse(
        "[[version]]\nfrom = 100\ncontracts = \"v9\"\nreducer = true\n",
        &emitters,
    )
    .unwrap();
    let error = refusal(
        &mut MapStorage::default(),
        (&emitters, &versions, &layout),
        100,
    );
    assert!(error.contains("names no `layout` for `v9`"), "{error}");
}

#[test]
fn a_proxy_that_runs_an_unlisted_implementation_is_refused() {
    let (emitters, versions, layout) = inputs();
    let mut storage = proxies(&emitters, &versions, BLOCK);
    let oracle = emitters.address("oracle").unwrap();
    let slot: U256 = IMPLEMENTATION.parse().unwrap();
    storage.0.insert((oracle, slot), U256::from(1));
    let error = refusal(&mut storage, (&emitters, &versions, &layout), BLOCK);
    assert_eq!(
        error,
        format!(
            "at block {BLOCK} oracle runs {}, which config/versions.toml does not list",
            Address::with_last_byte(1)
        )
    );
}
