//! `risex-audit index`: stat, an account, a transaction, and the comparison with a scan.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{path::Path, sync::atomic::AtomicBool};

use alloy::{
    primitives::{Address, B256, Bytes, aliases::U56},
    sol_types::SolEvent,
};
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, write_segment};
use risex_abi::RisexEvents as E;
use risex_audit::index::{AccountArgs, CheckArgs, StatArgs, TxArgs, account, check, stat, tx};
use risex_index::{
    INDEX_DIR, Index, IndexError, Pos,
    build::{BuildReport, index_pass},
};

/// One pass of the builder over the log in `dir`, in the store `dir/index`, which it opens and closes again.
fn build(dir: &Path, stop: &AtomicBool) -> Result<BuildReport, IndexError> {
    let index = Index::open(&dir.join(INDEX_DIR))?;
    index_pass(&index, dir, stop, &mut None, &mut |_| {})
}

const fn tracked() -> Address {
    Address::repeat_byte(0xee)
}

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "test".into(),
        tracked: vec![tracked()],
    }
}

fn log_of<T: SolEvent>(event: &T, log_index: u32) -> LoggedLog {
    let data = event.encode_log_data();
    LoggedLog {
        log_index,
        address: tracked(),
        topics: data.topics().to_vec(),
        data: data.data.clone(),
    }
}

const fn tx_of(tx_index: u32, hash_byte: u8, logs: Vec<LoggedLog>) -> LoggedTx {
    LoggedTx {
        tx_index,
        tx_hash: B256::repeat_byte(hash_byte),
        from: Address::repeat_byte(1),
        logs,
    }
}

const fn block(number: u64, txs: Vec<LoggedTx>) -> LoggedBlock {
    LoggedBlock {
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs,
    }
}

fn withdrawn(a: u8, log_index: u32) -> LoggedLog {
    log_of(
        &E::Withdrawn {
            account: Address::repeat_byte(a),
            ..Default::default()
        },
        log_index,
    )
}

/// Blocks 10 to 15. The registration of `0x05` as user 5 is in the first; `0x06` never registers; one log has an
/// unknown topic; one names the same account by address and inside an order id.
fn blocks() -> Vec<LoggedBlock> {
    let registered = log_of(
        &E::AccountRegistered {
            account: Address::repeat_byte(5),
            userId: 5,
        },
        0,
    );
    let ordered = log_of(
        &E::OrderWithBuilder {
            account: Address::repeat_byte(5),
            orderId: U56::from((5u64 << 2) | 1),
            ..Default::default()
        },
        2,
    );
    let unknown = LoggedLog {
        log_index: 0,
        address: tracked(),
        topics: vec![B256::repeat_byte(0x77)],
        data: Bytes::new(),
    };
    vec![
        block(10, vec![tx_of(0, 1, vec![registered])]),
        block(11, vec![tx_of(0, 2, vec![withdrawn(5, 0)])]),
        block(12, vec![tx_of(0, 3, vec![unknown])]),
        block(
            13,
            vec![tx_of(0, 4, vec![withdrawn(5, 0), withdrawn(5, 1), ordered])],
        ),
        block(
            14,
            vec![
                tx_of(0, 5, vec![withdrawn(6, 0)]),
                tx_of(1, 6, vec![withdrawn(5, 0)]),
            ],
        ),
        block(15, vec![]),
    ]
}

fn built(dir: &Path) {
    write_segment(dir, &meta(), &blocks(), 3).unwrap();
    build(dir, &AtomicBool::new(false)).unwrap();
}

#[test]
fn stat_reports_coverage_and_entries_per_table() {
    let dir = tempfile::tempdir().unwrap();
    built(dir.path());
    let report = stat(&StatArgs {
        log: dir.path().into(),
    })
    .unwrap();
    assert_eq!(report.covered_blocks, 6);
    let table = |name: &str| {
        report
            .tables
            .iter()
            .find(|t| t.table == name)
            .unwrap()
            .entries
    };
    assert_eq!(
        (table("txh"), table("acct"), table("addr"), table("pend")),
        (6, 4, 1, 1)
    );
    assert!(
        report
            .coverage
            .iter()
            .any(|c| c.table == "acct" && c.ranges == [(10, 15)])
    );
}

#[test]
fn an_account_lists_its_transactions_newest_first_and_reads_them_from_the_log() {
    let dir = tempfile::tempdir().unwrap();
    built(dir.path());
    let report = account(&AccountArgs {
        log: dir.path().into(),
        address: Some(Address::repeat_byte(5)),
        user: None,
        limit: 2,
        with_txs: true,
    })
    .unwrap();
    assert_eq!(report.user, Some(5));
    let at: Vec<(u32, u16, u8)> = report.txs.iter().map(|t| (t.block, t.tx, t.logs)).collect();
    assert_eq!(at, [(14, 1, 1), (13, 0, 3)]);
    assert_eq!(report.txs[1].hash, Some(B256::repeat_byte(4)));

    // An address that never registered has no user; its entries wait.
    let report = account(&AccountArgs {
        log: dir.path().into(),
        address: Some(Address::repeat_byte(6)),
        user: None,
        limit: 10,
        with_txs: false,
    })
    .unwrap();
    assert_eq!((report.user, report.pending), (None, 1));
}

#[test]
fn a_transaction_is_found_by_its_full_hash_and_an_absent_one_is_not() {
    let dir = tempfile::tempdir().unwrap();
    built(dir.path());
    let found = tx(&TxArgs {
        log: dir.path().into(),
        hash: B256::repeat_byte(6),
    })
    .unwrap();
    let at = found.found.unwrap();
    assert_eq!((at.block, at.tx, at.logs), (14, 1, 1));
    let none = tx(&TxArgs {
        log: dir.path().into(),
        hash: B256::repeat_byte(0x42),
    })
    .unwrap();
    assert!(none.found.is_none());
    // A hash that shares its first 8 bytes with a stored one is a candidate and not a match.
    let mut near = B256::repeat_byte(6);
    near.0[31] = 0;
    let near = tx(&TxArgs {
        log: dir.path().into(),
        hash: near,
    })
    .unwrap();
    assert_eq!((near.candidates, near.found.is_none()), (1, true));
}

#[test]
fn check_finds_no_difference_in_an_index_built_from_the_log_and_finds_a_changed_entry() {
    let dir = tempfile::tempdir().unwrap();
    built(dir.path());
    let args = CheckArgs {
        log: dir.path().into(),
        accounts: 10,
        hashes: 10,
        misses: 5,
        seed: 1,
    };
    let report = check(&args).unwrap();
    assert_eq!(report.difference_count, 0, "{:?}", report.differences);
    assert_eq!(
        (
            report.expected.acct,
            report.expected.txh,
            report.expected.pend
        ),
        (4, 6, 1)
    );
    assert!(report.accounts_checked >= 1 && report.hashes_checked == 6);

    // Change the logs counted for user 5 in block 13, as a bug in the builder would.
    let index = Index::open(&dir.path().join("index")).unwrap();
    let mut batch = index.batch();
    batch.acct(5, Pos { block: 13, tx: 0 }, 2);
    index.write(batch, &[]).unwrap();
    drop(index);
    let report = check(&args).unwrap();
    assert!(report.difference_count >= 1);
}

/// An anchor at block 9 whose registry holds `0x06` as user 6, an address that no event of the log registers.
fn anchor_with_user_six(dir: &Path) {
    use risex_state::state::{Contracts, State};
    let a = |n| Address::repeat_byte(n);
    let mut state = State::new(Contracts {
        perps_manager: a(0xa1),
        orders_manager: a(0xa2),
        collateral_manager: a(0xa3),
        collateral_limit_keeper: a(0xa9),
        fee_manager: a(0xa4),
        funding: a(0xa5),
        account_registry: a(0xa6),
        oracle: a(0xa7),
        stork: a(0xa8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    state.register(a(6), 6);
    let path = dir.join("start-9.snap");
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        9,
        B256::repeat_byte(9),
        1_009,
        &state,
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir, &path).unwrap();
}

/// The newest anchor is another reducer's: the builder sets it aside, as no failure, and the addresses of its registry
/// come from events alone. The check expects the same and finds no difference, where it used to end in the error of
/// reading that anchor. A damaged newest anchor is a failure still.
#[test]
fn check_sets_aside_a_newest_anchor_another_reducer_wrote_as_the_builder_does() {
    let dir = tempfile::tempdir().unwrap();
    write_segment(dir.path(), &meta(), &blocks(), 3).unwrap();
    let path = rise_history::anchor_path(dir.path(), 9);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let old = "0.0.1+contracts-v0.1.30+state-3";
    rise_store::write(&path, old, 4153, 9, B256::repeat_byte(9), 1_009, &0u64).unwrap();
    let built = build(dir.path(), &AtomicBool::new(false)).unwrap();
    assert!(built.anchor_failed.is_none(), "{:?}", built.anchor_failed);
    let args = CheckArgs {
        log: dir.path().into(),
        accounts: 10,
        hashes: 10,
        misses: 5,
        seed: 1,
    };
    let report = check(&args).unwrap();
    assert_eq!(report.difference_count, 0, "{:?}", report.differences);
    assert!(
        report.set_aside_anchor.is_some(),
        "the report says the anchor is set aside"
    );

    std::fs::write(&path, b"junk").unwrap();
    let error = check(&args).unwrap_err();
    assert!(format!("{error:#}").contains("9.snap"), "{error:#}");
}

/// An index that a build which could read the newest anchor seeded, audited once that anchor is another reducer's (an
/// archived log checked by a newer build): the registry the build seeded cannot be told from a real difference, since
/// the anchor is not decoded, so the report says the anchor is set aside and what that does to the differences.
#[test]
fn check_says_a_set_aside_newest_anchor_over_an_index_seeded_from_it() {
    let dir = tempfile::tempdir().unwrap();
    write_segment(dir.path(), &meta(), &blocks(), 3).unwrap();
    anchor_with_user_six(dir.path());
    let built = build(dir.path(), &AtomicBool::new(false)).unwrap();
    assert_eq!(built.seeded, 1);
    let path = rise_history::anchor_path(dir.path(), 9);
    std::fs::remove_file(&path).unwrap();
    let old = "0.0.1+contracts-v0.1.30+state-3";
    rise_store::write(&path, old, 4153, 9, B256::repeat_byte(9), 1_009, &0u64).unwrap();
    let args = CheckArgs {
        log: dir.path().into(),
        accounts: 10,
        hashes: 10,
        misses: 5,
        seed: 1,
    };
    let report = check(&args).unwrap();
    assert!(report.difference_count > 0, "the seeded addresses differ");
    // Read through the JSON, which the command prints: the field is only there when something is said.
    let said = serde_json::to_value(&report).unwrap();
    let said = said["set_aside_anchor"]
        .as_str()
        .expect("the report says the anchor is set aside");
    assert!(said.contains("block 9") && said.contains(old), "{said}");
    assert!(said.contains("in the index and not in the log"), "{said}");
}

#[test]
fn check_expects_the_addresses_of_the_newest_anchor() {
    let dir = tempfile::tempdir().unwrap();
    write_segment(dir.path(), &meta(), &blocks(), 3).unwrap();
    anchor_with_user_six(dir.path());
    build(dir.path(), &AtomicBool::new(false)).unwrap();
    let args = CheckArgs {
        log: dir.path().into(),
        accounts: 10,
        hashes: 10,
        misses: 5,
        seed: 1,
    };
    let report = check(&args).unwrap();
    assert_eq!(report.difference_count, 0, "{:?}", report.differences);
    // An anchor this build reads is not set aside, so the report has no line about it.
    assert!(
        report.set_aside_anchor.is_none(),
        "{:?}",
        report.set_aside_anchor
    );
    // `0x06` is user 6 now: its transaction is on the timeline and nothing waits under its address.
    assert_eq!(report.expected.pend, 0);
    assert_eq!(report.expected.addr, 2);

    // An address the log registers one way and the anchor another is a difference, not a choice.
    let conflict = tempfile::tempdir().unwrap();
    write_segment(conflict.path(), &meta(), &blocks(), 3).unwrap();
    {
        use risex_state::state::{Contracts, State};
        let a = |n| Address::repeat_byte(n);
        let mut state = State::new(Contracts {
            perps_manager: a(0xa1),
            orders_manager: a(0xa2),
            collateral_manager: a(0xa3),
            collateral_limit_keeper: a(0xa9),
            fee_manager: a(0xa4),
            funding: a(0xa5),
            account_registry: a(0xa6),
            oracle: a(0xa7),
            stork: a(0xa8),
            spot_manager: Address::repeat_byte(0x5a),
            token_manager: Address::repeat_byte(0x5b),
        });
        state.register(a(5), 55);
        let path = conflict.path().join("start-9.snap");
        rise_store::write(
            &path,
            &risex_state::reducer_version(),
            4153,
            9,
            B256::repeat_byte(9),
            1_009,
            &state,
        )
        .unwrap();
        rise_history::add_anchor::<risex_dapp::Risex>(conflict.path(), &path).unwrap();
    }
    // The builder refuses it; the audit reads the index of a build made before the anchor arrived.
    let plain = tempfile::tempdir().unwrap();
    built(plain.path());
    std::fs::create_dir_all(plain.path().join("anchors")).unwrap();
    std::fs::copy(
        conflict.path().join("anchors").join("9.snap"),
        plain.path().join("anchors").join("9.snap"),
    )
    .unwrap();
    let report = check(&CheckArgs {
        log: plain.path().into(),
        ..args
    })
    .unwrap();
    assert!(
        report
            .differences
            .iter()
            .any(|d| d.contains("user 5") && d.contains("user 55")),
        "{:?}",
        report.differences
    );
}
