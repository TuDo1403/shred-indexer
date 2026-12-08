# The follow loop split into a pending and a sealed side (plan 23)

Results of `docs/superpowers/plans/2026-11-16-risex-indexer-23-hot-loop-split.md` at `81f3780c`. Nothing is pushed or merged. Chain: RISE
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

The rounds of this document ran the executable that command builds directly
(`target/release/deps/seal_cost-<hash> --nocapture`, the same code), because the shell wrapper used here cut the test's
standard output. "The newest anchor" is, exactly, the newest state range with room for `RISEX_BLOCKS` blocks after its anchor,
else the widest (section 5 names the one case where that matters).

Five rounds, microseconds. The histogram's buckets are coarse (the same value repeats between rounds), so read p50 and p99 as
bucket values. `snapshot_copy` has three samples per run, so its p99, p99.9 and max are one and the same sample.

| Call | count | p50 (median of 5) | p99 (median) | p99.9 (median) | max (median) |
|---|---|---|---|---|---|
| `on_tx` | 196,122 | 0 | 9 | 11 | 286 |
| `on_seal` | 2,000 | 51 (51 in all five) | 207 (191 to 207) | 479 (447 to 575) | 1,429 (1,358 to 1,481) |
| `on_rollback` | 0 | n/a | n/a | n/a | n/a |
| `snapshot_copy` | 3 (blocks 600, 1,200, 1,800) | 831 (415 to 959) | 1,372 | 1,372 | 1,372 |

`on_seal` p50 is 51 us, below the hundreds of microseconds the plan expected: the sealed apply of a block of this size takes about
that long on this machine, and the clone of the sealed state for a snapshot (`snapshot_copy`, 0.4 to 1.4 ms) is what sits above it
once per 600 blocks.

The replay is not the live stream: every transaction is a shred of its own (live, one shred carries several), the shreds are
numbered afresh from the sealed block's transactions, so the orderer counts every block in `logless_differences` (2,000 here),
and the whole replay takes under a second where live it would take 2,000 seconds.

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
- Live, the shred stream task runs on the main runtime (Task 4 moved it to the pending thread and is reverted, section 6):
  every shred then crosses from that task to the pending thread, a wake this harness does not have. Whether it costs more than the thread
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

## 5. Proof (Task 6)

Only the offline half was run: the link was degraded for the whole session (below), so the live pairs (Steps 3 to 5) were not
made.

### Equality on mainnet (Step 1)

The plan's range, from the anchor 27,052,810 to 27,065,178: 12,368 blocks (27,052,811 to 27,065,178), 2,673,107 transactions. The
plan's `RISEX_BLOCKS=12369` counts the anchor too. The harness takes the newest state range with room for `RISEX_BLOCKS` blocks
after its anchor; the range of 27,052,810 ends at 27,065,178 (the block before the next anchor, 27,065,179), so it has room for
12,368, and with 12,369 the harness would have taken the range of 27,032,810 instead. Every run below used `RISEX_BLOCKS=12368`
and ended at 27,065,178.

Three runs, one after the other:

- **`main`**: the harness of `2c098c1` (Task 1's commit, `run` as on `main`), built from that commit's tree in a scratch
  directory outside the repository, with its print extended by `undecodable` and `inexact` (only the print; this branch's
  harness prints them from `6f4a12c` on). It kept its final snapshot with `RISEX_OUT`.
- **joined** and **threaded**: this branch's harness (`6f4a12c`), without and with `RISEX_PENDING_THREAD=1`, each with
  `RISEX_EXPECT` set to `main`'s snapshot.

| | `main` | joined | threaded |
|---|---|---|---|
| end block | 27,065,178 | 27,065,178 | 27,065,178 |
| final sealed state equal to `main`'s (`RISEX_EXPECT`) | the reference | yes | yes |
| pending equal to sealed at the end | yes | yes | yes |
| `reducer_errors`, `pending_errors`, `undecodable` | 0, 0, 0 | 0, 0, 0 | 0, 0, 0 |
| `inexact` | none | none | none |
| seals from shreds / from receipts, rollbacks | 12,368 / 0, 0 | 12,368 / 0, 0 | 12,368 / 0, 0 |
| `shred_txs` | 2,673,107 | 2,673,107 | 2,673,107 |

0 differences.

The same three runs' timings, microseconds, p50 / p99 / p99.9 / max, one run each (the proof, not an A/B; sections 2 and 3 are
the A/B). `main`'s harness of `2c098c1` does not print `shred_to_applied` (Task 3 added it). Peak memory is the whole test
process (`/usr/bin/time -l`), which holds the 12,368 blocks twice.

| | `main` | joined | threaded |
|---|---|---|---|
| `on_tx` (2,673,107) | 0 / 7 / 12 / 907 | 0 / 7 / 11 / 2,501 | 0 / 7 / 10 / 1,195 |
| `on_seal` (12,368) | 87 / 383 / 575 / 3,526 | 0 / 0 / 3 / 497 | 0 / 2 / 17 / 27 |
| `shred_to_applied` (2.67 million) | not printed | 207 / 639 / 895 / 4,284 | 111 / 319 / 383 / 1,241 |
| `snapshot_copy` (20) | 415 / 3,463 / 3,463 / 3,463 | 447 / 2,173 / 2,173 / 2,173 | 415 / 1,396 / 1,396 / 1,396 |
| `sealed_backlog_max` | n/a | 5 | 5 |
| peak memory, MB | 5,844 | 6,560 | 6,733 |

Over six times the blocks of sections 1 to 3, the picture is the same: the seal is off the pending loop (`on_seal` p99 2 µs
threaded against 383 µs on `main`, max 27 µs against 3.5 ms), and with the thread a shred waits half as long at p50 and p99.
`main`'s `on_seal` p50 is 87 µs here against 51 µs over the first 2,000 of these blocks (section 1); not separated.

### Rollbacks (Step 2)

`RISEX_ALTER_EVERY=50` (the first two transactions of every 50th block with two or more are swapped in the shreds), three rounds
of the three runs, alternating, each with `RISEX_EXPECT` set to Step 1's snapshot. All nine ended at 27,065,178 in Step 1's
state, with pending equal to sealed, no reducer error, no undecodable log and no inexact mark. Rollbacks; seals from shreds /
from receipts; `pending_errors`; `on_rollback` p50 / p99 / max in microseconds (247 or fewer samples, so p99.9 is the max):

| Round | `main` | joined | threaded |
|---|---|---|---|
| 1 | 247; 12,121 / 247; 6; 511 / 959 / 1,398 | 247; 12,121 / 247; 6; 575 / 1,407 / 1,690 | 247; 12,121 / 247; 6; 575 / 1,023 / 1,502 |
| 2 | 247; 12,121 / 247; 6; 479 / 895 / 2,566 | **41; 2,057 / 10,311; 0**; 575 / 2,124 / 2,124 | 247; 12,121 / 247; 6; 575 / 1,151 / 13,554 |
| 3 | 247; 12,121 / 247; 6; 479 / 895 / 2,991 | **99; 4,867 / 7,501; 2**; 575 / 1,062 / 1,062 | 247; 12,121 / 247; 6; 575 / 1,151 / 1,414 |

- **`main` and the threaded branch, the binary's configuration:** 247 rollbacks in every run, above 100, with the same seals
  and the same 6 pending errors. `on_rollback` p99 on the branch is 1,023 to 1,151 µs threaded (1,062 to 2,124 joined): under
  10 ms. One threaded rollback took 13.6 ms (round 2; that run's `shred_to_applied` max, 14.0 ms, is the same moment); the other
  eight runs' maxima are 1.1 to 3.0 ms. One sample of 741 threaded rollbacks, not traced.
- **Joined, rounds 2 and 3: pending lost its lead** for 10,311 and 7,501 of the 12,368 blocks: they sealed from their
  receipts with nothing of them in pending, the altered ones among them, so those did not roll back (`completed_blocks` and
  `broken_blocks` 0). The states are the same; the counts are not.
  The sealed side's counts on that state are unaffected (no reducer error in any run); `pending_errors` falls with the
  transactions pending applied.

Why, measured with a probe built once and not committed (in `GatedSource`, the largest gap between the newest block the feeder
had opened and the block the sealed fetch asked for), four more rounds of joined and threaded, altered every 50:

| Round | joined: gap, rollbacks, seals from receipts | threaded: gap, rollbacks, seals from receipts |
|---|---|---|
| 1 | 15, 247, 247 | 14, 247, 247 |
| 2 | 43, 247, 247 | 14, 247, 247 |
| 3 | 38, 247, 247 | 16, 247, 247 |
| 4 | **114, 114, 6,756** | 11, 247, 247 |

The lead was lost in the one run whose gap passed 64, `risex_order::MAX_AHEAD`: the orderer starts no block more than 64 ahead
of the next sealed one, and a block whose first shred it did not take is applied from its receipts. No shred was late
(`late_shreds` 0): the shreds of the blocks lost were too far ahead, not behind.

How the gap grows is the harness's: its feeder opens the next block as soon as the loop has taken the shreds of the one before,
without waiting for a seal, so the shreds run ahead of the sealed fetch whenever the fetch is late, and `drive`'s biased select
takes a ready shred before a fetched block, so a fetched block is taken only in a moment when the shred channel is empty.
Joined, those are also the moments in which `join!` runs the sealed side, which then applies the blocks queued for it; most
likely that is what lets the fetch fall further behind (not traced). Threaded the gap stays at 11 to 16; `main`'s harness has no
probe, but its counts were the threaded ones in every round. Live, shreds come about one block a second, and the gap could only
reach 64 if the receipts came over a minute late, which `MAX_AHEAD` is for. The binary always runs threaded
(`RunOptions::pending_thread`); the joined mode is what the tests run, on short inputs. So this is a property of the harness in
the joined mode, not a difference of state, but Step 2's "the same rollbacks in all three" holds only for `main` and the
threaded branch: in 3 of 7 joined runs it does not.

### The link (Steps 3 and 6)

Three `eth_blockNumber` calls to `https://rpc.risechain.com`, five times, on 2026-11-16 (+07), each call a new connection:

| Time | curl, total s | TCP connect s | TLS done s |
|---|---|---|---|
| 20:36 | 0.59, 0.51, 0.53 | | |
| 20:36 | 0.51, 0.50, 0.47 | 0.135 to 0.145 | 0.29 to 0.33 |
| 20:38 | 0.47, 0.52, 0.49 | 0.142 to 0.145 | 0.28 to 0.34 |
| 20:43 | 0.61, 0.54, 0.48 | 0.143 to 0.147 | 0.29 to 0.35 |
| 20:48 | 0.47, 0.54, 0.48 | 0.143 to 0.150 | 0.29 to 0.35 |

`cast block-number` at 20:43: 0.91, 0.49 and 0.52 s. Every call was above 0.3 s: by the plan's rule a degraded hour, and no
live comparison is decided from it. The TCP connect alone (one round trip) is 0.14 s, so a call on a new connection (TCP, TLS,
request: three round trips) cannot come under 0.3 s from this host on this route at all. Besides, the tip was 27,230,872 and
the newest anchor in `data/mainnet` 27,065,179: 165,693 blocks (about 46 hours) behind, so a live run needs a fresh `bootstrap`
first.

Not run, and so unproven: Step 3 (the two live pairs and their table), Step 4 (Task 4's verdict from a third pair), Step 5 (the
stalls). The offline harness cannot stand in for them: it feeds the loop's channel directly, so it has no socket, no parse and
no stream task, and it cannot show a stall of 50 to 70 ms in runs of 6 to 8 seconds; the stall method of
`docs/audit/2026-11-tail.md` needs the live `slowest_tx`, `slowest_seal` and `slowest` lists to start from.

## 6. Task 4's verdict: reverted

Task 4 (`b87c868`, the shred stream started and closed on the pending thread) is reverted. It could only be judged live, no
live pair justified it, and the measure the plan names for it is biased in its favour: with the stream on the pending thread,
`recv` is stamped when that thread reads the socket, so the time a frame waits in the kernel's buffer while the thread applies
other shreds is in none of `shred_queue`, `shred_handover`, `shred_to_applied`, `slowest` or the lead times, and the monitor's
`shred_to_detected` is biased the same way. Numbers from before and after it would stop being comparable, and a lower
`shred_handover` p50 could come from where the clock starts. Parse and apply would also share one thread: under a burst a
shred's apply waits behind the parse of later frames.

The stream task is on the main runtime again, as on `main`: it reads the socket promptly, and the crossing to the pending
thread is counted in the stages. The pending side keeps its thread. Whether the stream belongs on that thread is a question for
a live pair that does not start its clock at `recv` (`on_tx`, the stall lists, the seals from shreds against from receipts,
`late_shreds`, the exit code); until one exists, it stays where `main` has it.

## 7. Targets, and what is left

| Target (plan) | Reached | Verdict |
|---|---|---|
| A seal on the pending loop (`on_seal`), p50 under 20 µs, p99 under 100 µs | offline 0 / 2 µs threaded (sections 3 and 5; 12,368 blocks: p99.9 17, max 27 µs), 0 / 0 joined | met offline; live unproven |
| No copy of the sealed state on the pending loop | the copy is the sealed side's since Task 2, on another thread since Task 3 (`on_seal` max 27 µs threaded across 20 copies) | met offline; live unproven |
| No grid check on the pending loop | the check is the sealed side's since Task 2 | met by construction, except through a rollback or a full queue, which wait for the sealed side, the check included (up to 10 s per new market), as on `main`; not measured, no market opened in the replays |
| A rollback under 10 ms | p99 1.0 to 1.2 ms threaded over 741 rollbacks; one of them took 13.6 ms | met at p99 offline; live unproven (rollbacks were 0 in the recent live runs) |
| `shred_handover` under 5 µs at p50 and 50 µs at p99 (Task 4) | Task 4 reverted (section 6); not measured | dropped |
| `shred_to_applied` live: p50 not above the control's, p99 below it | not measured live; offline the thread halves p50 and p99 (section 3; 12,368 blocks: 111 / 319 against 207 / 639 joined) | unproven live |
| Step 1: equal states and counts | 0 differences | met |
| Step 2: the same rollbacks in all three, above 100 | 247 in every run of `main` and the threaded branch; joined lost its lead in 3 of 7 runs | met for the binary's configuration; not for the joined mode (above) |
| Step 5: the stalls | live only | unproven |

Left:

- **The live pairs** (Steps 3 to 5) on a healthy link and from a fresh `bootstrap`; Task 4 is reverted (section 6).
- **The joined mode's lost lead** in the harness (section 5). Not a state difference. If the tests ever replay long inputs in
  the joined mode, the feeder should wait for the block before to seal.
- `b967f14` is typed `test(indexer)` but also changes production code: the pending thread's stack is 8 MiB
  (`pending.rs`, the monitor and the reducer run on it) instead of the 2 MiB default. `7d2e568` is also typed
  `test()` and adds the `sealed_queue > 0` check in `run.rs`.
- The plan's `RISEX_BLOCKS=12369` for the range is one too many (Step 1 above).

Reproduce (Steps 1 and 2; `<main>` is the harness built from `2c098c1`, `<branch>` from this branch, both by
`cargo test --release -p risex-indexer --test seal_cost --no-run` and run directly):

```
RISEX_LOG_DIR=<copy> RISEX_BLOCKS=12368 RISEX_OUT=ref.snap <main> --nocapture
RISEX_LOG_DIR=<copy> RISEX_BLOCKS=12368 RISEX_EXPECT=ref.snap <branch> --nocapture
RISEX_LOG_DIR=<copy> RISEX_BLOCKS=12368 RISEX_EXPECT=ref.snap RISEX_PENDING_THREAD=1 <branch> --nocapture
# Step 2: the same three with RISEX_ALTER_EVERY=50, all with RISEX_EXPECT=ref.snap
```

The link check: `curl -w '%{time_total}' -X POST -H 'content-type: application/json' --data
'{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' https://rpc.risechain.com`, three times.

## 8. After the review: merged with `main`, fixes and proofs

The branch was brought up to date with `main` (plan 22, `1b2c84a`) by a merge commit, and the review's findings were fixed on it.
Every number below is from this session (2026-11-17); the link was degraded (`eth_blockNumber` 0.48 to 0.53 s a call on the public
endpoint, 0.86 to 0.91 s on the archive one), so the live latencies are a comparison of two binaries at the same time and not an
absolute figure.

### What was merged and where the monitor is called

`drive`'s `on_item` takes `last`, `MonitorOptions` has `batch`, and the monitor is driven by `before_tx`, `note_tx` and `flush`. The
textual conflicts (`run.rs`, `tests/follow.rs`) were resolved by taking the branch's `run.rs` (the loop is in `pending.rs`); the
real change is in `PendingSide::run`:

| Step | Monitor calls (pending side) |
|---|---|
| Transaction | `before_tx(state, block)`, then the reducer applies it, then `note_tx`, then `flush` when `last` |
| Seal | `flush`, then the reducer's `begin_block`, then `time_moved` and `sealed_through(block, cleared)` |
| Rollback | no flush before the wait for the sealed side's copy; after it, `rolled_back` on the restored state, which republishes what was noted and not flushed |
| End of the loop | `flush` of what is noted, then `stopped` if the sealed side ended the run on a cause, then `finish` |

A batch still never spans a seal, a rollback or a change of block time. Test: `monitor.rs::the_transactions_of_one_shred_are_one_batch`
(a shred of three transactions is one batch; it failed with `max_batch` 1 before the port).

**Ruling: notes left when the loop breaks off are flushed before `finish`.** They are of transactions applied to a pending state
that stands (the break happens before the next item is applied), so their verdicts are as valid as any pending verdict; dropping
them would leave the consumer behind for no reason. There is no deterministic test: the break can only fall between two
transactions of one step when the sealed side closes in the middle of that step, which needs the threaded mode and a race.

### The monitor does not say "settled" for a state the sealed side has not cleared

`sealed::Progress` (shared by an `Arc`) holds the last block whose causes passed (`cleared`, starting at the snapshot's block) and
where the sealed side ended the run on a cause. The pending side settles a suspect period (`Monitor::sealed_through`) only when
`cleared` has reached the block it began at, and ends a run the sealed side stopped with `Monitor::stopped`, which tells the
consumer the state is suspect from the cause's block. Tests (`monitor_split.rs`, both failed first): a reducer error sealed while
the sealed side is held three seconds in a grid check is not followed by "settled" until the sealed side passed it (the closeout
of the next block comes before the end of the doubt); a grid the order book does not confirm, which pending never sees, ends the
run with one `suspect` line at the cause's block.

**Ruling: with `--on-error continue`, a block with causes still advances `cleared`.** The operator chose to go on past them, and
`main` cleared the doubt at that seal as well. Only a block the run stops on does not.

**2026-11-18, reversed by convergence phase 1 (`docs/audit/2026-11-correctness.md`, Task 2).** Under `--on-error continue` a block
with causes no longer advances `cleared`, no snapshot (periodic or final) is written from the first cause, and the monitor is told
`stopped` at it, so the doubt is never settled. The owner was told and did not object.

**Ruling: the doubt ends at the first pending seal after the sealed side passed the block**, not at the next shred. On a live chain
that is the next block; two tests that had the error in the last block of the run (`a_pending_error_is_suspect_and_cleared_at_the_seal`
and its batched twin) got a third block for it.

### Task 4 reverted

`git revert b87c868` (commit `3250774`, typed `revert`), with the conflicts in `run.rs`, `tests/common/mod.rs` and
`tests/split_thread.rs` resolved to the reverted side while keeping the tests added after it (hurry, stop cause). Section 6 now says
why. The pending side keeps its thread.

### Smaller fixes

- **A stop cause with a silent chain** ended after the 60 s drain: pending held the shred of a block no seal would complete. The
  sealed side's closing now joins `hurry`, and the "the snapshot is of the last sealed block" line is not logged when the run ended on
  a cause (no snapshot is written). Test `split.rs::a_stop_cause_with_a_silent_chain_ends_the_run_at_once` (failed first: the
  30 s timeout elapsed).
- **A rollback no longer frees the old pending state on the shred thread.** `ToSealed::Copy` carries the old `Reducer`; the sealed
  side clones its state, gives the copy the old state's reporting setting, answers, and only then drops the old one. The first
  version, `clone_from` into the old state, was measured and not kept: the derived `clone_from` clones and then drops the old state
  before it can answer, so the drop stayed on the path the pending side waits behind (`on_rollback` p50 703 against 575 to 639 µs
  before). Answering first: 12,368 blocks with 247 forced rollbacks, pending on its thread, `on_rollback` of the commit before
  against the commit after, four interleaved runs each:

  | | p50 | p90 | p99 | max |
  |---|---|---|---|---|
  | before (`9884ecf`) | 639, 639, 639, 639 | 767, 767, 767, 831 | 1,151 to 1,535 | 2,014 to 3,549 |
  | after (`5a8e360`) | 511, 511, 511, 511 | 639, 639, 703, 639 | 767 to 2,303 | 1,748 to 16,747 |

  The median and the 90th percentile are lower by one to two buckets in every pair; the p99 and the maximum are noise (they are a
  few of 247 rollbacks, and one pair's maximum was 16.7 ms on the "after" side). `State::contracts()` was added for the empty
  state that stands in for the old one while it is away. Reporting stays on after the rollback: `monitor.rs::the_monitor_still_sees_changes_after_a_rollback`.
- **A panic on the sealed side** was not caught: it unwound through `run`. The sealed side now borrows the log handle and its panic is
  caught in `run`, which finishes the writer and returns "the sealed side panicked" as the run's error. Test
  `split.rs::a_panic_on_the_sealed_side_is_the_run_s_error_and_the_log_is_finished` (failed first: the panic reached the test).
  `run` was split (`finish_log`, `write_outputs`, `guarded`) to stay under the line limit.

### A rollback the sealed side never answered

`restore` puts an empty stand-in in `reducer` while the copy is away. If the sealed side ends meanwhile, the loop breaks with the
stand-in in place, and the end-of-run flush would have published the noted accounts as records of an empty state. `finish_monitor`
now flushes only when the rollback completed (the suspect notice of `stopped` still goes out); `restore`'s comment says `reducer` is
not pending's state on `Break`. Test: `pending.rs::nothing_noted_is_published_after_a_rollback_that_did_not_complete` (failed first,
on the signature). The run's report is not false in that case: the sealed side only ends this way on a stop cause (exit code 2,
`stopped_on` set), a recorded-stop failure or a panic (both return an error), so `states_equal` is false because the stand-in
differs from the sealed state, as it is for any stopped run whose pending was ahead.

### Tests added

`split_thread.rs` (threaded mode): a rollback while the sealed side lags in a 300 ms grid check ends where the joined run does;
a queue of one with twenty blocks makes the pending side wait and loses nothing (equal state and counters); the monitor's consumer
is told the same changes with a batch of 1 and of 32 as in the joined mode, and the same units. `monitor_split.rs`, `split.rs` and
`monitor.rs` as above.

### Proof

- `cargo test --workspace`: 921 passed, 0 failed, 16 ignored (`main`: 893). `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --all --check`, `scripts/check-file-length.sh` (warnings only; `state.rs` is 504 lines now), `scripts/check-commits.sh main..HEAD`: clean.
  `monitor_shards::a_shard_that_fell_behind_is_reset_and_equals_a_fresh_start` (plan 22's, wall-clock based: it holds a shard for 400 ms)
  failed twice in runs made while other builds were running, and passes alone (five runs); it is not touched here.
- **The monitor against the full sweep** over mainnet 27,052,810 to 27,065,178 (12,368 blocks, 2,673,107 transactions, a
  clone-on-write copy of `data/mainnet`), 247 rollbacks injected: 1 shard 0 differences, 4 shards 0 differences, and 2 shards with
  `RISEX_MONITOR_BATCH=32` 0 differences (max batch 32, 90,321 flushes). This test drives `Monitor` directly: it does not run
  `pending.rs`, so the call sites are covered by the run-level tests above and by the live runs, not by it.
- **The PR's equality runs** (`tests/split.rs`, `split_thread.rs` in the workspace run; the `seal_cost` harness over the same 12,368
  blocks, final state compared with the pre-split harness of `2c098c1`, which `main` lacks): equal in joined and in threaded mode, with
  and without 247 forced rollbacks (`RISEX_ALTER_EVERY=50`), also with the final rollback code.
- **`risex-audit shadow`** over `recordings/replay-26946853` (blocks 26,946,853 to 26,947,852): the end snapshot of this branch against
  `main`'s `diff-snapshots`: `different` is empty (0 different).

### Live

Fresh `risex-audit bootstrap` at block 27,288,100 (57 markets and books, none failed, 32,510 requests, 1,012 s). Then at the same time,
from that snapshot, 1,200 s each, `main`'s binary (`1b2c84a`) and this branch, both `run --monitor --shards 2 --log <dir>` (batch 32,
the default):

| | this branch | `main` |
|---|---|---|
| Exit code | not captured (the report meets every condition of the success test: no error, equal states, nothing unsealed, 0 receipts since shreds) | same |
| Blocks (catch-up) | 3,225 (2,107) | 3,226 (2,110) |
| Sealed from shreds / from receipts | 975 / 2,250 | 988 / 2,238 |
| Reducer errors, pending errors, rollbacks, stream gaps | 0, 0, 0, 0 | 0, 0, 0, 0 |
| `states_equal` | yes | yes |
| Log `written` / `blocks`, dropped, gaps | 3,225 / 3,225, 0, 0 | 3,226 / 3,226, 0, 0 |
| Shred to applied p50 / p99 / p99.9 (µs) | 87 / 575 / 2,047 | 87 / 575 / 2,047 |
| Shred queue p50 / p99 (µs) | 39 / 383 | 39 / 383 |
| Shred handover p50 / p99 (µs) | 21 / 319 | 19 / 319 |
| `on_tx` p50 / p99 (µs), about 516,000 | 0 / 191 | 0 / 191 |
| `on_seal` p50 / p99 / max (µs) | **35 / 191 / 2,971** | 159 / 831 / 4,314 |
| Monitor `shred_to_detected` p50 / p90 / p99 / p99.9 (µs) | **87 / 239 / 575 / 2,047** | 87 / 239 / 575 / 1,919 |
| Monitor `batch_delay` p50 / p99 (µs) | 43 / 287 | 39 / 287 |
| Monitor records, flushes, max batch, queue overflows, suspect periods | 165,761, 163,784, 32, 0, 0 | 166,087, 164,374, 32, 0, 0 |
| `sealed_backlog_max` | 3 | |

The time from a shred to its verdict is the same in both at every percentile the run resolves (87 µs at the median, against 79 µs
that `main` measured with the same flags on 2026-11-17 and 511 µs at p99: this link's day and the other run on the machine make up
the difference, and the two binaries were measured together). What the split changes is the seal: `on_seal` on the shred path
drops from 159 µs at the median to 35 µs (p99 831 to 191). The monitor ends the run with no suspect period and 0 units on both.
The end snapshots are of different blocks (27,291,325 and 27,291,326) and were not compared; the sealed state of each equalled its
own pending state.

Signals, this branch, from the first run's end snapshot with `--monitor --shards 2 --log`, 25 s after catch-up: one SIGINT: exit 0,
70 blocks, nothing unsealed, `states_equal`, log 70 written for 70 blocks; two SIGINTs one second apart: exit 0, 39 blocks, nothing
unsealed, `states_equal`, log 39 for 39 (the drain had finished before the second signal reached it, so this does not exercise
`hurry` live; `a_hurry_reaches_the_pending_thread_and_ends_the_drain` does, offline).

### Not done

- Exit codes of the two 20-minute runs were not captured (the processes were started in the background without `wait`).
- The break-off flush has no deterministic test (above).
- No live run with a rollback, a sealed-side lag or a stop cause: none happened in the 20 minutes (0 rollbacks, as in earlier live runs).
