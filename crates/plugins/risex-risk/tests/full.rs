//! The full-set file: every market row and every active account's record of a state, as of a block, for one run
//! of a ring, written whole or not at all, and read only when it checks.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use rise_feed::{
    ReadError,
    frame::Frame,
    full::{FullSet, full_path, read_full},
};
use rise_plugin::At;
use risex_dapp::Risex;
use risex_risk::{Publisher, Shard, Update};
use risex_risk::{RING_ID, Risk, RiskItem};
use risex_testkit::{reference_units, replay_state};
use std::path::{Path, PathBuf};

/// The full set of a fresh risk plugin over `state`.
fn write_full(
    path: &Path,
    run: u64,
    block: u64,
    state: &risex_state::state::State,
) -> std::io::Result<u64> {
    rise_feed::full::write_full::<Risex, _>(
        path,
        RING_ID,
        run,
        block,
        &mut Risk::new(1, false),
        state,
        &rise_plugin::Keys::all(),
    )
}

fn dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring.full");
    (dir, path)
}

/// What the publisher's start emits for the state, as the frames of a full set of `block`.
fn expected(state: &risex_state::state::State, block: u64) -> Vec<Frame<RiskItem>> {
    let mut frames = Vec::new();
    Publisher::new(1).start(state, &mut |_, update| {
        frames.push(match update {
            Update::Commit => Frame::Commit {
                at: At { block, tx: 0 },
                wall_ns: 0,
            },
            Update::Record(record) => Frame::Record(RiskItem::Record(record)),
            Update::Market(row) => Frame::Record(RiskItem::Market(row)),
            Update::Suspect(at) => Frame::Suspect(at),
            Update::Settled => Frame::Settled,
            Update::Reset => Frame::Reset,
        });
    });
    // The full set lists the markets by ascending id; the publisher's start, in the order of the state's map.
    let rows = frames
        .iter()
        .filter(|frame| matches!(frame, Frame::Record(RiskItem::Market(_))))
        .count();
    frames[1..=rows].sort_by_key(|frame| match frame {
        Frame::Record(RiskItem::Market(row)) => row.market,
        _ => u16::MAX,
    });
    frames
}

fn read(path: &Path) -> Result<FullSet<RiskItem>, ReadError> {
    read_full(path, RING_ID)
}

#[test]
fn what_is_written_is_read_back_and_is_the_publishers_start() {
    let (_dir, path) = dir();
    let state = replay_state();
    let bytes = write_full(&path, 77, 1_234, &state).unwrap();
    assert_eq!(bytes, std::fs::metadata(&path).unwrap().len());
    let set = read(&path).unwrap();
    assert_eq!((set.run, set.block), (77, 1_234));
    assert_eq!(set.frames, expected(&state, 1_234));
    // Applied to a fresh shard, it holds the state's units.
    let mut shard = Shard::with_wake(true);
    let mut changes = Vec::new();
    for frame in set.frames {
        match frame {
            Frame::Record(RiskItem::Record(record)) => {
                shard.apply(Update::Record(record), &mut changes);
            }
            Frame::Record(RiskItem::Market(row)) => shard.apply(Update::Market(row), &mut changes),
            Frame::Suspect(at) => shard.apply(Update::Suspect(at), &mut changes),
            Frame::Settled => shard.apply(Update::Settled, &mut changes),
            Frame::Reset => shard.apply(Update::Reset, &mut changes),
            Frame::Commit { .. } => shard.apply(Update::Commit, &mut changes),
            Frame::Lost => panic!("a full set has no lost marker"),
        }
    }
    assert_eq!(shard.units(), reference_units(&state, true));
}

#[test]
fn the_file_is_written_whole_by_rename_and_replaces_the_one_before() {
    let (dir, path) = dir();
    let state = replay_state();
    write_full(&path, 1, 10, &state).unwrap();
    write_full(&path, 1, 20, &state).unwrap();
    assert_eq!(read(&path).unwrap().block, 20);
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no temporary file is left: {names:?}");
}

#[test]
fn a_flipped_byte_anywhere_is_refused() {
    let (_dir, path) = dir();
    write_full(&path, 5, 99, &replay_state()).unwrap();
    let good = std::fs::read(&path).unwrap();
    let step = good.len() / 120;
    let places = (0..64)
        .chain((0..good.len()).step_by(step))
        .chain(good.len() - 64..good.len());
    for at in places {
        let mut bad = good.clone();
        bad[at] ^= 0x01;
        std::fs::write(&path, &bad).unwrap();
        assert!(read(&path).is_err(), "a flipped bit at byte {at} was read");
    }
    std::fs::write(&path, &good).unwrap();
    assert!(read(&path).is_ok(), "put back");
}

#[test]
fn a_truncated_file_is_refused() {
    let (_dir, path) = dir();
    write_full(&path, 5, 99, &replay_state()).unwrap();
    let good = std::fs::read(&path).unwrap();
    for len in [
        0,
        7,
        8,
        39,
        40,
        41,
        good.len() / 2,
        good.len() - 8,
        good.len() - 1,
    ] {
        std::fs::write(&path, &good[..len]).unwrap();
        assert!(
            read(&path).is_err(),
            "{len} of {} bytes were read",
            good.len()
        );
    }
    // Bytes added at the end are not part of the file either.
    let mut more = good;
    more.extend_from_slice(&[0; 8]);
    std::fs::write(&path, more).unwrap();
    assert!(read(&path).is_err());
    assert!(matches!(
        read(&path.with_extension("none")),
        Err(ReadError::Io(_))
    ));
}

/// Another run's file reads fine and says whose it is: refusing it is the caller's, with the ring's run id.
#[test]
fn a_file_of_another_run_is_returned_with_its_run_id() {
    let (_dir, path) = dir();
    write_full(&path, 0xdead_beef, 5, &replay_state()).unwrap();
    assert_eq!(read(&path).unwrap().run, 0xdead_beef);
}

#[test]
fn the_full_set_lives_beside_the_ring() {
    assert_eq!(
        full_path(Path::new("/feed/updates.ring")),
        PathBuf::from("/feed/updates.ring.full")
    );
}
