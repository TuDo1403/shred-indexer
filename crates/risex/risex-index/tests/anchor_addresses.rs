//! Addresses learned from an anchor: the registry inside the newest anchor names accounts whose registration
//! lies before the first block of the log, and the builder uses it beside the registration events.

mod common;

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256};
use common::{addr, block, dump, log_of, open, registered, seal, tx};
use rise_history::add_anchor;
use rise_log::{LoggedBlock, LoggedLog};
use risex_abi::RisexEvents as E;
use risex_dapp::Risex;
use risex_index::{
    Index, IndexError, Pos, Table,
    build::{BuildReport, build, build_index},
};
use risex_state::state::{Contracts, State};

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn withdrawn(a: Address) -> LoggedLog {
    log_of(
        &E::Withdrawn {
            account: a,
            ..Default::default()
        },
        0,
    )
}

/// Blocks 20 and 21: `addr(5)` and `addr(6)` withdraw, and nothing registers either.
fn unregistered() -> Vec<LoggedBlock> {
    vec![
        block(20, vec![tx(0, 1, vec![withdrawn(addr(5))])]),
        block(
            21,
            vec![
                tx(0, 2, vec![withdrawn(addr(6))]),
                tx(1, 3, vec![withdrawn(addr(5)), withdrawn(addr(6))]),
            ],
        ),
    ]
}

/// Blocks 10 to 12: `addr(5)` registers as user 5 and then withdraws.
fn older() -> Vec<LoggedBlock> {
    vec![
        block(10, vec![tx(0, 11, vec![registered(addr(5), 5)])]),
        block(11, vec![tx(0, 12, vec![withdrawn(addr(5))])]),
        block(12, vec![]),
    ]
}

/// Blocks 13 and 14: both addresses withdraw.
fn newer() -> Vec<LoggedBlock> {
    vec![
        block(13, vec![tx(0, 13, vec![withdrawn(addr(5))])]),
        block(14, vec![tx(0, 14, vec![withdrawn(addr(6))])]),
    ]
}

/// An anchor at `at` whose registry holds `accounts`.
fn anchor(dir: &Path, at: u64, accounts: &[(Address, u32)]) {
    let path = dir.join(format!("start-{at}.snap"));
    snapshot(&path, at, accounts);
    add_anchor::<Risex>(dir, &path).expect("anchor");
}

/// A snapshot at `path` of block `at` whose registry holds `accounts`.
fn snapshot(path: &Path, at: u64, accounts: &[(Address, u32)]) {
    let mut state = State::new(Contracts {
        perps_manager: addr(0xa1),
        orders_manager: addr(0xa2),
        collateral_manager: addr(0xa3),
        collateral_limit_keeper: addr(0xa9),
        fee_manager: addr(0xa4),
        funding: addr(0xa5),
        account_registry: addr(0xa6),
        oracle: addr(0xa7),
        stork: addr(0xa8),
    });
    for &(a, user) in accounts {
        state.register(a, user);
    }
    rise_store::write(
        path,
        &risex_state::reducer_version(),
        4153,
        at,
        B256::repeat_byte(at as u8),
        1_000 + at,
        &state,
    )
    .expect("snapshot");
}

fn try_run(dir: &Path) -> Result<BuildReport, IndexError> {
    build(dir, true, Duration::ZERO, &AtomicBool::new(false))
}

fn run(dir: &Path) -> BuildReport {
    try_run(dir).expect("build")
}

#[test]
fn an_anchor_resolves_an_address_registered_before_the_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    anchor(dir.path(), 19, &[(addr(5), 5), (addr(6), 6)]);
    run(dir.path());
    let index = open(dir.path());
    assert_eq!(index.user_of(addr(5)).expect("addr"), Some(5));
    assert_eq!(index.user_of(addr(6)).expect("addr"), Some(6));
    assert!(index.pending(addr(5)).expect("pending").is_empty());
    assert!(index.pending(addr(6)).expect("pending").is_empty());
    assert_eq!(
        index.account_txs(5, None, false, 10).expect("user 5"),
        vec![(p(20, 0), 1), (p(21, 1), 1)]
    );
    assert_eq!(
        index.account_txs(6, None, false, 10).expect("user 6"),
        vec![(p(21, 0), 1), (p(21, 1), 1)]
    );
}

#[test]
fn an_anchor_that_arrives_later_moves_the_pending_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    let first = run(dir.path());
    assert_eq!(first.unattributed, 4, "no anchor: events only");
    assert_eq!(open(dir.path()).pending(addr(5)).expect("pending").len(), 2);

    anchor(dir.path(), 19, &[(addr(5), 5)]);
    run(dir.path());
    let index = open(dir.path());
    assert!(index.pending(addr(5)).expect("pending").is_empty());
    assert_eq!(
        index.account_txs(5, None, false, 10).expect("user 5"),
        vec![(p(20, 0), 1), (p(21, 1), 1)]
    );
    // The address the anchor does not know stays pending, and is no user's.
    assert_eq!(open(dir.path()).pending(addr(6)).expect("pending").len(), 2);
    assert_eq!(index.user_of(addr(6)).expect("addr"), None);
}

#[test]
fn a_registration_event_and_an_anchor_agree() {
    let events_only = tempfile::tempdir().expect("tempdir");
    seal(events_only.path(), &older());
    run(events_only.path());

    let with_anchor = tempfile::tempdir().expect("tempdir");
    seal(with_anchor.path(), &older());
    anchor(with_anchor.path(), 11, &[(addr(5), 5)]);
    run(with_anchor.path());
    assert_eq!(
        dump(events_only.path()),
        dump(with_anchor.path()),
        "the same registration from two places writes nothing twice"
    );
}

#[test]
fn a_registration_event_and_an_anchor_disagreeing_is_an_error_naming_both() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    anchor(dir.path(), 11, &[(addr(5), 6)]);
    let error = try_run(dir.path()).expect_err("event says 5, anchor says 6");
    let text = error.to_string();
    assert!(
        text.contains(&addr(5).to_string()) && text.contains("user 5") && text.contains("user 6"),
        "{text}"
    );

    // The other way round: the events are in the store and the anchor arrives later.
    let late = tempfile::tempdir().expect("tempdir");
    seal(late.path(), &older());
    run(late.path());
    anchor(late.path(), 11, &[(addr(5), 6)]);
    let error = try_run(late.path()).expect_err("anchor disagrees with the stored registration");
    let text = error.to_string();
    assert!(text.contains("user 5") && text.contains("user 6"), "{text}");
}

#[test]
fn seeding_is_the_same_whatever_order_segments_arrive_in() {
    let accounts = [(addr(5), 5), (addr(6), 6)];

    // The anchor first, then the newer segment, then the one that registers addr(5).
    let one = tempfile::tempdir().expect("tempdir");
    anchor(one.path(), 9, &accounts);
    seal(one.path(), &newer());
    run(one.path());
    seal(one.path(), &older());
    run(one.path());

    // Everything sealed and indexed, the anchor last.
    let two = tempfile::tempdir().expect("tempdir");
    seal(two.path(), &older());
    seal(two.path(), &newer());
    run(two.path());
    anchor(two.path(), 9, &accounts);
    run(two.path());

    // The oldest segment first, then the anchor, then the newer segment.
    let three = tempfile::tempdir().expect("tempdir");
    seal(three.path(), &older());
    run(three.path());
    anchor(three.path(), 9, &accounts);
    seal(three.path(), &newer());
    run(three.path());

    let reference = dump(one.path());
    assert_eq!(reference, dump(two.path()));
    assert_eq!(reference, dump(three.path()));
    let index = open(one.path());
    assert_eq!(index.user_of(addr(6)).expect("addr"), Some(6));
    assert!(index.pending(addr(6)).expect("pending").is_empty());
}

#[test]
fn no_anchor_means_events_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    let report = run(dir.path());
    assert_eq!(report.unattributed, 4);
    let index = open(dir.path());
    assert_eq!(index.user_of(addr(5)).expect("addr"), None);
    assert_eq!(index.pending(addr(5)).expect("pending").len(), 2);
    assert!(
        index
            .account_txs(5, None, false, 10)
            .expect("txs")
            .is_empty()
    );
    assert!(index.coverage(Table::Acct).expect("coverage").len() == 1);
}

/// Stops the builder when the test ends by a failed assertion too, or the scope would wait for it for ever.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_running_builder_sees_an_anchor_that_arrives_while_it_idles() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let builder = scope.spawn(|| build(dir.path(), false, Duration::from_millis(20), &stop));
        let _guard = StopOnDrop(&stop);
        // Wait for the first pass: the segment is indexed and the address is pending.
        let started = Instant::now();
        loop {
            let ready = Index::open_read_only(&dir.path().join("index"))
                .ok()
                .is_some_and(|i| !i.pending(addr(5)).unwrap_or_default().is_empty());
            if ready {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "first pass");
            std::thread::sleep(Duration::from_millis(20));
        }
        anchor(dir.path(), 19, &[(addr(5), 5)]);
        let started = Instant::now();
        loop {
            let done = Index::open_read_only(&dir.path().join("index"))
                .ok()
                .is_some_and(|i| i.user_of(addr(5)).ok().flatten() == Some(5));
            if done {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "anchor seen");
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(_guard);
        builder.join().expect("join").expect("build");
    });
    assert!(
        open(dir.path())
            .pending(addr(5))
            .expect("pending")
            .is_empty()
    );
}

/// An anchor is never rewritten, so a handle that has read the newest one does not read it again: the passes of
/// a service that keeps its handle open skip the snapshot.
#[test]
fn a_handle_that_builds_again_does_not_read_the_same_anchor_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    anchor(dir.path(), 19, &[(addr(5), 5)]);
    let index = Index::open(&dir.path().join("index")).expect("open");
    let stop = AtomicBool::new(false);
    let again = || build_index(&index, dir.path(), true, Duration::ZERO, &stop).expect("build");
    assert_eq!(again().seeded, 1);
    // The kept anchor now names another id for the address: a pass that read it would refuse it.
    snapshot(
        &rise_history::anchors_dir(dir.path()).join("19.snap"),
        19,
        &[(addr(5), 7)],
    );
    assert_eq!(again().seeded, 0);
    drop(index);
    assert!(matches!(
        try_run(dir.path()),
        Err(IndexError::RegistryConflict { .. })
    ));
}

/// A seeding that fails has not seeded: the next build on the same handle refuses the anchor again, and does not
/// report a success for addresses that were never learned.
#[test]
fn a_seeding_that_fails_is_tried_again_by_the_next_build_on_the_handle() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &older());
    let index = Index::open(&dir.path().join("index")).expect("open");
    let stop = AtomicBool::new(false);
    let again = || build_index(&index, dir.path(), true, Duration::ZERO, &stop);
    again().expect("the events register addr(5) as user 5");
    // An anchor that arrives later and disagrees with the stored registration.
    anchor(dir.path(), 11, &[(addr(5), 6)]);
    for _ in 0..2 {
        assert!(matches!(again(), Err(IndexError::RegistryConflict { .. })));
    }
}

/// An anchor that cannot be read now is not given up for the life of the handle: a service that keeps one open
/// reads it again at its next pass, when the failure was a moment's.
#[test]
fn an_unreadable_anchor_is_read_again_by_the_next_build_on_the_handle() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    anchor(dir.path(), 19, &[(addr(5), 5)]);
    let path = rise_history::anchors_dir(dir.path()).join("19.snap");
    std::fs::write(&path, b"not a snapshot").expect("damage");
    let index = Index::open(&dir.path().join("index")).expect("open");
    let stop = AtomicBool::new(false);
    let again = || build_index(&index, dir.path(), true, Duration::ZERO, &stop).expect("build");
    assert_eq!(again().seeded, 0, "events only while the anchor is damaged");
    snapshot(&path, 19, &[(addr(5), 5)]);
    assert_eq!(again().seeded, 1, "the anchor is read again once it can be");
}

/// The seed lists the anchors and reads nothing else: a `coverage.json` that does not parse (which fails the inexact
/// pass, whose ranges need the stops) is not "the anchors cannot be listed", and the newest anchor seeds all the same.
#[test]
fn a_coverage_file_that_does_not_parse_does_not_stop_the_seed() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    anchor(dir.path(), 19, &[(addr(5), 5)]);
    std::fs::write(dir.path().join("coverage.json"), b"not json").expect("damage");
    let report = run(dir.path());
    assert_eq!(report.anchor_failed, None);
    assert_eq!(report.seeded, 1);
    assert!(
        report.inexact_failed.is_some(),
        "the inexact pass needs the stops"
    );
}

/// The `index` process makes one build call for its life: an anchor that cannot be read at its first pass is
/// read again at a later pass of the same call, when the failure was a moment's.
#[test]
fn a_running_builder_reads_an_anchor_again_that_it_could_not_read_at_an_earlier_pass() {
    let dir = tempfile::tempdir().expect("tempdir");
    seal(dir.path(), &unregistered());
    anchor(dir.path(), 19, &[(addr(5), 5)]);
    let path = rise_history::anchors_dir(dir.path()).join("19.snap");
    std::fs::write(&path, b"not a snapshot").expect("damage");
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let builder = scope.spawn(|| build(dir.path(), false, Duration::from_millis(20), &stop));
        let _guard = StopOnDrop(&stop);
        // Wait for the first pass: the segment is indexed, the anchor was refused, and the address is pending.
        let started = Instant::now();
        loop {
            let ready = Index::open_read_only(&dir.path().join("index"))
                .ok()
                .is_some_and(|i| !i.pending(addr(5)).unwrap_or_default().is_empty());
            if ready {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "first pass");
            std::thread::sleep(Duration::from_millis(20));
        }
        snapshot(&path, 19, &[(addr(5), 5)]);
        let started = Instant::now();
        loop {
            let done = Index::open_read_only(&dir.path().join("index"))
                .ok()
                .is_some_and(|i| i.user_of(addr(5)).ok().flatten() == Some(5));
            if done {
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "anchor read again"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(_guard);
        builder.join().expect("join").expect("build");
    });
}
