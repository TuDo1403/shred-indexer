//! The block index in the ring's header: what a writer records at a block start, what a reader finds, and every
//! way a reader is refused instead of guessing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use rise_feed::{
    Entry, Pushed, ReadError, Reader, Writer,
    frame::{Frame, MAX_FRAME},
};
use rise_plugin::At;
use std::{
    fs::OpenOptions,
    io::{Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const SMALL: u64 = 4 * MAX_FRAME as u64;
const CAP: u64 = SMALL.next_power_of_two() / 8;
const GUARD: u64 = 2 * (MAX_FRAME as u64 / 8);
/// Entries of the index, as the format says.
const ENTRIES: u64 = 1024;

mod common;
use common::{PLUGIN, Toy};

fn dir() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("updates.ring");
    (dir, path)
}

const fn commit(n: u64) -> Frame<Toy> {
    Frame::Commit {
        at: At { block: n, tx: 0 },
        wall_ns: n,
    }
}

fn push(writer: &mut Writer, frame: &Frame<Toy>) {
    assert!(matches!(writer.push(frame), Pushed::Written));
}

fn entry_after(path: &Path, after: u64) -> Result<Option<Entry>, ReadError> {
    Reader::attach(path, PLUGIN).unwrap().entry_after(after)
}

#[test]
fn entries_are_recorded_and_found() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    push(&mut writer, &commit(1));
    let first = writer.written_words();
    writer.block_starts(10, None);
    push(&mut writer, &commit(2));
    push(&mut writer, &commit(3));
    let second = writer.written_words();
    let doubt = At { block: 9, tx: 4 };
    writer.block_starts(11, Some(doubt));

    let run = writer.run_id();
    let e10 = entry_after(&path, 0).unwrap().expect("an entry above 0");
    assert_eq!(
        e10,
        Entry {
            run,
            block: 10,
            position: first,
            doubt: None
        }
    );
    let e11 = entry_after(&path, 10).unwrap().expect("an entry above 10");
    assert_eq!(
        e11,
        Entry {
            run,
            block: 11,
            position: second,
            doubt: Some(doubt)
        }
    );
    // Nothing above the last block yet: the reader waits.
    assert_eq!(entry_after(&path, 11).unwrap(), None);
    assert_eq!(entry_after(&path, 500).unwrap(), None);
}

#[test]
fn a_block_not_above_the_last_is_ignored() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    writer.block_starts(10, None);
    push(&mut writer, &commit(1));
    // The same block again, and an older one (a replay after a rollback): no entry.
    writer.block_starts(10, Some(At { block: 1, tx: 1 }));
    writer.block_starts(9, None);
    let e = entry_after(&path, 0).unwrap().unwrap();
    assert_eq!((e.block, e.position, e.doubt), (10, 0, None));
    assert_eq!(entry_after(&path, 10).unwrap(), None);
    // Above it, a new entry: the replay got past where it had been.
    writer.block_starts(11, None);
    assert_eq!(entry_after(&path, 10).unwrap().unwrap().block, 11);
}

#[test]
fn the_index_wraps_and_the_oldest_entry_is_gone() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    for block in 1..=ENTRIES {
        writer.block_starts(block, None);
        push(&mut writer, &commit(block));
    }
    // Full, nothing overwritten yet. Block 1's entry is there, and shows that nothing above it was lost; from
    // below it a full index cannot tell (it would need to know what was never written), and does not guess.
    assert_eq!(entry_after(&path, 1).unwrap().unwrap().block, 2);
    assert!(matches!(entry_after(&path, 0), Err(ReadError::TooLate)));
    writer.block_starts(ENTRIES + 1, None);
    // Block 1's entry is gone. A reader that would need it is told, not handed block 2's, which would skip
    // what block 1 did.
    assert!(matches!(entry_after(&path, 0), Err(ReadError::TooLate)));
    assert!(matches!(entry_after(&path, 1), Err(ReadError::TooLate)));
    // From block 2 on every block above has its entry, and block 2's own is proof that none was lost.
    assert_eq!(entry_after(&path, 2).unwrap().unwrap().block, 3);
    assert_eq!(
        entry_after(&path, ENTRIES).unwrap().unwrap().block,
        ENTRIES + 1
    );
    assert_eq!(entry_after(&path, ENTRIES + 1).unwrap(), None);
}

#[test]
fn a_reader_at_an_entry_reads_exactly_the_frames_pushed_after_it() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    push(&mut writer, &commit(1));
    push(&mut writer, &commit(2));
    writer.block_starts(5, None);
    push(&mut writer, &commit(3));
    push(&mut writer, &commit(4));
    let entry = entry_after(&path, 0).unwrap().unwrap();
    let mut reader = Reader::at(&path, PLUGIN, &entry).unwrap();
    let mut scratch = Vec::new();
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), Some(commit(3)));
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), Some(commit(4)));
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), None);
    push(&mut writer, &commit(5));
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), Some(commit(5)));
}

/// An entry at a place that falls on a filler (the frame did not fit before the end) is still read from there.
#[test]
fn an_entry_before_a_wrap_reads_across_the_filler() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    let mut scratch = Vec::new();
    // One-word frames up to two words from the end of the ring: a record does not fit there.
    while CAP - writer.written_words() % CAP != 2 {
        push(&mut writer, &Frame::Settled);
    }
    writer.block_starts(7, None);
    push(&mut writer, &commit(1));
    push(&mut writer, &commit(2));
    let entry = entry_after(&path, 0).unwrap().unwrap();
    // The ring has not come around, so the entry is whole; the commits are two words each and the second wraps.
    let mut reader = Reader::at(&path, PLUGIN, &entry).unwrap();
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), Some(commit(1)));
    assert_eq!(reader.next::<Toy>(&mut scratch).unwrap(), Some(commit(2)));
}

#[test]
fn an_entry_whose_position_is_overwritten_is_too_late() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    writer.block_starts(3, None);
    let entry = entry_after(&path, 0).unwrap().unwrap();
    assert_eq!(entry.position, 0);
    while writer.written_words() < CAP - GUARD {
        push(&mut writer, &Frame::Settled);
    }
    assert!(
        Reader::at(&path, PLUGIN, &entry).is_ok(),
        "the position is still whole"
    );
    push(&mut writer, &Frame::Settled);
    assert!(matches!(
        Reader::at(&path, PLUGIN, &entry),
        Err(ReadError::TooLate)
    ));
}

#[test]
fn an_entry_of_another_run_is_refused() {
    let (_dir, path) = dir();
    let mut writer = Writer::create(&path, SMALL, PLUGIN).unwrap();
    writer.block_starts(3, None);
    let entry = entry_after(&path, 0).unwrap().unwrap();
    drop(writer);
    let _again = Writer::create(&path, SMALL, PLUGIN).unwrap();
    assert!(matches!(
        Reader::at(&path, PLUGIN, &entry),
        Err(ReadError::OtherRun)
    ));
}

/// A version 1 ring (the header without the index) is not read, and `create` replaces it.
#[test]
fn a_version_1_ring_is_unsupported_and_replaced_by_create() {
    let (_dir, path) = dir();
    drop(Writer::create(&path, SMALL, PLUGIN).unwrap());
    let mut file = OpenOptions::new().write(true).open(&path).unwrap();
    file.seek(SeekFrom::Start(8)).unwrap();
    file.write_all(&1u64.to_le_bytes()).unwrap();
    drop(file);
    assert!(matches!(
        Reader::open(&path, PLUGIN),
        Err(ReadError::Unsupported)
    ));
    assert!(matches!(
        Reader::attach(&path, PLUGIN),
        Err(ReadError::Unsupported)
    ));
    // A version 1 file as version 1 wrote it: its header, then the data, a different length.
    let old = path.with_extension("v1");
    let mut bytes = vec![0u8; (16 + CAP as usize) * 8];
    bytes[..8].copy_from_slice(b"RISEFEED");
    bytes[8..16].copy_from_slice(&1u64.to_le_bytes());
    bytes[16..24].copy_from_slice(&CAP.to_le_bytes());
    bytes[24..32].copy_from_slice(&5u64.to_le_bytes());
    std::fs::write(&old, bytes).unwrap();
    let mut writer =
        Writer::create(&old, SMALL, PLUGIN).expect("a ring of an older version is replaced");
    push(&mut writer, &commit(1));
    assert!(Reader::open(&old, PLUGIN).is_ok());
    // The file at the same length with an older version in it: begun anew too.
    let mut writer = Writer::create(&path, SMALL, PLUGIN).expect("the same size, an older version");
    push(&mut writer, &commit(1));
    assert!(Reader::open(&path, PLUGIN).is_ok());
}
