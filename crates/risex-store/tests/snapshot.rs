//! The snapshot file: what `write` stores, `read` returns, and what `read` refuses.

#![allow(missing_docs, clippy::unwrap_used)]

use std::{collections::VecDeque, fs, path::Path};

use alloy::primitives::{Address, B256, I256, U256};
use risex_state::{
    book::{Book, Level, Order, Segment},
    gaps::Gaps,
    ids::{RestingOrderId, Side},
    position::{MarginMode, Position},
    state::{Contracts, Funding, Market, State},
};
use risex_store::{Header, SCHEMA_VERSION, StoreError, read, reducer_version, write};

const TOKEN: Address = Address::repeat_byte(0x70);
const HASH: B256 = B256::repeat_byte(0xb1);

const fn contracts() -> Contracts {
    Contracts {
        perps_manager: Address::repeat_byte(1),
        orders_manager: Address::repeat_byte(2),
        collateral_manager: Address::repeat_byte(3),
        fee_manager: Address::repeat_byte(4),
        funding: Address::repeat_byte(5),
        account_registry: Address::repeat_byte(6),
        oracle: Address::repeat_byte(7),
        stork: Address::repeat_byte(8),
    }
}

/// One of everything the state holds.
fn state() -> State {
    let mut state = State::new(contracts());
    state.set_market(
        2,
        Market {
            step_size: 1_000,
            step_price: 10,
            max_leverage: 20,
            maintenance_margin_factor: U256::from(40),
            quote_token: TOKEN,
            open_interest: 77,
            funding: Funding {
                accumulated: -5,
                current_rate: 3,
                last_updated_at: 1_700_000_000,
            },
        },
    );
    state.register(Address::repeat_byte(0xaa), 9);
    state.set_token_decimals(TOKEN, 6);
    state.set_position(
        2,
        9,
        Position {
            size: -4,
            quote: 400,
            last_funding: -5,
            leverage: 7,
            margin_mode: MarginMode::Isolated,
            isolated_balance: 12,
        },
    );
    state.set_balance(TOKEN, 9, I256::try_from(-123).unwrap());
    let id = RestingOrderId::new(Side::Sell, 9, 3);
    let mut book = Book::new(1_000, 10, 41);
    book.seed_level(
        500,
        Level {
            entries: vec![0, id.0],
            claimable: 6,
            settled: 1,
            segment_head: 2,
            segment_offset: 1,
            segments: VecDeque::from([Segment {
                size_steps: 5,
                match_seq: 41,
                funding: -5,
                taker_fee_ppm: Some(450),
            }]),
        },
        &[(
            id,
            Order {
                size_steps: 8,
                filled_steps: 1,
                claimed: 2,
                fee_ppm: -10,
                tick: 500,
                seq_id: 2,
                reduce_only: true,
            },
        )],
    )
    .unwrap();
    state.set_book(2, book);
    let feed = state.oracle_mut().feed_mut(B256::repeat_byte(0xfe));
    feed.stork_value = I256::try_from(-9).unwrap();
    feed.fallback_price = U256::from(3);
    state.oracle_mut().market_mut(2).index_feed = Some(B256::repeat_byte(0xfe));
    state.seed_gaps(2, 9, Gaps { bid: 1, ask: 2 });
    state.set_gaps_complete(2);
    state.begin_block(1_700_000_123);
    state
}

fn written(dir: &Path) -> (std::path::PathBuf, Header) {
    let path = dir.join("s.snap");
    let header = write(&path, 4153, 100, HASH, 1_700_000_123, &state()).unwrap();
    (path, header)
}

/// The header and the body of a snapshot file.
fn split(bytes: &[u8]) -> (Header, &[u8]) {
    let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (header, _): (Header, usize) =
        bincode::serde::decode_from_slice(&bytes[4..4 + len], bincode::config::standard()).unwrap();
    (header, &bytes[4 + len..])
}

/// A snapshot file with this header and body.
fn join(header: &Header, body: &[u8]) -> Vec<u8> {
    let header = bincode::serde::encode_to_vec(header, bincode::config::standard()).unwrap();
    [&(header.len() as u32).to_le_bytes(), &header[..], body].concat()
}

#[test]
fn round_trip_preserves_the_state() {
    let dir = tempfile::tempdir().unwrap();
    let (path, header) = written(dir.path());
    let (read_header, read_state) = read(&path).unwrap();
    assert_eq!(read_state, state());
    assert_eq!(read_header, header);
    assert_eq!(
        (
            header.schema,
            header.chain_id,
            header.block,
            header.block_hash,
            header.timestamp
        ),
        (SCHEMA_VERSION, 4153, 100, HASH, 1_700_000_123)
    );
    assert_eq!(header.reducer, reducer_version());
}

#[test]
fn flipped_body_byte_fails_the_checksum() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let mut bytes = fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(read(&path), Err(StoreError::Checksum)));
}

#[test]
fn other_reducer_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    let (mut header, body) = split(&bytes);
    header.reducer = "0.0.0+other".to_owned();
    fs::write(&path, join(&header, body)).unwrap();
    assert!(matches!(read(&path), Err(StoreError::Reducer { found }) if found == "0.0.0+other"));
}

#[test]
fn other_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    let (mut header, body) = split(&bytes);
    header.schema = SCHEMA_VERSION + 1;
    fs::write(&path, join(&header, body)).unwrap();
    assert!(
        matches!(read(&path), Err(StoreError::Schema { found }) if found == SCHEMA_VERSION + 1)
    );
}

#[test]
fn schema_1_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    let (mut header, body) = split(&bytes);
    header.schema = 1;
    fs::write(&path, join(&header, body)).unwrap();
    assert!(matches!(read(&path), Err(StoreError::Schema { found: 1 })));
}

/// The header says which block the state is of: a file that claims another block is not the one written.
#[test]
fn changed_header_block_fails_the_checksum() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    let (mut header, body) = split(&bytes);
    header.block += 1;
    fs::write(&path, join(&header, body)).unwrap();
    assert!(matches!(read(&path), Err(StoreError::Checksum)));
}

#[test]
fn huge_string_length_in_the_header_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    // The schema, then the reducer string's length as a u64 varint of 2^62 where the real length was.
    let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) + 8;
    let mut file = len.to_le_bytes().to_vec();
    file.extend([SCHEMA_VERSION as u8, 0xfd]);
    file.extend((1u64 << 62).to_le_bytes());
    file.extend(&bytes[6..]);
    fs::write(&path, file).unwrap();
    assert!(matches!(read(&path), Err(StoreError::Decode(_))));
}

#[test]
fn header_length_above_the_cap_is_a_decode_error() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let mut bytes = fs::read(&path).unwrap();
    bytes[..4].copy_from_slice(&4097u32.to_le_bytes());
    bytes.resize(8192, 0);
    fs::write(&path, bytes).unwrap();
    assert!(
        matches!(read(&path), Err(StoreError::Decode(reason)) if reason.contains("header")),
    );
}

#[test]
fn truncated_file_is_a_decode_error() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    // Cut inside the header, and inside the length prefix.
    for len in [10, 2] {
        fs::write(&path, &bytes[..len]).unwrap();
        assert!(
            matches!(read(&path), Err(StoreError::Decode(_))),
            "{len} bytes"
        );
    }
}

#[test]
fn write_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let names: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [path.file_name().unwrap()]);
}

/// The body's encoding of a fixed state. bincode is not self-describing: a field added, removed or
/// reordered in `State` changes these bytes while an old snapshot would still decode, into the wrong
/// fields. When this fails, bump `risex_state::STATE_REVISION` (old snapshots are then refused) and pin the
/// new hash.
#[test]
fn state_encoding_is_pinned_to_the_state_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (path, header) = written(dir.path());
    let bytes = fs::read(&path).unwrap();
    assert_eq!(risex_state::STATE_REVISION, 3);
    assert!(header.reducer.ends_with("+state-3"), "{}", header.reducer);
    assert_eq!(
        alloy::primitives::keccak256(split(&bytes).1),
        "0x3b4f1197e1a64f75f11122ca73717019c9bdc44bcd78836bcd4cc753f8227357"
            .parse::<B256>()
            .unwrap(),
        "the encoding of `State` changed: bump STATE_REVISION"
    );
}
