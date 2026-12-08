# The event log and its live writer

Plan 15 (`docs/superpowers/plans/2026-11-13-risex-indexer-15-event-log.md` at `81f3780c`), step 1 of
`docs/superpowers/specs/2026-11-13-history-design.md` at `81f3780c`. RISE mainnet, chain id 4153, contracts v0.1.30.

What changed in the code: a new crate, `risex-log`, keeps every sealed block's logs of the tracked contracts in
an append-only log on disk: an open segment the writer appends checksummed records to and syncs, sealed into a
zstd-compressed immutable segment every 1,000 blocks. `risex-indexer run --log <dir>` hands each sealed block, as
a shared pointer, to a writer thread through a bounded queue and never waits for it. `risex-audit` gained `log
pack`, `log stat` and `shadow --log`. Sealed transactions now carry their sender and the chain's log index
(`TxLogs::from`, `TxLogs::first_log_index`).

All figures below are from the same laptop as earlier plans (Apple M4 Max, 14 cores, macOS 27.2). Other
applications were running: the load average was 7.7 to 9.4 during the measurements of sections 1 and 2, which
is why numbers are given as medians of repeated runs, with their spread.

## 1. Size and read speed

The input is the 1,000 recorded blocks of `recordings/replay-26946853` (blocks 26,946,853 to 26,947,852),
packed with `risex-audit log pack --config config/mainnet.toml` into a fresh log at each level, three packs and
three `log stat` reads per level. These blocks hold 188,880 transactions with a log of a tracked contract (189
per block) and 765,004 such logs (765 per block). The block records are 167,143 bytes each before compression
(14.4 GB a day at one block a second). The transaction hashes alone are 32 bytes each, 6,044 bytes a block, and
do not compress.

| zstd level | Bytes per block | Ratio to raw | GB per day | Seal 1,000 blocks, ms (3 runs) | Read and decode 1,000 blocks, ms (median of 9) |
|---|---|---|---|---|---|
| 1 | 17,992 | 9.3 | 1.55 | 343 (339 to 350) | 89 |
| 3 | 17,415 | 9.6 | 1.50 | 406 (400 to 429) | 87 |
| 9 | 16,117 | 10.4 | 1.39 | 1,138 (1,104 to 1,148) | 78 |
| 15 | 15,634 | 10.7 | 1.35 | 5,154 (5,125 to 5,158) | 74 |
| 19 | 14,404 | 11.6 | 1.24 | 39,283 (34,885 to 39,534) | 70 |

Sealing runs once per 1,000 blocks on the writer thread. Level 9 takes 1.1 s of it: 0.11 % of one core.

**Level kept as the default: 9**, the highest of the five whose seal of 1,000 blocks takes under 2 seconds on one
core. Level 15 is 3 % smaller and takes 5 s; level 19 is 11 % smaller and takes 39 s, a full core for half a
minute every 1,000 blocks. Reading is not what separates the levels: it is 70 to 89 ms for 1,000 blocks at all of
them. `bytes` in `log stat` includes the sealed segment's header and checksum and nothing else.

The size of the log is 16.1 KB a block, 1.39 GB a day, in the design's range (0.8 to 1.7 GB; section 3 of the
design measured 14.9 KB with zlib 9 on 200 blocks that held 642 logs each, this set holds 765).

## 2. Replay from the log against replay from recorded JSON

`risex-audit shadow --snapshot start.snap --from 26946853 --to 26947852`, ten runs of each source, alternating,
the log being the level-9 one from section 1.

| | `--dir` (recorded JSON) | `--log` |
|---|---|---|
| Wall time, median (min to max) | 1.025 s (1.011 to 1.378) | 0.267 s (0.261 to 0.299) |
| `apply_micros_total`, median (min to max) | 96,852 (95,297 to 101,547) | 92,019 (89,339 to 94,237) |
| Transactions applied | 238,778 | 188,880 |
| Reducer errors | 0 | 0 |

Reading from the log is 3.8 times faster than reading and parsing the recordings: the whole replay of 1,000
blocks takes 0.27 s, of which 0.09 s is the reducer's apply. The log holds only the transactions that have a log
of a tracked contract (188,880 of 238,778), so `--log` applies fewer, and its `apply_micros_total` is lower by
the transactions that changed nothing. The two end snapshots are the same state: `risex-audit diff-snapshots`
over 26,947,852 compared 13,860 balances, 93,441 positions, 25,100 accounts and 54 markets, books, oracles and
fee tiers, and 0 differ.

## 3. The replay is not slower

`risex-audit shadow --dir` over the same 1,000 blocks, `main` (`d084fcd`, built from a clean export into its own
target directory) against the branch, interleaved, 15 runs each, medians of `apply_micros_total` with their minimum
and maximum, in microseconds. The code measured is the final code (`adda29d`); the laptop's load average was 4.7
to 5.0.

| Set | `main` | Branch |
|---|---|---|
| A, `main` first in each pair | 109,005 (100,357 to 119,055) | 105,880 (101,105 to 114,297) |
| B, branch first in each pair | 109,360 (102,966 to 115,762) | 107,764 (100,599 to 113,541) |

The branch's median is below `main`'s in both sets, by 2.9 % and 1.5 %.

That was the second time it was measured, and the first did not look like this. Two sets taken an hour earlier on
the same code, with the load average at 7 to 9, gave branch medians **above** `main`'s: 96,458 against 95,483
(+1.0 %) and 96,278 against 95,391 (+0.9 %); a permutation test over the 30 runs of each gives p = 0.095. That
repeated, so it was run down before anything else:

- The same measurement with a byte-identical copy of `main`'s binary in place of the branch: +0.16 % and +0.12 %.
- The branch at its first commit (`TxLogs` grown by two fields, nothing else): 97,840 against 99,127 (-1.3 %) and
  96,507 against 97,001 (-0.5 %).
- The branch's head with `main`'s `shadow.rs`: 96,554 against 97,096 (-0.6 %) and 97,999 against 97,018 (+1.0 %).
- 60 pairs, alternating which goes first, on the head, with the machine visibly noisier (a maximum of 310,723
  µs): medians 109,860 against 110,058, means of the fastest 80 % 104,710 against 105,069.

No cause was found and none is claimed: the reducer's code is the same in both binaries, the difference
reproduced in two sets and did not in four others, and run to run the replay moves by 5 % to 9 % between its
minimum and maximum. `/usr/bin/sample` cannot show a 1 % difference in a function that did not change. What the
measurements do say is that a difference of 1 % to 3 % in either direction between two sets taken an hour apart is
what this laptop produces, and that the final code is not slower by more than that.

## 4. Mainnet: the live path with the log on

**Runs.** `risex-audit bootstrap` at block 26,979,916 (1,075 s, 30,822 requests; 25,114 users, 54 markets, 54
books). Then five runs of `risex-indexer run --snapshot-every 600 --log <dir>` at commit `adda29d` and a control
of `main`'s binary with no log, all on 2026-11-13:

| | Start snapshot | Link | Result |
|---|---|---|---|
| Run 1 | the bootstrap | 0.5 to 5 MB/s | exit 1, section 6 |
| Runs 2, 3 | the end of the run before | the same | exit 1, section 6 |
| Control A (`main`) | end of run 3 | the same | `ok()` false, section 6 |
| **Run 5** | the end of control A | **18 to 30 MB/s** | **exit 0** |
| **Control B (`main`)** | the end of run 5 | **good** | exit 0 |

The first runs met a degraded link (section 6), and the plan's run was repeated when it recovered. Runs after the
first started from the end snapshot of the run before, not from a fresh bootstrap (a bootstrap is 18 minutes, and
the replay proof of section 5 needs no import: it compares the log's replay with the run's own end state, and the
end state of run 1, which did start from a fresh import, was confirmed that way). Each run had a log of its own.

**Run 5**, link measured just before: 30.0 and 25.7 MB/s (20 MB downloads), then 19.5 and 18.3 MB/s (30 MB); the
stream needs about 1.1 MB/s. Started 18:27:46 UTC, `caught up` at 18:27:55 (529 blocks in 9 s), stopped with
SIGTERM at 18:47:56, 20 minutes after. **Exit 0. 0 reducer errors, 0 pending errors, pending equal to sealed, 0
rollbacks, 0 undecodable logs, 0 unconfirmed grids, 0 broken blocks, 0 timestamp mismatches, 0 copies of a first
shred differing, 2 snapshots written, 0 failed; `log.written` 1,731, `log.dropped` 0, `log.skipped_known` 0,
`log.gaps` 0, `log.failed` false.** 1,731 blocks (26,988,188 to 26,989,918): 1,169 sealed from shreds and 562 from
receipts (529 of them catch-up; 33 of the 1,202 after it, 2.7 %), 15 completed blocks, 216,674 transactions from
shreds (about 180 a second, the last run of the series had 311). One shred stream disconnect, after 358 s and 441
MB, with a reconnect gap (26,989,061 to 26,989,073) that receipts filled; one fetch timeout, retried after 200 ms.

Microseconds, p50 / p90 / p99 / p99.9 / max, histogram upper bounds, shreds after catch-up. "Last run" is section 4
of `2026-11-build-and-profile.md` (373,374 shreds timed, 311 transactions a second). "Control" is `main`'s
binary, no log, started at 18:49 on the same link a minute after run 5 ended (157,377 shreds timed, 926 blocks
from shreds, exit 0). Run 5 timed 216,648 shreds.

| Stage | Last run | Run 5 (log) | Control (`main`, same hour) |
|---|---|---|---|
| `shred_queue` | 17 / 51 / 175 / 767 / 6,904 | 35 / 79 / 255 / 703 / 18,999 | 39 / 79 / 255 / 703 / 20,533 |
| `shred_queue_first` | 27 / 59 / 175 / 652 / 652 | 51 / 79 / 143 / 255 / 273 | 55 / 79 / 223 / 4,306 / 4,306 |
| `shred_parse` | 5 / 19 / 71 / 239 / 2,452 | 12 / 27 / 143 / 351 / 16,643 | 13 / 29 / 175 / 319 / 19,036 |
| `shred_handover` | 9 / 29 / 119 / 703 / 6,890 | 21 / 51 / 175 / 639 / 13,982 | 25 / 51 / 175 / 575 / 3,788 |
| `shred_to_applied` | 21 / 71 / 239 / 831 / 12,634 | 47 / 103 / 351 / 831 / 19,021 | 47 / 103 / 383 / 895 / 20,609 |
| `on_tx` | 0 / 6 / 25 / 87 / 1,894 | 1 / 14 / 47 / 127 / 4,553 | 2 / 13 / 59 / 143 / 1,941 |
| `on_seal` | 207 / 639 / 1,535 / 2,559 / 4,380 | 447 / 831 / 1,279 / 4,095 / 10,945 | 479 / 767 / 1,151 / 4,607 / 5,582 |
| `snapshot_copy` | 2,303 / 3,413 / 3,413 / 3,413 / 3,413 | 2,815 / 3,561 / 3,561 / 3,561 / 3,561 (2) | 3,839 / 5,162 / 5,162 / 5,162 / 5,162 (2) |
| `tail_shred_late` | 589,823 / 917,503 / 1,235,276 / 1,235,276 / 1,235,276 | 425,983 / 851,967 / 1,048,575 / 1,048,575 / 1,052,469 | 458,751 / 1,048,575 / 1,703,935 / 1,741,969 / 1,741,969 |

**What one run can show.** Run 5 and the control are the same at the median and the 90th percentile of every stage
that the log could touch (`shred_to_applied` 47 and 103 in both; `on_seal` 447 and 831 against 479 and 767) and
run 5 is lower at p99 (351 against 383) and p99.9 (831 against 895). Both are slower than the last run (the median
`shred_to_applied` 47 µs against 21), and so is the control, and so are the stages the writer cannot touch
(`shred_queue`, `shred_parse`): the difference from the last run is the laptop and the hour (the replay of section
3 also ran 13 % slower at this hour than at the earlier one), not the log. `on_seal`, the one stage that now holds
the push of the block to the writer's queue, shows nothing: its median is below the control's. What this cannot
show is a few microseconds: each figure is a bucket bound, a stage's p99 of two runs an hour apart on this
laptop differs by more than that, and the maxima (19,021 and 20,609 µs) are stalls both have.

## 5. The log is complete, its size, and the replay proof

`risex-audit log stat` over run 5's log before anything else touched it: coverage `[26988188, 26989918]`, **one
range, no gap**, 1,731 blocks (one sealed segment and an open one of 731), 249,757 stored transactions and
1,174,743 stored logs; `written` 1,731 in the run's report. Reading and verifying all of it took 167 ms.

`risex-audit shadow --snapshot <start snapshot> --log <dir> --from 26988188 --to 26989918` ended in the run's end
snapshot: `diff-snapshots` over block 26,989,918 compared 13,876 balances, 93,708 positions, 25,120 accounts, 54
markets, books and oracle entries, 406 fee tiers and 2,480 gap entries, and **0 differ** (128,788 µs in the
reducer, 0 errors). The same held for the three runs on the degraded link, each against its own log: run 1 (2,914
blocks, 871,125 transactions), run 2 (2,962; 645,000) and run 3 (1,542; 264,086), 0 differ each, though 88 % to 95 %
of their blocks were sealed from receipts: the log holds the sealed block either way.

**Size at this activity.** The ten sealed segments of the five logs (level 9, 1,000 blocks each) are 26,994,
23,439, 20,464, 19,401, 19,457, 18,489, 15,537, 13,975, 12,619 and 12,398 KB: 12.4 to 27.0 KB a block, mean 18.3 KB,
which is **1.07 to 2.33 GB a day, 1.58 on average** at one block a second. The activity varies by a factor of two
within a day (run 1 stored 299 transactions and 1,055 logs a block; run 5, 144 and 679; section 1's recording, 189
and 765). The open segment is not compressed: 132 to 177 KB a block, at most 177 MB.

**Restarts**, run 5's log, each for two minutes (`--seconds 120`), both exit 0 with 0 reducer errors and pending
equal to sealed:

| Restart | From | Blocks re-applied | Written | `skipped_known` | `gaps` | `log stat` afterwards |
|---|---|---|---|---|---|---|
| A | run 5's end snapshot (26,989,918) | 1,412 (26,989,919 to 26,991,330) | 1,412 | 0 | 0 | one range, 26,988,188 to 26,991,330, no gap |
| B | run 5's **start** snapshot (26,988,187) | 3,265 (26,988,188 to 26,991,452) | 122 | 3,143 | 0 | one range, 26,988,188 to 26,991,452, 3,265 blocks, no gap |

A continued the log exactly where it stood. B re-applied 3,143 blocks the log held and wrote none of them, then
wrote the 122 it did not hold: 3,143 + 122 = 3,265, no duplicate and no gap. A replay of the whole log
(3,265 blocks, 450,632 transactions) from the start snapshot ended in B's end snapshot: 0 differ. The same two
restarts on run 1's log, made while the link was bad, gave the same counts (written 1,091 and 0; skipped 0 and
1,093; no gap).

Not covered:

- **A real disk stall on mainnet.** A stalled sink is proven by test only: 100 pushes return within 50 ms with a
  queue of 2 (`a_full_queue_drops_without_blocking`), a run over 20 blocks with a writer held shut applies them all
  and ends with pending equal to sealed (`a_stalled_log_does_not_delay_the_loop`), and a disk failing under the
  writer stops the writer and not the loop (`a_failed_disk_stops_the_writer_and_not_the_caller`). At the end of a
  run, `finish` waits for the writer to drain: a disk that never answers would hold the process's exit.
- **A changed contracts label or tracked list on an existing log directory.** The open segment is refused (a
  `Meta` error) and the indexer does not start with `--log`; a new label or list needs its own directory, or the
  stale `open.rxl` removed by hand (its unsealed blocks, up to 999, are then a gap). Sealing it under the meta it
  was written with belongs to the plan that adds contract versions.
- **Backfill and gap filling.** A gap is counted and warned about; nothing fills it yet (plan 17).
- **Reading while writing from another process.** `Reader` reads the open segment up to its last whole record and
  does not repair it; it was tested against files at rest only.

## 6. The degraded link

The earlier runs of this series had 20 to 37 MB/s. Before run 1, three 30 MB downloads from a neutral host gave
0.7, 1.1 and 28.7 MB/s, and for the next hours 0.3 to 8 MB/s, mostly under 4. The stream needs about 1.1 MB/s.
Runs 1 to 3 and control A had it:

| | Run 1 | Run 2 | Run 3 | Control A (`main`) |
|---|---|---|---|---|
| Blocks applied | 2,914 | 2,962 | 1,542 | 853 |
| Catch-up | 1,715 blocks in 402 s | 1,757 in 292 s | 341 in 322 s | 16 in 2 s |
| Sealed from shreds / from receipts | 139 / 2,775 | 68 / 2,894 | 79 / 1,463 | 50 / 803 |
| Of the blocks after catch-up, from receipts | 1,060 of 1,199 (88 %) | 1,137 of 1,205 | 1,122 of 1,201 | 787 of 837 (94 %) |
| Shred stream disconnects | 3 | 4 | 4 | 1 |
| Reducer errors; pending errors; rollbacks | 0; 0; 0 | 0; 0; 0 | 0; 0; 0 | 0; 0; 0 |
| `log.written` / `dropped` / `gaps` / `failed` | 2,914 / 0 / 0 / no | 2,962 / 0 / 0 / no | 1,542 / 0 / 0 / no | no log |
| Exit code | 1 | 1 | 1 | `ok()` false |

`RunReport::ok` asks that at least half of the blocks after catch-up be sealed from shreds. On this link the
public RPC answered at about 4 blocks a second where it had answered at 50 or more, so a catch-up took five to
seven minutes; the stream task could not be drained meanwhile and the node dropped it (a disconnect at 286 to 397 s,
94 to 234 MB behind), and a reconnect left a gap that receipts filled. `main`'s binary with no log did the same on
that link (94 % of its blocks from receipts), so it is the link and not the writer. The log is not part of `ok()`,
and these four runs show the writer unaffected: 0 dropped, 0 failed. Their latency figures are not used above.

## 7. Reproduce

```bash
cargo run --release -p risex-audit -- log pack --config config/mainnet.toml --dir recordings/replay-26946853/blocks --from 26946853 --to 26947852 --log log9 --level 9
cargo run --release -p risex-audit -- log stat --log log9
cargo run --release -p risex-audit -- shadow --snapshot recordings/replay-26946853/start.snap --log log9 --from 26946853 --to 26947852 --out-snapshot b.snap --out shadow.out
```

```bash
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --snapshot a.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --snapshot-every 600 --log log --out-snapshot c.snap --out c.out
cargo run --release -p risex-audit -- log stat --log log
cargo run --release -p risex-audit -- shadow --snapshot a.snap --log log --from <first> --to <last> --out-snapshot proof.snap --out proof.out
cargo run --release -p risex-audit -- diff-snapshots proof.snap c.snap --out proof.diff
```
