//! Turning one transaction's storage diff into attributed rows.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path as FsPath;

use alloy::primitives::{B256, U256, b256};
use common::{
    LAYOUT_JSON, MAINNET_TOML, ROOTS_TOML, fixture_diff_json, fixture_preimages, fixture_slots,
};
use rise_source::{BlockSource, FileSource};
use risex_audit::{
    collect::{Attributor, CollectArgs, PrestateDiff, class_of, run},
    ctx::ChainArgs,
    trace::Preimages,
};
use risex_config::Emitters;
use risex_layout::layout::Layout;
use risex_layout::roots::Roots;

const TX: B256 = b256!("675357510d13e83dd318d99cb64f53e032abca33d1b993587b582b8ebd7c6540");
const ORDER_RISK: &str = "risex.storage.perps.market.TradingAccount+0[0x2][0x883]+2";

struct Ctx {
    roots: Roots,
    layout: Layout,
    emitters: Emitters,
}

fn ctx() -> Ctx {
    Ctx {
        roots: Roots::load(FsPath::new(ROOTS_TOML)).unwrap(),
        layout: Layout::load(FsPath::new(LAYOUT_JSON)).unwrap(),
        emitters: Emitters::load(FsPath::new(MAINNET_TOML)).unwrap(),
    }
}

impl Ctx {
    fn attributor(&self) -> Attributor<'_> {
        Attributor {
            roots: &self.roots,
            layout: &self.layout,
            emitters: &self.emitters,
        }
    }
}

fn fixture_diff() -> PrestateDiff {
    serde_json::from_value(fixture_diff_json()).unwrap()
}

#[test]
fn fixture_tx_yields_one_resolved_row_per_written_slot() {
    let ctx = ctx();
    let rows =
        ctx.attributor()
            .attribute(TX, 26_708_390, "c", &fixture_diff(), &fixture_preimages());
    assert_eq!(rows.len(), fixture_slots().len());
    assert!(rows.iter().all(|r| r.path.is_some()));
    let risk = rows
        .iter()
        .find(|r| r.path.as_deref() == Some(ORDER_RISK))
        .unwrap();
    assert_eq!(
        (
            risk.contract.as_str(),
            risk.block,
            risk.tx,
            risk.class.as_str()
        ),
        ("perps_manager", 26_708_390, TX, "c")
    );
    assert!(risk.field.as_deref().unwrap().ends_with(".orderRisk"));
    assert!(!risk.changed.is_empty());
    assert_ne!(risk.pre, risk.post);
}

#[test]
fn without_preimages_rows_are_kept_unresolved() {
    let ctx = ctx();
    let rows = ctx
        .attributor()
        .attribute(TX, 1, "c", &fixture_diff(), &Preimages::default());
    assert_eq!(rows.len(), fixture_slots().len());
    assert!(rows.iter().any(|r| r.path.is_none()));
    // A field at a fixed offset from its root needs no preimage.
    assert!(
        rows.iter()
            .any(|r| r.path.as_deref() == Some("risex.storage.oracles.Perps+4"))
    );
}

#[test]
fn slot_only_in_pre_reads_as_zeroed() {
    let ctx = ctx();
    let diff: PrestateDiff = serde_json::from_value(serde_json::json!({
        "pre":  { "0x53f10facfc8965750494e6965f5d6da39b41d852": { "storage": { "0x05": "0x09" } } },
        "post": {}
    }))
    .unwrap();
    let rows = ctx
        .attributor()
        .attribute(TX, 1, "c", &diff, &Preimages::default());
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].pre, rows[0].post), (U256::from(9), U256::ZERO));
    assert_eq!(rows[0].path.as_deref(), Some("plain+5"));
}

#[test]
fn account_without_storage_changes_yields_no_rows() {
    let ctx = ctx();
    let diff: PrestateDiff = serde_json::from_value(serde_json::json!({
        "pre":  { "0x53f10facfc8965750494e6965f5d6da39b41d852": { "balance": "0x1" } },
        "post": { "0x53f10facfc8965750494e6965f5d6da39b41d852": { "balance": "0x2" } }
    }))
    .unwrap();
    assert!(
        ctx.attributor()
            .attribute(TX, 1, "c", &diff, &Preimages::default())
            .is_empty()
    );
}

#[test]
fn untracked_contracts_produce_no_rows() {
    let ctx = ctx();
    let none = Emitters::empty();
    let attributor = Attributor {
        roots: &ctx.roots,
        layout: &ctx.layout,
        emitters: &none,
    };
    assert!(
        attributor
            .attribute(TX, 1, "c", &fixture_diff(), &fixture_preimages())
            .is_empty()
    );
}

#[tokio::test]
async fn class_is_sorted_and_deduplicated() {
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let block = FileSource::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures"))
        .block(26_708_390)
        .await
        .unwrap();
    let tx = block.txs.iter().find(|t| t.tx_hash == TX).unwrap();
    assert_eq!(
        class_of(tx, &emitters),
        "oracle.PerpsImpactPricesUpdated,orders_manager.PlaceOrder,router.OrderWithClientId"
    );
    let logless = block.txs.iter().find(|t| t.logs.is_empty()).unwrap();
    assert_eq!(class_of(logless, &emitters), "");
}

/// A range that ends before it starts samples nothing, and the command went on to write an empty file and exit 0:
/// it is refused at the start, before the chain files are read: they are not there, so a check made after loading
/// them would fail on that instead.
#[tokio::test]
async fn a_range_that_ends_before_it_starts_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let error = run(CollectArgs {
        chain: ChainArgs {
            config: dir.path().join("missing.toml"),
            roots: dir.path().join("missing-roots.toml"),
            layout: dir.path().join("missing-layout.json"),
            rpc: "http://127.0.0.1:1".parse().unwrap(),
        },
        dir: dir.path().to_path_buf(),
        from: 5,
        to: 4,
        per_class: 3,
        out: dir.path().join("rows.jsonl"),
        txs: Vec::new(),
    })
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "--from 5 is after --to 4");
    assert!(!dir.path().join("rows.jsonl").exists());
}

/// A `--out` that cannot be made is refused before the recordings are read, or the run is lost after them: the
/// directory holds no block, so a read first would fail on that instead.
#[tokio::test]
async fn an_out_that_cannot_be_made_is_refused_before_the_recordings_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let out = file.join("rows.jsonl");
    let error = run(CollectArgs {
        chain: ChainArgs {
            config: MAINNET_TOML.into(),
            roots: ROOTS_TOML.into(),
            layout: LAYOUT_JSON.into(),
            // Nothing listens here: the node is never reached.
            rpc: "http://127.0.0.1:1".parse().unwrap(),
        },
        dir: dir.path().to_path_buf(),
        from: 1,
        to: 1,
        per_class: 3,
        out: out.clone(),
        txs: Vec::new(),
    })
    .await
    .unwrap_err();
    let said = format!("{error:#}");
    assert!(
        said.contains(&format!("creating {}", out.display())),
        "{said}"
    );
}
