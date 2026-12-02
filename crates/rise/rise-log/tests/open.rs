//! The open segment: appending, and what is left after a crash.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, block, meta};
use rise_log::{LogError, OpenSegment, Reader};

fn read_all(dir: &std::path::Path, from: u64, to: u64) -> Vec<rise_log::LoggedBlock> {
    Reader::open(dir)
        .unwrap()
        .blocks(from, to)
        .collect::<Result<_, _>>()
        .unwrap()
}

#[test]
fn appended_blocks_are_read_back_after_reopen() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 5, 9));
    let open = OpenSegment::open(dir.path(), &meta()).unwrap();
    assert_eq!(open.range(), Some((5, 9)));
    assert_eq!(
        read_all(dir.path(), 5, 9),
        (5..=9).map(block).collect::<Vec<_>>()
    );
}

#[test]
fn a_torn_tail_is_cut_off_and_the_rest_kept() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 0, 2));
    let path = dir.path().join("open.rxl");
    let len = std::fs::metadata(&path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 5)
        .unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    assert_eq!(open.range(), Some((0, 1)));
    // The block it belonged to is written again, as the indexer re-applies it.
    open.append(&block(2)).unwrap();
    drop(open);
    assert_eq!(
        read_all(dir.path(), 0, 2),
        (0..=2).map(block).collect::<Vec<_>>()
    );
}

#[test]
fn a_flipped_byte_in_the_last_record_cuts_it_off() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 0, 2));
    let path = dir.path().join("open.rxl");
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 20;
    bytes[last] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(
        OpenSegment::open(dir.path(), &meta()).unwrap().range(),
        Some((0, 1))
    );
}

#[test]
fn a_block_out_of_order_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut open = append(dir.path(), 5, 5);
    assert!(matches!(
        open.append(&block(7)),
        Err(LogError::OutOfOrder {
            expected: 6,
            got: 7
        })
    ));
    assert_eq!(open.range(), Some((5, 5)));
}

#[test]
fn an_open_segment_of_another_chain_or_list_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 0, 1));
    let mut other_chain = meta();
    other_chain.chain_id = 1;
    assert!(matches!(
        OpenSegment::open(dir.path(), &other_chain),
        Err(LogError::Meta { .. })
    ));
    let mut other_list = meta();
    other_list.tracked.pop();
    assert!(matches!(
        OpenSegment::open(dir.path(), &other_list),
        Err(LogError::Meta { .. })
    ));
}

#[test]
fn a_seal_that_stopped_before_removing_the_open_file_is_finished() {
    let dir = tempfile::tempdir().unwrap();
    let open = append(dir.path(), 0, 4);
    let kept = std::fs::read(dir.path().join("open.rxl")).unwrap();
    open.seal(3).unwrap();
    // The crash: the sealed segment is in place and the open file is still there.
    std::fs::write(dir.path().join("open.rxl"), kept).unwrap();
    let open = OpenSegment::open(dir.path(), &meta()).unwrap();
    assert_eq!(open.range(), None);
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(0, 4)]);
}

/// A sealed name that cannot be looked at is not "no sealed segment": the open file is not taken for a live one on
/// the strength of a look that failed, and the open says what the disk said.
#[test]
fn a_sealed_name_that_cannot_be_looked_at_is_an_error_and_the_open_file_stays() {
    let dir = tempfile::tempdir().unwrap();
    drop(append(dir.path(), 0, 4));
    let sealed = rise_log::sealed_path(dir.path(), 0, 4);
    // A link to itself: looking at it fails with ELOOP, which is not "not found".
    std::os::unix::fs::symlink(&sealed, &sealed).unwrap();
    let error = OpenSegment::open(dir.path(), &meta()).unwrap_err();
    assert!(matches!(error, LogError::Io(_)), "{error}");
    assert!(error.to_string().contains("0-4"), "{error}");
    assert!(dir.path().join("open.rxl").exists());
}

/// An open segment of blocks `0..count`, and the file's length after the header and after each record.
fn segment_with_lengths(dir: &std::path::Path, count: u64) -> Vec<u64> {
    let path = dir.join("open.rxl");
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    let mut lengths = vec![std::fs::metadata(&path).unwrap().len()];
    for number in 0..count {
        open.append(&block(number)).unwrap();
        lengths.push(std::fs::metadata(&path).unwrap().len());
    }
    lengths
}

#[test]
fn damage_in_the_middle_is_an_error_and_nothing_is_cut() {
    let dir = tempfile::tempdir().unwrap();
    let lengths = segment_with_lengths(dir.path(), 5);
    let path = dir.path().join("open.rxl");
    let mut bytes = std::fs::read(&path).unwrap();
    // A byte of the second record's body.
    bytes[(lengths[1] + 20) as usize] ^= 1;
    std::fs::write(&path, &bytes).unwrap();
    let error = OpenSegment::open(dir.path(), &meta()).unwrap_err();
    assert!(
        matches!(
            error,
            LogError::DamagedOpen { at, whole_after, .. } if at == lengths[1] && whole_after == lengths[2]
        ),
        "{error}"
    );
    // Three synced blocks follow the damage: they are still there.
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

/// Cutting the file of three records at any length leaves the records whole before the cut and no error: a
/// crash can only tear the last record.
#[test]
fn every_truncation_point_reopens_to_the_whole_records_before_it() {
    let source = tempfile::tempdir().unwrap();
    let lengths = segment_with_lengths(source.path(), 3);
    let bytes = std::fs::read(source.path().join("open.rxl")).unwrap();
    for cut in 0..=bytes.len() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("open.rxl"), &bytes[..cut]).unwrap();
        let open = OpenSegment::open(dir.path(), &meta()).unwrap();
        let whole = lengths[1..]
            .iter()
            .filter(|&&end| end as usize <= cut)
            .count() as u64;
        let want = (whole > 0).then(|| (0, whole - 1));
        assert_eq!(open.range(), want, "cut at {cut} of {}", bytes.len());
    }
}

/// ABI-shaped data: 32-byte words that are zeros but for a small number, so that many four-byte windows read
/// as a length that fits the file.
fn abi_block(number: u64, words: usize) -> rise_log::LoggedBlock {
    let mut b = block(number);
    let data: Vec<u8> = (0..words as u32)
        .flat_map(|k| {
            let mut word = [0u8; 32];
            word[24..28].copy_from_slice(&(k * 256).to_be_bytes());
            word
        })
        .collect();
    b.txs[0].logs[0].data = data.into();
    b
}

/// A damaged record at the start of a large open file is found in bounded time: the search for a whole record
/// after it does not hash a megabyte for every byte that happens to read as a length.
#[test]
fn damage_early_in_a_large_open_file_is_refused_quickly() {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for n in 0..40 {
        open.append(&abi_block(n, 4_000)).unwrap();
    }
    drop(open);
    let path = dir.path().join("open.rxl");
    let mut bytes = std::fs::read(&path).unwrap();
    assert!(bytes.len() > 5_000_000);
    bytes[200] ^= 1;
    std::fs::write(&path, bytes).unwrap();
    let started = std::time::Instant::now();
    let error = OpenSegment::open(dir.path(), &meta()).unwrap_err();
    assert!(matches!(error, LogError::DamagedOpen { .. }), "{error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}
