//! Starting a run from the chain's state: what is taken and when, and what an import must refuse.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{fs, path::Path};

use alloy::primitives::{Address, B256};
use rise_history::Coverage;
use risex_config::Emitters;
use risex_import::{
    import::{ImportCtx, MapStorage},
    state::{BootstrapCtx, ImportReport, import_state},
};
use risex_indexer::{
    import::{ImportAt, Next, refuse_failed_books, save_and_start, start_or_import},
    start::{Located, Start, StartFrom, Unusable, find_start},
};
use risex_layout::{layout::Layout, roots::Roots};
use risex_state::state::State;

/// A start that found no state and no refusal.
const NOTHING: Located = Located {
    found: None,
    refused: None,
    reach: None,
};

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
    let tokens: Vec<(Address, u8)> = emitters.token_decimals().into_iter().collect();
    let slots = emitters.token_balance_slots();
    let ctx = BootstrapCtx {
        import: ImportCtx::new(&roots, &layout, &contracts),
        contracts,
        tokens: &tokens,
        balance_slots: &slots,
        relayers: &[],
        spot_tokens: None,
    };
    let at = ImportAt {
        chain_id: emitters.chain_id(),
        block: 27_000_000,
        hash: B256::repeat_byte(7),
        timestamp: 1_700_000_000,
    };
    body(&ctx, &emitters, at)
}

/// What `import_at_tip` does after the guard: the import of an empty chain, written and started from.
fn import_start(
    ctx: &BootstrapCtx<'_>,
    at: ImportAt,
    out: &Path,
    log: Option<&Path>,
) -> eyre::Result<(Start, ImportReport)> {
    let (state, report) = import_state(&mut MapStorage::default(), ctx)?;
    save_and_start(state, report, at, out, log)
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
        let (start, report) = import_start(ctx, at, &out, Some(&log)).unwrap();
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
        let (start, _) = import_start(ctx, at, &out, None).unwrap();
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
            start_or_import(
                Located {
                    found: Some(found()),
                    refused: None,
                    reach: None
                },
                flag
            ),
            Next::Start(_)
        ));
    }
    assert!(matches!(start_or_import(NOTHING, true), Next::Import));
    let Next::Fail(error) = start_or_import(NOTHING, false) else {
        panic!("nothing on disk and no --import must fail");
    };
    let message = format!("{error:#}");
    assert!(message.contains("risex-audit bootstrap"), "{message}");
}

/// A refusal names the block to import after from what `locate` read with the log: nothing lists the log again.
#[test]
fn a_refusal_names_the_block_the_start_read() {
    let refused = Unusable::Reducer {
        own: true,
        found: "an older build".to_owned(),
        expected: "this build".to_owned(),
    };
    let Next::Fail(error) = start_or_import(
        Located {
            found: None,
            refused: Some(refused),
            reach: Some(120),
        },
        false,
    ) else {
        panic!("a refusal with no --import must fail");
    };
    let message = format!("{error:#}");
    assert!(
        message.contains("`risex-audit bootstrap` after block 120"),
        "{message}"
    );
}
