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
- `snapshot_copy` is the same copy, now made on the sealed side: off the item's path, still on the same thread (Task 5 tried to remove it and did not: section 4).
- `sealed_backlog_max` (4 to 5) counts the messages waiting when one more was sent. The sealed side runs only when the pending
  side waits, so the seals the read-ahead delivers in a burst queue up before it drains them; it says nothing yet about the
  sealed side on its own thread.

## 3. The pending side on a thread of its own (Task 3)

With `RunOptions::pending_thread` (the binary sets it; every test before this task runs without it), the pending side runs on
an OS thread named `pending` with a current-thread runtime of its own; the sealed side stays a future on the run's task. The
sealed fetch, and with it `Ahead`'s read-ahead tasks, is spawned on the run's runtime (`drive`'s new `fetch_on`), never on the
pending thread. `stop` and `hurry` reach the thread over two oneshot channels whose senders the run keeps until the pending side
has ended; on the thread a sender dropped unsent is no signal. The thread's result comes back over a third oneshot, so no
runtime thread blocks on a join, and a panic there (the result never sent) is the run's error.

Measured with the harness of section 1, which now also prints `latency.shred_to_applied` and reads `RISEX_PENDING_THREAD=1`:
the same data and blocks, one executable (this commit's), the thread off and on alternating, 7 rounds of each in both
configurations. `RISEX_EXPECT` is `main`'s final snapshot of section 2: the final sealed state of all 28 runs equals it,
pending equalled sealed at the end of each, `reducer_errors` is 0 and the end block 27,054,810 in all. Microseconds, median of
7 and range.

| Call | off p50 | on p50 | off p99 | on p99 | off p99.9 | on p99.9 | off max | on max |
|---|---|---|---|---|---|---|---|---|
| `on_tx` (196,122) | 0 | 0 | 9 (8 to 9) | 8 (8 to 8) | 10 | 10 | 281 (274 to 467) | 280 (248 to 297) |
| `on_seal` (2,000) | 0 | 0 | 0 (0 to 0) | 2 (2 to 3) | 0 (0 to 159) | 14 (7 to 19) | 141 (1 to 262) | 21 (17 to 102) |
| `shred_to_applied` (about 195,000) | 103 (103 to 111) | 51 (51 to 55) | 447 (415 to 479) | 255 (239 to 255) | 831 (703 to 1,279) | 287 (282 to 351) | 1,490 (1,410 to 1,760) | 334 (282 to 366) |
| `snapshot_copy` (3) | 767 (447 to 1,151) | 831 (447 to 1,151) | 1,331 | 1,287 | 1,331 | 1,287 | 1,331 | 1,287 |

`sealed_backlog_max`: 4 to 6 off, 7 to 10 on. `shred_to_applied` p99 is lower with the thread in each of the 7 rounds
(239 to 255 against 415 to 479).

With `RISEX_ALTER_EVERY=7` (285 rollbacks and 1,715 seals from shreds in every run of both):

| Call | off p50 | on p50 | off p99 | on p99 | off max | on max |
|---|---|---|---|---|---|---|
| `on_rollback` (285) | 447 (447 to 447) | 447 (447 to 447) | 1,407 (1,151 to 1,535) | 1,151 (895 to 1,405) | 3,053 (1,359 to 4,100) | 1,447 (1,337 to 1,586) |
| `on_seal` (2,000) | 0 | 0 | 0 | 3 | 211 (148 to 268) | 18 (14 to 116) |
| `on_tx` | 0 | 0 | 9 | 9 | 281 (279 to 342) | 287 (269 to 368) |
| `shred_to_applied` | 127 (127 to 143) | 63 (63 to 63) | 2,815 (1,791 to 3,071) | 1,535 (1,407 to 1,663) | 3,266 (2,385 to 3,924) | 2,093 (1,987 to 2,649) |
| `snapshot_copy` (3) | 383 | 405 | 422 | 405 | 422 | 405 |

`sealed_backlog_max`: 4 to 6 off, 2 to 3 on. As in section 2, `on_tx`'s count in the altered runs is not fixed (566,216 to
903,317 off, 359,030 to 430,832 on), and with it `pending_errors` (17 to 30 off, 10 to 14 on): after a rollback the orderer
gives pending again the shreds it holds of later blocks, and how many it holds depends on timing. The sealed state and its
errors are the same.

What this shows and what it does not:

- A shred no longer waits for the sealed side: `shred_to_applied` p50 halves (103 to 51 us), p99 falls by 43 % (447 to
  255 us), p99.9 by two thirds (831 to 287 us) and max by three quarters (1,490 to 334 us). Joined, the sealed side's apply of the block before (about 50 us) ran on the
  same thread whenever the pending side waited for its next shred; on its own thread it runs beside it.
- `on_seal` cannot show this: since Task 2 it is the pending side's part of a seal only, under 1 us at p99. With the thread its
  p99 is 2 to 3 us and p99.9 7 to 19 us: the send now wakes the sealed side's task on another thread. Its max falls (141 to
  21 us), which fits section 2's reading of the joined tail (the send yielding to tokio's budget and `join!` running the
  sealed side inside the call; still not traced). Both targets
  (p50 under 20 us, p99 under 100 us) still hold.
- `on_rollback` is not worse: same p50, lower p99 and max. The rollback still waits for the sealed side to apply the blocks
  sent before it and then for its copy, but that side has been applying them meanwhile instead of only when the pending side
  waits.
- `sealed_backlog_max` now says how far the sealed side fell behind while it ran beside the pending side: 7 to 10 messages,
  most likely while it copied its state for a snapshot (about 1 ms, several blocks at this replay's pace; not traced). In
  the altered runs every rollback waits for the queue to drain, so it stays at 2 to 3.
- The harness's shred timings are not live latencies. One block's shreds (98 on average, one transaction each) go into the
  channel at once and the feeder waits until the loop has taken them, so `shred_to_applied` here is mostly the wait behind
  the earlier shreds of the same burst; a shred's receive and parse times are the feeder's send time, so `shred_queue` and
  `shred_handover` are not measured. Only the difference between off and on means something.
- Live, the shred stream task still runs on the main runtime (Task 4 moves it to the pending thread): every shred then
  crosses from that task to the pending thread, a wake this harness does not have. Whether it costs more than the thread
  saves is for Task 6's live pairs.
- The thread is not pinned, and an offline replay of under a second does not show the stalls of 50 to 70 ms in which the
  loop's thread was not running (`docs/audit/2026-11-tail.md`). The harness runs without the monitor, whose calls are on the
  pending thread in the binary: unchanged, not measured here.
- `snapshot_copy` is the same copy on the sealed side, now off the pending thread but still on the run's task (Task 5 tried to remove it and did not: section 4).

## 4. Writing snapshots from the sealed state without a copy: tried, not adopted

Tried: the sealed side writes the periodic and the history snapshot straight from its state with the blocking
`risex_store::write` and `risex_history::write_snapshot`, with no clone, no spawned task and no "a write still running" rule.
The code is not in the tree: `snapshot_copy` and the spawned writes stay as they were. What stays is the test
`a_snapshot_is_of_the_block_it_is_named_for` (tests/split.rs: the periodic and history snapshots equal the reference
follower's sealed state at the block in their header) and the harness variable `RISEX_SNAPSHOT_EVERY`.

Measured with the harness of section 1, `RISEX_PENDING_THREAD=1`, `RISEX_EXPECT` set to `main`'s final snapshot (all 28 runs
equal it, `states_equal` true, end block 27,054,810), the same 2,000 blocks. Two executables, alternating, 7 rounds each: before
is `b87c868` (plus the harness variable), after is the tried change. Peak memory is `/usr/bin/time -l` maximum resident set of
the whole test process, which also holds the log's 2,000 blocks and their shreds. Median and range. Microseconds unless
noted. Before's write column is the clone (`snapshot_copy`), after's is the write itself.

| `snapshot_every` | | snapshots | clone / write p50 | clone / write max | `sealed_backlog_max` | `shred_to_applied` p99 | `on_seal` max | peak MB |
|---|---|---|---|---|---|---|---|---|
| 600 | before | 3 | 895 (767 to 1,279) | 1,313 | 8 (6 to 9) | 255 | 17 | 930 |
| 600 | tried | 3 | 13,189 (12,883 to 13,663) | 13,189 (12,883 to 14,981) | 114 (105 to 136) | 255 | 16 | 925 |
| 100 | before | 17 to 18 | 351 (351 to 383) | 1,216 | 11 (8 to 12) | 239 | 20 | 997 |
| 100 | tried | 20 | 12,287 (12,287 to 13,311) | 15,407 | 799 (756 to 843) | 239 | 17 | 1,039 |

What this shows:

- A write with its file sync takes 12 to 15 ms here, 15 to 35 times the clone it replaces (0.4 to 1.3 ms). Before, the
  sealed side paid only the clone and a spawned task did the write; tried, it pays all of it.
- The pending side does not see the difference: `shred_to_applied`, `on_seal` and `on_tx` are the same. Since Task 2 the clone
  already runs on the sealed side, so removing it gains the pending loop nothing.
- The sealed side falls behind by what the harness feeds during a write: `sealed_backlog_max` 114 at 600 (105 to 136 in every
  round) against 8, and 799 at 100 against 11, with a queue of 1,024. The plan's gate (under 100 blocks at the default
  interval) is not met.
- Peak memory is the same at 600 (925 against 930 MB) and 4 % higher at 100 (1,039 against 997), most likely the queued blocks.

Caveats: the harness feeds blocks about 0.4 ms apart where live blocks come about 1 s apart, so a 13 ms write that costs 100
queued blocks here would be a few blocks live; the backlog measures the sealed side against a burst, not live. The harness has 3
periodic snapshots in 2,000 blocks at 600, which is why 100 is also reported. It feeds shreds before receipts. Not measured: the
disk of the production host and a live pair.

Decision: not adopted. No gain for the pending side after Task 2, and the sealed side would pay 13 ms instead of about 1 ms per
snapshot and queue more blocks behind it.
