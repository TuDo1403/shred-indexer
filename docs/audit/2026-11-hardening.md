# Hardening for unattended operation: measurements and soak run

Plan 9 (`docs/superpowers/plans/2026-11-12-risex-indexer-09-hardening.md` at `81f3780c`). RISE mainnet, chain id 4153,
contracts v0.1.30. All runs on 2026-11-12.

## 1. Size of the mainnet state

`risex-audit stats --snapshot <file>` (removed in plan 19; present at the git tag `pre-cleanup`) on a fresh import and on the end snapshot of a 600-second
`risex-indexer run` started from it. Percentiles are over all levels of all 54 books (nearest rank).

| | Import at 26,880,976 | After the run, at 26,883,107 |
|---|---|---|
| Books | 54 | 54 |
| Levels, all books | 4,224 | 4,102 |
| Levels of the largest book | 505 | 465 |
| Resting orders | 4,411 | 4,275 |
| Entries of the longest level (tombstones included) | 19 | 19 |
| Entries per level, p99 | 3 | 3 |
| Leading tombstones of the worst level | 18 | 18 |
| Leading tombstones per level, p99 | 2 | 2 |
| Pending fill segments | 0 | 0 |
| Positions held | 93,063 | 93,071 |

The run between the two: 2,131 sealed blocks, 2,022 of them caught up from receipts in 511 s, 109 sealed
from shreds, 0 rollbacks, 0 reducer errors, pending equal to sealed at the end. The import took 1,515 s
(30,732 requests).

**What this decides (plan 9, task 6).**

| Index | Trigger | Measured | Built |
|---|---|---|---|
| First live entry per level | leading tombstones max > 1,000, or entries p99 > 500 | 18, 3 | No: not needed at this size |
| Ordered set of levels with pending segments | levels of one book > 2,000 | 505 | No: not needed at this size |

The review's 229 µs per cancel-and-rest was measured with 10,000 leading tombstones. Mainnet's worst level
has 18, and both snapshots hold no pending segment at all, so neither scan is long today. The numbers are
one afternoon's: `stats` is the command to run again when volume grows.

## 2. The soak

Second attempt (section 6 has the first), binary at commit `9ac0472`, 14:48 to 17:24 UTC. A fresh import,
two one-hour `risex-indexer run --snapshot-every 600` processes with a SIGTERM between them, the second
started from the snapshot the first left and reading sealed blocks through a local forwarder that held every
request for 60 seconds, then a fresh import at the end block, `diff-snapshots` and `views`.

| | Run 1 | Run 2 |
|---|---|---|
| Wall time (UTC) | 15:07:11 to 16:07:12 | 16:07:13 to 17:07:14 |
| Blocks | 26,889,138 to 26,893,874 (4,737) | 26,893,875 to 26,897,476 (3,602) |
| Catch-up at start | 1,356 blocks in 219 s | 4 blocks in 1 s |
| Sealed from shreds / from receipts | 1,371 / 3,366 | 2,749 / 853 |
| Shred transactions applied | 617,352 | 1,101,387 |
| Rollbacks | 134 | 371 |
| Stream gaps (all reconnects) | 7 | 1 |
| Sealed fetches timed out | 4 | 5 |
| Longest sealed-side stall | 10 s | 56 s |
| Periodic snapshots written, failed | 7, 0 | 6, 0 |
| Reducer errors, sealed / pending | 0 / 0 | 0 / 0 |
| Undecodable tracked logs | 0 | 0 |
| Inexact reports | 6 | 0 |
| Pending equal to sealed at the end | yes | yes |
| Exit code, time from SIGTERM to exit | 0, 1 s | 0, under 1 s |

**The comparisons at block 26,897,476** (the end import took 999 s, 30,738 requests):

- `diff-snapshots`, nothing excluded: 93,220 positions, 13,846 balances, 2,454 gap entries, 54 books, 54
  markets, 54 oracle entries, 403 fee entries and 25,079 registry entries compared; **0 different**.
- `views`: 200,632 account numbers of 25,079 accounts and 648 market numbers; **0 different**.

Run 1's six inexact reports (one `TakerFlip`, five `RestingGap` of one account in market 1) were not passed
to the comparison, so those pairs were compared like any other and were equal two hours later.

**What the plan expected, and what happened.**

| Expected | Result |
|---|---|
| Both runs exit 0 | Yes |
| Run 1 leaves a snapshot no older than 600 blocks | Yes. The file copied 100 s before the SIGTERM holds block 26,893,337, about 440 blocks behind the tip; the shutdown then wrote the end block itself |
| Run 2 catches up from it without a rollback | Yes, but it proves little: run 2 started one second after run 1 stopped, so there were 4 blocks to catch up. Run 1's own catch-up (1,356 blocks) had one rollback |
| 0 reducer errors, 0 state differences, 0 view differences | Yes |
| The log shows the stall and the recovery to depth 16 | The stall, yes. The depth is not logged, so its recovery is not shown; it rests on Task 4's tests |

**The stall.** The forwarder held requests from 16:27:13 to 16:28:13.

```
16:27:24 WARN sealed block fetch failed block=26895076 error=block 26895076: no answer within 10 s failures=1 retry_in=200ms
16:27:46 WARN sealed side stalled at block 26895076 seconds=31
16:27:56 WARN sealed block fetch failed block=26895076 error=block 26895076: no answer within 10 s failures=3 retry_in=1.6s
```

During that minute the sealed side applied 3 blocks while pending went on from shreds, from block 26,895,077
to 26,895,138, with no rollback. In the minute after, 119 blocks sealed: 108 from the shreds pending already
held and 11 from receipts. No line says the stall ended; the next `following` line shows it.

**Rollbacks.** 504 of the 505 were `Incomplete`: the block's receipts arrived before its last shred. One was
`Broken`, the block cut by run 2's reconnect. Each rebuilt pending from sealed, and none left a difference.
While the stream kept up with the chain, about one block in ten was rolled back (plan 7 saw 1.9 %). Whether
that is this machine's link or the stream itself was not separated.

**The stream was starved for run 1's first half hour.** Blocks carried about 700 transactions until about
15:38 UTC and about 200 after. Until then the endpoint dropped the stream seven times, and each reconnect
resumed 143 to 238 blocks further on: the stream this machine received was that many seconds behind the
chain. In that half hour 118 of 2,936 blocks sealed from shreds; the rest came from receipts, correctly. The
run's report still said ok, because it judged the stream only by the last blocks before the end (fixed, see
below).

**Found in the soak's logs, fixed after it** (commit `b5c4b99`; the soak itself ran the binary before it):

- One WARN line per shred of a block that was already rolled back: 32,381 lines in run 1 and 63,255 in run
  2, 6 and 12 MB of log per hour. Now one line per block; the rest are counted in `shreds_after_rollback`,
  in the `following` line and in the report.
- `snapshot written block=N` was logged when the next periodic write started, one interval after the file
  was written. Now it is logged when the write ends.
- A run whose stream was starved for half an hour reported ok, and no line said a stall had ended. The
  report now counts the blocks applied from receipts after catch-up (`receipts_after_catch_up`), and a run
  where they are more than half of the blocks after catch-up is not ok: run 1 (2,010 of 3,381) would not
  have been, run 2 (849 of 3,598) would. A warning says when 60 blocks in a row came from receipts, and
  `sealed side advances again block=N seconds=S` says when a reported stall ends.

How it was checked: each with a test that failed first (550 tests pass), and a 10-minute run on mainnet
(20:32 to 20:42 UTC, 1,606 blocks, `--snapshot-every 120`, the forwarder holding requests for 40 s), which
exited 0 with 0 reducer errors:

- 34 rollbacks, 34 late-shred lines, 2,877 late shreds of those blocks counted.
- 13 `snapshot written` lines, each for the block sealed at that moment (one came 34 s late, behind the
  stall).
- `sealed side stalled at block 26910109 seconds=31`, then `sealed side advances again block=26910109
  seconds=40`; two single timeouts were each followed by the same line with `seconds=11`.
- 139 of the 533 blocks after catch-up came from receipts; the report is ok.

Not seen in that run, resting on its test: the 60-blocks-in-a-row warning. The report's
`stalled_seconds_max` said 31 for the 40-second stall (a deferred minor of section 7).

Not measured: apply time per transaction.

## 3. Fee tiers, checked per transaction

`risex-audit verify` now seeds and compares the fee-tier words an `UpdateFeeTier`-family event names (four
fields per tier: both rates and both `isSet` flags; the two default rates), and a written fee-tier or
default-fee slot that no event of the transaction names is reported as uncovered.

Which events of the family have fired on mainnet since block 26,616,862 (subgraph `indexedEvents`):

| Event | Rows in the subgraph | Last block | Fixture |
|---|---|---|---|
| `UpdateFeeTier` | 811 | 26,831,746 | `fixtures/verify/fee_tier`: transaction `0x7f5bb11d…52237f`, block 26,807,119, 15 events (tiers set for the first time and tiers overwritten); 0 mismatches, all 30 written slots covered |
| `UpdateRelayerFeeTier` | 26 | 8,549,133 | none since v0.1.30: unproven per transaction |
| `UpdateDefaultMakerFee` | 3 | 8,549,125 | none since v0.1.30: unproven per transaction |
| `UpdateDefaultTakerFee` | 3 | 8,549,126 | none since v0.1.30: unproven per transaction |
| `UpdateMarketFeeTier` | 0 | never | unproven per transaction |

The four without a fixture are seeded and compared by the same code, and rest on unit tests and on the
whole-state comparison of the bootstrap (`diff-snapshots` compares fee tiers and default fees with storage).
The attribution label of a fee slot does not carry the protocol, so a tier written for another protocol
than perps would be reported as uncovered; none exists on mainnet.

## 4. A market opened after the bootstrap

The reducer now creates a market from its `OpenMarket` event (empty book on the event's grid, zero gaps, zero
oracle words) and `run` confirms the grid with one `getBookConfig` call at the sealing block's hash.

- **No mainnet fixture exists.** The subgraph indexes no `OpenMarket` at all (0 rows, although 54 markets
  exist), so the archive node was asked instead: `eth_getLogs` for the perps manager's `OpenMarket` topic
  from block 26,616,862 to 26,882,142, in 54 ranges of 5,000 blocks, returned no log and no error. No market
  has been opened since v0.1.30. The onboarding path rests on unit tests.
- The `getBookConfig` call itself was run against mainnet (ignored test
  `mainnet_grid_of_market_1_is_read_by_block_hash`): market 1 returns the grid `(1e12, 1e17)` at a recent
  block's hash.
- **Request to the contracts team:** emit the stored grid. `openMarket` stores step size and step price from
  its `bookConfig` argument and emits `perpsConfig`; `setBookConfig` emits nothing. Either
  `OpenMarket` carrying `bookConfig`, or an event in `setBookConfig`, removes the one chain read `run` makes
  besides blocks, and the reason it can stop at a listing.
- Not exact for a new market: between its first funding call (which sets the funding cursors and emits
  nothing) and its first `SnapshotPremiumIndex`, the state holds `lastUpdatedAt = 0`. From that event on it
  is the contract's value. A feed binding made before the bootstrap for a market opened after it is not
  known, so that market has no mark until a `PerpsFeedsConfigured` is seen.

## 5. The position scan, checked in full

The bootstrap finds positions by reading the second position word of every (market, user) and treats a zero
there as "no position and no gap". Plan 7 sampled that (2,000 pairs and the active-market bitmaps). The
ignored test `mainnet_every_zero_second_slot_has_no_position_and_no_gap` reads, at block 26,708,573, the
second word of every pair, and the first position word and the gap word of every pair whose second word is
zero.

| | |
|---|---|
| Users, markets | 24,948, 54 |
| Pairs read | 1,347,192 |
| With a zero second word | 1,255,103 |
| Of those, with a non-zero first position word or gap word | 0 |
| With a non-zero second word | 92,089 |
| Requests, time | 38,652, 1,478 s |

The assumption holds for every pair at that block. It is one block: a contract path that writes a position
or a gap and leaves the second word zero would still have to be found by reading the code, as plan 7 did.

## 6. A peak window, and what it broke

The first soak attempt (binary at commit `6ba4ff6`) ran into a rise in chain activity at about 14:20 UTC.

| | Afternoon (section 1's run) | From 14:20 UTC |
|---|---|---|
| Receipts of one block, as JSON | 437 to 694 KB | 1.4 to 2.5 MB |
| The same, gzip | 33 to 46 KB | 97 to 162 KB |
| Transactions per second in shreds | about 170 (plan 7) | about 540 |
| Inbound bytes of the shred stream alone | not measured | 3.4 MB/s |

The sealed fetch asked for uncompressed answers. On this machine's link (1.2 to 2.6 MB/s to a neutral host,
0.5 MB/s from the public endpoint, measured idle) the stream and the receipts did not fit: in 22 minutes the
run applied 643 blocks, 89 requests timed out, one block took 497 s to arrive, and no block ever sealed from
shreds. A second run started beside it, to confirm the review fixes, shared the link and made it worse.

What the stalled run did show, on mainnet and not by design:

- It never died and never applied a wrong block: 0 reducer errors, pending equal to sealed.
- The log said so: a `sealed block fetch failed … no answer within 10 s` line at the first failure and a
  `sealed side stalled at block N seconds=…` line every 30 s.
- A periodic snapshot was written after 600 blocks.
- SIGTERM while the sealed side was stalled 319 s on one block: the process exited within one second and
  left the sealed state as a snapshot at its last block, 26,886,582.

**Fix (commit `9ac0472`).** The HTTP client now asks for gzip. Twenty consecutive sealed blocks fetched one
after another in that window: 152 s before, 19 s after. The shred stream is a WebSocket without
compression and is not changed: a consumer needs about 3.5 MB/s inbound for it at this activity.

The soak of section 2 is the second attempt, with the final binary.

## 7. Review

One review of the whole branch by a fresh reviewer: 0 Critical, 2 Important, 10 Minor.

- Fixed, each with a test that failed first: a `getBookConfig` call that is never answered hung the run
  (now bounded like a sealed fetch); the look-ahead asked for a block the endpoint lacked without waiting
  for the poll interval.
- Deferred: the run and follow reports are written before the final snapshot; the `--seconds` deadline
  counts as a second signal; `shadow` never drains the opened-market list; the report's row cap keeps the
  newest rows, not the first; `stalled_seconds_max` under-reports a stall that ends between two failures;
  a sealed log is decoded twice; `ctrl_c()` is rebuilt on every loop turn; the look-ahead does not abort its
  fetches when dropped; `seed_level` accepts a segment offset equal to the segment's size; two tests are
  missing (no periodic write starts in the stopping block; a timeout inside a look-ahead fetch).

## 8. Still not handled

- **A sealed-block reorg.** `run` checks at start that the snapshot's block hash is the chain's; after that
  sealed blocks are final.
- **Re-seeding.** A stopped run is restarted by the operator from a fresh bootstrap (about 17 to 25 minutes
  on the archive endpoint). Nothing re-seeds one market, and half-applied state is not repaired.
- **Metrics export.** The numbers exist only in the log and in the report written at exit.
- **Stream-gap attribution.** A gap marks the newest pending block broken, whichever block lost shreds.
- **The stream and the sealed endpoint failing together** was not exercised.
- **The shred stream's bandwidth.** It is an uncompressed WebSocket, about 3.4 MB/s at the peak of section 6.
  A consumer on a slower link falls behind and is dropped, as run 1 was; it stays correct on receipts but
  its pending side is then no earlier than the sealed one.
- **A market opened on mainnet** has not been seen (section 4), and four of the five fee-tier events have no
  transaction to check (section 3).
