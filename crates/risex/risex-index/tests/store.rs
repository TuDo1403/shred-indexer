//! The store: coverage, paging by a cursor, and candidates by hash prefix.

use alloy::primitives::{Address, B256};
use risex_index::{Index, IndexError, Pos, TABLES, Table};

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().expect("tempdir");
    let index = Index::open(dir.path()).expect("open");
    (dir, index)
}

#[test]
fn a_query_outside_coverage_is_not_covered() {
    let (_d, index) = open();
    // Nothing covered yet: the first block asked for is the first outside.
    let err = index
        .account_txs_in(1, 100, 150, None, false, 10)
        .expect_err("empty coverage");
    assert!(
        matches!(
            err,
            IndexError::NotCovered {
                table: Table::Acct,
                block: 100
            }
        ),
        "{err:?}"
    );

    let mut b = index.batch();
    b.acct(1, p(120, 0), 3);
    index.write(b, &[(Table::Acct, 100, 199)]).expect("write");
    assert_eq!(
        index
            .account_txs_in(1, 100, 199, None, false, 10)
            .expect("covered"),
        vec![(p(120, 0), 3)]
    );
    let err = index
        .account_txs_in(1, 150, 250, None, false, 10)
        .expect_err("past the end");
    assert!(
        matches!(
            err,
            IndexError::NotCovered {
                table: Table::Acct,
                block: 200
            }
        ),
        "{err:?}"
    );
    let err = index
        .inexact(1, 100, 150)
        .expect_err("inex has no coverage");
    assert!(
        matches!(
            err,
            IndexError::NotCovered {
                table: Table::Inex,
                block: 100
            }
        ),
        "{err:?}"
    );
}

#[test]
fn coverage_merges_ranges_that_touch() {
    let (_d, index) = open();
    for (from, to) in [(0, 9), (20, 29), (10, 19)] {
        index
            .write(index.batch(), &[(Table::Acct, from, to)])
            .expect("write");
    }
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(0, 29)]
    );
    index
        .write(index.batch(), &[(Table::Acct, 40, 49)])
        .expect("write");
    assert_eq!(
        index.coverage(Table::Acct).expect("coverage"),
        vec![(0, 29), (40, 49)]
    );
}

#[test]
fn account_txs_pages_with_a_cursor_both_ways() {
    let (_d, index) = open();
    let all = [
        p(5, 0),
        p(5, 3),
        p(7, 1),
        p(9, 0),
        p(9, 2),
        p(300, 1),
        p(70_000, 0),
    ];
    let mut b = index.batch();
    for (i, pos) in all.iter().enumerate() {
        b.acct(1, *pos, i as u8 + 1);
    }
    b.acct(2, p(6, 0), 1); // a neighbour that must never appear
    b.acct(0, p(6, 0), 1);
    index.write(b, &[(Table::Acct, 0, 100_000)]).expect("write");

    let everything = |newest_first| index.account_txs(1, None, newest_first, 100).expect("all");
    let up: Vec<Pos> = everything(false).iter().map(|x| x.0).collect();
    assert_eq!(up, all);
    let down: Vec<Pos> = everything(true).iter().map(|x| x.0).collect();
    assert_eq!(down, all.iter().rev().copied().collect::<Vec<_>>());
    assert_eq!(everything(false)[2].1, 3, "the count of logs rides along");

    for newest_first in [true, false] {
        let mut pages = Vec::new();
        let mut cursor = None;
        loop {
            let page = index.account_txs(1, cursor, newest_first, 3).expect("page");
            let Some(last) = page.last() else { break };
            cursor = Some(last.0);
            pages.extend(page);
        }
        assert_eq!(
            pages,
            everything(newest_first),
            "three pages equal one big page, newest_first={newest_first}"
        );
    }
}

#[test]
fn two_hashes_with_one_prefix_are_both_candidates() {
    let (_d, index) = open();
    let mut a = [7u8; 32];
    let mut b = a;
    a[31] = 1;
    b[31] = 2; // same first 8 bytes, different hashes
    let (a, b) = (B256::from(a), B256::from(b));
    let other = B256::repeat_byte(9);
    let mut batch = index.batch();
    batch.txh(&a, p(10, 4));
    batch.txh(&b, p(12, 0));
    batch.txh(&other, p(11, 1));
    index.write(batch, &[(Table::Txh, 0, 20)]).expect("write");
    assert_eq!(index.tx_candidates(a).expect("a"), vec![p(10, 4), p(12, 0)]);
    assert_eq!(index.tx_candidates(b).expect("b"), vec![p(10, 4), p(12, 0)]);
    assert_eq!(index.tx_candidates(other).expect("other"), vec![p(11, 1)]);
    assert!(
        index
            .tx_candidates(B256::repeat_byte(1))
            .expect("absent")
            .is_empty()
    );
}

#[test]
fn an_address_resolves_to_its_user() {
    let (_d, index) = open();
    let a = Address::repeat_byte(5);
    assert_eq!(index.user_of(a).expect("absent"), None);
    let mut b = index.batch();
    b.addr(a, 77);
    index.write(b, &[]).expect("write");
    assert_eq!(index.user_of(a).expect("present"), Some(77));
}

#[test]
fn a_reader_in_another_handle_sees_a_later_batch_after_refresh() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open(dir.path()).expect("open");
    let mut reader = Index::open_read_only(dir.path()).expect("open read only");
    assert!(reader.coverage(Table::Acct).expect("coverage").is_empty());
    let mut b = writer.batch();
    b.acct(1, p(1, 0), 1);
    writer.write(b, &[(Table::Acct, 0, 9)]).expect("write");
    reader.refresh().expect("refresh");
    assert_eq!(
        reader.coverage(Table::Acct).expect("coverage"),
        vec![(0, 9)]
    );
    assert_eq!(
        reader.account_txs(1, None, true, 10).expect("txs"),
        vec![(p(1, 0), 1)]
    );
}

#[test]
fn a_reader_that_must_open_the_store_again_hands_the_new_one_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open(dir.path()).expect("open");
    let mut reader = Index::open_read_only(dir.path()).expect("open read only");
    let coverage = |index: &Index| index.coverage(Table::Acct).expect("coverage");
    let txs = |index: &Index, user| index.account_txs(user, None, true, 10).expect("txs");
    let write = |user, pos, to| {
        let mut b = writer.batch();
        b.acct(user, pos, 1);
        writer.write(b, &[(Table::Acct, 0, to)]).expect("write");
    };
    write(1, p(1, 0), 9);
    // The writer's files are as they were: there is nothing to replace, and `reopened` changes nothing here.
    assert!(reader.reopened().expect("reopened").is_none());
    assert!(coverage(&reader).is_empty());
    reader.catch_up().expect("catch up");
    assert_eq!(coverage(&reader), [(0, 9)]);
    // The second batch writes a key that no earlier one did, so a reader that has it was caught up past the first.
    write(2, p(11, 0), 19);
    writer.flush().expect("flush");
    // The flush made table files: the new reader has both writes, and the one it is handed back from is as it was.
    let next = reader.reopened().expect("reopened").expect("a new reader");
    assert_eq!(coverage(&next), [(0, 19)]);
    assert_eq!(txs(&next, 2), [(p(11, 0), 1)]);
    assert_eq!(coverage(&reader), [(0, 9)]);
    assert!(
        txs(&reader, 2).is_empty(),
        "the old reader was caught up in place"
    );
}

/// What `catch_up` does is for files that stand: when the writer has flushed since the reader looked (`reopened` said
/// `None`, and a flush landed before the exclusion `catch_up` needs was granted), what it replays would hide what the
/// flush made, so it leaves the reader as it is for the next `refresh` to open again.
#[test]
fn a_reader_is_not_caught_up_in_place_once_the_writers_files_moved() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open(dir.path()).expect("open");
    let mut reader = Index::open_read_only(dir.path()).expect("open read only");
    writer
        .write(writer.batch(), &[(Table::Acct, 0, 9)])
        .expect("write");
    writer.flush().expect("flush");
    reader.catch_up().expect("catch up");
    assert!(reader.coverage(Table::Acct).expect("coverage").is_empty());
    reader.refresh().expect("refresh");
    assert_eq!(reader.coverage(Table::Acct).expect("coverage"), [(0, 9)]);
}

#[test]
fn a_reader_does_not_trust_coverage_written_by_another_builder_version() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open_versioned(dir.path(), risex_index::BUILDER_VERSION + 1).expect("open");
    writer
        .write(writer.batch(), &[(Table::Acct, 0, 9)])
        .expect("write");
    let reader = Index::open_read_only(dir.path()).expect("open read only");
    assert!(reader.coverage(Table::Acct).expect("coverage").is_empty());
    assert!(matches!(
        reader.account_txs_in(1, 0, 9, None, false, 1),
        Err(IndexError::NotCovered {
            table: Table::Acct,
            block: 0
        })
    ));
}

#[test]
fn a_reader_follows_a_store_that_was_deleted_and_built_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("index");
    let writer = Index::open(&path).expect("open");
    writer
        .write(writer.batch(), &[(Table::Acct, 0, 9)])
        .expect("write");
    let mut reader = Index::open_read_only(&path).expect("open read only");
    assert_eq!(
        reader.coverage(Table::Acct).expect("coverage"),
        vec![(0, 9)]
    );
    drop(writer);

    std::fs::remove_dir_all(&path).expect("delete");
    let again = Index::open(&path).expect("open again");
    again
        .write(again.batch(), &[(Table::Acct, 20, 29)])
        .expect("write");
    reader.refresh().expect("refresh");
    assert_eq!(
        reader.coverage(Table::Acct).expect("coverage"),
        vec![(20, 29)]
    );
}

/// One process writes a store: a second writer on the directory is refused by the store's own lock, so the
/// index builder needs no lock file of its own.
#[test]
fn a_second_writer_on_one_store_is_refused() {
    let (dir, _first) = open();
    assert!(Index::open(dir.path()).is_err());
}

/// A store that a builder of version 3 or older wrote holds a `kind` family, which `RocksDB` opens only
/// along with the others: the writer opens it and drops it, a reader opens it beside the writer's.
#[test]
fn a_store_that_holds_the_old_kind_family_opens_and_loses_it() {
    use rocksdb::{DB, Options};

    let dir = tempfile::tempdir().expect("tempdir");
    let (mut options, mut names) = (Options::default(), risex_index::TABLES.to_vec());
    options.create_if_missing(true);
    options.create_missing_column_families(true);
    names.push("kind");
    drop(DB::open_cf(&options, dir.path(), &names).expect("an old store"));
    {
        let reader = Index::open_read_only(dir.path()).expect("a reader beside an old writer");
        assert!(reader.coverage(Table::Acct).expect("coverage").is_empty());
    }
    let writer = Index::open(dir.path()).expect("the writer");
    writer
        .write(writer.batch(), &[(Table::Acct, 0, 9)])
        .expect("write");
    drop(writer);
    let families = DB::list_cf(&Options::default(), dir.path()).expect("families");
    assert!(!families.iter().any(|name| name == "kind"), "{families:?}");
    Index::open_read_only(dir.path()).expect("a reader after the drop");
}

/// What the builder of version 3 kept under the coverage key of `kind` goes with the tables it dropped with:
/// nothing reads it, and it would stay in the `cov` family for ever.
#[test]
fn dropping_the_tables_of_an_old_version_drops_the_old_kind_coverage_too() {
    use rocksdb::{DB, Options};

    let dir = tempfile::tempdir().expect("tempdir");
    let (mut options, mut names) = (Options::default(), risex_index::TABLES.to_vec());
    options.create_if_missing(true);
    options.create_missing_column_families(true);
    names.push("kind");
    {
        let db = DB::open_cf(&options, dir.path(), &names).expect("an old store");
        let mut coverage = 3u32.to_be_bytes().to_vec();
        coverage.extend(0u64.to_be_bytes());
        coverage.extend(9u64.to_be_bytes());
        let cov = db.cf_handle("cov").expect("cov");
        // `acct` is 0, `kind` was 2.
        for table in [0u8, 2] {
            db.put_cf(cov, [table], &coverage).expect("coverage");
        }
    }
    let writer = Index::open(dir.path()).expect("the writer");
    assert!(writer.drop_stale().expect("drop"));
    let mut keys = Vec::new();
    writer
        .visit("cov", |k, _| keys.push(k.to_vec()))
        .expect("visit");
    assert!(keys.is_empty(), "{keys:?}");
}

/// The reader directories (`secondary-*`) inside a store's directory.
fn readers(dir: &std::path::Path) -> usize {
    std::fs::read_dir(dir)
        .expect("dir")
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("secondary-"))
        })
        .count()
}

#[test]
fn a_reader_that_fails_to_open_leaves_no_directory_of_its_own() {
    // A store caught in its creation (`IDENTITY` written, nothing else), then one with a damaged manifest: the open
    // fails after the reader's directory is named, and the service that retries it must not collect one per try.
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("IDENTITY"), b"a store").expect("identity");
    for _ in 0..3 {
        Index::open_read_only(dir.path()).expect_err("no store yet");
    }
    assert_eq!(readers(dir.path()), 0);

    let dir = tempfile::tempdir().expect("tempdir");
    drop(Index::open(dir.path()).expect("open"));
    std::fs::write(dir.path().join("CURRENT"), b"MANIFEST-999999\n").expect("current");
    for _ in 0..3 {
        Index::open_read_only(dir.path()).expect_err("damaged");
    }
    assert_eq!(readers(dir.path()), 0);
}

#[test]
fn a_reader_whose_reopen_fails_keeps_only_the_directory_it_has() {
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open(dir.path()).expect("open");
    let mut reader = Index::open_read_only(dir.path()).expect("reader");
    assert_eq!(readers(dir.path()), 1);
    // A new table file makes the reader open the store again, and the manifest it would read is gone.
    std::fs::write(dir.path().join("000999.sst"), b"").expect("sst");
    std::fs::write(dir.path().join("CURRENT"), b"MANIFEST-999999\n").expect("current");
    for _ in 0..3 {
        reader.refresh().expect_err("damaged");
    }
    assert_eq!(readers(dir.path()), 1);
    drop(writer);
}

/// A reader's own `LOG` records every catch-up at the information level, the API refresher catches up every 2 s, and
/// nothing rolls that file: the reader is told to log warnings only. `RocksDB` flushes its log at most every 5 s, so
/// the catch-up is made after that, and a control proves the log was flushed: a reader of the same store at `RocksDB`'s
/// own level, caught up at the same moment, must show its line. Without the control an unflushed log would pass.
#[test]
fn a_reader_does_not_log_each_catch_up() {
    let log_in = |dir: &std::path::Path| std::fs::read_to_string(dir.join("LOG")).expect("LOG");
    // The reader's own directory is looked for and must be there: a test that fell back to another `LOG` would
    // check nothing.
    let reader_log = |dir: &std::path::Path| {
        let own = std::fs::read_dir(dir)
            .expect("dir")
            .filter_map(Result::ok)
            .find(|e| e.file_name().to_string_lossy().starts_with("secondary-"))
            .expect("the reader's directory");
        log_in(&own.path())
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let writer = Index::open(dir.path()).expect("open");
    let mut reader = Index::open_read_only(dir.path()).expect("reader");
    let control_dir = tempfile::tempdir().expect("tempdir");
    let mut options = rocksdb::Options::default();
    options.set_max_open_files(-1);
    let control =
        rocksdb::DB::open_cf_as_secondary(&options, dir.path(), control_dir.path(), TABLES)
            .expect("control");
    std::thread::sleep(std::time::Duration::from_millis(5_200));
    reader.refresh().expect("catch up");
    control
        .try_catch_up_with_primary()
        .expect("control catch up");
    let line = "Last sequence is";
    assert!(
        log_in(control_dir.path()).contains(line),
        "the control's log was not flushed or does not say it: the test proves nothing"
    );
    let held = reader_log(dir.path());
    assert!(!held.contains(line), "{held}");
    drop((writer, control));
}

/// A directory is a store a reader can open once its writer has created one, and not before.
#[test]
fn a_directory_is_an_index_once_a_writer_has_created_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert!(!Index::exists(dir.path()).expect("nothing found is no error"));
    Index::open_read_only(dir.path()).expect_err("no store yet");
    let _writer = Index::open(dir.path()).expect("open");
    assert!(Index::exists(dir.path()).expect("looked at"));
    Index::open_read_only(dir.path()).expect("a reader opens it");
}

/// A directory that cannot be looked at is the disk's error, not "no store yet": a caller that waits for a store
/// would wait for ever without a word.
#[test]
fn a_directory_that_cannot_be_looked_at_is_an_error_and_not_no_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    // A link to itself: looking at `IDENTITY` fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink("IDENTITY", dir.path().join("IDENTITY")).expect("link");
    let error = Index::exists(dir.path()).expect_err("an error of looking");
    assert_ne!(error.kind(), std::io::ErrorKind::NotFound);
}

/// The tables that have a coverage are named as their column families, which `TABLES` lists: the names the
/// service's status and `index stat` print, and are on disk.
#[test]
fn the_tables_with_a_coverage_have_the_names_they_always_had() {
    let names: Vec<_> = Table::ALL.iter().map(|table| table.name()).collect();
    assert_eq!(names, ["acct", "txh", "inex"]);
    assert!(names.iter().all(|name| TABLES.contains(name)));
}

/// What the writer opened the store with, as `RocksDB` records it in the newest `OPTIONS` file of the directory.
fn options_file(dir: &std::path::Path) -> String {
    let newest = std::fs::read_dir(dir)
        .expect("dir")
        .filter_map(|e| Some(e.ok()?.file_name().to_string_lossy().into_owned()))
        .filter(|name| name.starts_with("OPTIONS-"))
        .max()
        .expect("an options file");
    std::fs::read_to_string(dir.join(newest)).expect("options")
}

/// Every batch writes `cov`, which never fills a write buffer, so with `RocksDB`'s own cap (about 5.6 GB for these
/// families) a pass keeps every write-ahead log file since it began, and a reader's open replays them all.
#[test]
fn the_writer_caps_its_write_ahead_log() {
    let (dir, _index) = open();
    assert!(options_file(dir.path()).contains("max_total_wal_size=67108864"));
}

/// The writer's `LOG` dumps statistics every 10 minutes at the information level and nothing rolls it.
#[test]
fn the_writer_rolls_its_info_log() {
    let (dir, _index) = open();
    let options = options_file(dir.path());
    assert!(options.contains("max_log_file_size=4194304"), "{options}");
    assert!(options.contains("keep_log_file_num=2"), "{options}");
}
