//! The log's readers on arbitrary and damaged bytes (register rows 82, 83): a record, a sealed segment and an
//! open file never panic and never allocate more than a small multiple of what they were given, and damage
//! is an error or a value that writes back to the bytes it was read from. The steps of a seal are crashed at
//! every point and the directory read again: every block is there once.
#![allow(
    clippy::unwrap_used,
    clippy::missing_const_for_fn,
    clippy::type_complexity,
    missing_docs
)]

mod common;

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    fs,
    path::Path,
};

use alloy::primitives::{Address, B256, Bytes, Log, keccak256};
use common::{TRACKED, block, meta};
use proptest::prelude::*;
use rise_log::{
    LogError, LoggedBlock, LoggedLog, LoggedTx, OpenSegment, Reader, decode, encode, write_segment,
};

/// Counts the bytes this thread asks the allocator for, so that a test can say how much a call reserved.
struct Counting;

thread_local! {
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

fn add(bytes: usize) {
    let _ = ASKED.try_with(|asked| asked.set(asked.get().saturating_add(bytes)));
}

// SAFETY: every call is passed to the system allocator unchanged; only a counter is kept.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        add(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// The result of `f` and the bytes it asked the allocator for.
fn asked<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ASKED.with(|asked| asked.set(0));
    let result = f();
    (result, ASKED.with(Cell::get))
}

use rise_source::{Block, TxLogs};

// ---- generated blocks

fn logged_log() -> impl Strategy<Value = LoggedLog> {
    (
        any::<u32>(),
        0..TRACKED.len(),
        prop::collection::vec(any::<[u8; 32]>(), 0..=5),
        prop::collection::vec(any::<u8>(), 0..40),
    )
        .prop_map(|(log_index, which, topics, data)| LoggedLog {
            log_index,
            address: TRACKED[which],
            topics: topics.into_iter().map(B256::from).collect(),
            data: Bytes::from(data),
        })
}

fn logged_block() -> impl Strategy<Value = LoggedBlock> {
    let tx = (
        any::<u32>(),
        any::<[u8; 32]>(),
        any::<[u8; 20]>(),
        prop::collection::vec(logged_log(), 0..4),
    )
        .prop_map(|(tx_index, hash, from, logs)| LoggedTx {
            tx_index,
            tx_hash: B256::from(hash),
            from: Address::from(from),
            logs,
        });
    (
        any::<u64>(),
        any::<[u8; 32]>(),
        any::<u64>(),
        prop::collection::vec(tx, 0..4),
    )
        .prop_map(|(number, hash, timestamp, txs)| LoggedBlock {
            number,
            hash: B256::from(hash),
            timestamp,
            txs,
        })
}

fn encoded(block: &LoggedBlock) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode(block, &TRACKED, &mut bytes).unwrap();
    bytes
}

/// What a decoder may ask for: the input, a small multiple of it and a little more.
fn within(asked: usize, input: usize) -> bool {
    asked <= 16 * input + 4096
}

/// [`within`] for what goes through zstd, whose decoder holds a window and buffers of its own (about 150 KiB)
/// whatever the input: still nowhere near what a damaged length can claim.
fn within_zstd(asked: usize, input: usize) -> bool {
    asked <= 16 * input + 512 * 1024
}

// ---- the record

proptest! {
    #[test]
    fn a_record_decodes_to_the_block_it_was_encoded_from(block in logged_block()) {
        prop_assert_eq!(decode(&encoded(&block), &TRACKED).unwrap(), block);
    }

    #[test]
    fn arbitrary_bytes_never_panic_and_never_reserve_much(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
    ) {
        let (_, reserved) = asked(|| decode(&bytes, &TRACKED));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
    }

    /// A header that claims counts the bytes cannot hold: the reservation follows the bytes, not the claim.
    #[test]
    fn a_count_that_claims_more_than_the_bytes_hold_reserves_nothing_like_it(
        transactions in any::<u32>(),
        logs in any::<u16>(),
        tail in prop::collection::vec(any::<u8>(), 0..200),
    ) {
        let mut bytes = vec![7; 48];
        bytes.extend_from_slice(&transactions.to_le_bytes());
        bytes.extend_from_slice(&tail);
        let (_, reserved) = asked(|| decode(&bytes, &TRACKED));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
        // The same for the count of logs of the first transaction.
        let mut bytes = vec![7; 48];
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&[9; 4 + 32 + 20]);
        bytes.extend_from_slice(&logs.to_le_bytes());
        bytes.extend_from_slice(&tail);
        let (_, reserved) = asked(|| decode(&bytes, &TRACKED));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
    }

    /// One byte changed, one removed, one added or the tail cut: an error, or a record that writes back to
    /// the very bytes read.
    #[test]
    fn a_damaged_record_is_an_error_or_writes_back_to_what_was_read(
        block in logged_block(),
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..4u8,
    ) {
        let mut bytes = encoded(&block);
        let at = at.index(bytes.len());
        match kind {
            0 => bytes[at] ^= flip,
            1 => { bytes.remove(at); }
            2 => bytes.insert(at, flip),
            _ => bytes.truncate(at),
        }
        let (result, reserved) = asked(|| decode(&bytes, &TRACKED));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
        if let Ok(read) = result {
            prop_assert_eq!(encoded(&read), bytes);
        }
    }
}

// ---- from a block of the source

proptest! {
    /// A log's index counts from the transaction's first, which a node can put anywhere in 32 bits: the
    /// logs are kept, with an index that does not wrap, or refused, and nothing panics.
    #[test]
    fn a_transaction_that_starts_near_the_top_of_the_log_indexes_does_not_panic(
        first in prop_oneof![Just(u32::MAX), Just(u32::MAX - 1), Just(u32::MAX - 3), any::<u32>()],
        logs in 0..5usize,
    ) {
        let block = Block {
            parent_hash: None,
            number: 1,
            hash: B256::ZERO,
            timestamp: 1,
            txs: vec![TxLogs {
                tx_index: 0,
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                first_log_index: first,
                logs: (0..logs)
                    .map(|_| Log::new_unchecked(TRACKED[0], vec![], Bytes::new()))
                    .collect(),
            }],
        };
        let stored = LoggedBlock::from_block(&block, &TRACKED);
        prop_assert_eq!(stored.txs.len(), usize::from(logs > 0));
        for tx in &stored.txs {
            prop_assert_eq!(tx.logs.first().map(|l| l.log_index), Some(first));
        }
    }
}

// ---- a sealed segment

/// The bytes of the sealed segment of blocks 5 to 14, written once.
fn sealed_bytes() -> Vec<u8> {
    static BYTES: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    BYTES
        .get_or_init(|| {
            let dir = tempfile::tempdir().unwrap();
            let blocks: Vec<_> = (5..=14).map(block).collect();
            let path = write_segment(dir.path(), &meta(), &blocks, 3).unwrap();
            fs::read(path).unwrap()
        })
        .clone()
}

/// The file of a sealed segment with the field at `offset` (past the header) set to `value`, and its
/// checksum made right again: the damage a bit flip cannot do, since it fails the checksum.
fn sealed_with(dir: &Path, field: usize, value: u64) -> std::path::PathBuf {
    let blocks: Vec<_> = (5..=14).map(block).collect();
    let path = write_segment(dir, &meta(), &blocks, 3).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    let header = 4 + 2 + 8 + 1 + meta().contracts.len() + 2 + 20 * TRACKED.len();
    let at = header + 8 * field;
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    let end = bytes.len() - 32;
    let check = keccak256(&bytes[..end]);
    bytes[end..].copy_from_slice(check.as_slice());
    fs::write(&path, &bytes).unwrap();
    path
}

#[test]
fn a_raw_length_the_file_claims_is_not_reserved_whole() {
    // Field 2 of the four after the header is the raw length.
    for claimed in [1u64 << 34, 1 << 40, 1 << 62, u64::MAX] {
        let dir = tempfile::tempdir().unwrap();
        let path = sealed_with(dir.path(), 2, claimed);
        let size = fs::metadata(&path).unwrap().len() as usize;
        let (blocks, reserved) = asked(|| {
            Reader::open(dir.path())
                .unwrap()
                .blocks(5, 14)
                .collect::<Result<Vec<_>, _>>()
        });
        assert!(
            blocks.is_err(),
            "a raw length of {claimed} is not the segment's"
        );
        assert!(
            within_zstd(reserved, size),
            "a raw length of {claimed}: {reserved} bytes reserved for a file of {size}"
        );
    }
}

#[test]
fn a_sealed_segment_with_a_wrong_length_field_is_an_error() {
    for (field, value) in [
        (2, 0),
        (2, 1),
        (3, 0),
        (3, u64::MAX),
        (0, u64::MAX),
        (1, u64::MAX),
    ] {
        let dir = tempfile::tempdir().unwrap();
        sealed_with(dir.path(), field, value);
        let read = Reader::open(dir.path())
            .and_then(|reader| reader.blocks(5, 14).collect::<Result<Vec<_>, _>>());
        assert!(read.is_err(), "field {field} set to {value} was read");
    }
}

proptest! {
    #[test]
    fn a_sealed_segment_damaged_anywhere_is_an_error_or_the_same_blocks(
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..3u8,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let blocks: Vec<_> = (5..=14).map(block).collect();
        let path = dir.path().join("segments/5-14.rxl");
        fs::create_dir_all(dir.path().join("segments")).unwrap();
        let mut bytes = sealed_bytes();
        let at = at.index(bytes.len());
        match kind {
            0 => bytes[at] ^= flip,
            1 => { bytes.remove(at); }
            _ => bytes.truncate(at),
        }
        fs::write(&path, &bytes).unwrap();
        let (read, reserved) = asked(|| {
            Reader::open(dir.path())
                .and_then(|reader| reader.blocks(5, 14).collect::<Result<Vec<_>, _>>())
        });
        prop_assert!(within_zstd(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
        if let Ok(read) = read {
            prop_assert_eq!(read, blocks);
        }
    }
}

// ---- the open file

/// The bytes of an open segment: the header and one framed record per block. Built once per set of blocks: a
/// write syncs, and a property runs it for every case.
fn open_file(blocks: &[LoggedBlock]) -> Vec<u8> {
    static CACHE: std::sync::Mutex<Vec<(Vec<LoggedBlock>, Vec<u8>)>> =
        std::sync::Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap();
    if let Some((_, bytes)) = cache.iter().find(|(known, _)| known == blocks) {
        return bytes.clone();
    }
    let bytes = open_file_uncached(blocks);
    cache.push((blocks.to_vec(), bytes.clone()));
    bytes
}

fn open_file_uncached(blocks: &[LoggedBlock]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for block in blocks {
        open.append(block).unwrap();
    }
    fs::read(dir.path().join("open.rxl")).unwrap()
}

/// A framed record, as the open file holds it.
fn frame(block: &LoggedBlock) -> Vec<u8> {
    let record = encoded(block);
    let mut out = (record.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&keccak256(&record)[..4]);
    out.extend_from_slice(&record);
    out
}

/// Where a framed record's block number is: after the length and the check.
const FRAME_NUMBER: std::ops::Range<usize> = 8..16;

fn header_of_open(file: &[u8]) -> usize {
    // The bytes before the first record: what an empty open segment is.
    open_file(&[]).len().min(file.len())
}

/// The framed record of block 0 renumbered: `block(n)` adds to `n`, which the largest number cannot take.
fn frame_numbered(number: u64) -> Vec<u8> {
    let mut record = encoded(&block(0));
    record[..8].copy_from_slice(&number.to_le_bytes());
    let mut out = (record.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&keccak256(&record)[..4]);
    out.extend_from_slice(&record);
    out
}

#[test]
fn a_block_numbered_u64_max_followed_by_another_record_is_damage_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = open_file(&[]);
    file.extend(frame_numbered(u64::MAX));
    file.extend(frame_numbered(0));
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    assert!(OpenSegment::open(dir.path(), &meta()).is_err());
    // A reader of the same directory says the same.
    assert!(Reader::open(dir.path()).is_err());
}

/// A crash leaves the last record with its length and not its number. The writer cuts it as a torn tail, so
/// a reader lists the blocks before it, as it would with any other torn tail; a whole record out of
/// sequence is damage.
#[test]
fn a_last_record_torn_in_its_number_ends_the_list_and_a_whole_one_out_of_order_is_damage() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    let mut file = open_file(&(0..3).map(block).collect::<Vec<_>>());
    let mut torn = frame(&block(3));
    torn[FRAME_NUMBER].fill(0);
    file.extend(&torn);
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(0, 2)]);
    assert_eq!(
        OpenSegment::open(dir.path(), &meta()).unwrap().range(),
        Some((0, 2))
    );

    let mut file = open_file(&(0..3).map(block).collect::<Vec<_>>());
    file.extend(frame_numbered(9));
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    assert!(Reader::open(dir.path()).is_err());
}

/// A torn record that does not end the file, with nothing whole after it (zeros where the device had not
/// yet written): the writer cuts it, so a reader lists the blocks before it.
#[test]
fn a_torn_record_followed_by_nothing_whole_ends_the_list_as_the_writer_cuts_it() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    let mut file = open_file(&(0..3).map(block).collect::<Vec<_>>());
    let mut torn = frame(&block(3));
    torn[FRAME_NUMBER].fill(0);
    file.extend(&torn);
    file.extend([0; 100]);
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    assert_eq!(Reader::open(dir.path()).unwrap().coverage(), [(0, 2)]);
    let open = OpenSegment::open(dir.path(), &meta()).unwrap();
    assert_eq!(open.range(), Some((0, 2)));
}

/// A length field damaged in the middle of the file, with whole records after it: the writer refuses the
/// file, and a reader must not list the blocks before it as if the rest were not there.
#[test]
fn a_damaged_length_in_the_middle_is_an_error_for_a_reader_as_it_is_for_the_writer() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    let blocks: Vec<_> = (0..10).map(block).collect();
    let mut file = open_file(&blocks);
    let at = header_of_open(&file) + blocks[..5].iter().map(|b| frame(b).len()).sum::<usize>();
    file[at..at + 4].copy_from_slice(&0x00ff_ffffu32.to_le_bytes());
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    assert!(OpenSegment::open(dir.path(), &meta()).is_err());
    assert!(Reader::open(dir.path()).is_err());
}

#[test]
fn nothing_can_be_appended_after_a_block_numbered_u64_max() {
    let dir = tempfile::tempdir().unwrap();
    let mut file = open_file(&[]);
    file.extend(frame_numbered(u64::MAX));
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    // Whether it opens or not, appending after it is an error, not an overflow.
    if let Ok(mut open) = OpenSegment::open(dir.path(), &meta()) {
        assert!(open.append(&block(0)).is_err());
    }
}

#[test]
fn a_block_numbered_u64_max_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    let last = LoggedBlock {
        number: u64::MAX,
        ..block(0)
    };
    assert!(
        open.append(&last).is_err(),
        "a first block numbered u64::MAX"
    );
    assert!(write_segment(dir.path(), &meta(), &[last.clone(), last], 3).is_err());
}

#[test]
fn a_range_that_ends_at_u64_max_ends_after_the_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("segments");
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("5-14.rxl"), sealed_bytes()).unwrap();
    let read: Vec<_> = Reader::open(dir.path())
        .unwrap()
        .blocks(5, u64::MAX)
        .take(50)
        .collect();
    // Ten blocks, then the gap at 15, and nothing after the error.
    assert_eq!(
        read.len(),
        11,
        "{:?}",
        read.iter().skip(10).take(3).collect::<Vec<_>>()
    );
    assert!(read[10].is_err());
}

proptest! {
    /// The file cut at any length is what a crash leaves: it opens, holds the whole records before the cut and
    /// nothing else, and takes the next block.
    #[test]
    fn an_open_file_cut_anywhere_keeps_its_whole_records(cut in 0usize..2_000) {
        let blocks: Vec<_> = (5..=8).map(block).collect();
        let file = open_file(&blocks);
        let cut = cut % (file.len() + 1);
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("segments")).unwrap();
        fs::write(dir.path().join("open.rxl"), &file[..cut]).unwrap();
        let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
        let whole = blocks
            .iter()
            .scan(header_of_open(&file), |end, b| {
                *end += frame(b).len();
                Some(*end)
            })
            .filter(|end| *end <= cut)
            .count() as u64;
        prop_assert_eq!(open.range(), (whole > 0).then(|| (5, 4 + whole)));
        let next = block(5 + whole);
        open.append(&next).unwrap();
        drop(open);
        let read: Vec<_> = Reader::open(dir.path())
            .unwrap()
            .blocks(5, 5 + whole)
            .collect::<Result<_, _>>()
            .unwrap();
        prop_assert_eq!(read, (5..=5 + whole).map(block).collect::<Vec<_>>());
    }

    /// One byte of a record changed: an error, or the blocks read are a prefix of what was written. (The
    /// header has no checksum of its own: see the test of the header below.)
    #[test]
    fn an_open_file_with_a_changed_record_byte_is_an_error_or_a_prefix(
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
    ) {
        let blocks: Vec<_> = (5..=8).map(block).collect();
        let mut file = open_file(&blocks);
        let header = header_of_open(&file);
        let at = header + at.index(file.len() - header);
        file[at] ^= flip;
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("segments")).unwrap();
        fs::write(dir.path().join("open.rxl"), &file).unwrap();
        let Ok(reader) = Reader::open(dir.path()) else { return Ok(()) };
        let Some((first, last)) = reader.coverage().first().copied() else { return Ok(()) };
        let read: Vec<_> = reader.blocks(first, last).collect::<Result<_, _>>().unwrap_or_default();
        prop_assert!(blocks.starts_with(&read), "{read:?}");
    }
}

/// The open file's header holds the tracked contracts and has no checksum of its own, so a reader cannot tell
/// a flipped byte in it from the truth; the writer holds the list it expects and refuses the file. (A sealed
/// segment's checksum covers its header.) A finding recorded in `docs/audit/2026-11-types-and-proofs.md`, not
/// one a reader can close without changing the format.
#[test]
fn a_changed_byte_in_the_header_of_the_open_file_is_refused_by_the_writer() {
    let file = open_file(&[block(5)]);
    for at in 0..header_of_open(&file) {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("segments")).unwrap();
        let mut changed = file.clone();
        changed[at] ^= 1;
        fs::write(dir.path().join("open.rxl"), &changed).unwrap();
        assert!(
            OpenSegment::open(dir.path(), &meta()).is_err(),
            "byte {at} of the header was changed and the writer opened the file"
        );
    }
}

// ---- a seal, crashed at every step

/// What `seal` does to a directory, in order: a temporary file written and synced, renamed into place, the
/// open file removed. A crash leaves the directory as after one of its steps, or part way through the write.
#[test]
fn a_seal_crashed_at_any_step_loses_no_block_and_repeats_none() {
    let blocks: Vec<_> = (5..=14).map(block).collect();
    let (before, sealed) = {
        let dir = tempfile::tempdir().unwrap();
        let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
        for b in &blocks {
            open.append(b).unwrap();
        }
        let before = fs::read(dir.path().join("open.rxl")).unwrap();
        open.seal(3).unwrap();
        (
            before,
            fs::read(dir.path().join("segments/5-14.rxl")).unwrap(),
        )
    };
    // Every directory a crash can leave: the open file with a part of the temporary one (none, some, all),
    // with the sealed file as well, and with the sealed file alone.
    let mut states: Vec<(String, Option<&[u8]>, Option<Vec<u8>>, Option<&[u8]>)> = vec![
        ("before".into(), Some(&before), None, None),
        ("renamed".into(), Some(&before), None, Some(&sealed)),
        ("done".into(), None, None, Some(&sealed)),
    ];
    for part in (0..=sealed.len()).step_by(97).chain([sealed.len()]) {
        states.push((
            format!("{part} bytes of the temporary file"),
            Some(&before),
            Some(sealed[..part].to_vec()),
            None,
        ));
    }
    for (name, open, tmp, done) in &states {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("segments")).unwrap();
        if let Some(open) = open {
            fs::write(dir.path().join("open.rxl"), open).unwrap();
        }
        if let Some(tmp) = tmp {
            fs::write(dir.path().join("segments/5-14.rxl.1-0.tmp"), tmp).unwrap();
        }
        if let Some(done) = done {
            fs::write(dir.path().join("segments/5-14.rxl"), done).unwrap();
        }
        // A reader of the directory as the crash left it.
        let read: Vec<_> = Reader::open(dir.path())
            .unwrap()
            .blocks(5, 14)
            .collect::<Result<_, _>>()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(read, blocks, "{name}: read before the writer is back");
        // The writer comes back, and the log goes on.
        let mut open =
            OpenSegment::open(dir.path(), &meta()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let next = open.range().map_or(15, |(_, last)| last + 1);
        open.append(&block(next)).unwrap();
        drop(open);
        let all: Vec<_> = Reader::open(dir.path())
            .unwrap()
            .blocks(5, next)
            .collect::<Result<_, _>>()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(
            all,
            (5..=next).map(block).collect::<Vec<_>>(),
            "{name}: after the writer is back"
        );
    }
}

/// Listing an open file reads its frames and its last record, not the whole file: the server lists on every
/// refresh, and the file is up to 150 MB.
#[test]
fn listing_a_large_open_file_does_not_read_it_whole() {
    let dir = tempfile::tempdir().unwrap();
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for n in 0..40 {
        let mut b = block(n);
        b.txs[0].logs[0].data = vec![n as u8; 100_000].into();
        open.append(&b).unwrap();
    }
    drop(open);
    let size = fs::metadata(dir.path().join("open.rxl")).unwrap().len() as usize;
    let (reader, reserved) = asked(|| Reader::open(dir.path()).unwrap());
    assert_eq!(reader.coverage(), [(0, 39)]);
    assert!(
        reserved < size / 10,
        "{reserved} bytes for a file of {size}"
    );
}

/// An open file that is empty (created, not yet written) or missing holds no blocks: the readers do not fail
/// on it, as the writer does not.
#[test]
fn an_empty_or_missing_open_file_lists_no_blocks() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    assert!(Reader::open(dir.path()).unwrap().coverage().is_empty());
    fs::write(dir.path().join("open.rxl"), b"").unwrap();
    assert!(Reader::open(dir.path()).unwrap().coverage().is_empty());
    fs::write(dir.path().join("open.rxl"), b"RXL").unwrap();
    assert!(Reader::open(dir.path()).unwrap().coverage().is_empty());
}

/// The open file is cut inside its header after the listing saw it whole (the writer started it again): the read
/// is an error that names the header, and nothing follows it. Not a read of bytes that are no header.
#[test]
fn an_open_file_cut_inside_its_header_after_it_was_listed_is_an_error_when_read() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("segments")).unwrap();
    let open = dir.path().join("open.rxl");
    fs::write(&open, open_file(&(5..=7).map(block).collect::<Vec<_>>())).unwrap();
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(5, 7)]);
    fs::write(&open, b"RXL").unwrap();
    let mut read = reader.blocks(5, 7);
    let error = read.next().unwrap().unwrap_err();
    assert!(
        matches!(&error, LogError::Damaged { path, why } if path == &open && why == "the header is cut short"),
        "{error:?}"
    );
    assert!(read.next().is_none());
}

/// A read that starts late in a segment does not build the blocks before it: the blocks of the whole range ask
/// the allocator for at least half of their data more than the last block alone does. A sealed segment has
/// no record lengths in its head, so its earlier records are walked, not built; an open one's are skipped.
#[test]
fn a_read_that_starts_late_builds_only_the_blocks_it_returns() {
    const BLOCKS: u64 = 20;
    const DATA: usize = 20_000;
    let heavy = |n: u64| {
        let mut b = block(n);
        b.txs[0].logs[0].data = vec![n as u8; DATA].into();
        b
    };
    let sealed = tempfile::tempdir().unwrap();
    let blocks: Vec<_> = (0..BLOCKS).map(heavy).collect();
    write_segment(sealed.path(), &meta(), &blocks, 3).unwrap();
    let open = tempfile::tempdir().unwrap();
    let mut file = OpenSegment::open(open.path(), &meta()).unwrap();
    for b in &blocks {
        file.append(b).unwrap();
    }
    drop(file);
    // Both kinds are measured before one is asserted, so that a failure shows each.
    let mut short = Vec::new();
    for (kind, dir) in [("sealed", &sealed), ("open", &open)] {
        let reader = Reader::open(dir.path()).unwrap();
        let (last, one) = asked(|| {
            reader
                .blocks(BLOCKS - 1, BLOCKS - 1)
                .collect::<Result<Vec<_>, _>>()
        });
        assert_eq!(last.unwrap(), [heavy(BLOCKS - 1)], "{kind}");
        let (_, all) = asked(|| reader.blocks(0, BLOCKS - 1).collect::<Vec<_>>());
        let data = BLOCKS as usize * DATA;
        if all < one + data / 2 {
            short.push(format!(
                "{kind}: the last block asked for {one} bytes, the whole range {all}, its data is {data}"
            ));
        }
    }
    assert!(short.is_empty(), "{}", short.join("; "));
}

/// An open file of `blocks` written at once (an `append` syncs, and a thousand of them would be felt).
fn open_written(dir: &Path, blocks: &[LoggedBlock]) -> Vec<u8> {
    let mut file = open_file(&[]);
    for b in blocks {
        file.extend(frame(b));
    }
    fs::create_dir_all(dir.join("segments")).unwrap();
    fs::write(dir.join("open.rxl"), &file).unwrap();
    file
}

/// A read of the last block of an open file reads the header, the frames and that one record: it does not read
/// the file whole, as listing does not.
#[test]
fn a_read_of_the_last_block_of_a_large_open_file_does_not_read_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocks: Vec<_> = (0..1_000)
        .map(|n| {
            let mut b = block(n);
            b.txs[0].logs[0].data = vec![n as u8; 1_000].into();
            b
        })
        .collect();
    let size = open_written(dir.path(), &blocks).len();
    let reader = Reader::open(dir.path()).unwrap();
    let (read, reserved) = asked(|| reader.blocks(999, 999).collect::<Result<Vec<_>, _>>());
    assert_eq!(read.unwrap(), [blocks[999].clone()]);
    assert!(
        reserved < size / 10,
        "{reserved} bytes for a read of one block of a file of {size}"
    );
}

/// A record is hashed when it is returned, not when it is passed: a changed record is an error for the read
/// that returns it and no more than that for the reads of the records after it.
#[test]
fn a_changed_record_is_an_error_where_it_is_returned_and_not_where_it_is_passed() {
    let dir = tempfile::tempdir().unwrap();
    let blocks: Vec<_> = (0..10).map(block).collect();
    let mut file = open_written(dir.path(), &blocks);
    // The last byte of block 3's record.
    let at = header_of_open(&file) + blocks[..4].iter().map(|b| frame(b).len()).sum::<usize>() - 1;
    file[at] ^= 1;
    fs::write(dir.path().join("open.rxl"), &file).unwrap();
    let reader = Reader::open(dir.path()).unwrap();
    assert_eq!(reader.coverage(), [(0, 9)]);

    let after: Vec<_> = reader.blocks(4, 9).collect::<Result<_, _>>().unwrap();
    assert_eq!(after, blocks[4..]);
    let through: Vec<_> = reader.blocks(0, 9).collect();
    assert_eq!(through.len(), 4, "three blocks, the error, and no more");
    assert!(through[..3].iter().all(Result::is_ok));
    assert!(through[3].is_err());
    let err = reader.blocks(3, 3).next().unwrap().unwrap_err();
    assert!(matches!(err, LogError::Damaged { .. }), "{err}");
}

/// What a listing saw is not what a read finds if the file changed between them: a frame that runs past the
/// end, or a record out of sequence, is damage, not a block.
#[test]
fn an_open_file_changed_since_it_was_listed_is_damage_where_a_read_meets_it() {
    let dir = tempfile::tempdir().unwrap();
    let blocks: Vec<_> = (0..10).map(block).collect();
    let file = open_written(dir.path(), &blocks);
    let reader = Reader::open(dir.path()).unwrap();
    let cut =
        header_of_open(&file) + blocks[..6].iter().map(|b| frame(b).len()).sum::<usize>() + 20;
    fs::write(dir.path().join("open.rxl"), &file[..cut]).unwrap();
    let read: Vec<_> = reader.blocks(0, 9).collect();
    assert_eq!(read.len(), 7, "six blocks, then the error");
    assert!(
        matches!(read[6], Err(LogError::Damaged { .. })),
        "{:?}",
        read[6]
    );
    // The same file met by the walk that passes records, not the read that returns one.
    let err = reader.blocks(8, 8).next().unwrap().unwrap_err();
    assert!(matches!(err, LogError::Damaged { .. }), "{err}");

    let mut changed = open_file(&blocks[..4]);
    changed.extend(frame_numbered(7));
    for b in &blocks[5..] {
        changed.extend(frame(b));
    }
    fs::write(dir.path().join("open.rxl"), &changed).unwrap();
    let err = reader.blocks(4, 4).next().unwrap().unwrap_err();
    assert!(matches!(err, LogError::Damaged { .. }), "{err}");
    assert!(err.to_string().contains("expected 4"), "{err}");
    // The renumbered frame is passed, not returned: the walk meets it.
    let err = reader.blocks(5, 5).next().unwrap().unwrap_err();
    assert!(matches!(err, LogError::Damaged { .. }), "{err}");
    assert!(err.to_string().contains("expected 4"), "{err}");
}
