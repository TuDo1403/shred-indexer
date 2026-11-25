// Makes risex-airdrop's tests/vector.json once, with OpenZeppelin's own StandardMerkleTree.
// Install the library outside the repo, without install scripts:
//   mkdir /tmp/oz && cd /tmp/oz && npm init -y && npm install --ignore-scripts @openzeppelin/merkle-tree@1.0.8
// Then, from anywhere:
//   node crates/plugins/risex-airdrop/tests/make_vector.cjs /tmp/oz/node_modules/@openzeppelin/merkle-tree crates/plugins/risex-airdrop/tests/vector.json
// It printed root 0x4baf24d3c907241b04b42ed7e41d766410ae789bd80f7403d8e6dd8f64a46d74 on 2026-11-26, and every
// proof verified with StandardMerkleTree.verify.
const fs = require("fs");
const { StandardMerkleTree } = require(process.argv[2]);

// Seven leaves: a 7-leaf tree is unbalanced, so the layout (leaf i at len-1-i, sorted by hash) is exercised.
// Amounts cover 1, a token amount at 18 decimals, an amount above 2^128 and uint256's maximum.
const values = [
  ["0x0000000000000000000000000000000000000001", "1"],
  ["0x1111111111111111111111111111111111111111", "5000000000000000000"],
  ["0x2222222222222222222222222222222222222222", "2500000000000000000"],
  ["0x9999999999999999999999999999999999999999", "21229211351782278036056306"],
  ["0xabcdefabcdefabcdefabcdefabcdefabcdefabcd", "340282366920938463463374607431768211457"],
  ["0xfffffffffffffffffffffffffffffffffffffffe", "115792089237316195423570985008687907853269984665640564039457584007913129639935"],
  ["0x5555555555555555555555555555555555555555", "42"],
];

const tree = StandardMerkleTree.of(values, ["address", "uint256"]);
const out = {
  values,
  root: tree.root,
  proofs: values.map((_, i) => tree.getProof(i)),
};
for (let i = 0; i < values.length; i++) {
  if (!StandardMerkleTree.verify(tree.root, ["address", "uint256"], values[i], out.proofs[i])) {
    throw new Error(`proof ${i} does not verify`);
  }
}
fs.writeFileSync(process.argv[3], JSON.stringify(out, null, 2) + "\n");
console.log(tree.root);
