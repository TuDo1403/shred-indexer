//! Where the limit keeper's policy, the collateral manager's global bucket and a token's balance of the manager
//! live, against the words mainnet held for them at block 27,983,993.
#![allow(clippy::unwrap_used, missing_docs)]

use std::path::Path;

use alloy::primitives::{Address, U256, address, uint};
use risex_layout::{
    decode::decode_token_balance,
    layout::Layout,
    locate::{Location, Step, extract, locate, token_balance_slot},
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
