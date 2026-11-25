//! Starting a run from the chain's state: what is taken and when, and what an import must refuse.
#![allow(clippy::unwrap_used, missing_docs)]

use std::fs;

use alloy::primitives::{Address, B256, U256};
use rise_history::Coverage;
use risex_config::{Emitters, Versions, load_tokens};
use risex_import::{
    import::{ImportCtx, MapStorage},
    state::{BootstrapCtx, ImportReport},
};
use risex_indexer::{
    import::{
        ImportAt, Next, check_implementations, import_start, refuse_failed_books, save_and_start,
        start_or_import,
    },
    start::{StartFrom, find_start},
};
use risex_layout::{layout::Layout, roots::Roots};
use risex_state::state::State;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/mainnet.toml");
const ROOTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit/roots.toml");
const LAYOUT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../audit/layout/layout.json"
);

/// Runs `body` with the import's inputs: the mainnet config's contracts and the layout files, and a chain
/// whose storage is empty (no users, no markets).
fn with_ctx<R>(body: impl FnOnce(&BootstrapCtx<'_>, &Emitters, ImportAt) -> R) -> R {
    let emitters = Emitters::load(CONFIG.as_ref()).unwrap();
    let (roots, layout) = (
        Roots::load(ROOTS.as_ref()).unwrap(),
        Layout::load(LAYOUT.as_ref()).unwrap(),
    );
    let contracts = emitters.contracts().unwrap();
    let tokens: Vec<(Address, u8)> = load_tokens(CONFIG.as_ref()).unwrap().into_iter().collect();
    let slots: Vec<(Address, u64)> = tokens
        .iter()
        .map(|(token, _)| (*token, emitters.token_balance_slot(token).unwrap()))
        .collect();
    let ctx = BootstrapCtx {
        import: ImportCtx {
            roots: &roots,
            layout: &layout,
            orders_manager: contracts.orders_manager,
            perps_manager: contracts.perps_manager,
            account_registry: contracts.account_registry,
        },
        contracts,
        tokens: &tokens,
        balance_slots: &slots,
        relayers: &[],
    };
    let at = ImportAt {
        chain_id: emitters.chain_id(),
        block: 27_000_000,
        hash: B256::repeat_byte(7),
        timestamp: 1_700_000_000,
    };
    body(&ctx, &emitters, at)
}

fn failed_book() -> ImportReport {
    ImportReport {
        books_failed: vec![(3, "why".into())],
        ..ImportReport::default()
    }
}

#[test]
fn imports_writes_and_anchors() {
    let dir = tempfile::tempdir().unwrap();
    // The log directory does not exist yet: a fresh disk.
    let (out, log) = (dir.path().join("out.snap"), dir.path().join("log"));
    with_ctx(|ctx, _, at| {
        let (start, report) =
            import_start(&mut MapStorage::default(), ctx, at, &out, Some(&log)).unwrap();
        assert!(!report.failed());
        assert_eq!(
            (start.header.block, start.from, start.replayed),
            (at.block, StartFrom::Import, 0)
        );
        assert_eq!(
            (start.header.block_hash, start.header.timestamp),
            (at.hash, at.timestamp)
        );
        let (header, state) =
            rise_store::read::<State>(&out, &risex_state::reducer_version()).unwrap();
        assert_eq!(
            (
                header.chain_id,
                header.block,
                header.block_hash,
                header.timestamp
            ),
            (at.chain_id, at.block, at.hash, at.timestamp)
        );
        assert_eq!(state, start.state);
        assert_eq!(Coverage::load(&log).unwrap().anchors(), [at.block]);
    });
}

#[test]
fn without_a_log_it_writes_only_the_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.snap");
    with_ctx(|ctx, _, at| {
        let (start, _) = import_start(&mut MapStorage::default(), ctx, at, &out, None).unwrap();
        assert_eq!(start.from, StartFrom::Import);
    });
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    assert!(out.exists());
}

#[test]
fn a_failed_book_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (out, log) = (dir.path().join("out.snap"), dir.path().join("log"));
    with_ctx(|ctx, _, at| {
        let error = refuse_failed_books(&failed_book()).unwrap_err().to_string();
        assert!(
            error.contains("market 3") && error.contains("why"),
            "{error}"
        );
        let error = save_and_start(
            State::new(ctx.contracts),
            failed_book(),
            at,
            &out,
            Some(&log),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("market 3"), "{error}");
    });
    // Neither the snapshot nor the anchor was written.
    assert!(!out.exists() && !log.exists());
}

#[test]
fn import_is_not_reached_when_a_start_is_found() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("own.snap");
    with_ctx(|ctx, _, at| {
        let state = State::new(ctx.contracts);
        rise_store::write(
            &own,
            &risex_state::reducer_version(),
            at.chain_id,
            at.block,
            at.hash,
            at.timestamp,
            &state,
        )
        .unwrap();
    });
    let found = || find_start(Some(&own), None).unwrap().unwrap();
    for flag in [true, false] {
        assert!(matches!(
            start_or_import(Some(found()), flag),
            Next::Start(_)
        ));
    }
    assert!(matches!(start_or_import(None, true), Next::Import));
    let Next::Fail(message) = start_or_import(None, false) else {
        panic!("nothing on disk and no --import must fail");
    };
    assert!(message.contains("risex-audit bootstrap"), "{message}");
}

/// The EIP-1967 implementation slot.
const IMPLEMENTATION_SLOT: &str =
    "0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc";

/// Storage where every tracked proxy runs its v0.1.31 implementation, as listed in config/versions.toml.
fn at_v0_1_31(emitters: &Emitters, versions: &Versions) -> MapStorage {
    let slot: U256 = IMPLEMENTATION_SLOT.parse().unwrap();
    let mut map = MapStorage::default();
    for proxy in emitters.addresses() {
        // A token is no proxy of ours: it keeps its implementation elsewhere than the EIP-1967 slot (Circle's
        // proxy does), and so reads as an empty slot.
        if emitters.is_token(&proxy) {
            continue;
        }
        let name = emitters.name(&proxy).unwrap();
        let implementation = versions.at(27_922_370).unwrap().implementations[name][0];
        map.0.insert(
            (proxy, slot),
            U256::from_be_slice(implementation.as_slice()),
        );
    }
    map
}

/// An upgrade while nothing was following has no `Upgraded` log to stop on: the import reads every tracked
/// proxy's implementation at its block and refuses one the versions file does not list.
#[test]
fn an_import_refuses_an_implementation_the_versions_file_does_not_list() {
    let emitters = Emitters::load(CONFIG.as_ref()).unwrap();
    let versions = Versions::load(
        concat!(env!("CARGO_MANIFEST_DIR"), "/../../config/versions.toml").as_ref(),
        &emitters,
    )
    .unwrap();
    let mut storage = at_v0_1_31(&emitters, &versions);
    check_implementations(&mut storage, &emitters, &versions, 27_922_370).unwrap();

    let oracle = emitters.address("oracle").unwrap();
    let slot: U256 = IMPLEMENTATION_SLOT.parse().unwrap();
    storage.0.insert((oracle, slot), U256::from(1));
    let error = check_implementations(&mut storage, &emitters, &versions, 27_922_370)
        .unwrap_err()
        .to_string();
    assert_eq!(
        error,
        format!(
            "at block 27922370 oracle runs {}, which config/versions.toml does not list",
            Address::with_last_byte(1)
        )
    );
}
