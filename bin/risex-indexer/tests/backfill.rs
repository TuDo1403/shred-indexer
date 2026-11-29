//! The fetch pass of the backfill, against a fake node.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use alloy::primitives::{Address, B256, Bytes, Log};
use rise_log::{LoggedBlock, OpenSegment, Reader};
use rise_source::{Block, SourceError, TxLogs};
use risex_config::{Emitters, Versions};
use risex_indexer::backfill::{BackfillConfig, missing, run};

const TRACKED: Address = Address::repeat_byte(0xa1);

fn versions(text: &str) -> Versions {
    Versions::parse(text, &Emitters::empty()).unwrap()
}

const ONE: &str = r#"
[[version]]
from = 100
contracts = "v"
reducer = false
tracked = ["0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"]
"#;

const TWO: &str = r#"
[[version]]
from = 100
contracts = "old"
reducer = false
tracked = ["0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1"]

[[version]]
from = 200
contracts = "new"
reducer = true
tracked = ["0xa1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1", "0xa2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2"]
"#;

fn fake(n: u64) -> Block {
    Block {
        parent_hash: None,
        number: n,
        hash: B256::repeat_byte(n as u8),
        timestamp: 1_000 + n,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x50),
            from: Address::ZERO,
            first_log_index: 0,
            logs: vec![Log::new_unchecked(
                TRACKED,
                vec![B256::repeat_byte(1)],
                Bytes::from(vec![n as u8; 4]),
            )],
        }],
    }
}

fn config(dir: &Path, v: Versions, floor: u64, ceiling: u64) -> BackfillConfig {
    BackfillConfig {
        log: dir.to_path_buf(),
        chain_id: 4153,
        versions: v,
        floor: Some(floor),
        ceiling: Some(ceiling),
        concurrency: 4,
        segment_blocks: 10,
        level: 3,
        once: true,
        idle: Duration::from_secs(60),
        attempts: 3,
    }
}

fn never() -> std::future::Pending<()> {
    std::future::pending()
}

fn ranges(m: Vec<(u64, u64, &risex_config::Version)>) -> Vec<(u64, u64)> {
    m.into_iter().map(|(a, b, _)| (a, b)).collect()
}

#[test]
fn missing_lists_newest_first_and_splits() {
    let v = versions(ONE);
    let got = missing(&[(500, 599), (800, 899)], 100, 899, &v, 150);
    assert_eq!(
        ranges(got),
        [(650, 799), (600, 649), (350, 499), (200, 349), (100, 199)]
    );
    // Nothing is missing in a log that holds the whole span.
    assert!(missing(&[(100, 899)], 100, 899, &v, 150).is_empty());
    // The floor cuts a gap's low end.
    assert_eq!(
        ranges(missing(&[(150, 160)], 120, 160, &v, 100)),
        [(120, 149)]
    );
}

/// The gaps of `coverage` inside `floor..=ceiling`, ascending, by the walk `missing` made by hand before it used
/// `ranges::subtract`: the reference the two are compared with.
fn walked(coverage: &[(u64, u64)], floor: u64, ceiling: u64) -> Vec<(u64, u64)> {
    let mut gaps = Vec::new();
    let mut next = floor;
    for &(first, last) in coverage {
        if last < next {
            continue;
        }
        if first > ceiling {
            break;
        }
        if first > next {
            gaps.push((next, first - 1));
        }
        next = last + 1;
    }
    if next <= ceiling {
        gaps.push((next, ceiling));
    }
    gaps
}

/// With one version from block 100 and pieces as large as a gap, `missing` is the gaps, newest first.
fn gaps(coverage: &[(u64, u64)], floor: u64, ceiling: u64) -> Vec<(u64, u64)> {
    let mut found = ranges(missing(coverage, floor, ceiling, &versions(ONE), u64::MAX));
    found.reverse();
    found
}

/// The gaps are those of the hand walk on the edges (nothing held, a range that touches the floor or the ceiling,
/// ranges that touch or overlap, a floor above the ceiling) and on every coverage of ten blocks.
#[test]
fn the_gaps_missing_fills_are_those_of_the_hand_walk() {
    /// Coverage, floor, ceiling and the gaps wanted.
    type Edge<'a> = (&'a [(u64, u64)], u64, u64, &'a [(u64, u64)]);
    let edges: [Edge<'_>; 8] = [
        (&[], 100, 109, &[(100, 109)]),
        (&[(100, 109)], 100, 109, &[]),
        (&[(100, 104), (105, 109)], 100, 109, &[]),
        (&[(100, 106), (104, 109)], 100, 109, &[]),
        (&[(103, 105)], 100, 109, &[(100, 102), (106, 109)]),
        (&[(90, 120)], 100, 109, &[]),
        (&[(100, 109)], 110, 105, &[]),
        (&[(105, 105)], 110, 105, &[]),
    ];
    for (coverage, floor, ceiling, want) in edges {
        assert_eq!(gaps(coverage, floor, ceiling), want, "{coverage:?}");
        assert_eq!(walked(coverage, floor, ceiling), want, "the reference");
    }
    for mask in 0_u32..1 << 10 {
        // The runs of set bits, as a reader's merged coverage gives them.
        let mut coverage: Vec<(u64, u64)> = Vec::new();
        for bit in (0_u32..10).filter(|bit| (mask >> bit) & 1 == 1) {
            let block = 100 + u64::from(bit);
            match coverage.last_mut() {
                Some((_, last)) if *last + 1 == block => *last = block,
                _ => coverage.push((block, block)),
            }
        }
        for floor in 100..=111 {
            for ceiling in 99..=112 {
                assert_eq!(
                    gaps(&coverage, floor, ceiling),
                    walked(&coverage, floor, ceiling),
                    "{coverage:?} in {floor}..={ceiling}"
                );
            }
        }
    }
}

/// A log that holds blocks up to `u64::MAX` has no gap above them: the hand walk added one to it.
#[test]
fn coverage_to_the_top_leaves_no_gap_above_it() {
    assert!(gaps(&[(100, u64::MAX)], 100, 200).is_empty());
    assert_eq!(gaps(&[(150, u64::MAX)], 100, 200), [(100, 149)]);
}

#[test]
fn missing_splits_at_a_version_boundary() {
    let v = versions(TWO);
    let got = missing(&[], 150, 250, &v, 1_000);
    let got: Vec<_> = got
        .into_iter()
        .map(|(a, b, v)| (a, b, v.contracts.clone()))
        .collect();
    assert_eq!(
        got,
        [(200, 250, "new".to_owned()), (150, 199, "old".to_owned())]
    );
    // Before the first entry nothing is fetched.
    assert!(missing(&[], 10, 99, &v, 1_000).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_pass_fills_every_gap() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 139);
    let report = run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    assert_eq!(
        (report.segments, report.blocks, report.failed_segments),
        (4, 40, 0)
    );
    assert_eq!(report.remaining_blocks, 0);
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(100, 139)]);
    let tracked = [TRACKED];
    for block in reader.blocks(100, 139) {
        let block = block.unwrap();
        assert_eq!(
            block,
            LoggedBlock::from_block(&fake(block.number), &tracked)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_failing_block_leaves_its_segment_unwritten_and_the_rest_filled() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 139);
    let report = run(
        &c,
        |n| async move {
            if n == 115 {
                Err(SourceError::Transport("down".into()))
            } else {
                Ok(fake(n))
            }
        },
        never(),
    )
    .await
    .unwrap();
    assert_eq!((report.segments, report.failed_segments), (3, 1));
    assert_eq!(report.remaining_blocks, 10);
    assert_eq!(
        Reader::open(dir.path()).unwrap().coverage(),
        [(100, 109), (120, 139)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_block_that_fails_twice_then_answers_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 109);
    let tries = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&tries);
    let report = run(
        &c,
        move |n| {
            let seen = Arc::clone(&seen);
            async move {
                if n == 104 && seen.fetch_add(1, Ordering::SeqCst) < 2 {
                    return Err(SourceError::NotYetAvailable(n));
                }
                Ok(fake(n))
            }
        },
        never(),
    )
    .await
    .unwrap();
    assert_eq!(
        (report.segments, report.retries, report.failed_segments),
        (1, 2, 0)
    );
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 109)]);
}

/// One level up: a block that answers for another number is refused.
#[tokio::test(start_paused = true)]
async fn a_block_of_another_number_is_not_stored() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 109);
    let report = run(
        &c,
        |n| async move { Ok(fake(if n == 103 { 7 } else { n })) },
        never(),
    )
    .await
    .unwrap();
    assert_eq!((report.segments, report.failed_segments), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn a_second_run_fetches_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 139);
    let calls = Arc::new(AtomicU64::new(0));
    for expected in [40, 0] {
        calls.store(0, Ordering::SeqCst);
        let seen = Arc::clone(&calls);
        run(
            &c,
            move |n| {
                seen.fetch_add(1, Ordering::SeqCst);
                async move { Ok(fake(n)) }
            },
            never(),
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), expected);
    }
}

#[tokio::test(start_paused = true)]
async fn open_rxl_is_not_touched() {
    let dir = tempfile::tempdir().unwrap();
    let v = versions(ONE);
    let meta = v.at(100).unwrap().meta(4153);
    let mut open = OpenSegment::open(dir.path(), &meta).unwrap();
    for n in 120..=125 {
        open.append(&LoggedBlock::from_block(&fake(n), &[TRACKED]))
            .unwrap();
    }
    drop(open);
    let path = dir.path().join("open.rxl");
    let before = (
        std::fs::read(&path).unwrap(),
        std::fs::metadata(&path).unwrap().modified().unwrap(),
    );
    let c = config(dir.path(), v, 100, 125);
    let report = run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    assert_eq!(report.blocks, 20);
    let after = (
        std::fs::read(&path).unwrap(),
        std::fs::metadata(&path).unwrap().modified().unwrap(),
    );
    assert_eq!(before, after);
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 125)]);
}

/// Killing the process, or asking it to stop, in the middle of a segment leaves no file of it.
#[tokio::test(start_paused = true)]
async fn stop_mid_segment_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 119);
    let stop = tokio::time::sleep(Duration::from_secs(5));
    // Newest piece first: 110..=119 hangs on its last block, so the stop lands inside it.
    let report = run(
        &c,
        |n| async move {
            if n == 119 {
                std::future::pending::<()>().await;
            }
            Ok(fake(n))
        },
        stop,
    )
    .await
    .unwrap();
    assert_eq!(report.segments, 0);
    let names: Vec<_> = std::fs::read_dir(dir.path().join("segments"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(names.is_empty(), "{names:?}");
}

#[tokio::test(start_paused = true)]
async fn an_empty_log_without_a_ceiling_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(dir.path(), versions(ONE), 100, 139);
    c.ceiling = None;
    assert!(
        run(&c, |n| async move { Ok(fake(n)) }, never())
            .await
            .is_err()
    );
}

/// A standing backfill is busy for days on the old range. A gap the live writer leaves meanwhile (the
/// indexer was stopped) is the newest one, and must not wait for the old range to be done: the log is
/// listed again after every segment.
#[tokio::test(start_paused = true)]
async fn a_standing_run_fills_a_new_gap_before_the_old_ones() {
    let dir = tempfile::tempdir().unwrap();
    let v = versions(ONE);
    let meta = v.at(100).unwrap().meta(4153);
    let live = |first: u64, last: u64| {
        let blocks: Vec<_> = (first..=last)
            .map(|n| LoggedBlock::from_block(&fake(n), &[TRACKED]))
            .collect();
        rise_log::write_segment(dir.path(), &meta, &blocks, 3).unwrap();
    };
    live(150, 159);
    let mut c = config(dir.path(), v, 100, 0);
    c.ceiling = None;
    c.once = false;
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&order);
    let path = dir.path().to_path_buf();
    let meta2 = meta.clone();
    let stop = tokio::time::sleep(Duration::from_secs(30));
    run(
        &c,
        move |n| {
            seen.lock().unwrap().push(n);
            // While the first piece (140 to 149) is being fetched, the live writer lands 180 to 189,
            // leaving 160 to 179 as a new gap above everything the backfill has still to do.
            if n == 140 {
                let blocks: Vec<_> = (180..=189)
                    .map(|n| LoggedBlock::from_block(&fake(n), &[TRACKED]))
                    .collect();
                rise_log::write_segment(&path, &meta2, &blocks, 3).unwrap();
            }
            async move { Ok(fake(n)) }
        },
        stop,
    )
    .await
    .unwrap();
    let order = order.lock().unwrap();
    let first_new = order.iter().position(|&n| n >= 160).unwrap();
    let first_old = order.iter().position(|&n| n < 140).unwrap();
    assert!(first_new < first_old, "{order:?}");
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 189)]);
}

/// A standing run is idle for most of its life, and a full open of the log reads the head of every sealed segment
/// (about 370 ms for 19,000): it keeps its listing and refreshes it, so a head it has listed is not read again.
/// The proof is a head ruined in place, in the middle of the run (the same inode, so a refresh reuses the head it
/// has), which a fresh open fails on, and which a run that opened the log at each pass would take for a gap and
/// write again. Every segment the run writes itself is listed at the next pass, or it would be written again.
#[tokio::test(start_paused = true)]
async fn a_standing_run_refreshes_the_listing_it_kept_and_reads_no_head_it_has() {
    use std::{fs::OpenOptions, io::Write};
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(dir.path(), versions(ONE), 100, 139);
    c.once = false;
    let head = dir.path().join("segments/130-139.rxl");
    let stop = tokio::time::sleep(Duration::from_secs(30));
    // The newest piece is written first, so its head is there while the oldest is fetched.
    let report = run(
        &c,
        |n| {
            if n == 100 {
                let mut file = OpenOptions::new().write(true).open(&head).unwrap();
                file.write_all(b"ruined").unwrap();
            }
            async move { Ok(fake(n)) }
        },
        stop,
    )
    .await
    .unwrap();
    assert_eq!(
        (report.segments, report.blocks, report.remaining_blocks),
        (4, 40, 0)
    );
    assert!(Reader::open(dir.path()).is_err(), "the head is ruined");
}

/// A segment with a ruined head is left out of the kept listing and written again once, under its own name: the
/// refresh after it reads the new file's head.
#[tokio::test(start_paused = true)]
async fn a_standing_run_fills_a_ruined_segment_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(dir.path(), versions(ONE), 100, 129);
    run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    std::fs::write(dir.path().join("segments/110-119.rxl"), b"ruined").unwrap();
    c.once = false;
    let stop = tokio::time::sleep(Duration::from_secs(30));
    let report = run(&c, |n| async move { Ok(fake(n)) }, stop).await.unwrap();
    assert_eq!(
        (report.segments, report.blocks, report.remaining_blocks),
        (1, 10, 0)
    );
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 129)]);
}

/// One sealed segment with a ruined head stopped every backfill with an error naming it, though the gap it leaves is
/// what a backfill is for: the listing leaves it out, and the pass writes the range again, under the same name.
#[tokio::test(start_paused = true)]
async fn a_segment_with_a_ruined_head_is_a_gap_and_is_filled_again() {
    let dir = tempfile::tempdir().unwrap();
    let c = config(dir.path(), versions(ONE), 100, 129);
    run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    let ruined = dir.path().join("segments/110-119.rxl");
    std::fs::write(&ruined, b"ruined").unwrap();
    assert!(Reader::open(dir.path()).is_err());
    let report = run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    assert_eq!(
        (report.segments, report.blocks, report.failed_segments),
        (1, 10, 0)
    );
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 129)]);
}

/// The default ceiling is the end of what the log holds. A final segment with a ruined head is not held, but its
/// name still says where it ended: left at the end of the last healthy segment, the pass found no gap and said it
/// had succeeded on a log that `Reader::open` still refuses.
#[tokio::test(start_paused = true)]
async fn a_final_segment_with_a_ruined_head_is_filled_again_under_the_default_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = config(dir.path(), versions(ONE), 100, 129);
    run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    std::fs::write(dir.path().join("segments/120-129.rxl"), b"ruined").unwrap();
    assert!(Reader::open(dir.path()).is_err());
    c.ceiling = None;
    let report = run(&c, |n| async move { Ok(fake(n)) }, never())
        .await
        .unwrap();
    assert_eq!(
        (report.segments, report.blocks, report.remaining_blocks),
        (1, 10, 0)
    );
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(100, 129)]);
}
