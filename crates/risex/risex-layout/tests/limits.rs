//! Where the limit keeper's policy, the collateral manager's global bucket and a token's balance of the manager
//! live, against the words mainnet held for them at block 27,983,993.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::primitives::{Address, U256, address, uint};
use risex_layout::{
    decode::decode_token_balance,
    layout::Layout,
    locate::{
        Location, Step, address_set_contains, address_set_values, extract, locate,
        token_balance_slot,
    },
    roots::Roots,
};

const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const LIMIT_KEEPER: &str = "risex.storage.collateral.LimitKeeper";
const GUARD: &str = "risex.storage.collateral.Guard";

fn inputs() -> (Roots, Layout) {
    (
        Roots::load(Path::new(&format!("{ROOT}/../../../audit/roots.toml"))).unwrap(),
        Layout::load(Path::new(&format!(
            "{ROOT}/../../../audit/layout/layout.json"
        )))
        .unwrap(),
    )
}

/// The member at `path` of `namespace`, read out of the word `words` gives for its slot.
fn member(namespace: &str, path: &[Step<'_>], words: &[(U256, U256)]) -> (Location, U256) {
    let (roots, layout) = inputs();
    let at = locate(&roots, &layout, namespace, path).unwrap();
    let word = words.iter().find(|(slot, _)| *slot == at.slot).unwrap().1;
    (at, extract(word, &at))
}

/// The keeper's policy: four members packed in the second word of its namespace, 1,000 and 1,500 basis points of the
/// TVL for a token and the global bucket, refilled in 7,200 and 14,400 blocks.
#[test]
fn the_policy_is_one_packed_word_of_the_keepers_namespace() {
    let root = uint!(0x81b77a71a0f6bb0b2d4ca9db61883158c5739e620298fd062c5a5781bbeaca00_U256);
    let words = [(
        root + U256::from(1),
        uint!(0x00000000000000000000000000000000000000000000384000001c2005dc03e8_U256),
    )];
    let policy = |name| {
        member(
            LIMIT_KEEPER,
            &[Step::Member("policy"), Step::Member(name)],
            &words,
        )
    };
    let got = [
        "tokenCapBps",
        "globalCapBps",
        "tokenWindowBlocks",
        "globalWindowBlocks",
    ]
    .map(|name| policy(name).1);
    assert_eq!(got, [1_000, 1_500, 7_200, 14_400].map(U256::from));
    assert_eq!(policy("globalWindowBlocks").0.bytes, 4);
}

/// The manager's global bucket: capacity and refill rate fill its first word, and `enabled` sits in the second after
/// `available` and `lastBlock`.
#[test]
fn the_global_bucket_is_two_words_of_the_guard_namespace() {
    let root = uint!(0x4380b253cfc24a26b9e30cb925a1fc037f977924b31d5e364862859ede280600_U256);
    let words = [
        (
            root + U256::from(1),
            uint!(0x000000000000000c26112ccd5f19f55a000000000002ab5d4618202574292c00_U256),
        ),
        (
            root + U256::from(2),
            uint!(0x00000000000000010000000001ab0059000000000002ab5639fb58ea73612c00_U256),
        ),
    ];
    let bucket = |name| {
        member(
            GUARD,
            &[Step::Member("globalBucket"), Step::Member(name)],
            &words,
        )
        .1
    };
    assert_eq!(
        bucket("capacity"),
        uint!(0x2ab5d4618202574292c00_U256),
        "the capacity: 3.23 million USDC in WAD, 15 % of the TVL"
    );
    assert_eq!(bucket("refillPerBlock"), uint!(0xc26112ccd5f19f55a_U256));
    assert_eq!(bucket("enabled"), U256::from(1));
}

/// USDC's balance of the manager: the entry of the mapping at slot 9, and the word's top bit is not part of it.
#[test]
fn a_tokens_balance_of_the_manager_is_the_slot_of_its_mapping_entry() {
    let manager = address!("2c03c7d7e2974c6599b6b108879109281ef3f818");
    assert_eq!(
        token_balance_slot(manager, 9),
        uint!(0x5fd545cea217a7900bd54b51ff7e137b43a19b6b242928a4101cbf1758df212a_U256)
    );
    let word = uint!(0x000000000000000000000000000000000000000000000000000013917fb729fc_U256);
    assert_eq!(
        decode_token_balance(word),
        U256::from(21_515_633_895_932_u64)
    );
    let flagged = word | (U256::ONE << 255);
    assert_eq!(decode_token_balance(flagged), decode_token_balance(word));
    assert_ne!(
        token_balance_slot(Address::ZERO, 9),
        token_balance_slot(manager, 9)
    );
}

/// The manager's supported tokens: the set's root is the namespace's first member, and mainnet's holds the bridged USDC in
/// the packed word of its root slot, with a length of zero (an inline set of one).
#[test]
fn the_supported_tokens_set_is_found_and_read_as_the_contract_reads_it() {
    let (roots, layout) = inputs();
    let at = locate(
        &roots,
        &layout,
        "risex.storage.shared.token.Token",
        &[Step::Member("supportedTokens"), Step::Member("_spacer")],
    )
    .unwrap();
    assert_eq!(
        at.slot,
        uint!(0x9225a2d8e25375b189f7676090bd6b2890860e3abde43b71ff154cb0823f4f00_U256)
    );
    let usdc = address!("e436820ba0c69702c1d3e601d421c0ef38262739");
    let root = uint!(0x68e83c021f41d757bc9136c841282ff6cff3a151190a698d05c1c086e9f0c4ae_U256);
    let mut words = std::collections::BTreeMap::new();
    words.insert(root, U256::from_be_slice(usdc.as_slice()) << 96);
    let mut read = |slot: U256| Ok::<_, ()>(words.get(&slot).copied().unwrap_or_default());
    assert_eq!(address_set_contains(at.slot, usdc, &mut read), Ok(true));
    assert_eq!(
        address_set_contains(at.slot, Address::repeat_byte(1), &mut read),
        Ok(false)
    );
    assert_eq!(
        address_set_contains(at.slot, Address::ZERO, &mut read),
        Ok(false)
    );
    // The second and third values sit in the slots after the root.
    let (b, c) = (Address::repeat_byte(0xb), Address::repeat_byte(0xc));
    words.insert(
        root + U256::from(1),
        U256::from_be_slice(b.as_slice()) << 96,
    );
    words.insert(
        root + U256::from(2),
        U256::from_be_slice(c.as_slice()) << 96,
    );
    let mut read = |slot: U256| Ok::<_, ()>(words.get(&slot).copied().unwrap_or_default());
    for token in [usdc, b, c] {
        assert_eq!(address_set_contains(at.slot, token, &mut read), Ok(true));
    }
    assert_eq!(
        address_set_contains(at.slot, Address::repeat_byte(0xd), &mut read),
        Ok(false)
    );
}

/// Past three values the root word holds a length and each value has a slot of its position, which is not zero.
#[test]
fn a_larger_set_is_read_by_the_slot_of_the_values_position() {
    let set = uint!(0x9225a2d8e25375b189f7676090bd6b2890860e3abde43b71ff154cb0823f4f00_U256);
    let root = alloy::primitives::keccak256(
        [&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat(),
    );
    let root = U256::from_be_bytes(root.0);
    let held = Address::repeat_byte(7);
    let position = alloy::primitives::keccak256(
        [&held.into_word().0[..], &root.to_be_bytes::<32>()[..]].concat(),
    );
    let mut words = std::collections::BTreeMap::new();
    // A length of 4, stored shifted by one, and the value's position.
    words.insert(root, U256::from(8));
    words.insert(U256::from_be_bytes(position.0), U256::from(2));
    let mut read = |slot: U256| Ok::<_, ()>(words.get(&slot).copied().unwrap_or_default());
    assert_eq!(address_set_contains(set, held, &mut read), Ok(true));
    assert_eq!(
        address_set_contains(set, Address::repeat_byte(8), &mut read),
        Ok(false)
    );
}

/// The values of a set are listed as the library's `values` lists them: an inline set ends at its first zero word, and
/// a larger one keeps twice its length in the root word and its values in the slots from the root on.
#[test]
fn a_set_is_listed_whole_in_either_mode() {
    let set = uint!(0x9225a2d8e25375b189f7676090bd6b2890860e3abde43b71ff154cb0823f4f00_U256);
    let root = U256::from_be_bytes(
        alloy::primitives::keccak256(
            [&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat(),
        )
        .0,
    );
    let value = |n: u8| Address::repeat_byte(n);
    let word = |n: u8| U256::from_be_slice(value(n).as_slice()) << 96;
    let list = |words: &std::collections::BTreeMap<U256, U256>, asked: &mut Vec<usize>| {
        address_set_values(set, |slots| {
            asked.push(slots.len());
            Ok(slots
                .iter()
                .map(|slot| words.get(slot).copied().unwrap_or_default())
                .collect())
        })
    };
    let mut words = std::collections::BTreeMap::new();
    let mut asked = Vec::new();
    assert_eq!(list(&words, &mut asked).unwrap(), Vec::<Address>::new());
    words.insert(root, word(1));
    words.insert(root + U256::from(1), word(2));
    // The third slot is empty, so the fourth word is not part of the set.
    words.insert(root + U256::from(3), word(9));
    assert_eq!(list(&words, &mut asked).unwrap(), [value(1), value(2)]);
    assert_eq!(asked, [3, 3], "an inline set is one read");

    // Five values: twice the length in the low bits of the root word, which also holds the first value.
    words.insert(root, word(1) | U256::from(10));
    words.insert(root + U256::from(2), word(3));
    words.insert(root + U256::from(3), word(4));
    words.insert(root + U256::from(4), word(5));
    asked.clear();
    assert_eq!(
        list(&words, &mut asked).unwrap(),
        [value(1), value(2), value(3), value(4), value(5)]
    );
    assert_eq!(asked, [3, 2], "the rest of a larger set is one more read");

    // The zero address is stored as a sentinel.
    words.insert(root + U256::from(2), uint!(0xfbb67fda52d4bfb8bf_U256) << 96);
    assert_eq!(list(&words, &mut asked).unwrap()[2], Address::ZERO);

    // A length no set has is a layout that does not match the deployment.
    words.insert(root, U256::from(u64::MAX));
    let error = format!("{:#}", list(&words, &mut asked).unwrap_err());
    assert!(error.contains("disagree"), "{error}");
}
