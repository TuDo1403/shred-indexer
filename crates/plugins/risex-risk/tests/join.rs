//! Joining late: a mirror that starts after the ring's first frames are gone, or was lapped, loads the full set
//! and follows the ring from the block index. A join never guesses: every way it cannot be exact is a wait or
//! an error, never a partial state.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use rise_feed::{
    Mirror, Opened, ReadError, Reader, Reading, Step, Writer,
    frame::{Frame, MAX_FRAME},
    full::{full_path, write_full},
};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_risk::{RING_ID, Risk, RiskItem, RiskWorker, mirror_worker};
use risex_state::state::State;
use risex_testkit::replay_state;
use std::{
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const SMALL: u64 = 4 * MAX_FRAME as u64;
const CAP: u64 = SMALL.next_power_of_two() / 8;
const GUARD: u64 = 2 * (MAX_FRAME as u64 / 8);

struct Rig {
    _dir: tempfile::TempDir,
    ring: PathBuf,
    writer: Writer,
    state: State,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let ring = dir.path().join("updates.ring");
    let writer = Writer::create(&ring, SMALL, RING_ID).unwrap();
    Rig {
        _dir: dir,
        ring,
        writer,
        state: replay_state(),
    }
}

impl Rig {
    /// Pushes one-word frames until the first word of the ring is overwritten.
    fn overwrite_the_start(&mut self) {
        while self.writer.written_words() <= CAP - GUARD {
            self.writer.push(&Frame::<RiskItem>::Settled);
        }
        self.writer.push(&Frame::<RiskItem>::Settled);
    }

    fn full(&self, block: u64) {
        write_full::<Risex, _>(
            &full_path(&self.ring),
            RING_ID,
            self.writer.run_id(),
            block,
            &mut Risk::new(1, false),
            &self.state,
            &rise_plugin::Keys::all(),
        )
        .unwrap();
    }

    fn commit(&mut self, block: u64) {
        self.writer.push_commit(At { block, tx: 0 }, block);
    }
}

fn drain(mirror: &mut Mirror<RiskWorker>) -> u64 {
    let mut commits = 0;
    loop {
        match mirror.step().unwrap() {
            Step::Idle => return commits,
            Step::Committed { .. } => commits += 1,
            Step::Applied => {}
        }
    }
}

#[test]
fn a_ring_whose_first_frame_is_there_is_opened_from_the_start() {
    let mut rig = rig();
    rig.commit(1);
    let mirror = Mirror::open(&rig.ring, RING_ID, mirror_worker(true)).unwrap();
    assert!(matches!(mirror.opened(), Opened::FromStart));
}

#[test]
fn a_late_open_joins_from_the_full_set_and_follows_from_the_entry() {
    let mut rig = rig();
    rig.overwrite_the_start();
    assert!(matches!(
        Reader::open(&rig.ring, RING_ID),
        Err(ReadError::TooLate)
    ));
    rig.full(10);
    rig.writer.block_starts(11, None);
    rig.commit(11);
    rig.commit(12);
    let mut mirror = Mirror::open(&rig.ring, RING_ID, mirror_worker(true)).unwrap();
    assert!(matches!(
        mirror.opened(),
        Opened::Joined {
            block: 10,
            missed_blocks: None
        }
    ));
    assert!(
        mirror.worker().shard().accounts() > 0,
        "the full set was applied"
    );
    // The full set's own commit was applied by the join; the ring's two come from the entry on.
    assert_eq!(drain(&mut mirror), 2, "the frames from the entry on");
    rig.commit(13);
    assert_eq!(drain(&mut mirror), 1);
}

#[test]
fn a_join_during_a_doubt_starts_suspect() {
    let mut rig = rig();
    rig.overwrite_the_start();
    rig.full(10);
    let doubt = At { block: 9, tx: 3 };
    rig.writer.block_starts(11, Some(doubt));
    rig.commit(11);
    let mut mirror = Mirror::join(&rig.ring, RING_ID, Duration::ZERO, mirror_worker(true)).unwrap();
    assert_eq!(mirror.worker().shard().suspect(), Some(doubt));
    // Until the ring says it is settled.
    rig.writer.push(&Frame::<RiskItem>::Settled);
    rig.commit(12);
    drain(&mut mirror);
    assert_eq!(mirror.worker().shard().suspect(), None);
}

#[test]
fn a_full_set_of_another_run_is_refused() {
    let mut rig = rig();
    rig.overwrite_the_start();
    write_full::<Risex, _>(
        &full_path(&rig.ring),
        RING_ID,
        rig.writer.run_id() ^ 1,
        10,
        &mut Risk::new(1, false),
        &rig.state,
        &rise_plugin::Keys::all(),
    )
    .unwrap();
    rig.writer.block_starts(11, None);
    let began = Instant::now();
    let refused = Mirror::join(
        &rig.ring,
        RING_ID,
        Duration::from_millis(300),
        mirror_worker(true),
    );
    assert!(matches!(refused, Err(ReadError::OtherRun)), "{refused:?}");
    assert!(began.elapsed() >= Duration::from_millis(300), "it waited");
}

#[test]
fn a_damaged_or_missing_full_set_is_an_error_after_the_wait_and_never_a_partial_state() {
    let mut rig = rig();
    rig.overwrite_the_start();
    rig.writer.block_starts(11, None);
    let refused = Mirror::join(
        &rig.ring,
        RING_ID,
        Duration::from_millis(200),
        mirror_worker(true),
    );
    assert!(
        matches!(refused, Err(ReadError::NoJoin)),
        "no file: {refused:?}"
    );
    rig.full(10);
    let path = full_path(&rig.ring);
    let mut bytes = std::fs::read(&path).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let refused = Mirror::join(
        &rig.ring,
        RING_ID,
        Duration::from_millis(200),
        mirror_worker(true),
    );
    assert!(matches!(refused, Err(ReadError::Malformed)), "{refused:?}");
}

#[test]
fn a_join_with_no_entry_above_the_block_waits_for_the_next_entry() {
    let mut rig = rig();
    rig.overwrite_the_start();
    rig.writer.block_starts(10, None);
    rig.full(10);
    let ring = rig.ring.clone();
    let joining = thread::spawn(move || {
        Mirror::join(&ring, RING_ID, Duration::from_secs(20), mirror_worker(true))
    });
    thread::sleep(Duration::from_millis(200));
    assert!(!joining.is_finished(), "no entry above block 10 yet");
    rig.writer.block_starts(11, None);
    rig.commit(11);
    let mirror = joining.join().unwrap().unwrap();
    assert!(matches!(mirror.opened(), Opened::Joined { block: 10, .. }));
}

#[test]
fn a_join_whose_entry_was_overwritten_waits_for_the_next_file() {
    let mut rig = rig();
    // Block 5's entry is the start of the ring; then the ring is overwritten many times.
    rig.writer.block_starts(5, None);
    rig.overwrite_the_start();
    rig.full(4);
    let ring = rig.ring.clone();
    let joining = thread::spawn(move || {
        Mirror::join(&ring, RING_ID, Duration::from_secs(20), mirror_worker(true))
    });
    thread::sleep(Duration::from_millis(200));
    assert!(!joining.is_finished(), "the entry's place is overwritten");
    rig.writer.block_starts(6, None);
    rig.commit(6);
    rig.full(5);
    let mirror = joining.join().unwrap().unwrap();
    assert!(matches!(mirror.opened(), Opened::Joined { block: 5, .. }));
}

#[test]
fn a_lapped_mirror_rejoins_and_says_how_many_blocks_it_missed() {
    let mut rig = rig();
    rig.writer.block_starts(5, None);
    rig.commit(5);
    let mut mirror = Mirror::open(&rig.ring, RING_ID, mirror_worker(true)).unwrap();
    assert!(matches!(mirror.opened(), Opened::FromStart));
    drain(&mut mirror);
    // The writer goes on for blocks, the mirror does not read: lapped.
    for block in 6..=40 {
        rig.writer.block_starts(block, None);
        for _ in 0..CAP / 20 {
            rig.writer.push(&Frame::<RiskItem>::Settled);
        }
        rig.commit(block);
    }
    assert!(matches!(mirror.step(), Err(ReadError::Lapped { .. })));
    assert!(matches!(mirror.reading(), Reading::Lapped { .. }));
    // And it stays so: a lapped mirror says it again, without reading the ring.
    assert!(matches!(mirror.step(), Err(ReadError::Lapped { .. })));
    rig.full(38);
    mirror.rejoin(Duration::from_secs(5)).unwrap();
    assert_eq!(mirror.reading(), Reading::Attached);
    assert!(matches!(
        mirror.opened(),
        Opened::Joined {
            block: 38,
            missed_blocks: Some(missed)
        } if *missed == 33
    ));
    // It follows from the entry of block 39.
    let commits = drain(&mut mirror);
    assert_eq!(commits, 2, "block 39's and block 40's");
    assert_eq!(mirror.reading(), Reading::Following);
}

#[test]
fn a_rejoin_that_fails_leaves_the_mirror_in_the_state_it_was_in() {
    let mut rig = rig();
    rig.commit(1);
    let mut mirror = Mirror::open(&rig.ring, RING_ID, mirror_worker(true)).unwrap();
    drain(&mut mirror);
    assert_eq!(mirror.reading(), Reading::Following);
    // No full set to join from.
    assert!(mirror.rejoin(Duration::ZERO).is_err());
    assert_eq!(mirror.reading(), Reading::Following);
    assert!(matches!(mirror.opened(), Opened::FromStart));
    rig.commit(2);
    assert_eq!(drain(&mut mirror), 1, "it goes on from where it was");
}
