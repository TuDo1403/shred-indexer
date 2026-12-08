# The state engine and start-up from the log

Plan 16 (`docs/superpowers/plans/2026-11-13-risex-indexer-16-state-engine.md` at `81f3780c`), step 2 of
`docs/superpowers/specs/2026-11-13-history-design.md` at `81f3780c`. RISE mainnet, chain id 4153, contracts v0.1.30.

What changed in the code: a new crate, `risex-history`, keeps three things beside the event log of plan 15 in its
directory: anchors (`anchors/<block>.snap`, a state imported from the chain, kept for good), history snapshots
(`snapshots/<block>.snap.zst`, derived, one per `--history-every` blocks) and `coverage.json` (the stops: where a
reducer error or an unconfirmed market grid ended state). `History::state_at(block, tx)` loads the newest state
that is certain (a cached one, a history snapshot this reducer build reads, or the anchor) and replays the log to
the point asked for. One routine, `apply_block`, orders a block's time and transactions for `shadow`, the engine
and start-up alike. `risex-indexer run` writes a history snapshot off the loop every `--history-every` blocks
(3,600 by default), records its stop in `coverage.json` when it ends itself, and starts from whichever is later,
its own `--snapshot` or what the log can reach (`--snapshot` is optional with `--log`). `risex-audit history
anchor|snapshots|state-at|status` drive it. `risex_store::read_compatible` reads an anchor written by another
crate version of the same contracts tag and state revision.

All figures are from the same laptop as the earlier plans (Apple M4 Max, 14 cores, macOS 27.2), with other
applications running (load average 3 to 6 during the offline measurements). The code measured is that of `3cc97ae`. The review
of the branch then found that a stop must be recorded at the moment it is seen, and also with `--on-error continue`;
that commit changes the run only when a cause is found, and not the path of an ordinary block, so the runs were not
repeated.

## 1. Offline, on the recorded blocks

The 1,000 blocks of `recordings/replay-26946853` (26,946,853 to 26,947,852; 188,880 stored transactions in the log,
238,778 in the recordings), packed into a log (`risex-audit log pack`, 1 segment), `start.snap` (block 26,946,852)
kept as the anchor, `history snapshots --every 100` (10 files, 2.6 MB each, 0.46 s).

**The state at the last block equals a shadow replay of the recordings: 0 different.** `history state-at --block
26,947,852` (with the snapshots: from 26,947,800, 52 blocks; and with the snapshot directory moved away: from the
anchor, all 1,000 blocks) against `shadow --dir` over the same range, `diff-snapshots`: 13,860 balances, 54
books, 405 fee tiers, 2,210 gaps, 54 markets, 54 oracles, 93,441 positions and 25,100 accounts compared, both
times 0 different.

**A state in the middle of a block, plus the rest of the block, equals the block.** An ignored test
(`crates/risex-history/tests/mainnet_log.rs`, run with `RISEX_HISTORY_DIR` and `RISEX_HISTORY_BLOCKS`) takes the
state after a transaction in the middle of a block, applies the block's later stored transactions by hand, and
compares with `state_at` of the whole block (`==` on the whole state, and the part is checked to differ from the
whole). Five blocks spread over the range, all equal:

| Block | Stored transactions | Split after transaction |
|---|---|---|
| 26,946,901 | 86 | 50 |
| 26,947,077 | 129 | 83 |
| 26,947,350 | 116 | 66 |
| 26,947,611 | 352 | 224 |
| 26,947,830 | 131 | 69 |

## 2. Replay speed from disk

The design's open item (section 12): what a replay costs including reading and decompressing the segment. Ten runs
of each, `history state-at`, median (minimum to maximum), milliseconds. "In the process" is the engine's own
timing from opening the log to holding the state; "with the process" is wall time of the command.

| What | Blocks replayed | In the process | With the process |
|---|---|---|---|
| The anchor alone (block 26,946,852) | 0 | 10 (10 to 10) | 44 (42 to 44) |
| The last block, no snapshots | 1,000 | 190.5 (189 to 194) | 226 (217 to 228) |
| The last block, snapshot 52 blocks back | 52 | 91 (91 to 91) | 126 (125 to 127) |
| A block 99 blocks past a snapshot (the worst) | 99 | 96.5 (95 to 97) | 131 (128 to 133) |

`shadow --log` over the same 1,000 blocks (ten runs): 230 ms wall (225 to 233), of which the reducer's
`apply_micros_total` is 90.4 ms (89.4 to 92.4) for 188,880 transactions: 0.48 µs a transaction.

So a replay of the 1,000 blocks is 10 ms of loading the anchor, about 90 ms of reducer and about 90 ms of reading
and decoding the segment. **The segment is what a short replay costs:** it is one zstd frame of 1,000 blocks, so
reading any block of it decompresses all of them, about 75 to 80 ms. A snapshot 52 blocks back saves the reducer
and not that read, which is why 52 and 99 blocks cost 91 and 96 ms and 1,000 cost 190. A shorter read would need
smaller frames, not a shorter replay.

## 3. The replay is not slower

`risex-audit shadow --dir` over the same 1,000 blocks, `main` (`ae0822d`, built from a clean export into its own
target directory) against the branch, interleaved, 15 runs each, medians of `apply_micros_total` with minimum and
maximum, microseconds. Load average 3.7 to 5.8.

| Set | `main` | Branch | Branch over `main` |
|---|---|---|---|
| A, `main` first in each pair | 94,698 (92,668 to 97,232) | 94,920 (92,673 to 98,323) | +0.2 % |
| B, branch first in each pair | 95,360 (93,084 to 101,955) | 94,703 (92,878 to 96,742) | -0.7 % |

The two differ in sign and by less than the spread inside either set. `shadow` is the one tool whose loop changed
(it now runs through `apply_block_with`, a monomorphized closure form of the same loop); the live loop gained a
branch per seal and, once per `--history-every` blocks, the copy of section 4.

## 4. Mainnet: the live path

**Runs.** `risex-audit bootstrap` at block 27,029,166 (30,838 requests; 25,136 users, 54 markets, 54 books;
`seconds` 1,149, which includes the 30 s retries of a network outage that took the laptop's DNS away for a few
minutes mid-import; the later imports took 990 s and 942 s). Then `risex-indexer run --snapshot-every 600
--history-every 300 --log log` (every 300 and not the default 3,600, to get snapshots inside a 25-minute run) at
this branch, and `main`'s binary with no log as the control, all on 2026-11-14. No `--relayers` file was given to
any import: the 13 relayers of plan 7 hold no tier, and the imports compared below were made the same way.

| | Start | Link | Result |
|---|---|---|---|
| Run 1 | the bootstrap, 27,029,166 | good for 8 minutes, then 0.4 to 1.8 MB/s | stopped by SIGTERM after 12 minutes; **its latency is not used** |
| Run 2 | run 1's end, 27,033,799 (the same log) | 12 to 19 MB/s, recovering | **exit 0**, 27 minutes |
| Control A (`main`) | run 2's end | the same hour | exit 0, 25 minutes |
| Control B (`main`) | run 3's end (below) | 19 to 22 MB/s | exit 0, 25 minutes |
| Run B | control B's end, 27,040,688 | the same hour | **exit 0**, 25 minutes |

Run 1's link degraded at 06:55 UTC (shred stream disconnects, "no answer within 10 s" on block fetches, a 20 MB
download at 0.4 to 1.8 MB/s against 27 to 33 MB/s before), so it was stopped, per the plan's rule, rather than let
a degraded run into the latency table. It had run 4,633 blocks, 4,015 of them catch-up, with 15 history snapshots,
0 reducer errors, pending equal to sealed, the log with 0 dropped and 0 gaps, and the bootstrap snapshot registered
as the anchor. Section 5 and section 6 use its log, which is the log of every run here.

**Run 2**, 07:17:49 to 07:44:51 UTC: `starting state chosen from=Own block=27033799 replayed=0 millis=132`, `caught
up` after 24 s (1,137 blocks), 2,734 blocks (27,033,800 to 27,036,533): 1,434 sealed from shreds and 1,300 from
receipts (163 of those after catch-up, 10.2 % of 1,597), 263,780 transactions from shreds. **Exit 0. 0 reducer
errors, 0 pending errors, pending equal to sealed, 0 rollbacks, 0 undecodable logs, 0 unconfirmed grids, 0 stream
gaps, 0 fetch errors, 4 snapshots written, 9 history snapshots written and 0 failed; `log.written` 2,734,
`dropped` 0, `gaps` 0, `failed` false.**

**Run B**, 08:57:10 to 09:22:12: the start was control B's end snapshot, 27,040,688, past the log's end (27,038,366):
`the own snapshot is registered as an anchor block=27040688`, then `event log gap: these blocks are not in the log
from=27038367 to=27040688` from the writer. 1,686 blocks, 1,311 sealed from shreds, **exit 0, 0 reducer errors,
pending equal to sealed, 6 history snapshots written, 0 failed, `log.gaps` 1** (the one above, as designed).

Microseconds, p50 / p90 / p99 / p99.9 / max, histogram upper bounds, shreds after catch-up, with the number of
samples in parentheses. "Last run" is run 5 of `2026-11-event-log.md` section 4 (log on, no history).

| Stage | Last run (plan 15, run 5) | Run 2 (history every 300) | Control A (`main`, same hour) |
|---|---|---|---|
| `shred_queue` | 35 / 79 / 255 / 703 / 18,999 | 29 / 87 / 319 / 1,407 / 17,480 (263,681) | 31 / 95 / 319 / 831 / 14,488 (206,485) |
| `shred_queue_first` | 51 / 79 / 143 / 255 / 273 | 39 / 79 / 351 / 1,151 / 17,480 (1,573) | 39 / 103 / 287 / 831 / 1,595 (1,464) |
| `shred_parse` | 12 / 27 / 143 / 351 / 16,643 | 11 / 31 / 159 / 351 / 2,784 (263,681) | 10 / 35 / 159 / 383 / 5,330 (206,485) |
| `shred_handover` | 21 / 51 / 175 / 639 / 13,982 | 15 / 51 / 287 / 1,279 / 17,471 (262,108) | 17 / 59 / 239 / 767 / 14,449 (205,021) |
| `shred_to_applied` | 47 / 103 / 351 / 831 / 19,021 | 39 / 119 / 447 / 1,407 / 17,502 (263,681) | 39 / 127 / 415 / 895 / 15,401 (206,485) |
| `on_tx` | 1 / 14 / 47 / 127 / 4,553 | 1 / 14 / 51 / 127 / 2,465 (408,980) | 3 / 19 / 79 / 191 / 1,061 (221,741) |
| `on_seal` | 447 / 831 / 1,279 / 4,095 / 10,945 | 319 / 703 / 1,279 / 5,119 / 6,530 (2,734) | 383 / 703 / 1,279 / 6,655 / 7,875 (1,513) |
| `snapshot_copy` (periodic) | 2,815 / 3,561 (2 copies) | 2,303 / 5,865 (4 copies) | 6,655 / 7,421 (2 copies) |
| `tail_shred_late` | 425,983 / 851,967 / 1,048,575 / 1,048,575 / 1,052,469 | 327,679 / 720,895 / 1,179,647 / 1,375,571 / 1,375,571 (14,032) | 294,911 / 851,967 / 1,310,719 / 1,441,791 / 1,477,406 (9,979) |

| Stage | Control B (`main`) | Run B (history every 300), reverse order |
|---|---|---|
| `shred_queue` | 29 / 95 / 351 / 1,535 / 10,009 (155,480) | 27 / 79 / 255 / 767 / 6,058 (165,612) |
| `shred_queue_first` | 35 / 79 / 255 / 511 / 573 (1,309) | 39 / 79 / 207 / 338 / 338 (1,425) |
| `shred_parse` | 8 / 31 / 143 / 383 / 5,849 (155,480) | 11 / 35 / 159 / 383 / 5,681 (165,612) |
| `shred_handover` | 17 / 59 / 287 / 1,535 / 10,002 (154,171) | 14 / 35 / 159 / 639 / 5,483 (164,187) |
| `shred_to_applied` | 39 / 119 / 447 / 1,535 / 10,017 (155,480) | 39 / 111 / 383 / 959 / 6,094 (165,612) |
| `on_tx` | 1 / 13 / 47 / 143 / 4,647 (276,485) | 3 / 19 / 79 / 191 / 4,440 (204,629) |
| `on_seal` | 223 / 575 / 959 / 2,047 / 6,681 (2,322) | 319 / 639 / 1,151 / 7,679 / 8,495 (1,686) |
| `snapshot_copy` (periodic) | 5,886 (3 copies) | 5,631 / 8,084 (2 copies) |
| `tail_shred_late` | 294,911 / 720,895 / 983,039 / 1,110,747 / 1,110,747 (4,275) | 393,215 / 786,431 / 1,310,719 / 2,276,098 / 2,276,098 (9,544) |

Control B met a worse hour than run B (1 rollback, 1 stream gap, 36 sealed-block fetch errors, 1 timeout, against
none in run B).

**What the runs show.** The median of `shred_to_applied` is 39 µs in all four runs, the 90th percentile 119 and 127
(pair 1), 119 and 111 (pair 2), and the 99th 447 and 415, 447 and 383: the same, and in neither pair does the
history run lose at every percentile. The p99.9 of `shred_to_applied` is higher in run 2 than in control A (1,407
against 895) and lower in run B than in control B (959 against 1,535): it moves with the hour, and so do `shred_queue`
and `shred_parse`, the stages before the loop that this change cannot touch (`shred_queue` p99.9 1,407 against 831 in
pair 1, 767 against 1,535 in pair 2). One pair each way cannot show a few hundred microseconds at the 99.9th
percentile: each figure is a bucket bound and the p99.9 of 160,000 to 260,000 samples is its 160 to 260 slowest.
The one place the change must show, the copy of the sealed state at each history snapshot, is in `on_seal`: that
stage's median is below control's in pair 1 (319 against 383) and above it in pair 2 (319 against 223), and its p99.9
and maximum (5,119 and 6,530 µs in run 2, 7,679 and 8,495 in run B, against 6,655 and 7,875, 2,047 and 6,681 in the
controls) are where the copies sit: a history run at `--history-every 300` takes a copy of 2.3 to 8 ms at one seal
in 300, besides the periodic one every 600, which the control also takes, so about 0.5 % of its seals against 0.17 %.
At the default of 3,600 that is 0.03 % of the seals. The copy is not timed on its own: the history copies are the
same `State::clone` as the periodic ones, 2.3 to 8.1 ms in these runs (2.8 ms at the median in plan 15's run 5).

## 5. Time travel equals the chain

A block about the middle of the first part of the log and not a multiple of 300: **27,031,777**, 2,611 blocks after
the anchor. `risex-audit history state-at --block 27031777` from the log (the nearest history snapshot, 27,031,500:
277 blocks replayed, 118 ms), and a fresh `risex-audit bootstrap --block 27031777` on the archive node (30,841
requests, 990 s: 25,138 users, 54 markets, 93,861 positions, 13,886 balances, 54 books, 0 failed), `diff-snapshots`
of the two: 13,886 balances, 54 books, 406 fee tiers, 2,244 gaps, 54 markets, 54 oracles, 93,861 positions and
25,138 accounts compared, **0 different**. The same with the snapshot directory moved away (the replay from the
anchor, 2,611 blocks, 513 ms): **0 different**. This is the state the chain had at that block, and not only the one
the indexer carried: the comparison is with a fresh read of the contracts' storage, which no replay produced.

## 6. Start-up from the log

Run 2's end snapshot (the indexer's own, 27,036,533) was moved away, and `risex-indexer run --log log` started with
no `--snapshot` on the log that runs 1 and 2 wrote:

| Event (UTC) | Time | Since the process started |
|---|---|---|
| Process started | 08:10:22.420 | 0 |
| `starting state chosen from=History block=27036533 replayed=233 millis=237` | 08:10:23.612 | 1.19 s |
| `running from the snapshot snapshot_block=27036533 start=27036534` | 08:10:24.257 | 1.84 s |
| `caught up: shreds seal blocks from here blocks=1568 seconds=36` | 08:11:00.502 | 38.08 s |

The start was the newest history snapshot (27,036,300) and 233 blocks of the log, 237 ms for the choice itself; the
rest of the 1.19 s before it is the process and the check of the chain id, and the 0.65 s after it the check of the
snapshot's block hash against the endpoint and the start of the log writer and the stream. Catch-up then took the 36 s the chain's 1,568 blocks cost from receipts,
the same cost as from the indexer's own snapshot (24 s for 1,137 blocks in run 2). **An import takes 942 to 1,149 s
and 30,800 requests; a start-up from the log took 1.84 s to be running.** It ran 5 minutes and stopped by its time
limit: **exit 0, 0 reducer errors, pending equal to sealed, 6 history snapshots, `log.written` 1,833, `gaps` 0**
(27,036,534 to 27,038,366, one range with the earlier blocks). A fresh `risex-audit bootstrap --block 27038366` on
the archive node (30,840 requests, 942 s) and `diff-snapshots` against the run's end snapshot: 13,886 balances, 54
books, 406 fee tiers, 2,412 gaps, 54 markets, 54 oracles, 93,892 positions and 25,139 accounts compared, **0
different**: the state the indexer started from the log with, and carried 1,833 blocks further, is the chain's.

## 7. What it holds

`history status` over the log after all five runs: one anchor at 27,029,166 (the bootstrap) and one at 27,040,688
(the own snapshot that run B started from, past the log's end), two state ranges (27,029,166 to 27,038,366 and
27,040,688 to 27,042,374), the log's gap 27,038,367 to 27,040,688 listed between them, no stops, 36 history
snapshots of 2.6 MB (94.3 MB).

An hour of history, from the log of runs 1 and 2: the sealed segments are 8.8 to 10.5 MB a thousand blocks (9.6 KB a
block; the open segment is not yet compressed), so 3,600 blocks are 35 MB, and one history snapshot is 2.6 MB: about
37 MB an hour, 0.9 GB a day: the low end of the design's 0.8 to 1.7 GB a day for the log and 0.1 GB for the snapshots.

## 8. What is not covered

- States before an anchor: block 27,029,166 is the first. Backfill and the anchor at the v0.1.30 upgrade are plan 17.
- A stop on mainnet. `coverage.json` and a state range cut by a stop are proven by tests only (the range is cut at
  the block before; `state_at` past it is an error naming the stop; start-up does not carry a state across it; a
  run records its stop when it sees the cause, whatever `--on-error` says, and writes no history snapshot after it).
  No mainnet run met a cause.
- A process killed between a block's push to the log and the end of the grid check of a market it opened: the block is
  in the log with no stop, and the next start from the log replays through it without confirming the grid.
- A reducer release with history snapshots to rewrite: a snapshot of another build is skipped and rewritten by
  `fill_snapshots`, proven by tests only, with a snapshot whose header names another reducer string.
- An anchor of another crate version of the same state revision, and one of another state revision: both proven
  by tests only (`read_compatible`, `add_anchor`).
- Reading the log while another process writes it. The audit commands here ran after the indexer had stopped;
  `Reader` reads the open segment up to its last whole record, and a `History` opened during a run sees what the
  log held then.
- The default `--history-every` of 3,600. These runs used 300; one hour at the default was not run, and the copy
  of the sealed state at a history snapshot is not timed apart from the periodic one.
- The imports were made without a `--relayers` file, as in plan 15.
- A replay that crosses a gap: `state_at` stops at the gap by design (a range ends there), proven by tests and by
  run B's log, whose second range has its own anchor.

## 9. Reproduce

```bash
cargo run --release -p risex-audit -- log pack --config config/mainnet.toml --dir recordings/replay-26946853/blocks --from 26946853 --to 26947852 --log log
cargo run --release -p risex-audit -- history anchor --log log --snapshot recordings/replay-26946853/start.snap
cargo run --release -p risex-audit -- history snapshots --log log --every 100
cargo run --release -p risex-audit -- history state-at --log log --block 26947852 --out-snapshot at.snap
cargo run --release -p risex-audit -- shadow --snapshot recordings/replay-26946853/start.snap --dir recordings/replay-26946853/blocks --from 26946853 --to 26947852 --out-snapshot shadow.snap --out shadow.out
cargo run --release -p risex-audit -- diff-snapshots shadow.snap at.snap --out diff.jsonl
RISEX_HISTORY_DIR=log RISEX_HISTORY_BLOCKS=26946901,26947077,26947350,26947611,26947830 cargo test -p risex-history --release --test mainnet_log -- --ignored --nocapture
```

```bash
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block <block> --out a.snap
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --snapshot a.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --snapshot-every 600 --history-every 300 --log log --out-snapshot b.snap --out b.out --seconds 1620
cargo run --release -p risex-audit -- history state-at --log log --block <a block inside the log> --out-snapshot at.snap
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block <the same block> --out import.snap
cargo run --release -p risex-audit -- diff-snapshots at.snap import.snap --out diff.jsonl
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --log log --out-snapshot c.snap --out c.out --seconds 300
```
