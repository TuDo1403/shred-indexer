//! The builder, on small logs made by hand.

use std::{path::Path, sync::atomic::AtomicBool, time::Duration};

use alloy::{
    primitives::{Address, B256, Bytes, U256, aliases::U56},
    sol_types::SolEvent,
};
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, OpenSegment, write_segment};
use risex_abi::RisexEvents as E;
use risex_index::{
    BUILDER_VERSION, INDEX_DIR, Index, Pos, TABLES, Table,
    build::{BuildReport, build, build_index},
};

#[test]
fn the_index_directory_name_is_fixed() {
    assert_eq!(INDEX_DIR, "index");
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

const fn addr(n: u8) -> Address {
    Address::repeat_byte(n)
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

fn unknown_log(log_index: u32) -> LoggedLog {
    LoggedLog {
        log_index,
        address: tracked(),
        topics: vec![B256::repeat_byte(0x77)],
        data: Bytes::new(),
    }
}

const fn tx(tx_index: u32, hash_byte: u8, logs: Vec<LoggedLog>) -> LoggedTx {
    LoggedTx {
        tx_index,
        tx_hash: B256::repeat_byte(hash_byte),
        from: addr(1),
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

fn registered(a: Address, user: u32) -> LoggedLog {
    log_of(
        &E::AccountRegistered {
            account: a,
            userId: user,
        },
        0,
    )
}

fn withdrawn(a: Address, log_index: u32) -> LoggedLog {
    log_of(
        &E::Withdrawn {
            account: a,
            ..Default::default()
        },
        log_index,
    )
}

/// An order placed for `account` whose id is owned by `owner`: it names the same account twice, once by
/// address and once inside the order id.
fn order_with_builder(account: Address, owner: u32, log_index: u32) -> LoggedLog {
    let id = (u64::from(owner) << 2) | 1;
    log_of(
        &E::OrderWithBuilder {
            account,
            orderId: U56::from(id),
            ..Default::default()
        },
        log_index,
    )
}

fn seal(dir: &Path, blocks: &[LoggedBlock]) {
    write_segment(dir, &meta(), blocks, 3).expect("segment");
}

fn run(dir: &Path) -> BuildReport {
    build(dir, true, Duration::ZERO, &AtomicBool::new(false)).expect("build")
}

fn open(dir: &Path) -> Index {
    Index::open_read_only(&dir.join("index")).expect("reader")
}

/// Blocks 10 to 12: the registration of `addr(5)` as user 5 comes first.
fn older() -> Vec<LoggedBlock> {
    vec![
        block(10, vec![tx(0, 1, vec![registered(addr(5), 5)])]),
        block(11, vec![tx(0, 2, vec![withdrawn(addr(5), 0)])]),
        block(12, vec![tx(0, 3, vec![unknown_log(0)])]),
    ]
}

/// Blocks 13 to 15: `addr(5)` is used by address, and by address and order id in one log.
fn newer() -> Vec<LoggedBlock> {
    vec![
        block(
            13,
            vec![tx(
                0,
                4,
                vec![
                    withdrawn(addr(5), 0),
                    withdrawn(addr(5), 1),
                    order_with_builder(addr(5), 5, 2),
                ],
            )],
        ),
        block(
            14,
            vec![
                tx(0, 5, vec![withdrawn(addr(6), 0)]),
                tx(1, 6, vec![withdrawn(addr(5), 0)]),
            ],
        ),
        block(15, vec![]),
    ]
}

/// A table's name, a key and a value.
type Entry = (&'static str, Box<[u8]>, Box<[u8]>);

/// Every entry of every table, in key order, for comparing two stores.
fn dump(dir: &Path) -> Vec<Entry> {
    let index = open(dir);
    let mut out = Vec::new();
    for name in TABLES {
        index
            .visit(name, |k, v| out.push((name, k.into(), v.into())))
            .expect("visit");
    }
    out
}

#[test]
fn one_entry_per_account_per_transaction() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    seal(dir.path(), &newer());
    let report = run(dir.path());
    assert_eq!((report.blocks, report.txs, report.logs), (6, 6, 8));
    let index = open(dir.path());
    let p = |block, tx| Pos { block, tx };
    // User 5: its registration (the event names the address and the user id: one log, counted once), block 11 (1 log), block 13 (three logs; the order log names it twice and counts once), block 14 tx 1.
    assert_eq!(
        index.account_txs(5, None, false, 10).expect("user 5"),
        vec![(p(10, 0), 1), (p(11, 0), 1), (p(13, 0), 3), (p(14, 1), 1)]
    );
    // The account that never registered has no user id: its entry waits under its address.
    assert_eq!(report.unattributed, 1);
    // One entry for each transaction, one under each account named.
    assert_eq!(report.txh, 6);
    assert_eq!(
        index.tx_candidates(B256::repeat_byte(5)).expect("hash"),
        vec![p(14, 0)]
    );
}

#[test]
fn an_undecodable_log_names_nobody() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    let report = run(dir.path());
    assert_eq!(report.undecodable, 1);
    let acct_entries = dump(dir.path()).iter().filter(|e| e.0 == "acct").count();
    assert_eq!(
        acct_entries, 2,
        "the registration and the withdrawal: the unknown log names nobody"
    );
}

#[test]
fn newest_first_equals_oldest_first() {
    let all = tempfile::tempdir().expect("tempdir");
    seal(all.path(), &older());
    seal(all.path(), &newer());
    run(all.path());

    // The newer segment first, as a backfill writes it, then the one that holds the registration.
    let late = tempfile::tempdir().expect("tempdir");
    seal(late.path(), &newer());
    let first = run(late.path());
    assert!(
        first.unattributed > 0,
        "before the registration, the address is pending"
    );
    seal(late.path(), &older());
    run(late.path());

    assert_eq!(dump(all.path()), dump(late.path()));
}

#[test]
fn overlapping_segments_index_each_block_once() {
    let one = tempfile::tempdir().expect("tempdir");
    let mut whole = older();
    whole.extend(newer());
    seal(one.path(), &whole);
    run(one.path());

    let two = tempfile::tempdir().expect("tempdir");
    seal(two.path(), &whole[..4]); // blocks 10 to 13
    seal(two.path(), &whole[2..]); // blocks 12 to 15
    let report = run(two.path());
    assert_eq!(
        report.blocks, 6,
        "blocks 12 and 13 are in both files and are indexed once"
    );
    assert_eq!(dump(one.path()), dump(two.path()));
}

#[test]
fn a_failed_segment_leaves_the_rest_exactly_covered_and_a_rerun_completes() {
    let clean = tempfile::tempdir().expect("tempdir");
    seal(clean.path(), &older());
    seal(clean.path(), &newer());
    run(clean.path());

    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    let second = write_segment(dir.path(), &meta(), &newer(), 3).expect("segment");
    let good = std::fs::read(&second).expect("read");
    std::fs::write(&second, &good[..good.len() / 2]).expect("truncate");
    assert!(build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).is_err());
    let index = open(dir.path());
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(10, 12)]
    );
    assert!(matches!(
        index.account_txs_in(5, 10, 15, None, false, 10),
        Err(risex_index::IndexError::NotCovered { block: 13, .. })
    ));
    drop(index);

    std::fs::write(&second, good).expect("restore");
    run(dir.path());
    assert_eq!(dump(clean.path()), dump(dir.path()));
}

#[test]
fn a_new_builder_version_rebuilds_and_is_not_covered_meanwhile() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    run(dir.path());
    let stop = AtomicBool::new(false);

    let mut reader = open(dir.path());
    assert_eq!(
        reader.coverage(Table::Txh).expect("coverage"),
        vec![(10, 12)]
    );

    // A newer builder opens the store: the tables of the old one are dropped before anything else.
    let newer_builder =
        Index::open_versioned(&dir.path().join("index"), BUILDER_VERSION + 1).expect("open");
    assert!(newer_builder.drop_stale().expect("drop"));
    reader.refresh().expect("refresh");
    assert!(reader.coverage(Table::Txh).expect("coverage").is_empty());
    assert!(matches!(
        reader.account_txs_in(5, 10, 12, None, false, 10),
        Err(risex_index::IndexError::NotCovered { .. })
    ));
    assert!(
        reader
            .account_txs(5, None, false, 10)
            .expect("txs")
            .is_empty(),
        "no stale entries survive"
    );

    build_index(&newer_builder, dir.path(), true, Duration::ZERO, &stop).expect("rebuild");
    reader.refresh().expect("refresh");
    // The rebuilt tables are the newer version's: a reader of the old version does not trust them, and the
    // newer one does.
    assert_eq!(
        reader.stored_version(Table::Txh).expect("version"),
        Some(BUILDER_VERSION + 1)
    );
    assert!(reader.coverage(Table::Txh).expect("coverage").is_empty());
    assert_eq!(
        newer_builder.coverage(Table::Txh).expect("coverage"),
        vec![(10, 12)]
    );
}

#[test]
fn a_second_run_does_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    run(dir.path());
    let before = dump(dir.path());
    let again = run(dir.path());
    assert_eq!((again.blocks, again.txs, again.remaining_blocks), (0, 0, 0));
    assert_eq!(before, dump(dir.path()));
}

#[test]
fn the_open_segment_is_not_indexed() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    let mut open_segment = OpenSegment::open(dir.path(), &meta()).expect("open segment");
    open_segment
        .append(&block(13, vec![tx(0, 9, vec![withdrawn(addr(5), 0)])]))
        .expect("append");
    let report = run(dir.path());
    assert_eq!(report.blocks, 3);
    assert_eq!(
        open(dir.path()).coverage(Table::Acct).expect("coverage"),
        vec![(10, 12)]
    );
}

#[test]
fn a_finished_build_leaves_every_table_in_files() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    seal(dir.path(), &newer());
    run(dir.path());
    // A reader sees files and not the writer's memtables only after they were flushed: nothing is left to
    // replay from the write-ahead log when the builder stops.
    let index = open(dir.path());
    for table in ["acct", "txh", "pend", "cov"] {
        assert!(
            index.disk_bytes(table).expect("bytes") > 0,
            "{table} is not in a file"
        );
    }
}

/// A log may name any number of accounts: 256 counterparties that are registered, and one address that is
/// not, must wait under that address and move to its user when the registration comes, not stop the build.
#[test]
fn a_log_naming_many_accounts_beside_an_unknown_one_is_indexed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let counterparties: Vec<Address> = (0..256u32)
        .map(|n| Address::from_word(B256::from(U256::from(1_000 + n))))
        .collect();
    let registrations = counterparties
        .iter()
        .zip(1u32..)
        .map(|(&a, user)| registered(a, user))
        .collect();
    let adl = log_of(
        &E::ADL {
            account: addr(9),
            counterparties,
            ..Default::default()
        },
        0,
    );
    seal(
        dir.path(),
        &[
            block(10, vec![tx(0, 1, registrations)]),
            block(11, vec![tx(0, 2, vec![adl])]),
        ],
    );
    run(dir.path());
    let index = open(dir.path());
    assert_eq!(index.pending(addr(9)).expect("pending").len(), 1);
    assert_eq!(index.account_txs(7, None, false, 10).expect("txs").len(), 2);
    // The account registers later: the entry moves to its timeline, counted once.
    seal(
        dir.path(),
        &[block(12, vec![tx(0, 3, vec![registered(addr(9), 900)])])],
    );
    run(dir.path());
    let mut index = index;
    index.refresh().expect("refresh");
    assert!(index.pending(addr(9)).expect("pending").is_empty());
    assert_eq!(
        index.account_txs(900, None, false, 10).expect("txs"),
        vec![(Pos { block: 11, tx: 0 }, 1), (Pos { block: 12, tx: 0 }, 1)]
    );
}
