//! Shadowing recorded blocks from a snapshot: every transaction applied to one carried state.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::collections::BTreeMap;

use alloy::{
    primitives::{Address, B256, I256, U256},
    sol_types::SolEvent,
};
use common::{ALICE, CM, TOKEN, shadow_fixture as fixture};
use rise_source::write_envelope;
use risex_abi::RisexEvents::DepositedCollateral;
use risex_audit::shadow::{ShadowArgs, ShadowReport, run, run_with};
use risex_rules::{Cost, Kind, Level, Owner, Rule, Verdict};
use risex_state::state::State;
use serde_json::json;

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

/// The pair is refused as it is (the snapshot's block is fine here, 100 before `--from 101`), and a `--from` that does
/// not follow the snapshot is refused naming both.
#[tokio::test]
async fn shadow_names_the_flag_and_the_block_it_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        from: 101,
        to: 100,
        ..fixture(dir.path())
    };
    let error = run(args).await.unwrap_err().to_string();
    assert_eq!(error, "--from 101 is after --to 100");
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        from: 102,
        ..fixture(dir.path())
    };
    let error = run(args).await.unwrap_err().to_string();
    assert_eq!(
        error,
        "--from 102 does not follow the snapshot, which is as of block 100: it must be 101"
    );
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

    let (header, state) = rise_store::read::<risex_state::state::State>(
        &dir.path().join("out.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap();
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

/// A known event whose data is cut short: the reducer cannot apply it, and says so.
#[tokio::test]
async fn shadow_fails_on_a_log_that_does_not_decode() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    let deposit = DepositedCollateral {
        payer: Address::ZERO,
        receiver: Address::ZERO,
        token: TOKEN,
        amount: U256::from(1),
    }
    .encode_log_data();
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": [{ "logIndex": "0x0", "address": CM, "topics": deposit.topics(), "data": "0x01" }],
    }]);
    std::fs::write(
        args.dir.as_ref().unwrap().join("103.json"),
        write_envelope(103, B256::repeat_byte(103), 1_103, &receipts),
    )
    .unwrap();
    let report = run(ShadowArgs { to: 103, ..args }).await.unwrap();
    assert_eq!(report.undecodable, 1);
    assert!(report.failed());
    let rows = std::fs::read_to_string(dir.path().join("shadow/undecodable.jsonl")).unwrap();
    assert_eq!(rows.lines().count(), 1, "{rows}");
}

/// A token or a router emits events the reducer has no use for: they do not decode, and are not a finding.
#[tokio::test]
async fn shadow_ignores_the_unknown_events_of_a_contract_it_does_not_track() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": [{ "logIndex": "0x0", "address": TOKEN, "topics": [B256::repeat_byte(9)], "data": "0x" }],
    }]);
    std::fs::write(
        args.dir.as_ref().unwrap().join("103.json"),
        write_envelope(103, B256::repeat_byte(103), 1_103, &receipts),
    )
    .unwrap();
    let report = run(ShadowArgs { to: 103, ..args }).await.unwrap();
    assert_eq!(report.undecodable, 0);
}

/// The live run's rule: a log of any named emitter that does not decode is a finding, a router's included, and
/// a token's is not.
#[tokio::test]
async fn shadow_counts_the_logs_of_every_named_emitter_but_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    let router = Address::repeat_byte(0xcc);
    std::fs::write(
        args.config.as_ref().unwrap(),
        format!(
            "chain_id = 4153\n[emitters]\nrouter = \"{router}\"\ntoken = \"{TOKEN}\"\n[tokens]\n\"{TOKEN}\" = 6\n"
        ),
    )
    .unwrap();
    let log = |index: u8, address: Address| json!({ "logIndex": format!("{index:#x}"), "address": address, "topics": [B256::repeat_byte(9)], "data": "0x" });
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": [log(0, TOKEN), log(1, router)],
    }]);
    std::fs::write(
        args.dir.as_ref().unwrap().join("103.json"),
        write_envelope(103, B256::repeat_byte(103), 1_103, &receipts),
    )
    .unwrap();
    let report = run(ShadowArgs { to: 103, ..args }).await.unwrap();
    assert_eq!(report.undecodable, 1);
}

/// Without `--config` the snapshot's eleven contracts are the rule: a malformed log of one counts, a router's
/// (which the reducer applies nothing of) does not.
#[tokio::test]
async fn shadow_without_a_config_counts_the_nine_contracts() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        config: None,
        to: 103,
        ..fixture(dir.path())
    };
    let router = Address::repeat_byte(0xcc);
    let deposit = DepositedCollateral {
        payer: Address::ZERO,
        receiver: Address::ZERO,
        token: TOKEN,
        amount: U256::from(1),
    }
    .encode_log_data();
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": [
            { "logIndex": "0x0", "address": router, "topics": [B256::repeat_byte(9)], "data": "0x" },
            { "logIndex": "0x1", "address": CM, "topics": deposit.topics(), "data": "0x01" },
        ],
    }]);
    std::fs::write(
        args.dir.as_ref().unwrap().join("103.json"),
        write_envelope(103, B256::repeat_byte(103), 1_103, &receipts),
    )
    .unwrap();
    assert_eq!(run(args).await.unwrap().undecodable, 1);
}

/// The reducer keeps only the last thousand undecodable rows: a finding followed by more of them in one
/// transaction is still counted.
#[tokio::test]
async fn shadow_finds_a_malformed_log_among_a_thousand_unknown_ones() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    let deposit = DepositedCollateral {
        payer: Address::ZERO,
        receiver: Address::ZERO,
        token: TOKEN,
        amount: U256::from(1),
    }
    .encode_log_data();
    let mut logs = vec![
        json!({ "logIndex": "0x0", "address": CM, "topics": deposit.topics(), "data": "0x01" }),
    ];
    logs.extend((1..=1_001).map(|index| {
        json!({ "logIndex": format!("{index:#x}"), "address": TOKEN, "topics": [B256::repeat_byte(9)], "data": "0x" })
    }));
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": logs,
    }]);
    std::fs::write(
        args.dir.as_ref().unwrap().join("103.json"),
        write_envelope(103, B256::repeat_byte(103), 1_103, &receipts),
    )
    .unwrap();
    let report = run(ShadowArgs { to: 103, ..args }).await.unwrap();
    assert_eq!(report.undecodable, 1);
    let rows = std::fs::read_to_string(dir.path().join("shadow/undecodable.jsonl")).unwrap();
    assert_eq!(rows.lines().count(), 1, "{rows}");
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
        std::fs::write(
            args.dir.as_ref().unwrap().join(format!("{number}.json")),
            envelope,
        )
        .unwrap();
    }
    let report = run(ShadowArgs { to: 120, ..args }).await.unwrap();
    assert_eq!(report.txs, 20);
    let slowest = &report.slowest_txs;
    assert_eq!(slowest.len(), 16);
    assert!(slowest.windows(2).all(|w| w[0].micros >= w[1].micros));
    assert!(slowest.iter().all(|t| (101..=120).contains(&t.block)));
    assert!(report.apply_micros_total >= slowest[0].micros);
}

/// A `--out` that cannot be made is refused before the blocks are applied, or the run is lost after them: block
/// 103 is not recorded, so a read first would fail on that instead.
#[tokio::test]
async fn shadow_refuses_an_out_that_cannot_be_made_before_it_applies_a_block() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, "").unwrap();
    let args = ShadowArgs {
        to: 103,
        out: file.join("shadow"),
        ..fixture(dir.path())
    };
    let out = args.out.clone();
    let said = format!("{:#}", run(args).await.unwrap_err());
    assert!(
        said.contains(&format!("creating {}", out.display())),
        "{said}"
    );
    assert!(!dir.path().join("out.snap").exists());
}

fn rule_rows(dir: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("shadow/rules.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Broken for an account once the fixture's deposit has credited it.
fn funded(state: &State, owner: Owner) -> Verdict {
    match owner {
        Owner::Account(user) if !state.balance(TOKEN, user).is_zero() => {
            Verdict::Broken("funded".to_owned())
        }
        _ => Verdict::Holds,
    }
}

const fn row(
    id: &'static str,
    level: Level,
    cost: Cost,
    alarm: bool,
    check: fn(&State, Owner) -> Verdict,
) -> Rule {
    Rule {
        id,
        alert: id,
        level,
        kind: Kind::Protocol,
        cost,
        alarm,
        cites: "",
        check,
    }
}

const FUNDED: &[Rule] = &[
    row("alarm", Level::Account, Cost::Cheap, true, funded),
    row("noted", Level::Account, Cost::Cheap, false, funded),
];

const AT_END: &[Rule] = &[
    row("full", Level::Global, Cost::Full, true, |_, _| {
        Verdict::Broken("always".to_owned())
    }),
    row("unknown", Level::Global, Cost::Full, true, |_, _| {
        Verdict::Unknown
    }),
];

#[tokio::test]
async fn a_window_that_breaks_no_rule_reports_none_and_passes() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        to: 101,
        ..fixture(dir.path())
    };
    let report = run(args).await.unwrap();
    assert_eq!((report.rules_broken, report.rules_noted), (0, 0));
    assert!(!report.failed());
    assert!(rule_rows(dir.path()).is_empty());
    assert!(report.rules_unknown.is_empty());
}

#[tokio::test]
async fn a_rule_broken_at_a_transaction_is_one_row_at_that_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        to: 101,
        ..fixture(dir.path())
    };
    let report = run_with(args, FUNDED).await.unwrap();
    // Each pair is counted once though it stays broken to the end; the rule that is no alarm is counted apart.
    assert_eq!((report.rules_broken, report.rules_noted), (1, 1));
    assert!(report.failed());
    let at = |rule: &str| {
        json!({
            "block": 101, "tx_index": 0, "tx": B256::repeat_byte(201),
            "rule": rule, "owner": "Account(9)", "detail": "funded",
        })
    };
    assert_eq!(rule_rows(dir.path()), [at("alarm"), at("noted")]);
}

#[tokio::test]
async fn a_full_rule_broken_only_at_the_end_is_a_row_without_a_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let args = ShadowArgs {
        to: 101,
        ..fixture(dir.path())
    };
    let report = run_with(args, AT_END).await.unwrap();
    assert_eq!(report.rules_broken, 1);
    assert!(report.failed());
    assert_eq!(
        report.rules_unknown,
        BTreeMap::from([("unknown".to_owned(), 1)])
    );
    assert_eq!(
        rule_rows(dir.path()),
        [json!({
            "block": 101, "tx_index": null, "tx": null,
            "rule": "full", "owner": "Global", "detail": "always",
        })]
    );
}

/// `verdict` while the balance is the first deposit's alone, `Holds` before it and after the second.
fn after_one_deposit(state: &State, verdict: Verdict) -> Verdict {
    if state.balance(TOKEN, 9) == I256::try_from(5_000_000_000_000_000_000u64).unwrap() {
        verdict
    } else {
        Verdict::Holds
    }
}

const MID_RUN: &[Rule] = &[
    row("full", Level::Global, Cost::Full, true, |state, _| {
        after_one_deposit(state, Verdict::Broken("one deposit".to_owned()))
    }),
    row("unknown", Level::Global, Cost::Full, true, |state, _| {
        after_one_deposit(state, Verdict::Unknown)
    }),
];

/// The first pass over every rule is after the 600th block, 700. The second deposit, in the last block, makes both
/// rules hold again.
#[tokio::test]
async fn a_full_rule_broken_mid_run_and_whole_at_the_end_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let args = fixture(dir.path());
    let recordings = args.dir.clone().unwrap();
    for number in 102u64..=700 {
        std::fs::write(
            recordings.join(format!("{number}.json")),
            write_envelope(number, B256::ZERO, 1_000 + number, &json!([])),
        )
        .unwrap();
    }
    let deposit = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(5_000_000),
    }
    .encode_log_data();
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::repeat_byte(203),
        "from": Address::ZERO,
        "logs": [{ "logIndex": "0x0", "address": CM, "topics": deposit.topics(), "data": deposit.data }],
    }]);
    std::fs::write(
        recordings.join("701.json"),
        write_envelope(701, B256::ZERO, 1_701, &receipts),
    )
    .unwrap();

    let report = run_with(ShadowArgs { to: 701, ..args }, MID_RUN)
        .await
        .unwrap();
    assert_eq!((report.errors, report.rules_broken), (0, 1));
    assert!(report.failed());
    // The end of the run's alone.
    assert!(report.rules_unknown.is_empty());
    assert_eq!(
        rule_rows(dir.path()),
        [json!({
            "block": 700, "tx_index": null, "tx": null,
            "rule": "full", "owner": "Global", "detail": "one deposit",
        })]
    );
}
