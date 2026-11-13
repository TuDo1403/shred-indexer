//! Shadowing recorded blocks from a snapshot: every transaction applied to one carried state.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::{
    primitives::{Address, B256, I256, U256},
    sol_types::SolEvent,
};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_audit::shadow::{ShadowArgs, ShadowReport, run};
use risex_source::write_envelope;
use risex_state::state::{Contracts, State};
use serde_json::json;

const TOKEN: Address = Address::repeat_byte(0x70);
const ALICE: Address = Address::repeat_byte(0xaa);
const CM: Address = Address::repeat_byte(3);

/// A snapshot at block 100 with one registered account, and the recorded blocks 101 and 102: a deposit of
/// that account, then a deposit of an account the registry does not know.
fn fixture(dir: &Path) -> ShadowArgs {
    let contract = Address::repeat_byte;
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: CM,
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
    });
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    let snapshot = dir.join("in.snap");
    risex_store::write(&snapshot, 4153, 100, B256::repeat_byte(100), 1_000, &state).unwrap();

    let recordings = dir.join("recordings");
    std::fs::create_dir(&recordings).unwrap();
    for (number, receiver) in [(101u64, ALICE), (102, Address::repeat_byte(0xbb))] {
        let deposit = DepositedCollateral {
            payer: receiver,
            receiver,
            token: TOKEN,
            amount: U256::from(5_000_000),
        }
        .encode_log_data();
        let receipts = json!([{
            "transactionIndex": "0x0",
            "transactionHash": B256::repeat_byte(number as u8 + 100),
            "from": Address::ZERO,
            "logs": [{ "logIndex": "0x0", "address": CM, "topics": deposit.topics(), "data": deposit.data }],
        }]);
        std::fs::write(
            recordings.join(format!("{number}.json")),
            write_envelope(
                number,
                B256::repeat_byte(number as u8),
                1_000 + number,
                &receipts,
            ),
        )
        .unwrap();
    }
    ShadowArgs {
        snapshot,
        dir: recordings,
        from: 101,
        to: 102,
        out_snapshot: dir.join("out.snap"),
        out: dir.join("shadow"),
    }
}

#[tokio::test]
async fn shadow_refuses_a_snapshot_at_the_wrong_block() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        from: 102,
        ..fixture(dir.path())
    };
    let error = run(args).await.unwrap_err().to_string();
    assert!(error.contains("block 100"), "{error}");
    assert!(!dir.path().join("out.snap").exists());
}

#[tokio::test]
async fn shadow_writes_the_snapshot_at_the_end_block() {
    let dir = tempfile::tempdir().unwrap();
    let report = run(fixture(dir.path())).await.unwrap();
    assert_eq!((report.blocks, report.txs, report.errors), (2, 2, 1));
    // Both transactions are timed, slowest first, and each is named.
    let slowest = &report.slowest_txs;
    assert_eq!(slowest.len(), 2);
    assert!(slowest[0].micros >= slowest[1].micros);
    let mut named: Vec<_> = slowest
        .iter()
        .map(|t| (t.block, t.tx_index, t.tx_hash, t.logs))
        .collect();
    named.sort_unstable();
    assert_eq!(
        named,
        [
            (101, 0, B256::repeat_byte(201), 1),
            (102, 0, B256::repeat_byte(202), 1)
        ]
    );
    assert!(report.apply_micros_total >= slowest[0].micros);

    let (header, state) = risex_store::read(&dir.path().join("out.snap")).unwrap();
    assert_eq!(
        (
            header.chain_id,
            header.block,
            header.block_hash,
            header.timestamp
        ),
        (4153, 102, B256::repeat_byte(102), 1_102)
    );
    assert_eq!(
        state.balance(TOKEN, 9),
        I256::try_from(5_000_000_000_000_000_000u64).unwrap()
    );

    let errors = std::fs::read_to_string(dir.path().join("shadow/errors.jsonl")).unwrap();
    let rows: Vec<serde_json::Value> = errors
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["block"], 102);
    assert!(rows[0]["error"].as_str().unwrap().contains("no user id"));
    let inexact = std::fs::read_to_string(dir.path().join("shadow/inexact.jsonl")).unwrap();
    assert!(inexact.is_empty());
}

#[tokio::test]
async fn shadow_fails_on_a_block_that_was_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        to: 103,
        ..fixture(dir.path())
    };
    assert!(run(args).await.is_err());
    assert!(!dir.path().join("out.snap").exists());
}

#[test]
fn shadow_fails_on_a_reducer_error_and_passes_without() {
    let clean = ShadowReport {
        blocks: 1,
        txs: 1,
        ..ShadowReport::default()
    };
    assert!(!clean.failed());
    assert!(ShadowReport { errors: 1, ..clean }.failed());
}

/// Twenty recorded blocks of one transaction each: only the sixteen slowest are kept.
#[tokio::test]
async fn shadow_keeps_the_sixteen_slowest_transactions() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    for number in 103u64..=120 {
        let receipts = json!([{
            "transactionIndex": "0x0",
            "transactionHash": B256::repeat_byte(number as u8 + 100),
            "from": Address::ZERO,
            "logs": [],
        }]);
        let envelope = write_envelope(
            number,
            B256::repeat_byte(number as u8),
            1_000 + number,
            &receipts,
        );
        std::fs::write(args.dir.join(format!("{number}.json")), envelope).unwrap();
    }
    let report = run(ShadowArgs { to: 120, ..args }).await.unwrap();
    assert_eq!(report.txs, 20);
    let slowest = &report.slowest_txs;
    assert_eq!(slowest.len(), 16);
    assert!(slowest.windows(2).all(|w| w[0].micros >= w[1].micros));
    assert!(slowest.iter().all(|t| (101..=120).contains(&t.block)));
    assert!(report.apply_micros_total >= slowest[0].micros);
}
