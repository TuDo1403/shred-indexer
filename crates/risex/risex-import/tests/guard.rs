//! What an import refuses before it reads a word: a block no reducer covers, a layout generated from another
//! release, and a proxy that runs an implementation the versions file does not list.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::path::Path;

use alloy::primitives::{Address, U256};
use common::{IMPLEMENTATION_SLOT, LAYOUT_JSON, MAINNET_TOML};
use risex_config::{Emitters, Versions};
use risex_import::{guard::check_import_block, import::MapStorage, state::check_and_import_state};
use risex_layout::{layout::Layout, roots::Roots};

const ROOTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit/roots.toml");
const VERSIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../config/versions.toml");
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

/// A node whose proxies of ours run the implementation `versions` lists for `block`.
fn proxies(emitters: &Emitters, versions: &Versions, block: u64) -> MapStorage {
    let listed = &versions.at(block).unwrap().implementations;
    let mut map = MapStorage::default();
    for proxy in emitters.addresses() {
        let Some(name) = emitters.ours(&proxy) else {
            continue;
        };
        map.0.insert(
            (proxy, IMPLEMENTATION_SLOT),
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

/// A `SOURCE` beside the layout that cannot be read is the disk's error, naming it: it is not "no SOURCE beside them",
/// which the guard would give as the reason for refusing a layout of no known release.
#[test]
fn a_source_that_cannot_be_read_is_an_error_naming_it_and_not_no_source() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(LAYOUT_JSON, dir.path().join("layout.json")).unwrap();
    // A directory reads with EISDIR, which is not "not found".
    std::fs::create_dir(dir.path().join("SOURCE")).unwrap();
    let error = Layout::load(&dir.path().join("layout.json")).unwrap_err();
    let said = format!("{error:#}");
    assert!(said.contains("SOURCE"), "{said}");
    assert!(!said.contains("no SOURCE"), "{said}");
    let kind = error
        .root_cause()
        .downcast_ref::<std::io::Error>()
        .map(std::io::Error::kind);
    assert!(
        kind.is_some_and(|kind| kind != std::io::ErrorKind::NotFound),
        "{said}"
    );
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
    storage
        .0
        .insert((oracle, IMPLEMENTATION_SLOT), U256::from(1));
    let error = refusal(&mut storage, (&emitters, &versions, &layout), BLOCK);
    assert_eq!(
        error,
        format!(
            "at block {BLOCK} oracle runs {}, which config/versions.toml does not list",
            Address::with_last_byte(1)
        )
    );
}

/// The one function both binaries import through runs the guard first: a block no reducer covers is refused with
/// the guard's error before a word is read, and a covered block with listed proxies is imported (an empty chain).
#[test]
fn the_import_function_runs_the_guard_before_it_reads() {
    let (emitters, versions, layout) = inputs();
    let roots = Roots::load(Path::new(ROOTS)).unwrap();
    let import = |storage: &mut MapStorage, block| {
        check_and_import_state(storage, &emitters, &versions, (&roots, &layout), &[], block)
    };
    let error = import(&mut MapStorage::default(), 20_000_000).unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("`pre-v0.1.30`") && error.contains("no reducer"),
        "{error}"
    );
    let mut storage = proxies(&emitters, &versions, BLOCK);
    let (_, report) = import(&mut storage, BLOCK).unwrap();
    assert_eq!(report.users, 0);
}
