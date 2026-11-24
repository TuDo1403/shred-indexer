//! The snapshot decoder on arbitrary and damaged bytes (register row 83): a snapshot with any one byte
//! changed, removed or added, or cut short, is never read as a state; arbitrary bytes and a body that is
//! garbage under a right checksum are errors, not panics, and reserve no more than a small multiple of the
//! file.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use alloy::primitives::{B256, keccak256};
use proptest::prelude::*;
use risex_state::{reducer_version, state::State};
use risex_store::{Header, StoreError};

fn encode(
    chain_id: u64,
    block: u64,
    hash: B256,
    timestamp: u64,
    state: &State,
) -> Result<(Header, Vec<u8>), StoreError> {
    risex_store::encode(&reducer_version(), chain_id, block, hash, timestamp, state)
}

fn decode(bytes: &[u8]) -> Result<(Header, State), StoreError> {
    risex_store::decode(bytes, &reducer_version())
}

/// Counts the bytes this thread asks the allocator for.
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

fn asked<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ASKED.with(|asked| asked.set(0));
    let result = f();
    (result, ASKED.with(Cell::get))
}

/// A file read into a state holds more than the file: the state's maps and vectors. A garbage one is
/// bounded by what the file can hold.
fn within(asked: usize, input: usize) -> bool {
    asked <= 64 * input + 64 * 1024
}

/// A valid snapshot, and the header it carries.
fn snapshot() -> (Header, Vec<u8>) {
    static FILE: std::sync::OnceLock<(Header, Vec<u8>)> = std::sync::OnceLock::new();
    FILE.get_or_init(|| {
        encode(
            4153,
            7,
            B256::repeat_byte(7),
            99,
            &risex_state::fixture::sample(),
        )
        .unwrap()
    })
    .clone()
}

/// A file with this header and body, its checksum right: what damage past the checksum looks like.
fn file_with_body(body: &[u8]) -> Vec<u8> {
    let (mut header, _) = snapshot();
    header.checksum = B256::ZERO;
    let config = bincode::config::standard();
    let mut hashed = bincode::serde::encode_to_vec(&header, config).unwrap();
    hashed.extend_from_slice(body);
    header.checksum = keccak256(&hashed);
    // `checksum` is a Keccak256 over the header with a zero checksum and the body: the same bytes as hashed.
    let encoded = bincode::serde::encode_to_vec(&header, config).unwrap();
    let mut bytes = (encoded.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(&encoded);
    bytes.extend_from_slice(body);
    bytes
}

/// The body of the valid snapshot: the bytes after its length and its header.
fn body() -> Vec<u8> {
    let (header, bytes) = snapshot();
    let header_len = bincode::serde::encode_to_vec(&header, bincode::config::standard())
        .unwrap()
        .len();
    bytes[4 + header_len..].to_vec()
}

#[test]
fn the_file_this_builds_is_the_file_the_decoder_reads() {
    // The construction of `file_with_body` is right, or the garbage tests below prove nothing: the real body
    // under it reads as the real state.
    let (header, _) = snapshot();
    let (read, state) = decode(&file_with_body(&body())).unwrap();
    assert_eq!(read, header);
    assert_eq!(state, risex_state::fixture::sample());
}

proptest! {
    /// One byte changed, removed or added, or the file cut: never a state.
    #[test]
    fn a_damaged_snapshot_is_never_read(
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..4u8,
    ) {
        let (_, mut bytes) = snapshot();
        let at = at.index(bytes.len());
        match kind {
            0 => bytes[at] ^= flip,
            1 => { bytes.remove(at); }
            2 => bytes.insert(at, flip),
            _ => bytes.truncate(at),
        }
        let (read, reserved) = asked(|| decode(&bytes));
        prop_assert!(read.is_err(), "kind {kind} at {at} was read");
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
    }

    #[test]
    fn arbitrary_bytes_are_an_error_and_reserve_little(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
    ) {
        let (read, reserved) = asked(|| decode(&bytes));
        prop_assert!(read.is_err());
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
    }

    /// The real body with one byte changed, removed or added and the checksum made right again, so that the
    /// state's decoder sees it: it may read another state or fail, but it does not panic, and a length it now
    /// claims reserves what serde's cautious preallocation allows (a megabyte a container, so a few
    /// megabytes for this file, 2.1 MB at the worst case found: not what the length says).
    #[test]
    fn a_damaged_body_under_a_right_checksum_never_panics_and_reserves_a_bounded_amount(
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..3u8,
    ) {
        let mut body = body();
        let at = at.index(body.len());
        match kind {
            0 => body[at] ^= flip,
            1 => { body.remove(at); }
            _ => body.insert(at, flip),
        }
        let bytes = file_with_body(&body);
        let (_, reserved) = asked(|| decode(&bytes));
        prop_assert!(reserved <= 32 * 1024 * 1024, "{reserved} bytes for {}", bytes.len());
    }

    /// A header the writer made with a right checksum over a body that is garbage: an error, and what the
    /// file claims is not reserved.
    #[test]
    fn a_garbage_body_under_a_right_checksum_is_an_error_and_reserves_little(
        body in prop::collection::vec(any::<u8>(), 0..300),
    ) {
        let bytes = file_with_body(&body);
        let (read, reserved) = asked(|| decode(&bytes));
        prop_assert!(read.is_err());
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
    }
}
