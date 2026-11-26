//! Packing recorded blocks into an event log, inspecting it, and replaying from it.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::B256;
use common::{CM, TOKEN, shadow_fixture};
use risex_audit::{
    log::{PackArgs, StatArgs, pack, stat},
    shadow::{ShadowArgs, run},
    statediff::diff_states,
};

#[tokio::test]
async fn a_replay_from_a_packed_log_ends_in_the_state_of_a_replay_from_the_recordings() {
    let dir = tempfile::tempdir().unwrap();
    let from_files = shadow_fixture(dir.path());
    let config = dir.path().join("config.toml");
    std::fs::write(
        &config,
        format!("chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\n"),
    )
    .unwrap();
    let log = dir.path().join("log");
    let packed = pack(PackArgs {
        config,
        versions: "../../config/versions.toml".into(),
        dir: from_files.dir.clone().unwrap(),
        from: 101,
        to: 102,
        log: log.clone(),
        level: 3,
        segment_blocks: 1_000,
    })
    .await
    .unwrap();
    assert_eq!((packed.blocks, packed.txs, packed.logs), (2, 2, 2));

    let report = stat(&StatArgs { log: log.clone() }).unwrap();
    assert_eq!(report.coverage, [(101, 102)]);
    assert!(report.gaps.is_empty());
    assert_eq!((report.blocks, report.txs, report.logs), (2, 2, 2));

    let snapshot = from_files.snapshot.clone();
    let config = from_files.config.clone();
    let files = run(ShadowArgs {
        out_snapshot: dir.path().join("files.snap"),
        out: dir.path().join("files"),
        ..from_files
    })
    .await
    .unwrap();
    let logged = run(ShadowArgs {
        snapshot,
        dir: None,
        log: Some(log),
        config,
        from: 101,
        to: 102,
        out_snapshot: dir.path().join("log.snap"),
        out: dir.path().join("logged"),
    })
    .await
    .unwrap();
    assert_eq!(
        (logged.blocks, logged.txs, logged.errors),
        (files.blocks, files.txs, files.errors)
    );

    let (_, left) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("files.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    let (header, right) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("log.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(
        (header.block, header.block_hash),
        (102, B256::repeat_byte(102))
    );
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(left, right);
    assert_ne!(left.balance(TOKEN, 9), Default::default());
}
