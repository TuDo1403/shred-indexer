//! The index's keys and the reads of what the store holds (register row 84): keys sort as the numbers they
//! hold, for every value; a value that does not parse is `IndexError::Corrupt`.
#![allow(clippy::unwrap_used, missing_docs)]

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
