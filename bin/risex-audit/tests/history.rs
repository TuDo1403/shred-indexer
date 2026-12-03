//! The `history` commands: an anchor, snapshots, the state at a block, and what the directory covers.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{Address, B256, I256, U256};
use alloy::sol_types::SolEvent;
use common::{ALICE, CM, TOKEN, shadow_fixture};
use rise_source::write_envelope;
use risex_abi::RisexEvents::DepositedCollateral;
use risex_audit::{
    history::{
        AnchorArgs, SnapshotsArgs, StateAtArgs, StatusArgs, anchor, snapshots, state_at, status,
    },
    log::{PackArgs, pack},
    shadow::{ShadowArgs, run},
    statediff::diff_states,
};
use serde_json::json;

/// The shadow fixture with a second block that deposits for the registered account too, packed into a log.
async fn packed(dir: &std::path::Path) -> (ShadowArgs, std::path::PathBuf) {
    let fixture = shadow_fixture(dir);
    let recordings = fixture.dir.clone().unwrap();
    let (number, tx_hashes) = (102u64, [202u8, 203]);
    let deposits: Vec<_> = tx_hashes
        .iter()
        .enumerate()
        .map(|(index, hash)| {
            let deposit = DepositedCollateral {
                payer: ALICE,
                receiver: ALICE,
                token: TOKEN,
                amount: U256::from(5_000_000),
            }
            .encode_log_data();
            json!({
                "transactionIndex": format!("{index:#x}"),
                "transactionHash": B256::repeat_byte(*hash),
                "from": Address::ZERO,
                "logs": [{ "logIndex": format!("{index:#x}"), "address": CM, "topics": deposit.topics(), "data": deposit.data }],
            })
        })
        .collect();
    std::fs::write(
        recordings.join(format!("{number}.json")),
        write_envelope(
            number,
            B256::repeat_byte(number as u8),
            1_000 + number,
            &json!(deposits),
        ),
    )
    .unwrap();
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        format!("chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\n"),
    )
    .unwrap();
    let log = dir.join("log");
    pack(PackArgs {
        config,
        versions: "../../config/versions.toml".into(),
        dir: recordings,
        from: 101,
        to: 102,
        log: log.clone(),
        level: 3,
        segment_blocks: 1_000,
    })
    .await
    .unwrap();
    (fixture, log)
}

#[tokio::test]
async fn the_state_at_the_last_block_equals_a_shadow_replay_of_the_same_log() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, log) = packed(dir.path()).await;
    assert_eq!(
        anchor(&AnchorArgs {
            log: log.clone(),
            snapshot: fixture.snapshot.clone()
        })
        .unwrap()
        .block,
        100
    );
    // Block 102 is the only multiple of 2 after the anchor.
    let written = snapshots(&SnapshotsArgs {
        log: log.clone(),
        every: 2,
    })
    .unwrap();
    assert_eq!(written.written, 1);
    assert_eq!(
        snapshots(&SnapshotsArgs {
            log: log.clone(),
            every: 2
        })
        .unwrap()
        .written,
        0
    );

    let at = state_at(&StateAtArgs {
        log: log.clone(),
        block: 102,
        tx: None,
        out_snapshot: dir.path().join("at.snap"),
    })
    .unwrap();
    // The snapshot of 102 is the start.
    assert_eq!(
        (at.block, at.from, at.replayed, at.tx_index),
        (102, 102, 0, None)
    );

    run(ShadowArgs {
        snapshot: fixture.snapshot.clone(),
        dir: None,
        log: Some(log),
        config: fixture.config.clone(),
        from: 101,
        to: 102,
        out_snapshot: dir.path().join("shadow.snap"),
        out: dir.path().join("shadow"),
    })
    .await
    .unwrap();
    let (_, left) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("at.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    let (header, right) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("shadow.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(header.block, 102);
    let (diffs, _) = diff_states(&left, &right, &[]);
    assert!(diffs.is_empty(), "{diffs:?}");
    assert_eq!(left, right);
    assert_eq!(
        left.balance(TOKEN, 9),
        I256::try_from(15_000_000_000_000_000_000u64).unwrap()
    );
}

#[tokio::test]
async fn the_state_after_a_transaction_is_written_as_a_snapshot_of_its_block() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, log) = packed(dir.path()).await;
    anchor(&AnchorArgs {
        log: log.clone(),
        snapshot: fixture.snapshot,
    })
    .unwrap();
    let at = state_at(&StateAtArgs {
        log,
        block: 102,
        tx: Some(0),
        out_snapshot: dir.path().join("tx.snap"),
    })
    .unwrap();
    assert_eq!(
        (at.block, at.tx_index, at.from, at.replayed),
        (102, Some(0), 100, 2)
    );
    let (header, state) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("tx.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
    assert_eq!(
        (header.block, header.block_hash),
        (102, B256::repeat_byte(102))
    );
    // Block 101's deposit and the first of block 102's two.
    assert_eq!(
        state.balance(TOKEN, 9),
        I256::try_from(10_000_000_000_000_000_000u64).unwrap()
    );
}

#[tokio::test]
async fn a_block_with_no_state_is_an_error_and_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (_, log) = packed(dir.path()).await;
    let out = dir.path().join("none.snap");
    let error = state_at(&StateAtArgs {
        log,
        block: 102,
        tx: None,
        out_snapshot: out.clone(),
    })
    .unwrap_err()
    .to_string();
    assert!(error.contains("no anchor"), "{error}");
    assert!(!out.exists());
}

#[tokio::test]
async fn status_reports_the_anchor_the_range_the_log_and_the_snapshots() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, log) = packed(dir.path()).await;
    anchor(&AnchorArgs {
        log: log.clone(),
        snapshot: fixture.snapshot,
    })
    .unwrap();
    snapshots(&SnapshotsArgs {
        log: log.clone(),
        every: 1,
    })
    .unwrap();
    rise_history::record_stop(&log, 103, "a market whose grid was not confirmed").unwrap();
    let report = status(&StatusArgs { log }).unwrap();
    assert_eq!(report.anchors, [100]);
    assert_eq!(report.state_ranges.len(), 1);
    assert_eq!(
        (report.state_ranges[0].anchor, report.state_ranges[0].last),
        (100, 102)
    );
    assert_eq!(report.log_coverage, [(101, 102)]);
    assert!(report.log_gaps.is_empty());
    assert_eq!(report.stops.len(), 1);
    assert_eq!((report.stops[0].block, report.snapshots), (103, 2));
    assert!(report.snapshot_bytes > 0);
}

/// A log that outlived a state-revision release has a range whose anchor another reducer wrote: this build has no state
/// there. `status` lists it apart, and not among the ranges that have state.
#[test]
fn status_lists_a_range_set_aside_apart_from_the_ranges_that_have_state() {
    let dir = tempfile::tempdir().unwrap();
    let meta = rise_log::Meta {
        chain_id: 4153,
        contracts: risex_dapp::history::LABELS[0].into(),
        tracked: Vec::new(),
    };
    let blocks = |from: u64, to: u64| -> Vec<_> {
        (from..=to)
            .map(|number| rise_log::LoggedBlock {
                number,
                hash: B256::repeat_byte(number as u8),
                timestamp: 1_000 + number,
                txs: Vec::new(),
            })
            .collect()
    };
    rise_log::write_segment(dir.path(), &meta, &blocks(101, 110), 3).unwrap();
    rise_log::write_segment(dir.path(), &meta, &blocks(201, 210), 3).unwrap();
    let ours = risex_state::reducer_version();
    for (block, reducer) in [
        (100, "0.0.1+contracts-v0.1.30+state-3"),
        (200, ours.as_str()),
    ] {
        let path = rise_history::anchor_path(dir.path(), block);
        let hash = B256::repeat_byte(block as u8);
        rise_store::write(&path, reducer, 4153, block, hash, 1_000, &0u64).unwrap();
    }
    let report = status(&StatusArgs {
        log: dir.path().into(),
    })
    .unwrap();
    let said = serde_json::to_value(&report).unwrap();
    assert_eq!(said["anchors"], json!([100, 200]), "{said}");
    assert_eq!(
        said["state_ranges"],
        json!([{"anchor": 200, "last": 210}]),
        "{said}"
    );
    assert_eq!(
        said["set_aside_ranges"],
        json!([{"anchor": 100, "last": 110}]),
        "{said}"
    );
}

/// `anchor` and `snapshots` write files the live run writes: with its lock held they are refused, and write nothing.
#[test]
fn history_writers_are_refused_while_the_live_run_holds_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(rise_log::SEGMENTS_DIR)).unwrap();
    let _live = rise_store::FileLock::acquire(&dir.path().join(rise_log::LOCK)).unwrap();
    let error = snapshots(&SnapshotsArgs {
        log: dir.path().to_path_buf(),
        every: 10,
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains(rise_log::LOCK), "{error:#}");
    let error = anchor(&AnchorArgs {
        log: dir.path().to_path_buf(),
        snapshot: dir.path().join("none.snap"),
    })
    .unwrap_err();
    assert!(format!("{error:#}").contains(rise_log::LOCK), "{error:#}");
}

/// `snapshots` reads a log, and `anchor` may start one: a directory that is no log is refused by the first before its
/// lock makes anything in it, and kept by the second.
#[test]
fn snapshots_refuses_a_directory_that_is_no_log_and_makes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let args = SnapshotsArgs {
        log: dir.path().to_path_buf(),
        every: 10,
    };
    let error = snapshots(&args).unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "{}: not a log: no such directory, or it holds neither segments nor open.rxl",
            dir.path().display()
        )
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    // `anchor` makes the directory it keeps an anchor in: here it gets as far as the snapshot it was not given.
    let error = anchor(&AnchorArgs {
        log: dir.path().to_path_buf(),
        snapshot: dir.path().join("none.snap"),
    })
    .unwrap_err();
    assert!(!format!("{error:#}").contains("not a log"), "{error:#}");
}

/// `status` reads a log like `snapshots` does: a mistyped `--log` is refused as no log, not reported as an empty one,
/// and nothing is made.
#[test]
fn status_refuses_a_directory_that_is_no_log_and_makes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let error = status(&StatusArgs {
        log: dir.path().to_path_buf(),
    })
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "{}: not a log: no such directory, or it holds neither segments nor open.rxl",
            dir.path().display()
        )
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    let typo = dir.path().join("typo");
    assert!(status(&StatusArgs { log: typo.clone() }).is_err());
    assert!(!typo.exists());
}

/// `log pack` appends to the open segment, which the live writer owns: with the lock held it is refused, and
/// writes nothing.
#[tokio::test]
async fn log_pack_is_refused_while_the_live_run_holds_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, _) = packed(dir.path()).await;
    let log = dir.path().join("held");
    std::fs::create_dir(&log).unwrap();
    let _live = rise_store::FileLock::acquire(&log.join(rise_log::LOCK)).unwrap();
    let error = pack(PackArgs {
        config: dir.path().join("config.toml"),
        versions: "../../config/versions.toml".into(),
        dir: fixture.dir.clone().unwrap(),
        from: 101,
        to: 102,
        log: log.clone(),
        level: 3,
        segment_blocks: 1_000,
    })
    .await
    .unwrap_err();
    assert!(format!("{error:#}").contains(rise_log::LOCK), "{error:#}");
    assert!(!log.join(rise_log::OPEN_FILE).exists());
}

/// A `--from` above `--to` packs nothing and exited 0, after making and locking the log directory: it is refused at
/// the start, and the directory is not made.
#[tokio::test]
async fn log_pack_refuses_a_range_that_ends_before_it_starts() {
    let dir = tempfile::tempdir().unwrap();
    let (fixture, _) = packed(dir.path()).await;
    let log = dir.path().join("fresh");
    let error = pack(PackArgs {
        config: dir.path().join("config.toml"),
        versions: "../../config/versions.toml".into(),
        dir: fixture.dir.clone().unwrap(),
        from: 102,
        to: 101,
        log: log.clone(),
        level: 3,
        segment_blocks: 1_000,
    })
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "--from 102 is after --to 101");
    assert!(!log.exists());
}
