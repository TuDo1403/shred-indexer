# The follow loop split into a pending and a sealed side (plan 23)

Results of `docs/superpowers/plans/2026-11-16-risex-indexer-23-hot-loop-split.md`. Nothing is pushed or merged. Chain: RISE
mainnet (4153).

## 1. Baseline

What a sealed block costs the follow loop on `main` (`65aa1c5`), measured offline by `bin/risex-indexer/tests/seal_cost.rs`: a
stretch of a recorded event log replayed through `run` in real time, on a multi-thread runtime of 2 workers. The state at the
log's newest anchor is the start; the next 2,000 blocks are the sealed source, and every block's shreds (one per logged
transaction) are taken by the loop before the block is opened to the source, so pending is ahead of the sealed side as it is live.
`snapshot_every` is 600, no monitor, `OnError::Continue`, no event log written.

Data: a copy of `data/mainnet` (anchors, segments, open segment; 1.0 GB). Blocks 27,052,811 to 27,054,810 from the anchor 27,052,810:
2,000 blocks, 196,122 transactions (98 per block), 2,000 seals from shreds, 0 rollbacks, 0 reducer errors, pending equal to
sealed at the end.

```
RISEX_LOG_DIR=<copy> cargo test --release -p risex-indexer --test seal_cost -- --nocapture
```

Five rounds, microseconds. The histogram's buckets are coarse (the same value repeats between rounds), so read p50 and p99 as
bucket values.

| Call | count | p50 (median of 5) | p99 (median) | p99.9 (median) | max (median) |
|---|---|---|---|---|---|
| `on_tx` | 196,122 | 0 | 9 | 11 | 286 |
| `on_seal` | 2,000 | 51 (51 in all five) | 207 (191 to 207) | 479 (447 to 575) | 1,429 (1,358 to 1,481) |
| `on_rollback` | 0 | n/a | n/a | n/a | n/a |
| `snapshot_copy` | 3 (blocks 600, 1,200, 1,800) | 831 (415 to 959) | 1,372 | 1,372 | 1,372 |

`on_seal` p50 is 51 us, below the hundreds of microseconds the plan expected: the sealed apply of a block of this size takes about
that long on this machine, and the clone of the sealed state for a snapshot (`snapshot_copy`, 0.4 to 1.4 ms) is what sits above it
once per 600 blocks.

With `RISEX_ALTER_EVERY=7` (the first two transactions of every 7th block with two or more are swapped in the shreds: 285 blocks
roll back, 1,715 seal from shreds, 285 from receipts; `RISEX_EXPECT` confirms the final state equals the unaltered run's), five
rounds:

| Call | p50 (median of 5) | p99 (median) | max (median) |
|---|---|---|---|
| `on_rollback` (285 calls) | 447 | 1,151 | 1,663 |
| `on_seal` | 51 | 191 | 437 |
| `snapshot_copy` | 383 | 387 | 387 |

The rollback is the copy of the sealed state over the pending one: about 0.45 ms each.
