# risex-airdrop: design

The airdrop as a plugin that runs in a replay only: over a range of blocks `[A, B]` it works out, for each user, the
time-weighted average of the user's balance of one token in RISEx, and ends by committing to the amounts in a Merkle tree
a contract can check with `MerkleProof.verify`. It writes `root.json` and `proofs.jsonl` under the replay's `--out`.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`State::balance`, `balances`, `account`), `alloy` and `serde_json` for the
  two files. Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Airdrop: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL`, `WANTS_TIME`. No feed ring, so
  its record needs no `Codec`. `Airdrop::from_options` reads `token=<address>`, which is required: a missing or bad one is
  refused naming `token`.
- **`AirdropWorker: Worker`** keeps every user's balances and writes no rows (`Output = ()`): `finish` writes the files.
- **Replay only.** `bin/risex-indexer/src/plugins.rs` marks the row, and `run` and `serve` refuse it by name: a live run has
  no end to average to. A replay never rebuilds a worker: the `Time` that ends a rebuild would count as a block here.
- **Does not open** a file, a thread, a socket or a clock, except in the worker's `finish`.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Airdrop`, `AirdropRecord`, the option: the pending-thread half |
| `src/consume.rs` | `AirdropWorker`: the sums, `amounts`, and `finish` with the two files |
| `src/merkle.rs` | `Tree`, `leaf`, `verify`: OpenZeppelin's `StandardMerkleTree` for `(address, uint256)` |

## The amount

- **Definition:** a block counts the user's balance at the block's end, after its transactions, for every block `b` in
  `[A, B]`. `amount = (sum of balance_b) / (B - A + 1)`, integer division, rounding down. A user whose amount is 0, or
  who has no registered account, is left out.
- **Unit:** the one the state keeps a collateral balance in (WAD, whatever the token's own decimals). It is signed there:
  a balance below zero is a debt and counts as zero.
- **Width:** the sum is a `U512`. A balance is below 2^255 and a range below 2^64 blocks, so it cannot overflow; the
  average is below 2^255 and fits the `uint256`. The total in `root.json` is a `U512` too.
- **Cost:** a balance is added in when it changes, for the blocks it held the one before: a block costs what changed.

## How it is fed

- `extract` says a record for each user a transaction touched (`Touched::users`, which every write of a balance
  reports), with the balance the state holds then; `full` says one for each holder of the token. The records before a
  block's `Time` are what that block ended with, so the worker holds them until it: the start's records are replaced by
  the first block's changes. The first `Time` is `A` and the last is `B`.
- A record carries the account the registry holds, `None` before one is registered. The worker keeps the balance and takes
  the account when it comes, so a user registered late is counted for every block it held a balance.
- One worker holds every user (`Route::All`): the tree is one tree over all of them, and a worker per share of the users
  would need a merge at the end, for no gain in a run that happens once.

## The files

- `proofs.jsonl`: one line `{"address", "amount", "proof"}` per user, ascending by address; the amount is a decimal
  string (it is a `uint256`) and the proof is the list of hex nodes.
- `root.json`: `{"root", "total", "count"}`, written last so that a root never stands without its proofs.
- With no user left (the token was never held), `finish` fails and says so: the library refuses a tree of no leaf as well.

## The tree (`src/merkle.rs`)

OpenZeppelin's `StandardMerkleTree` for `["address", "uint256"]`: leaf `keccak256(keccak256(abi.encode(address,
amount)))`; leaves sorted by hash, ascending; `2n - 1` nodes with the `i`-th leaf of the sorted order at `len - 1 - i`;
node `i` the pair of `2i + 1` and `2i + 2`, hashed smaller first; a proof is the siblings from the leaf to the root.
`Tree::proof(address, amount)` finds the leaf by its hash. `tests/merkle.rs` folds trees of one, two and three leaves by
hand and verifies every proof of trees of 1 to 33 leaves by `MerkleProof.verify`'s rule.
