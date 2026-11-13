//! The open segment: appending, and what is left after a crash.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use common::{append, block, meta};
use risex_log::{LogError, OpenSegment, Reader};

fn read_all(dir: &std::path::Path, from: u64, to: u64) -> Vec<risex_log::LoggedBlock> {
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
