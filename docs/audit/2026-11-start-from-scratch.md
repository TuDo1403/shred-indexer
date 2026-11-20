# `run --import`: starting from an empty disk

Plan 36 (`docs/superpowers/plans/2026-11-20-risex-indexer-36-start-from-scratch.md`). RISE mainnet, chain id 4153,
2026-11-20, release build of this branch, one macOS host. Endpoints: `--rpc https://archive.rpc.risechain.com`,
`--ws wss://rpc.risechain.com/ws`. Nothing was written to `data/mainnet`.

What changed: the storage import moved from `bin/risex-audit` into the library crate `risex-import`, and
`shred-indexer run --import --layout F --roots F [--relayers F]` uses it when there is no own snapshot and the
log holds no state. It imports at the node's newest block, writes the state to `--out-snapshot`, and starts from
that file through the start path that registers it as an anchor of `--log`. Without `--import` a run with
nothing to start from fails with the message it always had.

## Baseline (`origin/main` at the branch point, `d67f314`)

- `cargo nextest run --workspace`: 1,168 run, 22 skipped. After the change, 1,176 run (8 new: 2 in
  `tests/start.rs`, 4 in `tests/import.rs`, 2 in `crates/risex-import/tests/relayers.rs`), 0 failed.
- `scripts/check-loc.sh`: 34,521 source lines; after, 34,828 (+56 for the move, +251 for the feature).
- `scripts/check-move.sh`: the move commit differs from a pure move only by widened visibility, doc comments on
  the namespace names, `Patient::new` and `requests`, `eprintln!` turned into `warn!` and `info!`, and the new
  file headers (listed in its message).

## The runs

```
shred-indexer run --import --log $T/log --out-snapshot $T/out.snap --out $T/out \
  --config config/mainnet.toml --layout audit/layout/layout.json --roots audit/roots.toml \
  --rpc https://archive.rpc.risechain.com --ws wss://rpc.risechain.com/ws --seconds 600
```

| Run | What | Result |
|---|---|---|
| 1 | from an empty directory, `--import` | imported block 27,564,146: **115 s, 33,703 requests**, 25,388 users, 59 markets, 59 books, 96,847 positions; started from the written file (`from=Own`, 39 ms), the anchor registered; then **exit 2**: the reducer stopped on the first block (see below) |
| bootstrap | `risex-audit bootstrap --block 27564146` on the same node, 4 minutes later | 113 s, 33,703 requests, the same counts |
| diff | `risex-audit diff-snapshots` of run 1's `out.snap` against the bootstrap snapshot | **0 differences** in 14,071 balances, 59 books, 455 fee tiers, 2,480 gap entries, 59 markets, 59 oracles, 96,847 positions, 25,388 registry entries. The anchor in the log is byte for byte `out.snap`. The two files are not byte-equal (the header checksum differs: the state is serialised in a different order), as `diff-snapshots` exists to get past |
| control | `run --snapshot <bootstrap snapshot>`, 60 s | **exit 2**, the same transaction (`0x5933…3825`, block 27,564,147) and the same cause as run 1 |
| 2 | from an empty directory, `--import --on-error continue`, 300 s | imported block 27,564,440: **115 s, 33,701 requests**; running from the snapshot 0.3 s later; **catch-up 119 blocks in 2 s**, then shreds seal blocks. 418 blocks, 283 sealed from shreds, 135 from receipts, 0 rollbacks, `states_equal` true. About **2 minutes from process start to following shreds.** Exit 1 (reducer errors, below) |
| 3 | run 2's command again, same `--log` and `--out-snapshot`, 30 s | **no import** (no `importing` line); `starting state chosen from=History block=27564440` in 89 ms; catch-up of 438 blocks in 4 s |
| 4 | empty disk, no `--import` | exit 1, `nothing to start from: …; import the chain's state with risex-audit bootstrap and give it as --snapshot` |

Run 3 started from the anchor (`replayed=0`) and not from the end of run 2's log. The likely reason is that the
log's blocks hold reducer errors (below) and history does not replay through one; that was not checked.

## What the runs found that this plan did not change

**The reducer's oracle mirror disagrees with mainnet for market 21 at these blocks**, from the first block after
any import: `OracleData (log N): mark of market 21: mirrored Some(Prices { index: 89.07…, mark: 90.83…, bid: 744.3…,
ask: 744.3… }), event mark 744.3… index 744.3…`. Run 2 had 836 such errors in 5 minutes, all market 21. The control
shows it with a snapshot made by `risex-audit bootstrap` and the same binary, so it is not the import's start path
(the imported state equals the bootstrap's in every compared field), and this branch changes none of
`risex-state`, `risex-reducer`, `risex-layout`, `risex-order` or `risex-views` against its base. The imported
oracle for market 21 holds an index near 89 where the chain reports 744: the feed it is bound to, or the feed's
stored value, is of another asset, or the market's bindings changed. Not investigated here. Until it is, a run on
mainnet stops at its first block with the default `--on-error stop`, with or without `--import`.

## Not measured

- Imports on the public non-archive endpoint (`https://rpc.risechain.com`) as `--rpc`: the run used the archive node.
- With `--relayers`: no relayers file was given, so relayer fee tiers were not imported (the run warns); the
  bootstrap it is compared with also had none.
- A kill during catch-up, and a kill between writing the snapshot and registering the anchor. The code paths are
  `save_and_start` and `find_start`, covered by `tests/import.rs`, not by a live kill.
- The time of 115 s is this node on this link today; earlier audits recorded 259 to 1,308 s for the same import.
- A run that ends clean: every run above ended with reducer errors or `--on-error continue` for the market 21 reason.
