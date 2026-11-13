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
