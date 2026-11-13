# The event log and its live writer

Plan 15 (`docs/superpowers/plans/2026-11-13-risex-indexer-15-event-log.md`), step 1 of
`docs/superpowers/specs/2026-11-13-history-design.md`. RISE mainnet, chain id 4153, contracts v0.1.30.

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

## 3. The replay is not slower, and the live path on mainnet

**Replay.** `risex-audit shadow --dir` over the same 1,000 blocks, `main` (`d084fcd`, built from a clean export into
its own target directory) against the branch, interleaved, 15 runs each, medians of `apply_micros_total` with
their minimum and maximum, in microseconds. The code measured is the final code (`adda29d`); the laptop's load
average was 4.7 to 5.0.

| Set | `main` | Branch |
|---|---|---|
| A, `main` first in each pair | 109,005 (100,357 to 119,055) | 105,880 (101,105 to 114,297) |
| B, branch first in each pair | 109,360 (102,966 to 115,762) | 107,764 (100,599 to 113,541) |

The branch's median is below `main`'s in both sets, by 2.9 % and 1.5 %.

This is the second time it was measured, and the first did not look like this. Two sets taken an hour earlier on
the same code, with the load average at 7 to 9, gave branch medians **above** `main`'s: 96,458 against 95,483
(+1.0 %) and 96,278 against 95,391 (+0.9 %); a permutation test over the 30 runs of each gives p = 0.095. That
repeated, so it was run down before anything else:

- The same measurement with a byte-identical copy of `main`'s binary in place of the branch: +0.16 % and +0.12 %.
- The branch at its first commit (`TxLogs` grown by two fields, nothing else): 97,840 against 99,127 (-1.3 %) and
  96,507 against 97,001 (-0.5 %).
- The branch's head with `main`'s `shadow.rs`: 96,554 against 97,096 (-0.6 %) and 97,999 against 97,018 (+1.0 %).
- 60 pairs, alternating which goes first, on the head, at a load average that had risen to 10: medians 109,860
  against 110,058, means of the fastest 80 % 104,710 against 105,069.

No cause was found and none is claimed: the reducer's code is the same in both binaries, the difference
reproduced in two sets and did not in four others, and run-to-run the replay moves by 5 % to 9 % between its
minimum and maximum. `/usr/bin/sample` cannot show a 1 % difference in a function that did not change. What the
measurements do say is that a difference of 1 % to 3 % in either direction between two sets taken an hour apart is
what this laptop produces, and that the final code is not slower by more than that.

**Mainnet.** `risex-audit bootstrap` at block 26,979,916 (1,075 s, 30,822 requests; 25,114 users, 54 markets, 54
books), then `risex-indexer run --snapshot-every 600 --log <dir>` from it, at commit `adda29d`, stopped with
SIGTERM 20 minutes after the `caught up` line (16:29:52 to 16:49:52 UTC on 2026-11-13). Two more runs were made
the same afternoon, each from the end snapshot of the one before and with a log of its own, and a fourth with
`main`'s binary and no log, as a control.

**The link was not the link of the earlier runs.** Before the first run, three 30 MB downloads from a neutral host
gave 0.7, 1.1 and 28.7 MB/s; later ones 0.5 to 5 MB/s, nearly always under 4. The earlier runs of this series had
20 to 37 MB/s, and the stream needs about 1.1 MB/s. What it did to the run, and to the control:

| | Run 1 | Run 2 | Run 3 | Control (`main`, no log) |
|---|---|---|---|---|
| Blocks applied | 2,914 | 2,962 | 1,542 | 853 |
| Catch-up | 1,715 blocks in 402 s | 1,757 in 292 s | 341 in 322 s | 16 in 2 s |
| Sealed from shreds / from receipts | 139 / 2,775 | 68 / 2,894 | 79 / 1,463 | 50 / 803 |
| Of the blocks after catch-up, from receipts | 1,060 of 1,199 (88 %) | 1,137 of 1,205 | 1,122 of 1,201 | 787 of 837 (94 %) |
| Shred stream disconnects | 3 | 4 | 4 | 1 |
| Transactions from shreds | 51,296 | 16,923 | 17,640 | 12,258 |
| Reducer errors; pending errors | 0; 0 | 0; 0 | 0; 0 | 0; 0 |
| Pending equal to sealed at the end | yes | yes | yes | yes |
| Rollbacks; undecodable; unconfirmed grids | 0; 0; 0 | 0; 0; 0 | 0; 0; 0 | 0; 0; 0 |
| Exit code | **1** | **1** | **1** | not recorded; `ok()` is false |

**None of the three runs with the log exited 0, and the control would not have either.** `RunReport::ok` asks that
at least half of the blocks after catch-up be sealed from shreds. The public RPC answered at about 4 blocks a
second where it had answered at 50 or more, so each catch-up took five to seven minutes, the stream task could not
be drained meanwhile, and the node dropped it (a disconnect at 286 to 397 s, 94 to 234 MB behind); a reconnect
then left a gap which receipts filled. The log is not part of `ok()` and every one of these runs had `log.dropped
0` and `log.failed false`; the criterion that the run exit 0 was not met on this link and is not claimed.

Microseconds, p50 / p90 / p99 / p99.9 / max, histogram upper bounds, shreds after catch-up. "Last run" is section 4
of `2026-11-build-and-profile.md` (373,374 shreds timed, 311 transactions a second, nothing else on the laptop
that was recorded); run 1 timed 50,845 shreds and 1,138,935 pending transactions; the control timed 11,939 shreds.

| Stage | Last run | Run 1 (log) | Control (`main`, same link) |
|---|---|---|---|
| `shred_queue` | 17 / 51 / 175 / 767 / 6,904 | 27 / 71 / 287 / 1,023 / 4,776 | 31 / 79 / 287 / 831 / 1,046 |
| `shred_queue_first` | 27 / 59 / 175 / 652 / 652 | 39 / 79 / 319 / 562 / 562 | 43 / 79 / 482 / 482 / 482 |
| `shred_parse` | 5 / 19 / 71 / 239 / 2,452 | 7 / 19 / 95 / 287 / 3,598 | 11 / 27 / 127 / 287 / 776 |
| `shred_handover` | 9 / 29 / 119 / 703 / 6,890 | 17 / 51 / 223 / 895 / 4,744 | 17 / 51 / 207 / 831 / 1,006 |
| `shred_to_applied` | 21 / 71 / 239 / 831 / 12,634 | 35 / 87 / 351 / 1,151 / 4,789 | 39 / 103 / 383 / 831 / 1,063 |
| `on_tx` | 0 / 6 / 25 / 87 / 1,894 | 0 / 1 / 12 / 39 / 1,825 | 0 / 4 / 35 / 95 / 1,313 |
| `on_seal` | 207 / 639 / 1,535 / 2,559 / 4,380 | 287 / 703 / 1,279 / 2,815 / 7,999 | 383 / 703 / 1,151 / 4,502 / 4,502 |
| `snapshot_copy` | 2,303 / 3,413 / 3,413 / 3,413 / 3,413 | 2,559 / 7,873 / 7,873 / 7,873 / 7,873 (4) | 4,256 (1) |
| `tail_shred_late` | 589,823 / 917,503 / 1,235,276 / 1,235,276 / 1,235,276 | 393,215 / 1,048,575 / 1,106,673 / 1,106,673 / 1,106,673 | 458,751 / 1,179,647 / 1,835,007 / 2,084,729 / 2,084,729 |

Runs 2 and 3, `shred_to_applied`: 23 / 79 / 319 / 1,663 / 2,443 and 35 / 103 / 351 / 1,023 / 1,803.

**What one run can show.** Against the last run, every stream stage and `shred_to_applied` are higher in run 1
(the median 35 µs against 21, p99 351 against 239). The control, `main`'s binary with no log, run the same
afternoon on the same link, is as high or higher (39 and 383), and so are runs 2 and 3. So the difference from the
last run is the machine and the hour, not the log: stages the writer cannot touch (`shred_queue`, `shred_parse`)
moved by the same amount. `on_seal`, the one stage that now includes the push of the block to the writer's queue,
is lower in run 1 than in the control at the median and at p99 (287 and 1,279 against 383 and 1,151: higher at
p99 by none, lower at the median by 96 µs); it is not shown to differ. These runs cannot show a few microseconds:
each stage's figure is a bucket bound, the samples are a seventh of the last run's, and the machine's state
differs between any two of them by more than that.

## 4. The log is complete, its size, and the replay proof

`risex-audit log stat` over run 1's log, taken before the restarts of section 5: coverage `[26979917, 26982830]`,
one range, no gap, 2,914 blocks (2 sealed segments and an open one of 914), 871,125 stored transactions and
3,073,029 stored logs, `written` 2,914 in the run's report, `dropped` 0, `skipped_known` 0, `gaps` 0, `failed`
false. Reading and verifying all of it took 504 ms.

`risex-audit shadow --snapshot <start snapshot> --log <dir> --from 26979917 --to 26982830` ended in the run's end
snapshot: `diff-snapshots` over block 26,982,830 compared 13,875 balances, 93,676 positions, 25,117 accounts, 54
markets, books and oracle entries, 406 fee tiers and 2,266 gap entries, and **0 differ** (432,078 µs in the
reducer, 0 errors). The same for runs 2 and 3, each against its own log and its own start and end snapshot: 2,962
blocks, 645,000 transactions, 0 differ; and 1,542 blocks, 264,086 transactions, 0 differ. Every block of those
logs was sealed from receipts or from shreds; the log holds the sealed block either way.

**Size at this activity.** The seven sealed segments of the three logs (level 9, 1,000 blocks each) are 26,994,
23,439, 20,464, 19,401, 19,457, 18,489 and 15,537 KB: 15.5 to 27.0 KB a block, mean 20.5 KB, which is **1.34 to
2.33 GB a day, 1.78 on average** at one block a second. Run 1 stored 299 transactions and 1,055 logs a block
(section 1's recording: 189 and 765). The open segment is not compressed: 167 to 170 KB a block, at most 170 MB.

## 5. Restarts, and what is not covered

After run 1, with its log (same `--log`), each for two minutes (`--seconds 120`):

| Restart | From | Blocks re-applied | Written | `skipped_known` | `gaps` | `log stat` |
|---|---|---|---|---|---|---|
| 1 | run 1's end snapshot (26,982,830) | 1,091 (26,982,831 to 26,983,921) | 1,091 | 0 | 0 | one range, 26,979,917 to 26,983,921, no gap |
| 2 | run 1's **start** snapshot (26,979,916) | 1,093 (26,979,917 to 26,981,009) | 0 | 1,093 | 0 | the same range, no gap, 4,005 blocks |

Both exited 1 (they were stopped before catching up on this link) with 0 reducer errors and pending equal to
sealed. The second run re-applied blocks the log held and wrote none of them: no duplicate, and no gap, since the
log's end did not move. The first continued the log exactly where it stood. `skipped_known` equals the blocks
re-applied, 1,093 of 1,093.

Not covered:

- **A real disk stall on mainnet.** A stalled sink is proven by test only: 100 pushes return within 50 ms with a
  queue of 2 (`a_full_queue_drops_without_blocking`), a run over 20 blocks with a writer held shut applies them all
  and ends with pending equal to sealed (`a_stalled_log_does_not_delay_the_loop`), and a disk failing under the
  writer stops the writer and not the loop (`a_failed_disk_stops_the_writer_and_not_the_caller`). At the end of a
  run, `finish` waits for the writer to drain: a disk that never answers would hold the process's exit.
- **Backfill and gap filling.** A gap is counted and warned about; nothing fills it yet (plan 17).
- **Reading while writing from another process.** `Reader` reads the open segment up to its last whole record and
  does not repair it; it was tested against files at rest only.
- A run on a good link: all three runs and the control were on the link of section 3, and none exited 0.

## 6. Reproduce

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
