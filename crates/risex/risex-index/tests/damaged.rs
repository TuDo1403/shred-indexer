//! The index's keys and the reads of what the store holds (register row 84): keys sort as the numbers they
//! hold, for every value; a value that does not parse is `IndexError::Corrupt`.
#![allow(clippy::unwrap_used, clippy::type_complexity, missing_docs)]

use std::path::Path;

use alloy::primitives::{Address, B256};
use proptest::prelude::*;
use risex_index::{Index, IndexError, Pos, Table, keys};
use rocksdb::{DB, Options};

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn pos() -> impl Strategy<Value = Pos> {
    // The edges of each part as well as anything: a part at 255 or 256 is where a little-endian or a
    // variable-width key would sort wrong.
    let part = |max: u32| {
        prop_oneof![
            1 => Just(0u32), 1 => Just(1u32), 1 => Just(255u32), 1 => Just(256u32),
            1 => Just(max), 1 => Just(max - 1), 4 => 0..=max,
        ]
    };
    (part(u32::MAX), part(u32::from(u16::MAX))).prop_map(|(block, tx)| Pos {
        block,
        tx: tx as u16,
    })
}

fn edge_u32() -> impl Strategy<Value = u32> {
    prop_oneof![
        1 => Just(0u32), 1 => Just(1u32), 1 => Just(255u32), 1 => Just(256u32), 1 => Just(65_535u32),
        1 => Just(65_536u32), 1 => Just(u32::MAX), 6 => any::<u32>(),
    ]
}

proptest! {
    /// Byte order of every key is the order of its parts as numbers.
    #[test]
    fn keys_sort_as_the_numbers_they_hold(
        a_user in edge_u32(), b_user in edge_u32(),
        a_pos in pos(), b_pos in pos(),
        a_market in any::<u16>(), b_market in any::<u16>(),
        a_reason in any::<u8>(), b_reason in any::<u8>(),
        a_hash in any::<[u8; 32]>(), b_hash in any::<[u8; 32]>(),
        a_addr in any::<[u8; 20]>(), b_addr in any::<[u8; 20]>(),
    ) {
        let part = |pos: Pos| (pos.block, pos.tx);
        prop_assert_eq!(
            keys::acct(a_user, a_pos).cmp(&keys::acct(b_user, b_pos)),
            (a_user, part(a_pos)).cmp(&(b_user, part(b_pos)))
        );
        prop_assert_eq!(
            keys::inex(a_user, a_pos, a_market, a_reason).cmp(&keys::inex(b_user, b_pos, b_market, b_reason)),
            (a_user, part(a_pos), a_market, a_reason).cmp(&(b_user, part(b_pos), b_market, b_reason))
        );
        // The hash is a prefix of 8 bytes, the topic of 4, the address whole: bytes, then the numbers.
        let (ha, hb) = (B256::from(a_hash), B256::from(b_hash));
        prop_assert_eq!(
            keys::txh(&ha, a_pos).cmp(&keys::txh(&hb, b_pos)),
            (&a_hash[..8], part(a_pos)).cmp(&(&b_hash[..8], part(b_pos)))
        );
        prop_assert_eq!(
            keys::kind(&ha, a_pos.block).cmp(&keys::kind(&hb, b_pos.block)),
            (&a_hash[..4], a_pos.block).cmp(&(&b_hash[..4], b_pos.block))
        );
        prop_assert_eq!(
            keys::pend(&Address::from(a_addr), a_pos).cmp(&keys::pend(&Address::from(b_addr), b_pos)),
            (a_addr, part(a_pos)).cmp(&(b_addr, part(b_pos)))
        );
    }

    /// What a key holds is what its reader gives back.
    #[test]
    fn a_key_gives_back_its_position(user in edge_u32(), pos in pos(), hash in any::<[u8; 32]>(), addr in any::<[u8; 20]>()) {
        prop_assert_eq!(keys::acct_pos(&keys::acct(user, pos)), pos);
        prop_assert_eq!(keys::txh_pos(&keys::txh(&B256::from(hash), pos)), pos);
        prop_assert_eq!(keys::pend_pos(&keys::pend(&Address::from(addr), pos)), pos);
        prop_assert_eq!(keys::kind_block(&keys::kind(&B256::from(hash), pos.block)), pos.block);
    }
}

// ---- a store holding what its writer did not put there

/// A store in a directory, the way a writer leaves it.
fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::open(dir.path()).unwrap();
    (dir, index)
}

/// Puts `value` under `key` in the table `table` of the store in `dir`, as nothing the builder writes does,
/// and opens the store again. The store must not be open.
fn plant(dir: &Path, table: &str, key: &[u8], value: &[u8]) -> Index {
    let mut options = Options::default();
    options.create_missing_column_families(true);
    {
        let db = DB::open_cf(&options, dir, risex_index::TABLES).unwrap();
        db.put_cf(db.cf_handle(table).unwrap(), key, value).unwrap();
    }
    Index::open(dir).unwrap()
}

#[test]
fn a_value_that_does_not_parse_is_corrupt() {
    // A kind count of one byte, an account entry of none, an address mapped to three bytes.
    let (dir, index) = open();
    let mut batch = index.batch();
    batch.kind(&B256::repeat_byte(1), 120, 3);
    index.write(batch, &[(Table::Kind, 100, 199)]).unwrap();
    drop(index);
    let topic = B256::repeat_byte(2);
    let index = plant(dir.path(), "kind", &keys::kind(&topic, 150), &[7]);
    assert!(matches!(
        index.blocks_with(topic, 100, 199, 10),
        Err(IndexError::Corrupt("kind"))
    ));
    drop(index);
    let index = plant(dir.path(), "acct", &keys::acct(5, p(1, 1)), &[]);
    assert!(matches!(
        index.account_txs(5, None, false, 10),
        Err(IndexError::Corrupt("acct"))
    ));
    drop(index);
    let address = Address::repeat_byte(9);
    let index = plant(dir.path(), "addr", address.as_slice(), &[1, 2, 3]);
    assert!(matches!(
        index.user_of(address),
        Err(IndexError::Corrupt("addr"))
    ));
}

#[test]
fn a_coverage_that_is_not_whole_ranges_is_corrupt() {
    let (dir, index) = open();
    index.write(index.batch(), &[(Table::Kind, 1, 2)]).unwrap();
    drop(index);
    // The version of the builder, then fifteen bytes: not a number of ranges.
    let mut value = risex_index::BUILDER_VERSION.to_be_bytes().to_vec();
    value.extend_from_slice(&[0; 15]);
    let index = plant(dir.path(), "cov", &[2], &value);
    assert!(matches!(
        index.coverage(Table::Kind),
        Err(IndexError::Corrupt("coverage"))
    ));
}

// ---- keys of a length the tables do not have

/// Every read that walks a table's keys, on a store that holds one key of the wrong length under the prefix
/// the read looks for: an error, never a panic and never a position read out of the wrong bytes. The extra
/// bytes of a key are 0x00, 0x80 or 0xff, so that the key lies where the walk goes, in either direction.
#[test]
fn a_key_of_the_wrong_length_is_corrupt_and_never_a_panic() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    type Read = fn(&Index) -> Result<usize, IndexError>;
    let user = 5u32;
    let hash = B256::repeat_byte(0x33);
    let topic = B256::repeat_byte(0x44);
    let address = Address::repeat_byte(0x55);
    // The table, its covered table if any, the bytes every key of it starts with, the right length, and the
    // reads that walk it.
    let cases: Vec<(&str, Option<Table>, Vec<u8>, usize, Vec<(&str, Read)>)> = vec![
        (
            "acct",
            None,
            user.to_be_bytes().to_vec(),
            10,
            vec![
                ("oldest first", |i| {
                    i.account_txs(5, None, false, 10).map(|v| v.len())
                }),
                ("newest first", |i| {
                    i.account_txs(5, None, true, 10).map(|v| v.len())
                }),
            ],
        ),
        (
            "txh",
            None,
            hash[..8].to_vec(),
            14,
            vec![("candidates", |i| {
                i.tx_candidates(B256::repeat_byte(0x33)).map(|v| v.len())
            })],
        ),
        (
            "kind",
            Some(Table::Kind),
            topic[..4].to_vec(),
            8,
            vec![("blocks with", |i| {
                i.blocks_with(B256::repeat_byte(0x44), 0, 1_000, 10)
                    .map(|v| v.len())
            })],
        ),
        (
            "inex",
            Some(Table::Inex),
            user.to_be_bytes().to_vec(),
            13,
            vec![("inexact", |i| i.inexact(5, 0, 1_000).map(|v| v.len()))],
        ),
        (
            "pend",
            None,
            address.as_slice().to_vec(),
            26,
            vec![("pending", |i| {
                i.pending(Address::repeat_byte(0x55)).map(|v| v.len())
            })],
        ),
    ];
    let mut failures = Vec::new();
    for (table, covered, prefix, right, reads) in &cases {
        for len in [prefix.len(), right - 1, right + 1, right + 6] {
            for filler in [0x00u8, 0x80, 0xff] {
                for (read_name, read) in reads {
                    let (dir, index) = open();
                    if let Some(covered) = covered {
                        index.write(index.batch(), &[(*covered, 0, 1_000)]).unwrap();
                    }
                    drop(index);
                    let mut key = prefix.clone();
                    key.resize(len, filler);
                    let index = plant(dir.path(), table, &key, &[1]);
                    let outcome = catch_unwind(AssertUnwindSafe(|| read(&index)));
                    match outcome {
                        Err(_) => failures.push(format!("{table}, {len} bytes of 0x{filler:02x}, {read_name}: a panic")),
                        // A key that the walk does not reach says nothing; one it reads is an error.
                        Ok(Ok(found)) if found > 0 => failures.push(format!(
                            "{table}, {len} bytes of 0x{filler:02x}, {read_name}: read as {found} entries"
                        )),
                        Ok(_) => {}
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} reads:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
