# The first shred's hold and the queue stage

Plan 11 (`docs/superpowers/plans/2026-11-13-risex-indexer-11-first-shred-and-queue.md` at `81f3780c`). RISE mainnet, chain
id 4153, contracts v0.1.30. The baseline is plan 10's run (`docs/audit/2026-11-latency.md`). Two runs on
2026-11-13: run A with more counters and no other change, run B with the changes run A allowed.

## 1. Run A: what was measured before anything changed

`risex-audit bootstrap` at block 26,944,624 (976 s, 30,750 requests), then a release build of
`risex-indexer run --snapshot-every 600` from it at commit `ad96d94` (plan 10's code, the counters of
tasks 1 and 2, nothing else), stopped with SIGTERM 20 minutes after the `caught up` line. Exit code 0.

| | |
|---|---|
| Time | 06:29:49 to 06:50:10 UTC; caught up at 06:30:09 |
| Sealed blocks applied | 2,228 (26,944,625 to 26,946,852) |
| Catch-up | 1,025 blocks in 19 s |
| Blocks after catch-up | 1,203: 1,187 sealed from shreds, 16 from receipts (1.3 %) |
| Rollbacks | 16, all `Incomplete` (1.3 % of the blocks after catch-up) |
| Reducer errors, sealed and pending | 0 and 0 |
| Pending equal to sealed at the end | yes |
| Transactions taken from shreds | 281,395; 235 per second between 06:30:49 and 06:49:49 |
| Shred stream, inbound | 1.46 MB/s mean, 1.16 to 1.99 MB/s by minute (06:30:52 to 06:49:20) |
| Stream gaps, disconnects | 0, 0 |
| Shreds that came after their block had sealed | 917 (0.3 %), all of a rolled-back block |
| Fetch errors, timeouts | 0, 0 |
| Copies of a first shred (`first_copies`, `first_copies_differing`) | 0, 0 |
| Link, to a neutral host, just before the run | 20 to 35 MB/s (three 30 MB downloads) |
| Host | Apple M4 Max, 14 cores, macOS 27.2, rustc 1.96.1 |

The stream was not starved: the link carried at least thirteen times the stream. Activity was a little below
plan 10's run (257 transactions per second, 1.62 MB/s). The stream's bytes per second are again the inbound
count of the process's one long-lived connection, read with `nettop` once a minute, TLS and WebSocket
framing included. That connection had received 1.73 GB fifty seconds before the run ended, so it ended
below 2^31 bytes and says nothing about the disconnect plan 10 saw there.

Microseconds; every figure but the count and the maximum is the upper bound of a histogram bucket (at most
12.5 % above the true value). Shred figures cover shreds taken after catch-up; `on_tx`, `on_seal`,
`on_rollback` and `fetch_poll` cover the whole run.

| Stage | Count | p50 | p90 | p99 | p99.9 | Max |
|---|---|---|---|---|---|---|
| `shred_queue`: socket read to the loop taking the shred | 280,727 | 27 | 95 | 383 | 36,863 | 102,681 |
| `shred_queue_first`: the same, index-0 shreds only | 1,200 | 11,263 | 53,247 | 102,681 | 102,681 | 102,681 |
| `shred_parse`: socket read to the frame being a shred (new) | 280,727 | 17 | 63 | 175 | 703 | 12,506 |
| `shred_handover`: parsed to the loop taking it, index other than 0 (new) | 279,527 | 8 | 21 | 95 | 895 | 9,664 |
| `shred_to_applied`: socket read to pending holding the transactions | 280,727 | 35 | 111 | 447 | 36,863 | 102,686 |
| `on_tx` | 566,021 | 2 | 12 | 43 | 143 | 5,659 |
| `on_seal` | 2,228 | 511 | 1,279 | 2,559 | 3,839 | 6,592 |
| `on_rollback` | 16 | 3,071 | 3,839 | 6,377 | 6,377 | 6,377 |
| `fetch_poll`: one poll of the sealed fetch by the loop (new) | 256,919 | 0 | 1 | 7 | 25 | 1,718 |
| `snapshot_copy` | 3 | 3,071 | 3,347 | 3,347 | 3,347 | 3,347 |

`fetch_poll` summed to 153,864 µs, 0.013 % of the run's 1,221 seconds. No shred went untimed
(`shreds_untimed` 0). The 16 slowest shreds are again all first shreds, held 101.3 to 102.7 ms.

**What the split says.** The queue stage is mostly the parse: 17 of 27 µs at the median (63 %) and 175 of
383 µs at p99 (46 %). The hand-over (the channel and the wake of the loop's task) is 8 µs at the median and
95 µs at p99 (25 %). The sealed fetch is not what p99 waits for: its polls are 7 µs at p99, and 0.013 % of
the time in all. In `run` the fetch already decodes on other tasks (`Ahead` spawns each request), and the
loop only polls their handles; one poll in 256,919 took 1.7 ms. So plan 10's first candidate for p99 is
ruled out for `run`, its second (the parse) is the largest part, and the wake is a quarter. Quantiles of
two stages do not add up, so these are shares of the same quantile, not a decomposition.

**The hold waits for a copy that did not come.** In 1,187 blocks sealed from shreds after catch-up, and
2,228 blocks in all, the stream saw no `(block, 0)` frame twice. The hold cost the first transaction of
every block 11 ms at the median and 103 ms at p99 and replaced nothing. The hold was written for an
endpoint that sends a block's first shred twice, the later copy being the one to keep (the code's comment
names "shadow"). Earlier plans did not count copies, so whether mainnet ever sent one before is not known;
plan 6 saw no shred replaced at a seal in 1,194 blocks.

## 2. The parse bench and the decisions

`cargo bench -p risex-source --bench shred_parse`, criterion's middle estimate, over 200 consecutive mainnet
frames recorded from block 26,944,749 (`crates/risex-source/benches/frames/frames.jsonl`, 1,406,833 bytes;
median frame 5,354 bytes, largest 115,337; `stateChanges` is 710,540 of the bytes, 50.5 %). The bench ran
while run A's bootstrap was fetching (network-bound, one core).

| Bench | 200 frames | One frame |
|---|---|---|
| `two_pass`: to a JSON value, then to a shred (plan 10's code) | 2.743 ms | 13.7 µs |
| `one_pass`: straight to a shred | 1.545 ms | 7.7 µs |
| `one_pass_no_state`: the same, `stateChanges` passed over | 0.680 ms | 3.4 µs |

| # | Change | Made when | Number | Fired |
|---|---|---|---|---|
| R1 | Parse a frame in one pass | Always | 13.7 to 7.7 µs per frame in the bench (44 % less) | yes |
| R2 | Do not parse `state_changes` in `run` and `follow` | `one_pass_no_state` at least 30 % faster than `one_pass` | 3.4 against 7.7 µs: 56 % faster | yes |
| R3 | Run the sealed fetch on its own task | `fetch_poll.max_us` 500 or more, or `fetch_poll_total_us` over 1 % of the wall time | max 1,718 µs; total 0.013 % | yes, by the maximum alone |
| R4 | Deliver a block's first shred at once (`dup_hold` default 0) | `first_copies_differing` 0, or under 0.5 % of the blocks sealed after catch-up | 0 of 1,203 (and 0 copies of any kind) | yes |
| R5 | Nothing about the hold | R4's condition fails | R4's condition held | no |

R3 fired on one poll of 256,919. Its other condition is a hundred times away from firing, and section 1
shows the fetch is not what p99 waits for, so R3 is made because the rule says so and is not expected to
move any quantile in `run`. It matters for `follow`, whose source decodes in the loop's task.

The plan's last check: is `shred_queue` at p99 (383 µs) explained? `shred_parse` at p99 is 175 µs (46 %)
and `shred_handover` 95 µs (24.8 %, a hair under the quarter). The parse alone passes the check, so yes:
it is explained, and the wake is not the only candidate left.

## 3. Run B: after the changes

The same command from run A's end snapshot (block 26,946,852) with the binary at commit `37a73d5`: R1 to R4
made. Stopped with SIGTERM 30 minutes after `caught up`. Exit code 0.

| | Plan 10 | Run A | Run B |
|---|---|---|---|
| Code | plan 10 | plan 10 and counters | R1, R2, R3, R4 |
| Time, UTC | 05:21:46 to 05:52:12 | 06:29:49 to 06:50:10 | 06:57:20 to 07:28:52 |
| Sealed blocks applied | 2,836 | 2,228 | 2,322 (26,946,853 to 26,949,174) |
| Catch-up | 1,033 blocks in 25 s | 1,025 in 19 s | 519 in 90 s |
| Blocks after catch-up | 1,803 | 1,203 | 1,803 |
| Of those, from receipts | 56 (3.1 %) | 16 (1.3 %) | 48 (2.7 %) |
| Rollbacks | 44 (2.4 %), all `Incomplete` | 16 (1.3 %), all `Incomplete` | 42 (2.3 %), all `Incomplete` |
| Reducer errors, sealed and pending | 0, 0 | 0, 0 | 0, 0 |
| Pending equal to sealed at the end | yes | yes | yes |
| Transactions per second, from shreds | 257 | 235 | 222 (06:58:20 to 07:28:20) |
| Shred stream, MB/s, mean and range by minute | 1.62, 1.32 to 1.91 | 1.46, 1.16 to 1.99 | 1.44, 1.06 to 2.16 |
| Stream gaps, disconnects | 1, 1 | 0, 0 | 0, 0 |
| Late shreds; of a rolled-back block | 7,422; 5,565 | 917; 917 | 4,280; 3,500 |
| Copies of a first shred; differing | not counted | 0; 0 | 0; 0 |
| Fetch errors, timeouts | 0, 0 | 0, 0 | 51, 0 |
| Link before the run, MB/s | 27 to 36 | 20 to 35 | 24 to 37 |

The three runs saw about the same activity (222 to 257 transactions per second, 1.4 to 1.6 MB/s), on the
same host and link, within two and a half hours. None was starved. Run B's 51 fetch errors are HTTP 503 and
502 answers of the public endpoint: 19 warnings during catch-up (06:58:00 to 06:58:43, which is why catch-up
took 90 s) and 6 between 07:03:34 and 07:03:49; the fetch backed off and went on. With R2 the copies of a
first shred are compared without their state changes in run B.

**Correctness.** A fresh `risex-audit bootstrap` at run B's end block 26,949,174 (982 s, 30,757 requests)
and `risex-audit diff-snapshots` against run B's end snapshot: 0 different in 135,248 compared values
(13,860 balances, 54 books, 405 fees, 2,271 gaps, 54 markets, 54 oracles, 93,450 positions, 25,100
registry entries), nothing excluded as inexact. The sealed state did not notice the changes.

Microseconds, as in section 1: p50 / p90 / p99 / p99.9 / max.

| Stage | Plan 10 | Run A | Run B |
|---|---|---|---|
| `shred_queue` | 39 / 119 / 575 / 28,671 / 102,718 | 27 / 95 / 383 / 36,863 / 102,681 | 25 / 71 / 287 / 1,407 / 69,442 |
| `shred_queue_first` | 9,215 / 53,247 / 102,718 / 102,718 / 102,718 | 11,263 / 53,247 / 102,681 / 102,681 / 102,681 | 35 / 79 / 255 / 1,791 / 2,918 |
| `shred_parse` | not measured | 17 / 63 / 175 / 703 / 12,506 | 8 / 29 / 119 / 383 / 5,003 |
| `shred_handover` | not measured | 8 / 21 / 95 / 895 / 9,664 | 14 / 43 / 191 / 1,151 / 69,439 |
| `shred_to_applied` | 47 / 159 / 639 / 28,671 / 102,724 | 35 / 111 / 447 / 36,863 / 102,686 | 39 / 111 / 383 / 1,663 / 71,826 |
| `on_tx` | 2 / 19 / 59 / 207 / 5,357 | 2 / 12 / 43 / 143 / 5,659 | 3 / 27 / 79 / 239 / 52,929 |
| `on_seal` | 703 / 1,535 / 2,559 / 7,679 / 17,848 | 511 / 1,279 / 2,559 / 3,839 / 6,592 | 767 / 1,791 / 3,071 / 4,607 / 37,445 |
| `on_rollback` | 3,327 / 5,119 / 9,733 / 9,733 / 9,733 | 3,071 / 3,839 / 6,377 / 6,377 / 6,377 | 3,071 / 5,631 / 8,191 / 8,191 / 8,191 |
| `fetch_poll` | not measured | 0 / 1 / 7 / 25 / 1,718 | 0 / 1 / 2 / 21 / 2,312 |
| `snapshot_copy` | 3,583 / 6,059 / 6,059 / 6,059 / 6,059 | 3,071 / 3,347 / 3,347 / 3,347 / 3,347 | 3,226 / 3,226 / 3,226 / 3,226 / 3,226 |

Counts in run B: 406,809 shreds timed (1,795 first shreds), 526,622 pending transactions, 2,322 seals, 42
rollbacks, 3 snapshot copies, 276,758 fetch polls summing to 187,269 µs (0.010 % of 1,892 s). No shred
untimed. Run A's counts are in section 1; plan 10's: 462,639 shreds (1,788 first shreds), 772,120
transactions, 2,836 seals, 44 rollbacks, 4 snapshot copies.

More blocks came from receipts after catch-up than rolled back (56 and 44 in plan 10, 48 and 42 in run B,
16 and 16 in run A). A block that seals from its receipts rolls pending back only when pending holds
something of it or after it; the others had no shred applied when they sealed. Plan 10's 12 include the
reconnect; run B's 6 were not looked into.

**Result.** The first transaction of a block now waits what every other one does: 35 µs at the median and
255 µs at p99 before the loop takes its shred, against 11 ms and 103 ms. Its p99.9 fell from
37 ms to 1.7 ms; the maximum is still 72 ms (section 6). The median to pending did not move (35 and 39 µs are neighbouring histogram buckets), and
p99 fell from 447 to 383 µs. Plan 10's code and run A's are the same on the live path, and their medians
(47 and 35 µs) differ by more than run A and run B do: one run each is not enough to see a change of a few
microseconds.

## 4. Each rule, before and after

Every before and after below is one run against one run, at slightly different activity.

**R1 and R2, the parse.** `shred_parse` went from 17 to 8 µs at the median, 63 to 29 at p90, 175 to 119 at
p99, 703 to 383 at p99.9. The bench promised a factor of four on its 200 frames (13.7 to 3.4 µs); the live
median improved by two. The two rules were made together and run B does not tell their shares apart; the
bench puts 6.0 µs per frame on R1 and 4.3 on R2.

**R3, the fetch on its own task.** `fetch_poll` at p99 went from 7 to 2 µs and its sum from 0.013 % to
0.010 % of the run. Its maximum did not fall (1,718 and 2,312 µs): a poll of a task's handle does no work,
so a poll of 2 ms is the loop's thread not running. As section 2 expected, nothing in `run` changed; the
fetch was never what p99 waited for.

**R4, the first shred at once.** `shred_queue_first`: 11,263 to 35 µs at p50, 53,247 to 79 at p90, 102,681
to 255 at p99, maximum 102,681 to 2,918. Rollbacks per block sealed after catch-up: 1.3 % in run A, 2.3 %
in run B, 2.4 % in plan 10's run with the hold. All 42 of run B have the cause `Incomplete`: the sealed
block was fetched before the block's last shreds arrived, as in every run so far. None is a first shred
that a later copy would have replaced: the stream saw no copy in run B either (`first_copies` 0 over 2,322
blocks). So the rate is not R4's doing. (`tail`, which no sealed block corrects, keeps the hold.) Why it was half as high in run A is not known.

**What got slower.** `shred_handover` doubled: 8 to 14 µs at p50, 95 to 191 at p99. So did `on_tx` at p90
and p99 (12 to 27, 43 to 79 µs). A shred waits in the channel while the loop applies the one before, so a
slower `on_tx` shows in the hand-over; and a faster parse moves waiting from before the receive time, where
it is in no figure, to after it. Whether `on_tx` was slower because of what the transactions were, because
of the host, or because the fetch task now competes with the loop was not separated.

## 5. Disconnects and 2^31 bytes

Neither run had a disconnect, so the stream's new line (`shred stream disconnected bytes=… seconds=…`) was
never written. Run A's connection ended at about 1.8 GB. Run B's connection passed 2^31 bytes (2,147,483,648)
between 07:21:11 (2,119,538,639 bytes received) and 07:22:17 (2,210,028,202) and went on to 2,705,547,034
at 07:28:47, without a gap. These are `nettop`'s inbound bytes for the connection, TLS and framing included,
the same measure that put plan 10's disconnect within 8 MB of 2^31. One connection that crossed it stands
against one that ended near it: the endpoint does not close every connection there. Plan 10's disconnect
has no known cause. Observation only; nothing was changed.

## 6. Not explained, not measured, and what is next

Not explained:

- **One transaction that took 52.9 ms to apply.** All 16 slowest shreds of run B are shreds 19 to 35 of
  block 26,948,760. Shred 19 waited 11.6 ms and was in pending 71.8 ms after its receipt; the 15 after it
  waited 65 to 69 ms in the channel behind it. `on_tx`'s maximum in that run is 52,929 µs, ten times the
  maximum of the two earlier runs. The log has no line for that block: no snapshot, no rollback, no
  warning. A transaction that is that costly, or a thread that was not scheduled: the report carries no
  transaction and no clock time for it.
- The hand-over and `on_tx` being slower in run B (section 4).
- The rollback rate: 1.3 % in run A, 2.3 to 2.4 % in the other two.
- The shares of R1 and R2 in the live parse.
- A seal of 37 ms in run B (`on_seal` maximum; 6.6 and 17.8 ms before).

Not measured, as before: the time from the sequencer to this machine; the wait before the stream task takes
a frame; peak activity (plan 9 met 3.4 MB/s, these runs 1.4 to 1.6); another host or link; more than one
run of each kind; `follow`, whose source decodes in what was the loop's task and is the command R3 helps.
A differing copy of a first shred was never seen, so the path that corrects one at the seal is proven by
its test (`a_first_shred_replaced_by_a_differing_copy_rolls_back_and_ends_equal`) and not on mainnet.

Next, ranked:

1. **The loop's own stalls.** With the hold gone the tail is the loop: one 53 ms apply made the 16 slowest
   shreds. Name the slowest `on_tx` calls (block, transaction, clock time) as `slowest` names shreds, then
   see whether they are transactions or scheduling.
2. **`Incomplete` rollbacks.** One block in 40 to 75 seals before its last shreds arrive; each costs a
   3 ms copy and pending is not ahead for that block. `late_shreds` says the shreds do come. Measure by
   how much the receipts beat them before choosing between waiting for the tail and nothing.
3. **The hand-over.** 14 µs at the median and 191 µs at p99 is now the larger half of the queue stage.
   It is the wake of the loop's task and the loop being busy; item 1's timestamps separate the two.
4. **The parse: nothing more.** 8 µs at the median. What is left is hex decoding of the transactions.
5. Plan 10's items 4 to 8 (views per shred, the rollback copy, the seal, applying a transaction, the
   snapshot copy) stand as they were.

