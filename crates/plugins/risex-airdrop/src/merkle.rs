//! The `StandardMerkleTree` of `@openzeppelin/merkle-tree` for the leaf type `["address", "uint256"]`, so that
//! a contract's `MerkleProof.verify` accepts what is built here.
//!
//! The library's choices are all kept, because each one is in the root: a leaf is `keccak256(keccak256(abi.encode(
//! address, amount)))` (hashed twice, so that no leaf can be taken for an inner node); the leaves are sorted by their
//! hash, ascending; the tree is an array of `2n - 1` nodes with the leaves at its end, the `i`-th of the sorted order at
//! `len - 1 - i`, and node `i` is the pair of nodes `2i + 1` and `2i + 2`; a pair is hashed smaller first, so a proof
//! says no side.

use alloy::{
    primitives::{Address, B256, U256, keccak256},
    sol_types::SolValue,
};

/// The leaf of `(address, amount)`.
pub fn leaf(address: Address, amount: U256) -> B256 {
    keccak256(keccak256((address, amount).abi_encode()))
}

/// The pair of two nodes: their hash, the smaller first (`MerkleProof`'s `commutativeKeccak256`).
fn pair(a: B256, b: B256) -> B256 {
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    let mut bytes = [0_u8; 64];
    bytes[..32].copy_from_slice(low.as_slice());
    bytes[32..].copy_from_slice(high.as_slice());
    keccak256(bytes)
}

/// Whether `proof` takes `leaf` to `root`: `MerkleProof.verify`.
pub fn verify(proof: &[B256], root: B256, leaf: B256) -> bool {
    proof
        .iter()
        .fold(leaf, |node, sibling| pair(node, *sibling))
        == root
}

/// The tree of a set of `(address, amount)`.
#[derive(Debug)]
pub struct Tree {
    /// `2n - 1` nodes: the inner ones first, then the `n` leaves, descending.
    nodes: Vec<B256>,
}

impl Tree {
    /// The tree of `values`, in any order; `None` for none, which the library refuses too.
    pub fn new(values: impl IntoIterator<Item = (Address, U256)>) -> Option<Self> {
        let mut leaves: Vec<B256> = values
            .into_iter()
            .map(|(address, amount)| leaf(address, amount))
            .collect();
        let n = leaves.len();
        if n == 0 {
            return None;
        }
        leaves.sort_unstable();
        let len = 2 * n - 1;
        let mut nodes = vec![B256::ZERO; len];
        for (i, leaf) in leaves.into_iter().enumerate() {
            nodes[len - 1 - i] = leaf;
        }
        // The inner nodes are 0..n - 1, and each one's children come after it, so from the last one back.
        for i in (0..n - 1).rev() {
            nodes[i] = pair(nodes[2 * i + 1], nodes[2 * i + 2]);
        }
        Some(Self { nodes })
    }

    /// The root.
    pub fn root(&self) -> B256 {
        self.nodes[0]
    }

    /// The proof of `(address, amount)`: the siblings from its leaf up to the root. `None` when the tree does not hold
    /// it.
    pub fn proof(&self, address: Address, amount: U256) -> Option<Vec<B256>> {
        let target = leaf(address, amount);
        let first = self.nodes.len() / 2;
        // The leaves are in descending order.
        let at = self.nodes[first..]
            .binary_search_by(|node| target.cmp(node))
            .ok()?;
        let mut index = first + at;
        let mut proof = Vec::new();
        while index > 0 {
            proof.push(self.nodes[if index % 2 == 1 { index + 1 } else { index - 1 }]);
            index = (index - 1) / 2;
        }
        Some(proof)
    }
}
