# The monitor's cost on the follow loop (plan 22)

Results of `docs/superpowers/plans/2026-11-15-risex-indexer-22-monitor-loop-cost.md` at `81f3780c`. Branch `tudo/loop-cost-a12872`, from `main`
at `40ab287` (plan 20 is in `main`). Nothing is pushed or merged. Chain: RISE mainnet (4153), contracts v0.1.30. All figures are
from a clone-on-write copy of `data/mainnet`, range 2 (state 27,052,810, blocks 27,052,811 to 27,065,178: 12,368 blocks,
2,673,107 transactions) unless said otherwise.

## 1. Where the 47 microseconds go

### 1.1 The accounts a transaction touches

`bin/risex-indexer/tests/monitor_touched.rs` (ignored; `RISEX_MONITOR_LOG`, `_FROM`, `_TO`) applies the log with reporting on and
no monitor, takes the touched users after every transaction (once each, as the publisher folds them) and counts.

| | |
|---|---|
| Transactions / records (touched accounts, once per transaction) | 2,673,107 / 2,534,402 (0.95 a transaction; 167,341 transactions touch nobody; at most 13 in one) |
| Distinct accounts touched in the range | 1,778 |
| Records per block / **distinct** accounts per block | 204.9 / 15.7 |
| Distinct records if folded once per 10 transactions / once per 50 (windows never span a block) | 930,174 (2.7 times fewer) / 465,054 (5.4 times fewer) |
| Share of all records: the 10 / 20 / 50 busiest accounts | 90.4 % / 96.9 % / 99.0 % |
| The busiest accounts' touches | 1,323,379 (52 % of all records), 464,577, 92,307, 81,503, ... |
| Resting orders of the 20 busiest accounts at each touch (median / maximum) | 635 / 840 |
| Their pending fills at each touch (median / maximum) | 0 / 25; 6.3 % of the 50 busiest's touches have any |
| Resting orders of other touched accounts (a sample of 381 records, median / maximum) | 0 / 92 |

So the loop's cost is the cost of folding market makers, one of them for every second transaction, each with hundreds of resting
orders: a median of 635 orders against under 1 for an ordinary account. Batching can save at most what the distinct counts show
(2.7 times at 10 transactions, 5.4 at 50, 13 per block); no cache can save the first fold of an account after a change.

### 1.2 One fold, by size

`crates/risex-views/benches/risk.rs`, group `risk_by_size` (reads `RISEX_SNAPSHOT`; measures nothing without it, so CI is
unaffected). State: `risex-audit history state-at --block 27059000` (a sealed state; 297 accounts with an order, **none with a
pending fill**: three more states after a transaction in the middle of a block, 27,059,100, 27,059,700 and 27,060,300, had none
either, so pending fills are measured on the replay below). `record` for the 20 accounts with most orders, median of 200 calls:

| Resting orders | Legs | `record` |
|---|---|---|
| 780 | 28 | 21.1 us |
| 754 | 25 | 22.1 us |
| 636 | 53 | 25.9 us |
| 110 / 87 / 79 / 78 | 3 to 5 | 3.2 to 4.4 us |
| 58 / 57 / 52 / 50 | 3 to 21 | 2.3 to 5.5 us |
| 43 to 49 | 1 to 4 | 0.75 to 3.4 us |
| 1 to 2 (ordinary accounts) | 1 to 5 | 0.3 to 0.7 us |

About 0.4 us for the account plus 28 ns for each resting order. The group over 20 accounts with most orders: 138.8 us
(6.9 us each); the 20 with most pending fills in that state (none have any: they are the first 20 by account number, 82.7 us);
1,000 ordinary accounts with a leg: 1.377 ms (1.4 us each).

Over the replay (`monitor_touched`, the 50 busiest accounts at each of 2,510,000 touches, `record` timed on the state at that
moment): median **25.3 us without pending fills (2,351,253 touches), 26.4 us with (158,716 touches)**, maximum 2.2 ms and
0.73 ms. A pending fill adds about 1 us at the median; it is not what the median pays.

### 1.3 Where it goes

The replay of range 2 with the monitor, one shard called directly, thresholds on, no comparison (`monitor_log` with
`RISEX_MONITOR_NOCHECK=1`), 38 us a transaction on average (median 43 us as `detect`, 111 us at the 99th percentile), sampled
for 40 s with `/usr/bin/sample` while it ran. 31,570 samples are inside `Monitor::after_tx`; the table splits them by call tree:

| | Samples | Share | Mean us / tx |
|---|---|---|---|
| **Folding the touched accounts, `record`** | 17,420 | 55.2 % | 20.9 |
| of which: each order's notional (`mulWad`, one 256-bit division per order) | 6,633 | 21.0 % | 7.9 |
| each order's open steps (`claimable_of`, a scan of the order's level) | 3,858 | 12.2 % | 4.6 |
| pending fills (`projected_chunks`: copies the levels that have a pending segment, after a scan of every level of the book) | 3,483 | 11.0 % | 4.2 |
| gaps lookups | 577 | 1.8 % | 0.7 |
| finding the active markets, hashing, loops (`record` itself) | 2,469 | 7.8 % | 3.0 |
| projection, sort, allocation | 400 | 1.3 % | 0.5 |
| **The shard's check after the transaction** (`Shard::commit`) | 9,419 | 29.8 % | 11.3 |
| of which: the verdicts of the changed records (`verdicts`, `market_facts` per leg) | 6,285 | 19.9 % | 7.5 |
| thresholds, heaps, the rest | 3,134 | 9.9 % | 3.8 |
| **Market rows compared after a transaction that wrote to the oracle** (54 markets, `Oracle::prices`) | 3,560 | 11.3 % | 4.3 |
| Handing a record to the shard (`Shard::apply`), the publisher's bookkeeping | 1,112 | 3.5 % | 1.3 |
| The rest | 59 | 0.2 % | 0.1 |
| Total | 31,570 | 100 % | 37.8 |

The sampled run reported 37.8 us a transaction on average, the reducer 0.86 us, 2,534,402 records, 948,662 market rows; the
sums above are the same 100 %.

### 1.4 What Tasks 2 to 4 can save, by these numbers

- **Task 2, the pending fills:** at most 11.0 % of the loop (4.2 us on average); a median fold has none, and a fold with pending
  fills costs 1 us more at the median. It pays at the tail (the maximum fold with pending fills is 0.73 ms), not at the median. A
  cheap part of it is the scan of every level of the book that `pending_copy` makes even when nothing is pending.
- **Task 3, running totals:** the notionals and the open steps are 33.2 % of the loop (12.5 us on average) and what makes a fold
  grow with the account's orders (28 ns each). With them gone `record` is left at about 0.4 us plus the pending and the gaps: for
  the median transaction (one fold of an account with 635 orders) from about 25 us to about 3 us.
- **Beyond the plan's two changes the loop would still pay 60 % of what it pays now**: the shard's check (29.8 %, per record, not
  per order: 7.5 us a transaction in `verdicts` alone) and the market rows (11.3 %). Together with a fold of 2 to 3 us the median
  transaction stays near 10 us and cannot reach the target of 3 us without **Task 4: folding and checking each touched account once
  per batch**, which divides the folds and the checks by the distinct counts above (2.7, 5.4 and 13 times). Task 4 is needed unless
  Tasks 2 and 3 move the numbers far beyond this estimate; it is decided by the measurement after Task 3.
- **The market rows** (an index from a feed to its markets, or comparing only the feeds that were written): 4.3 us on average,
  every transaction that wrote to the oracle. A visible share; the plan leaves it unless it is, and it is. Left for the decision
  after Task 3, with the batch (a batch pays for the 54 comparisons once).

## 2. A maker's pending fills without projecting the book (Task 2)

`Book::projected_chunks(user)` reads a per-maker view of the book's pending fills (`crates/risex-state/src/book/view.rs`): the
settlement walk's chunks grouped by the owner of each chunk's maker, in dispatch order. **Lazy and derived**: built the first
time it is asked for (one walk of the pending levels, shared by every maker), dropped by every change of a level that has a
pending segment or of one of that level's orders (`take`, a chunk, the head segment's advance, a finalization at such a level, a
cancel or a reduce-only adjustment of such an order, a rest or a seed there), kept by every other change (a rest, a cancel at
a level with nothing pending, a taker's fee); a clone starts without it; it is not encoded or compared. The old computation stays
as `projected_chunks_from_scratch`, the reference. Ruling: lazy with an exact drop rule instead of the plan's view maintained
where fills are created and settled, because the walk's output depends on the order of the segments across levels and a lazy
rebuild equals the walk by construction; the cost of a rebuild is one walk of the book's pending levels, paid only after a
change of what is pending.

Tests (`crates/risex-state/tests/pending_view.rs`): every book's view equals the reference for every maker with an order and
every maker the walk names, after every transaction of the replay fixture (13,023 transactions, release; the first 15 blocks in
the default run); a take across levels; a settlement chunk by chunk; a re-seeded book; a book moved to another state; a clone;
unrelated changes that must not rebuild and changes at a pending level that must (a counter of builds); the bytes of a snapshot
with and without the view built; a state decoded from a snapshot (every maker equal to the live state's). Without the hook in
`apply_chunk` two of them fail (`a_settlement_removes_in_order`, the rebuild counter test); the replay did not notice it, since a
transaction's chunks are always followed by a progressed event, which drops the view anyway.

| | Before | After |
|---|---|---|
| `record` of the 50 busiest accounts over range 2, median, without / with pending fills | 25.3 / 26.4 us | **18.2 / 18.5 us** |
| Publish plus shard per transaction over range 2 (mean, `detect` p50 / p99 / p99.9 / max) | 37.8 us (sampled run), 43 / 111 / 175 us / 210 ms | **32.2 us**, 39 / 79 / 143 us / 10.4 ms |
| Reducer alone, 15 interleaved replays of the 1,000 recorded blocks, reporting off, median `apply_micros_total` | main 103,880 us | branch 104,615 us (+0.7 %; min to min +2.5 %; the runs of one binary differ by 5 to 15 %) |
| criterion `reduce` `replay/all`, 6 interleaved rounds, medians | main 6.495 ms | branch 6.552 ms (+0.9 %) |
| End snapshot of `risex-audit shadow` over the 1,000 recorded blocks, `diff-snapshots` against `main`'s | | 0 different |
| `cargo test --workspace` | 863 | 872 |

**Kept.** It removes about 7 us of the median fold of the busiest accounts (the scan of every level of the book that the walk's
copy made even when nothing was pending, and the copy itself), more than the 4 us that the profile's `projected_chunks` share
suggested. A first version that tested `levels.get(tick)` at every mutation read +1.6 % and +2.6 % in the reducer; the
version above holds the segment check where the mutator already holds the level and does not take the lock out when it is empty.

## 3. Running totals of what an account's orders add (Task 3)

`Book::resting_totals(user)` gives a user's resting steps by side (reduce-only orders included) and the sum of the notionals of its
ordinary orders, from running totals per user (`crates/risex-state/src/book/totals.rs`): built the first time they are asked for
(one pass over the levels, each order's open steps from the running sum of the weights in front of it), then kept right by the
mutators: a rest adds the order; a take moves the frontier over `[from, to)` and updates the orders that lie in it (the loop that
reported them to the monitor already visited exactly those); a cancel subtracts the order's open steps (zero after it); a
reduce-only adjustment subtracts the old and adds the new; a finalized head subtracts its contribution (nothing in practice). A
seed drops the totals. Every contribution is `contribution(...)`, the one function that says what an order adds; each notional
is floored on its own and the total is kept by subtracting an order's old contribution and adding its new. The argument for what
else does not change an order's open steps (the orders behind a cancelled order, the shift of the frontier and the prefixes by a
finalization) is the module's documentation. A subtraction below zero marks the user's entry as drifted and the user is answered
from the loop from then on. The loop stays as `resting_totals_from_scratch`, and `gather` takes the totals only for the
monitor's `record`; `account_view`, `fold_account` and the sweep keep the loop, so the equality of the monitor with the full pass
is also an equality of the totals with the loop.

A book that is not asked for its totals pays a test of one lock in `rest`, `take`, `cancel_open`, `reduce_only_adjust` and
`finalize_head`. The slot is empty in a state that was just loaded or cloned (a rollback), and filled by the first fold that needs it.

Tests (`crates/risex-state/tests/order_totals.rs`): after every transaction of the replay fixture, every book's totals equal the
loop for every user that has held an order in that book at any time, and for a user that never has (the totals of every book are
built before the first transaction, so every change after it is a maintained one); a property test of random sequences of rests,
takes, cancels, reduce-only adjustments and chunk settlements on a book with sell levels and buy levels, after each operation
(400 cases a run, 300,000 once); resting then cancelling returns to zero; a take ahead of the queue; a partly taken order whose
notional keeps its own rounding (the sum of the floors is not the floor of the sum, asserted); a reduce-only order adds size and
no notional; a finalized order, and a finalized head with open steps (a seed the chain never produces); a re-seeded book; a clone
has none and equality ignores them; the bytes of a snapshot with and without them built; a loaded state's totals equal the live
state's. Each hook was removed in turn: without the rest, take, cancel, adjust or finalize hook the suite fails (the replay
and the property test among the failing tests; the finalize hook only by its own test).

| | Before (Task 2) | After |
|---|---|---|
| `record` of the 50 busiest accounts over range 2, median, without / with pending fills | 18.2 / 18.5 us | **2.67 / 2.96 us**; maximum 277 us / 152 us (was 3.4 ms / 0.86 ms) |
| Publish plus shard per transaction over range 2: mean; `detect` p50 / p99 / p99.9 / max | 32.2 us; 39 / 79 / 143 us / 10.4 ms | **17.8 us; 21 / 39 / 63 us / 1.6 ms** |
| The same, plan 20's figures | 47 us median; 191 us p99; 1.4 ms p99.9; 8 ms max | |
| Reducer alone, 15 interleaved replays, reporting off, median `apply_micros_total` | main 99,588 us | branch 100,001 us (+0.4 %; min to min +1.5 %) |
| criterion `reduce` `replay/all`, 12 interleaved rounds, medians | main 6.519 ms | branch 6.542 ms (+0.35 %; min to min +2.0 %) |
| End snapshot of the 1,000 recorded blocks against `main`'s | | 0 different |
| The monitor against the full pass, blocks 27,052,811 to 27,054,500, 8 pushes | | 0 differences |
| `cargo test --workspace` | 872 | 883 |

**Kept.** The median fold of the busiest accounts is under the 3 us target and no longer grows with their orders. The loop still
pays 21 us at the median per transaction against the target of 3: what is left is the shard's check of the changed record
(`verdicts`, one `market_facts` per leg, the busiest account holds up to 53 legs), the 54 market rows compared after a transaction that
wrote to the oracle, and a fold of 2 to 3 us per touched account per transaction. Task 4 (fold and check an account once per
batch) is needed.

## 4. Folding a touched account once per batch (Task 4)

Needed: after Tasks 2 and 3 the per-transaction cost of publishing plus the shard was 17.8 us on average and 21 us at the median,
against a target of 3 us, and what was left (the shard's check of each changed record, the market rows, a fold of 2 to 3 us per
transaction) is paid once per touched account per transaction. Section 1 had counted how much batching can save: 2.7 times at 10
transactions, 5.4 at 50.

**What it is.** `Publisher::note_tx` takes the touched lists after a transaction and keeps them (users, markets, the oracle flag,
the first reducer error); `Publisher::flush` publishes them once: a doubt first, the rows of the markets whose prices or shared
factors changed, the record of every account noted (once, from the state as it is then) and a commit. `after_tx` is the two in a row
(a test says its messages equal a batch of one). `Monitor` adds `before_tx` (publishes the batch if the transaction about to be
applied is of another block, so before that block's time reaches the state), `note_tx` (flushes at `batch` transactions) and `flush`;
`--monitor-batch N` (default 32; 1 is plan 20's behaviour). The loop flushes before `follower.on` of a seal and of a rollback, before
a transaction of a new block, and when no more transactions are ready: `drive` tells `on_item` whether an item is the last of its
burst (a shred's items, or a fetched block's). A rollback also republishes what was noted and not flushed. A change message carries
the position of the last transaction of its batch.

Ruling: market rows are computed before the records of a flush, not after (the plan's wording): a market whose shape changed adds its
holders to the accounts to publish, so the rows come first. The order cannot matter to a shard, which only notes updates until the
commit. Ruling: a flush is also made when no more transactions are ready (the plan names it) by an added parameter of `on_item`
and not by a timer, so that a batch ends with its burst and a quiet minute never holds a verdict back.

Tests: `crates/risex-views/tests/monitor_batch.rs` (an account touched ten times is folded once and ten times when flushed each
time; a verdict that appears and disappears inside a batch is not reported and is when flushed between; a batch of one is `after_tx`;
a rollback with notes unflushed; the shards equal the full pass at every flush of the replay fixture for batches of 1, 8 and 32, and
after every push of the largest market's mark: 12 blocks in the default run, every transaction of the 100 blocks in release, 105
s); `bin/risex-indexer/tests/monitor_batch.rs` (a batch never reaches into the next block: at the first transaction of a block
the notes are zero and the units equal the full pass while the state is still at the old block's time; without `before_tx`'s flush
it fails, as tried); `bin/risex-indexer/tests/monitor.rs` (a batched run ends where a run of one does; a rollback and a pending
error with a batched monitor).

Over range 2 (2,673,107 transactions, one direct shard, thresholds, the harness flushes at the end of every block as the loop's
seal does), publish plus shard, `monitor_log` with `RISEX_MONITOR_BATCH`:

| Batch | Mean per transaction | Per call (a note, or a note with its flush, or a flush): p50 / p99 / p99.9 / max | Transactions per flush (mean / most) | Records published | Delay of a verdict: p50 / p99 / max |
|---|---|---|---|---|---|
| 1 (plan 22 after Task 3) | 18.5 us | 21 / 43 / 103 us / 4.1 ms | 1 / 1 | 2,534,402 | 21 / 43 us / 4.1 ms |
| 8 | 4.95 us | 0 / 59 / 87 us / 2.7 ms | 7.9 / 8 | 1,026,492 | 39 / 87 us / 2.7 ms |
| **32** | **2.03 us** | 0 / 71 / 103 us / 2.1 ms | 29.9 / 32 | 562,748 | 71 / 143 us / 2.1 ms |
| per block | 0.61 us | 0 / 0 / 159 us / 2.0 ms | 216 / 1,412 | 194,630 | 223 / 831 us / 5.2 ms |

(Plan 20, before Task 2: 47 us at the median, 191 us at the 99th percentile, 1.4 ms, 8 ms.) A call that only notes costs under a
microsecond (p50 0); a flush costs what a batch of one costs once, about 20 us, and more with more distinct accounts, so the 99th
percentile of calls is a flush. The delay here is the replay's, in which transactions arrive back to back and a batch of 32 fills in
about 70 us; in a live run a batch ends with its burst, which is the time the reducer takes to apply one shred's transactions.
**Default 32**: it meets the 3 us target on average (2.03 us) with a delay of about 70 us at the median and 143 us at the 99th
percentile; 8 does not (4.95 us); per block saves another 1.4 us on average and delays by up to 5 ms, which is the wrong end to
trade at. The target of 30 us for the 99th percentile is met per transaction (a flush of 71 us at the 99th percentile shared by 30
transactions is 2.4 us each) and is not met per call (71 us): say which one is meant before reading it as met.

## 5. Proof on the final code

`bin/risex-indexer/tests/monitor_log.rs` (state ranges of the event log, a clone-on-write copy of `data/mainnet`; the monitor's units
against a full pass after every block; marks pushed 8 times; the default batch of 32 unless said; `RISEX_MONITOR_ROLLBACKS=50`
injects a rollback in every 50th block: half the block is applied to pending, pending is replaced by the sealed state (every other
time after the flush the loop makes, the rest with notes unflushed), `rolled_back` is called, the units are compared with a
full pass, then the block is applied whole):

| Run | Blocks | Transactions | Rollbacks injected | Differences |
|---|---|---|---|---|
| Range 2, 1 shard, thresholds | 12,368 | 2,673,107 | 0 | 0 |
| Range 2, 4 shards, thresholds | 12,368 | 2,673,107 | 0 | 0 |
| Range 1 (27,032,810 to 27,052,809), 1 shard | 19,999 | 2,006,693 | 0 | 0 |
| Range 2, 1 shard, step B | 12,368 | 2,673,107 | 0 | 0 |
| Range 2, 1 shard, **rollbacks** | 12,368 | 2,673,107 | 247 | 0 |
| Range 2, 4 shards, **rollbacks** | 12,368 | 2,673,107 | 247 | 0 |
| Range 2, 1 shard, batch of 1, rollbacks | 12,368 | 2,673,107 | 247 | 0 |

The replay fixture after every transaction (`monitor_replay --ignored`, 1 and 4 shards, steps B and C) and at every flush for batches
of 1, 8 and 32 (`monitor_batch --ignored`): 0 differences. The caches against their from-scratch values after every transaction of
the fixture: section 2 and 3. The pushes leave 0 units unhealthy at the end of these ranges, so the runs prove equality of an empty
set at block ends, and of the units at the pushes only to the extent plan 20 found 22 to 2,328 distinct units unhealthy at pushes
(not counted again here).

## 6. Cost, against the targets

| | Plan 20 | After this plan |
|---|---|---|
| Publish plus shard per transaction, median | 47 us | 0 us per call, 2.0 us amortized (batch 32; 21 us with a batch of 1) |
| The same, p99 | 191 us | 71 us per call (a flush), about 2.4 us amortized; 39 us with a batch of 1 |
| One account's `record`, the busiest accounts | 25.3 us | 2.67 us, no longer growing with orders |
| Reducer alone, reporting off, against `main` | | +0.4 % to +0.7 % (15 interleaved replays), +0.35 % (criterion, 12 rounds) |
| Reducer with reporting on and drained per transaction, criterion `replay/all_reporting`, 8 interleaved rounds | main 5.927 ms | branch 6.034 ms (+1.8 %) |

## 7. Live

Link: `eth_blockNumber` 0.48 to 0.52 s a call (the public link was as slow as in the last plans). Fresh `bootstrap` at block 27,180,865
(54 books, none failed, 30,356 requests, 259 s), then three runs at the same time for 1,200 s from that snapshot: this branch with
`--monitor` (batch 32), this branch without, and `main`'s binary.

| | monitor | branch, no monitor | main |
|---|---|---|---|
| Exit code | 0 | 0 | 0 |
| Blocks applied (catch-up) | 1,819 (628) | 1,819 | 1,819 |
| Sealed from shreds / receipts | 1,143 / 676 | similar | similar |
| Reducer errors, pending errors, rollbacks, stream gaps | 0, 0, 0, 0 | 0, 0, 0, 0 | 0, 0, 0, 0 |
| `states_equal` (pending = sealed at the end) | yes | yes | yes |
| Shred to applied p50 / p99 / p99.9 (us) | **191 / 767 / 1,279** | 39 / 223 / 479 | 39 / 239 / 575 |
| Shred queue p50 / p99 (us) | 47 / 575 | 29 / 175 | 31 / 191 |
| `on_tx` p50 / p99 (us) over ~469,000 transactions | 43 / 351 | 2 / 39 | 2 / 39 |

Monitor counters: 261,370 records, 112,084 market rows, 2 changes in 3 messages, 324,944 flushes for 469,155 transactions (a batch of
1.4 on average), batch delay p50 / p99 95 / 351 us, no queue overflow, no suspect period, no rollback. At the end the shard held 0 units
and a full pass of the end snapshot (block 27,182,684) finds 0: equal, though a set of 0 is a weak check.

**The live target is not met.** The loop with `--monitor` still pays about 150 us more at the median than the controls. The reason is in
the counters: live a shred carries about 1.5 transactions, and the loop flushes when no more transactions are ready (the end of a
burst), so the batch is 1.4 and the replay's 2 us does not carry over: a flush costs the loop about 40 us. To batch live, the flush
would have to be deferred for a short time (a timer of a few hundred microseconds after the first transaction noted, run when the loop
is idle) instead of being made at the end of every shred; that moves the cost off `shred_to_applied` and into the verdict delay, and
needs a timer in `drive`'s select. Not built here.

## 8. Not covered

- The live comparison's end check is a set of 0 units; the equality over units that were unhealthy is the replay's, with pushes.
- The market rows (11.3 % of the first profile; still one comparison of 54 markets per flush that wrote to the oracle) were not indexed. Done in plan 25: `docs/audit/2026-11-flush-cost.md`.
- `Publisher::start` is still one thread. Shards on other machines, an undo log: not in this plan.
- The 15 interleaved replays and the snapshot diff were not repeated after Task 4 (batching does not touch the reducer; criterion was).

## Reproduce

```bash
cargo test --release -p risex-indexer --test monitor_touched -- --ignored --nocapture   # RISEX_MONITOR_LOG, _FROM, _TO
risex-audit history state-at --log <copy of data/mainnet> --block 27059000 --out-snapshot s.snap
RISEX_SNAPSHOT=s.snap cargo bench -p risex-views --bench risk -- risk_by_size
RISEX_MONITOR_LOG=... RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27065178 RISEX_MONITOR_NOCHECK=1 \
  target/release/deps/monitor_log-<hash> --ignored --nocapture &  /usr/bin/sample <pid> 40
```
