//! The tree is the `StandardMerkleTree` of `OpenZeppelin` for `["address", "uint256"]`: the leaves, the roots of trees small
//! enough to fold by hand, and the proofs of trees of every size, checked by `MerkleProof.verify`'s rule.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, B256, U256, keccak256};
use risex_airdrop::merkle::{Tree, leaf, verify};

/// A value: an address of the byte `n`, and `n` thousand.
fn value(n: u8) -> (Address, U256) {
    (Address::repeat_byte(n), U256::from(u64::from(n) * 1_000))
}

/// The leaf as the library hashes it, from the bytes: the two 32-byte words of `abi.encode(address, uint256)`, hashed
/// twice.
fn by_hand(address: Address, amount: U256) -> B256 {
    let mut words = [0_u8; 64];
    words[12..32].copy_from_slice(address.as_slice());
    words[32..].copy_from_slice(&amount.to_be_bytes::<32>());
    keccak256(keccak256(words))
}

/// A pair as `MerkleProof` hashes it: the smaller first.
fn pair(a: B256, b: B256) -> B256 {
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    keccak256([low.as_slice(), high.as_slice()].concat())
}

#[test]
fn a_leaf_is_the_hash_of_the_hash_of_the_two_words() {
    for (address, amount) in [value(1), value(200), (Address::ZERO, U256::ZERO)] {
        assert_eq!(leaf(address, amount), by_hand(address, amount));
    }
    // The amount is a uint256: a value past 128 bits is told apart from its low half.
    let (address, _) = value(9);
    let wide = U256::from(1) << 200;
    assert_ne!(leaf(address, wide), leaf(address, U256::ZERO));
    assert_eq!(leaf(address, wide), by_hand(address, wide));
}

#[test]
fn the_root_of_one_leaf_is_the_leaf_and_its_proof_is_empty() {
    let (address, amount) = value(5);
    let tree = Tree::new([(address, amount)]).unwrap();
    assert_eq!(tree.root(), by_hand(address, amount));
    assert_eq!(tree.proof(address, amount), Some(vec![]));
    assert!(verify(&[], tree.root(), leaf(address, amount)));
}

#[test]
fn the_root_of_no_leaf_is_none() {
    assert!(Tree::new([]).is_none());
}

#[test]
fn two_leaves_are_one_pair_in_either_order() {
    let (a, b) = (value(1), value(2));
    let (la, lb) = (by_hand(a.0, a.1), by_hand(b.0, b.1));
    let tree = Tree::new([a, b]).unwrap();
    assert_eq!(tree.root(), pair(la, lb));
    assert_eq!(Tree::new([b, a]).unwrap().root(), tree.root());
    assert_eq!(tree.proof(a.0, a.1), Some(vec![lb]));
    assert_eq!(tree.proof(b.0, b.1), Some(vec![la]));
}

/// Three leaves, sorted by hash as l0 < l1 < l2, sit at indexes 4, 3, 2 of the five nodes; node 1 is the pair of nodes 3
/// and 4, and the root is the pair of node 1 and node 2.
#[test]
fn three_leaves_fold_as_the_library_lays_them_out() {
    let values = [value(1), value(2), value(3)];
    let mut leaves: Vec<B256> = values.iter().map(|(a, n)| by_hand(*a, *n)).collect();
    leaves.sort_unstable();
    let [l0, l1, l2] = leaves[..] else {
        panic!("three leaves")
    };
    let low = pair(l0, l1);
    let tree = Tree::new(values).unwrap();
    assert_eq!(tree.root(), pair(low, l2));
    let proof_of = |n: usize| {
        let (address, amount) = values[n];
        tree.proof(address, amount).unwrap()
    };
    let by_leaf = |n: usize| by_hand(values[n].0, values[n].1);
    for n in 0..3 {
        let want = if by_leaf(n) == l0 {
            vec![l1, l2]
        } else if by_leaf(n) == l1 {
            vec![l0, l2]
        } else {
            vec![low]
        };
        assert_eq!(proof_of(n), want, "value {n}");
    }
}

#[test]
fn every_proof_of_every_size_verifies_against_the_root() {
    for size in 1..=33_u8 {
        let values: Vec<_> = (1..=size).map(value).collect();
        let tree = Tree::new(values.clone()).unwrap();
        for &(address, amount) in &values {
            let proof = tree.proof(address, amount).unwrap();
            assert!(
                verify(&proof, tree.root(), leaf(address, amount)),
                "{size} leaves, {address}"
            );
            // The proof is for this amount only.
            assert!(!verify(
                &proof,
                tree.root(),
                leaf(address, amount + U256::from(1))
            ));
        }
    }
}

#[test]
fn a_value_the_tree_does_not_hold_has_no_proof() {
    let tree = Tree::new([value(1), value(2), value(3)]).unwrap();
    assert_eq!(tree.proof(Address::repeat_byte(1), U256::from(1)), None);
    assert_eq!(tree.proof(Address::repeat_byte(9), U256::from(9_000)), None);
}

#[test]
fn the_order_the_values_come_in_does_not_change_the_tree() {
    let values: Vec<_> = (1..=10).map(value).collect();
    let root = Tree::new(values.clone()).unwrap().root();
    assert_eq!(Tree::new(values.into_iter().rev()).unwrap().root(), root);
}

/// The root and every proof of a tree `OpenZeppelin`'s own `StandardMerkleTree` made from the same values
/// (`make_vector.cjs` makes the file), so the layout is checked against the library and not against this crate's reading
/// of it. Seven leaves leave the tree unbalanced.
#[test]
fn the_tree_equals_openzeppelin_for_the_committed_input() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vector.json");
    let vector: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let values: Vec<(Address, U256)> = vector["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v[0].as_str().unwrap().parse().unwrap(),
                v[1].as_str().unwrap().parse().unwrap(),
            )
        })
        .collect();
    let tree = Tree::new(values.clone()).unwrap();
    assert_eq!(
        tree.root(),
        vector["root"].as_str().unwrap().parse::<B256>().unwrap()
    );
    for (i, &(address, amount)) in values.iter().enumerate() {
        let want: Vec<B256> = vector["proofs"][i]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().parse().unwrap())
            .collect();
        assert_eq!(tree.proof(address, amount).unwrap(), want, "value {i}");
    }
}
