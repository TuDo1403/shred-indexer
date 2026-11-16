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

## 2. Two halves joined by a channel (Task 2)

`run` is now two futures joined on one task with `tokio::join!`: the pending side (`drive`, the pending reducer, the monitor)
and the sealed side (the sealed reducer, the event log, the stop causes, the grid check, history and periodic snapshots), joined
by a bounded channel of `sealed_queue` messages (1,024 in the binary). A seal on the pending side is `begin_block`, the monitor's
two calls and one send of the `Arc<Block>`; a rollback sends a request for a copy behind the blocks already sent and waits for
the answer.

Measured with the harness of section 1 on the same data and blocks, interleaved: `main`'s executable (the section 1 build of
`2c098c1`) and this branch's, alternating, 7 rounds of each, in both configurations. `RISEX_EXPECT` is `main`'s final snapshot
(written by `main`'s executable with `RISEX_OUT`): the final sealed state of all 28 runs equals it, altered runs included, and
pending equalled sealed at the end of each. Microseconds, median of 7 and range.

| Call | `main` p50 | split p50 | `main` p99 | split p99 | `main` p99.9 | split p99.9 | `main` max | split max |
|---|---|---|---|---|---|---|---|---|
| `on_tx` (196,122) | 0 | 0 | 9 | 9 | 11 | 11 | 255 (238 to 1,439) | 274 (255 to 488) |
| `on_seal` (2,000) | 51 (51 to 55) | 0 (0 to 0) | 207 (207 to 223) | 0 (0 to 0) | 511 | 87 | 1,389 (1,180 to 1,542) | 291 (201 to 528) |
| `snapshot_copy` (3) | 1,023 (575 to 1,151) | 959 (575 to 1,279) | 1,337 | 1,315 | 1,337 | 1,315 | 1,337 | 1,315 |

`sealed_backlog_max`: 4 to 5 in every split run.

With `RISEX_ALTER_EVERY=7` (285 rollbacks in every run of both):

| Call | `main` p50 | split p50 | `main` p99 | split p99 | `main` max | split max |
|---|---|---|---|---|---|---|
| `on_rollback` (285) | 447 (447 to 447) | 479 (479 to 511) | 1,407 (1,279 to 1,535) | 1,407 (1,279 to 1,535) | 4,394 (1,410 to 6,434) | 4,176 (4,067 to 5,149) |
| `on_seal` (2,000) | 51 | 0 | 207 | 0 | 496 | 229 |
| `on_tx` | 0 | 0 | 9 | 9 | 276 | 283 |
| `snapshot_copy` (3) | 415 | 415 | 422 | 475 | 422 | 475 |

`on_tx`'s count in the altered runs is not fixed (376,688 to 575,432 on `main`, 504,188 to 827,021 split): after a rollback the
orderer gives pending again the shreds it holds of later blocks, and how many it holds depends on timing.
`sealed_backlog_max`: 4 to 5.

What this shows and what it does not:

- `on_seal` is now the pending side's part of a seal, and p50 and p99 are under the histogram's first bucket (1 us): the
  targets of p50 under 20 us and p99 under 100 us are met for this measurement. But joined on one task, the sealed side's work
  still runs on the same thread between two items: when the pending side waits for its next item, `join!` polls the sealed
  side, which applies what is queued. `on_seal` proves only that the work left the item's path; a shred that arrives while the
  sealed side applies a block still waits for it. The loop is free of it from Task 3. The tail (p99.9 55 to 87 us, max up to
  528 us) is most likely the send yielding to tokio's cooperative budget (not traced): `join!` then runs the sealed side
  inside the call.
- `on_rollback` p50 went from 447 to 479 to 511 us, p99 is the same, the max is under 6.5 ms on both: under the 10 ms target.
  The rollback now waits for the sealed side to apply the blocks queued before the request, then for its copy; the copy is
  still most of it.
- `snapshot_copy` is the same copy, now made on the sealed side: off the item's path, still on the same thread (Task 5 removes
  it).
- `sealed_backlog_max` (4 to 5) counts the messages waiting when one more was sent. The sealed side runs only when the pending
  side waits, so the seals the read-ahead delivers in a burst queue up before it drains them; it says nothing yet about the
  sealed side on its own thread.
