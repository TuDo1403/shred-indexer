//! The snapshot file: what `write` stores, `read` returns, and what `read` refuses.

#![allow(missing_docs, clippy::unwrap_used)]

use std::{fs, path::Path};

use alloy::primitives::B256;
use rise_store::{Header, SCHEMA_VERSION, StoreError};
use risex_state::{reducer_version, state::State};

mod common;
use common::{decode, encode};

const HASH: B256 = B256::repeat_byte(0xb1);

// The store's functions with this build's reducer string and the RISEx state.

fn write(
    path: &Path,
    chain_id: u64,
    block: u64,
    hash: B256,
    timestamp: u64,
    state: &State,
) -> Result<Header, StoreError> {
    rise_store::write(
        path,
        &reducer_version(),
        chain_id,
        block,
        hash,
        timestamp,
        state,
    )
}

fn read(path: &Path) -> Result<(Header, State), StoreError> {
    rise_store::read(path, &reducer_version())
}

fn read_compatible(path: &Path) -> Result<(Header, State), StoreError> {
    rise_store::read_compatible(path, &reducer_version())
}

/// One of everything the state holds, every field with a value of its own.
fn state() -> State {
    risex_state::fixture::sample()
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
fn encode_is_the_file_write_puts_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let (path, header) = written(dir.path());
    let (encoded_header, bytes) = encode(4153, 100, HASH, 1_700_000_123, &state()).unwrap();
    assert_eq!(encoded_header, header);
    assert_eq!(bytes, fs::read(path).unwrap());
    assert_eq!(decode(&bytes).unwrap().1, state());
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

/// `decode` is `read` over bytes already in memory, such as a decompressed file.
#[test]
fn decode_returns_what_read_returns_and_refuses_what_read_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(decode(&bytes).unwrap(), read(&path).unwrap());
    *bytes.last_mut().unwrap() ^= 1;
    assert!(matches!(decode(&bytes), Err(StoreError::Checksum)));
    assert!(matches!(decode(&bytes[..2]), Err(StoreError::Decode(_))));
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
    assert!(
        matches!(read(&path), Err(StoreError::Reducer { found, .. }) if found == "0.0.0+other")
    );
}

/// The snapshot at `path` as another reducer build would have written it: `reducer` in the header and the
/// checksum made over that header, as `write` makes it.
fn rewritten_by(path: &Path, reducer: &str) {
    let bytes = fs::read(path).unwrap();
    let (mut header, body) = split(&bytes);
    header.reducer = reducer.to_owned();
    header.checksum = B256::ZERO;
    let mut hashed = bincode::serde::encode_to_vec(&header, bincode::config::standard()).unwrap();
    hashed.extend(body);
    header.checksum = alloy::primitives::keccak256(&hashed);
    fs::write(path, join(&header, body)).unwrap();
}

/// The reducer string of this build with another crate version in front.
fn other_crate_version() -> String {
    let current = reducer_version();
    let (_, encoding) = current.split_once('+').unwrap();
    format!("9.9.9+{encoding}")
}

#[test]
fn read_compatible_accepts_another_crate_version_of_the_same_revision() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    rewritten_by(&path, &other_crate_version());
    // The exact reader still refuses it; the compatible one returns the state and the header as written.
    assert!(matches!(read(&path), Err(StoreError::Reducer { .. })));
    let (header, state) = read_compatible(&path).unwrap();
    assert_eq!(state, self::state());
    assert_eq!(header.reducer, other_crate_version());
    assert_eq!(header.block, 100);
}

#[test]
fn read_compatible_refuses_another_state_revision_naming_both() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    let older = "0.1.0+contracts-v0.1.30+state-3".to_owned();
    rewritten_by(&path, &older);
    let error = read_compatible(&path).unwrap_err();
    assert!(
        matches!(&error, StoreError::Reducer { found, .. } if *found == older),
        "{error}"
    );
    let message = error.to_string();
    assert!(
        message.contains("state-3") && message.contains("state-9"),
        "{message}"
    );
    // Another contracts tag is as foreign as another revision.
    rewritten_by(&path, "0.1.0+contracts-v0.0.1+state-9");
    assert!(matches!(
        read_compatible(&path),
        Err(StoreError::Reducer { .. })
    ));
}

#[test]
fn read_compatible_still_checks_the_checksum() {
    let dir = tempfile::tempdir().unwrap();
    let (path, _) = written(dir.path());
    rewritten_by(&path, &other_crate_version());
    let mut bytes = fs::read(&path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(read_compatible(&path), Err(StoreError::Checksum)));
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
    assert!(matches!(read(&path), Err(StoreError::Decode(reason)) if reason.contains("header")),);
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
    assert_eq!(risex_state::STATE_REVISION, 9);
    assert!(header.reducer.ends_with("+state-9"), "{}", header.reducer);
    assert_eq!(
        alloy::primitives::keccak256(split(&bytes).1),
        "0x8579143f9708cb4e6c747f3b189197c121672e8f261c5d1044a5597c73eceed1"
            .parse::<B256>()
            .unwrap(),
        "the encoding of `State` changed: bump STATE_REVISION"
    );
}

// The fixture walked field by field: serde's data model, kept as a tree.

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tree {
    Leaf(String),
    Bool(bool),
    /// A sequence, tuple, map (of key-value pairs) or `Some`.
    Seq(Vec<Self>),
    Struct(&'static str, Vec<(&'static str, Self)>),
}

#[derive(Debug)]
struct Unsupported(String);

impl std::fmt::Display for Unsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unsupported {}
impl serde::ser::Error for Unsupported {
    fn custom<T: std::fmt::Display>(message: T) -> Self {
        Self(message.to_string())
    }
}

fn tree<T: serde::Serialize + ?Sized>(value: &T) -> Result<Tree, Unsupported> {
    value.serialize(Walker)
}

struct Walker;

/// The parts of a compound value so far: a struct's name and fields, or a sequence's items.
struct Parts {
    name: Option<&'static str>,
    fields: Vec<&'static str>,
    items: Vec<Tree>,
}

impl Parts {
    const fn new(name: Option<&'static str>) -> Self {
        Self {
            name,
            fields: Vec::new(),
            items: Vec::new(),
        }
    }
    fn push<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
        self.items.push(tree(value)?);
        Ok(())
    }
    fn finish(self) -> Tree {
        match self.name {
            Some(name) => Tree::Struct(name, self.fields.into_iter().zip(self.items).collect()),
            None => Tree::Seq(self.items),
        }
    }
}

macro_rules! leaves {
    ($($method:ident: $ty:ty),*) => {$(
        fn $method(self, v: $ty) -> Result<Tree, Unsupported> {
            Ok(Tree::Leaf(v.to_string()))
        }
    )*};
}

macro_rules! compound {
    ($($trait:ident: $method:ident),*) => {$(
        impl serde::ser::$trait for Parts {
            type Ok = Tree;
            type Error = Unsupported;
            fn $method<T: serde::Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Unsupported> {
                self.push(value)
            }
            fn end(self) -> Result<Tree, Unsupported> {
                Ok(self.finish())
            }
        }
    )*};
}
compound!(SerializeSeq: serialize_element, SerializeTuple: serialize_element,
    SerializeTupleStruct: serialize_field, SerializeTupleVariant: serialize_field);

impl serde::ser::SerializeMap for Parts {
    type Ok = Tree;
    type Error = Unsupported;
    fn serialize_key<T: serde::Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Unsupported> {
        self.push(key)
    }
    fn serialize_value<T: serde::Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), Unsupported> {
        let key = self
            .items
            .pop()
            .ok_or_else(|| Unsupported("value without a key".to_owned()))?;
        self.items.push(Tree::Seq(vec![key, tree(value)?]));
        Ok(())
    }
    fn end(self) -> Result<Tree, Unsupported> {
        Ok(self.finish())
    }
}

macro_rules! fields {
    ($($trait:ident),*) => {$(
        impl serde::ser::$trait for Parts {
            type Ok = Tree;
            type Error = Unsupported;
            fn serialize_field<T: serde::Serialize + ?Sized>(
                &mut self,
                name: &'static str,
                value: &T,
            ) -> Result<(), Unsupported> {
                self.fields.push(name);
                self.push(value)
            }
            fn end(self) -> Result<Tree, Unsupported> {
                Ok(self.finish())
            }
        }
    )*};
}
fields!(SerializeStruct, SerializeStructVariant);

impl serde::Serializer for Walker {
    type Ok = Tree;
    type Error = Unsupported;
    type SerializeSeq = Parts;
    type SerializeTuple = Parts;
    type SerializeTupleStruct = Parts;
    type SerializeTupleVariant = Parts;
    type SerializeMap = Parts;
    type SerializeStruct = Parts;
    type SerializeStructVariant = Parts;

    leaves!(serialize_i8: i8, serialize_i16: i16, serialize_i32: i32, serialize_i64: i64,
        serialize_i128: i128, serialize_u8: u8, serialize_u16: u16, serialize_u32: u32,
        serialize_u64: u64, serialize_u128: u128, serialize_f32: f32, serialize_f64: f64,
        serialize_char: char, serialize_str: &str);

    fn serialize_bool(self, v: bool) -> Result<Tree, Unsupported> {
        Ok(Tree::Bool(v))
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Tree, Unsupported> {
        Ok(Tree::Leaf(format!("{v:x?}")))
    }
    fn serialize_none(self) -> Result<Tree, Unsupported> {
        Ok(Tree::Leaf("None".to_owned()))
    }
    fn serialize_some<T: serde::Serialize + ?Sized>(self, value: &T) -> Result<Tree, Unsupported> {
        Ok(Tree::Seq(vec![tree(value)?]))
    }
    fn serialize_unit(self) -> Result<Tree, Unsupported> {
        Ok(Tree::Leaf("()".to_owned()))
    }
    fn serialize_unit_struct(self, name: &'static str) -> Result<Tree, Unsupported> {
        Ok(Tree::Leaf(name.to_owned()))
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        index: u32,
        variant: &'static str,
    ) -> Result<Tree, Unsupported> {
        // The index is what bincode writes: the first variant is the default-looking one.
        Ok(Tree::Leaf(if index == 0 {
            "0".to_owned()
        } else {
            variant.to_owned()
        }))
    }
    fn serialize_newtype_struct<T: serde::Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Tree, Unsupported> {
        tree(value)
    }
    fn serialize_newtype_variant<T: serde::Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Tree, Unsupported> {
        Ok(Tree::Seq(vec![
            Tree::Leaf(variant.to_owned()),
            tree(value)?,
        ]))
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Parts, Unsupported> {
        Ok(Parts::new(None))
    }
    fn serialize_tuple(self, _: usize) -> Result<Parts, Unsupported> {
        Ok(Parts::new(None))
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Parts, Unsupported> {
        Ok(Parts::new(None))
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Parts, Unsupported> {
        Ok(Parts::new(None))
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Parts, Unsupported> {
        Ok(Parts::new(None))
    }
    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Parts, Unsupported> {
        Ok(Parts::new(Some(name)))
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Parts, Unsupported> {
        Ok(Parts::new(Some(variant)))
    }
}

/// Every struct in `tree`, by name, with its fields.
fn structs<'a>(tree: &'a Tree, found: &mut Vec<(&'static str, &'a [(&'static str, Tree)])>) {
    match tree {
        Tree::Leaf(_) | Tree::Bool(_) => {}
        Tree::Seq(items) => items.iter().for_each(|item| structs(item, found)),
        Tree::Struct(name, fields) => {
            found.push((name, fields));
            fields.iter().for_each(|(_, field)| structs(field, found));
        }
    }
}

/// A value an untouched field would also hold: zero, `None`, the first variant, nothing.
fn is_default(tree: &Tree) -> bool {
    match tree {
        Tree::Leaf(leaf) => {
            let digits = leaf.trim_start_matches("0x");
            leaf == "None" || digits.chars().all(|c| c == '0')
        }
        Tree::Seq(items) => items.is_empty(),
        Tree::Bool(_) | Tree::Struct(..) => false,
    }
}

/// The pin only notices two fields changing places if they hold different values, and a field left out
/// of the fixture only if the others are not default either. Booleans are exempt from the comparison:
/// two flags of one struct cannot both be set and differ.
#[test]
fn pinned_fixture_has_distinct_fields() {
    let tree = tree(&state()).unwrap();
    let mut found = Vec::new();
    structs(&tree, &mut found);
    let names: std::collections::BTreeSet<&str> = found.iter().map(|(name, _)| *name).collect();
    for expected in [
        "State",
        "Contracts",
        "Market",
        "Funding",
        "Position",
        "FeeTier",
        "CustomFee",
        "Book",
        "Level",
        "Order",
        "Segment",
        "Oracle",
        "Feed",
        "MarketOracle",
        "GapBook",
        "Gaps",
        "TakerFill",
        "TakenLevel",
        "Shared",
        "Perps",
        "Release",
        "Spot",
        "SpotMarket",
        "Take",
    ] {
        assert!(names.contains(expected), "the fixture holds no {expected}");
    }
    for (name, fields) in found {
        for (i, (field, value)) in fields.iter().enumerate() {
            assert!(
                !is_default(value),
                "{name}.{field} holds a default value: {value:?}"
            );
            if matches!(value, Tree::Bool(_)) {
                continue;
            }
            for (other, same) in &fields[..i] {
                assert!(
                    value != same,
                    "{name}.{field} and {name}.{other} both hold {value:?}"
                );
            }
        }
    }
    // Both flags of the one feed are set.
    let feed = &state()
        .oracle()
        .feed(&B256::repeat_byte(0xfe))
        .copied()
        .unwrap();
    assert!(feed.halted && feed.fallback_only);
}

/// A state with sixty keys in every hash map and set the encoding holds, built the same way on each call.
fn crowded() -> State {
    use alloy::primitives::Address;
    use risex_state::{
        book::{Book, Level},
        position::Position,
        state::FeeTier,
    };
    let address = |n: u64| Address::left_padding_from(&n.to_be_bytes());
    let mut s = common::state();
    for n in 1..=60u16 {
        let (user, id) = (100 + u32::from(n), n + 1);
        s.register(address(1_000 + u64::from(n)), user);
        s.set_balance(common::USDC, user, common::i(5));
        let position = Position {
            size: 1,
            ..Position::default()
        };
        s.set_position(common::M, user, position);
        s.set_fee_tier(user, FeeTier::default());
        s.set_maker_scale(user, 500_000);
        s.set_relayer_fee_tier(address(u64::from(n)), FeeTier::default());
        s.set_market_fee_tier(id, FeeTier::default());
        s.set_growth_discount(id, 500_000);
        s.set_token_decimals(address(2_000 + u64::from(n)), 6);
        s.set_market(id, s.market(common::M).unwrap().clone());
        s.set_book(id, Book::new(1_000, 10, 0));
        s.oracle_mut().market_mut(id);
        s.oracle_mut().feed_mut(B256::repeat_byte(n as u8));
    }
    // Sixty orders of one book: its own hash map.
    let orders: Vec<_> = (1..=60u64)
        .map(|owner| (common::sell_id(owner), common::order(5, owner as u16)))
        .collect();
    let level = Level {
        entries: orders.iter().map(|(id, _)| id.0).collect(),
        ..Level::default()
    };
    let mut book = Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0);
    book.seed_level(common::TICK, level, &orders).unwrap();
    s.set_book(common::M, book);
    s
}

/// The maps are written in key order, so the bytes are a function of the state: two states built alike, whose
/// hash maps were seeded differently, encode to the same bytes, and the bytes decode to the state.
#[test]
fn two_states_built_alike_encode_to_the_same_bytes() {
    let (a, b) = (crowded(), crowded());
    assert_eq!(a, b);
    let bytes = common::encoded(&a);
    assert!(bytes == common::encoded(&b), "the encodings differ");
    let (_, decoded) = decode(&bytes).unwrap();
    assert_eq!(decoded, a);
}
