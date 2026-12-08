# The index store

Plan 18 (`docs/superpowers/plans/2026-11-14-risex-indexer-18-index-store.md` at `81f3780c`), step 4 of
`docs/superpowers/specs/2026-11-13-history-design.md` at `81f3780c`. RISE mainnet, chain id 4153, contracts v0.1.30.

All figures are from one laptop (Apple M4 Max, 14 cores, macOS 27.2) with other applications running. The data is the
event log of plan 17 as a work copy (`data/index-work`: the 69 sealed segments linked, anchors and snapshots copied): 68,369
blocks, 26,996,811 to 27,065,179, 10,077,043 stored transactions, 46,761,412 logs.

## 1. The engine

Throwaway code in the scratchpad (not committed) generated the entries of `acct`, `txh` and `kind` once into a flat file
(a first cut of "which accounts does a log name", from the field names of the ABI), then loaded the same entries into
RocksDB 0.24 (`librocksdb-sys` 0.17.3, RocksDB 10.4.2; zstd; prefix bloom on `acct`, `txh`, `kind`) and redb 4.6.0, in
batches of 1,000 blocks as a builder would write them.

**The entries.** 13,930,115 `acct` entries (204 a block), 10,077,043 `txh`, 897,067 `kind` (13 a block).
31,173,556 of the 46,761,412 logs have a topic0 of the RISEx ABI; 14,302,747 of those name an account (45.9 %), and
4,710,157 of them (a third) name an address that no `AccountRegistered` in this log resolves (the log holds 36 of them: the registry's
events are from before block 26,996,811). The 15,587,856 logs whose topic0 is not a RISEx event are, by their number, Stork's
`ValueUpdate` (not checked in this step; Task 5 counts by topic).

**Does RocksDB build here with nothing installed?** Yes, with one environment variable. `librocksdb-sys` runs `bindgen`,
which loads `libclang.dylib`; the machine has it in the Command Line Tools and not on the loader path, so every build of the crate
needs `DYLD_FALLBACK_LIBRARY_PATH=/Library/Developer/CommandLineTools/usr/lib` (an environment variable, nothing installed). Without it the
build script aborts with `Library not loaded: @rpath/libclang.dylib`. Clean build: 57.0 s wall (402 s of CPU) against 6.6 s for redb.

**Load and size,** same entries, same machine, after compaction (RocksDB `compact_range`; redb `compact()`):

| | RocksDB | redb |
|---|---|---|
| Load, blocks per second | 3,278 (20.9 s), then 5.6 s of compaction | 996 (68.6 s) and 367 (186.5 s) in two runs; no compaction while loading |
| `acct` | 43.5 MB, 636 B a block | 537 MB, 7,852 B a block |
| `txh` | 148.3 MB, 2,170 B a block | 322 MB, 4,709 B a block |
| `kind` | 5.6 MB, 81 B a block | 31.6 MB, 463 B a block |
| **Total** | **197.4 MB, 2,887 B a block** | **890.6 MB after compaction, 13,027 B a block** (2,281.7 MB before it, 33,373 B a block) |

RocksDB is 4.5 times smaller than redb after its compaction and 11.6 times smaller than redb as the loader left it. `txh` is the
largest table in both: its keys are random.

**Query time,** a fresh process on the compacted store (the files are in the operating system's cache: a purge
needs `sudo`), then the same queries again. Microseconds, p50 and p99. An account's newest 100 transactions: the 10 busiest
accounts, 100 drawn uniformly, 1,000 drawn by activity; a transaction hash that exists (1,000, found by its 8-byte prefix) and one
that does not (1,000).

| | RocksDB cold | RocksDB warm | redb cold | redb warm |
|---|---|---|---|---|
| account, 10 busiest | 174 / 662 | 17 / 28 | 11 / 46 | 5 / 8 |
| account, 100 uniform | 26 / 214 | 3 / 23 | 5 / 9 | 3 / 5 |
| account, 1,000 by activity | 15 / 193 | 15 / 19 | 4 / 9 | 5 / 9 |
| hash present | 112 / 168 | 2 / 3 | 5 / 9 | 3 / 4 |
| hash absent | 1 / 111 | 1 / 2 | 4 / 7 | 3 / 4 |

Opening the store: RocksDB 828 ms, redb 0 ms. redb is faster in every cell; every cell is under a millisecond. What an API answer costs
is reading the transactions from the log, and a sealed segment is one zstd frame of 1,000 blocks, 75 to 80 ms to decompress
(`2026-11-state-engine.md` section 2): the store's query time is under a thousandth of it.

**Two processes.** A writer adding a batch of 100 blocks every 700 ms (12 batches) and a second process polling every 50 ms:

| | Reader | Sees a new batch after |
|---|---|---|
| RocksDB | secondary instance (`open_cf_descriptors_as_secondary`, `try_catch_up_with_primary` each poll) | 6 to 47 ms, the first sighting 449 ms (open) |
| redb 4.6 | `Database::builder().set_concurrency_mode(SingleWriter)` in both processes, `open_read_only` in the reader | 3 to 52 ms, the first sighting 308 ms |

Both work; the lag is the poll interval. Two differences. redb needs 4.3 or later in both processes and its mode set to
`SingleWriter` (the default, exclusive, refuses a second process). And when the writer is killed with `kill -9`, a redb reader
cannot open the file at all (`DatabaseError::RepairAborted`: a reader cannot repair) until the builder has been started again and
repaired it; a RocksDB secondary opens the killed writer's directory and sees every batch that was written. The API would be down
for as long as the builder is.

**Decision: RocksDB**, by the plan's rule. (a) It builds here. (b) Its total size is 4.5 times smaller than redb's, not less than
1.5 times, so redb's faster queries do not decide. The costs, stated: a C++ dependency, 57 s more on a clean build, a build that
needs `DYLD_FALLBACK_LIBRARY_PATH` on this machine, and a first open of 0.8 s.

## 2. What was built

A new crate, `risex-index`: the tables of the plan in one RocksDB under `<log>/index/` (`acct`, `addr`, `txh`, `kind`,
`inex`, `pend`, `cov`), `Index::open` for the one writer and `Index::open_read_only` for any number of readers in
other processes (a RocksDB secondary instance; `refresh` follows the writer). `risex-indexer index --log DIR [--once]
[--idle S]` is the standing builder, `risex-audit index stat|account|tx|check` read and prove it, and `risex-history` has
`apply_block_reporting`, `apply_block` with the reducer's inexact reports kept, which the builder uses for `inex`.
Nothing in `crates/risex-state`, `bin/risex-indexer/src/follow.rs` or `run.rs` changed.

One change to the tables of the plan: the transaction-hash table is keyed by the hash's first 8 bytes **and the
position**, with an empty value, instead of a prefix with a value list. Two hashes that share a prefix are two keys; the size is the
same and a rebuilt segment writes the same keys. `inex` has the reason in its key for the same reason (a transaction
can make one position inexact twice).

## 3. Build and size

`risex-indexer index --once` on the work copy (68,369 blocks, 26,996,811 to 27,065,179, 69 sealed segments, release
build), three builds of 32, 30 and 30 s: **about 30 s, 2,280 blocks a second** (32,367 more blocks replayed for `inex` in 5.4 s of it), 1.56 GB at most
resident. Report of the build:

```
blocks 68,369   txs 10,077,043   logs 46,761,412   undecodable 0   unattributed 4,706,948
acct 9,283,767   txh 10,077,043   kind 897,067   (and 36 addr, 4,594,619 pend)
```

Size of the files after the builder's flush, not compacted by hand (RocksDB compacts in the background), per table
and per block, against the log's 920,633,401 bytes for the same blocks (13,465 bytes a block):

| Table | Entries | Bytes | Bytes a block |
|---|---|---|---|
| `acct` | 9,283,767 | 34,017,427 | 498 |
| `txh` | 10,077,043 | 156,051,875 | 2,282 |
| `kind` | 897,067 | 5,444,309 | 80 |
| `pend` | 4,594,619 | 15,645,379 | 229 |
| `addr`, `cov` | 36, 4 | 3,620 | 0 |
| **Total** | | **211,162,610** | **3,089** (23 % of the log) |

At this activity (147 transactions a block): **267 MB a day and 97 GB a year**, of which `txh` is 74 %: its keys are
random and do not compress. The 436,000 blocks of the v0.1.30 range would be about 1.35 GB. The older range
(19.3 million blocks) was not built; at the 2,384 bytes a block of section 9 it would be about 46 GB, an
extrapolation from one place in it.

## 4. The index equals a scan: 0 differences

`risex-audit index check` reads every block of the covered ranges again without the builder, decodes each log, names
its accounts with the final address table of the scan, and compares **every entry of every table** with the store:
`acct` (user, position and the number of logs), `addr`, `pend`, `txh` and `kind` (block and count). Then it samples the queries:
the whole list of 200 accounts (the 20 busiest and 180 at random) through `account_txs` in pages of 100,000, 2,000 transaction
hashes drawn from the log through `tx_candidates`, 100 random hashes that must not be found, and `blocks_with` for each of the
38 event kinds over the whole range. It took 24 s.

**0 differences**, on the first build, on the rebuild, and on the build made after the fixes of section 10. Entries compared: 9,283,767
`acct`, 36 `addr`, 4,594,619 `pend`, 10,077,043 `txh`, 897,067 `kind`.

**What is pending, and what it means here.** The log holds 36 `AccountRegistered` events: the registry's events are from before
block 26,996,811. 4,706,948 logs (10.1 % of all logs, 33 % of the 14.3 million that name an account) name an address with
no user id in the store, which is 4,594,619 pending `(address, transaction)` entries for 2,629 addresses. Almost all of that is
harmless: 4,588,794 of the entries (99.87 %) are transactions that the user already has in `acct`, because the same logs name
the user by id inside an order id. What a timeline lacks is the transactions that name the account **only** by address (deposits,
withdrawals, margin and leverage changes): 2,653 `(user, transaction)` pairs out of 9.29 million, plus 3,172 entries of 9 addresses
that no registry known to us holds. Measured against the registry inside the anchors (`27,032,810` and `27,052,810` both
know 2,620 of the 2,629 addresses): **seeding `addr` from an anchor would resolve it**, and it is the first thing to do before the API
serves timelines; it was not done here because the plan builds `addr` from events alone and the backfill, when it reaches the
registry's first block, resolves it by itself. Until then `index account --address A` for an unresolved address says `user: null`
and how many entries wait under it, and the timeline of a registered user lacks those 2,653 transactions.

## 5. Rebuild and kill

All with the binaries of commit `1a1a4fb`, before the fixes of section 10; the dump is a hash over every key and value of every
table in key order (`e1237984112ddd04`).

- **Delete the index and build again:** 30 s, the dump equals the first build's, table by table.
- **`kill -9` during the segment pass,** three times at random moments (8 s with 21 segments written, 13 s with 33, 11 s with 27):
  `index check` of the killed store, on the coverage it states (22,000, 34,000 and 28,000 blocks): **0 differences**; restart:
  the dump equals the first build's.
- **`kill -9` during the inexact pass,** at 27, 28 and 29 s (coverage of `acct` complete, of `inex` partial: 11,000 blocks of the first range;
  the first range and 4,000 of the second; the first and 8,000 of the second): `index check` 0 differences; restart: the dump equals again.

After the fixes the build made from nothing again gave the same dump (`e1237984112ddd04`).

## 6. While the log grows

A copy of the log directory (`data/index-live`: the segments linked, anchors and snapshots copied, the open segment), the standing
builder (`--idle 10`) started first, a second process (a throwaway watcher) opened read-only and calling `refresh` every
500 ms, and `risex-indexer run --snapshot runE-end.snap --history-every 600 --seconds 900` at commit `1a1a4fb`.

The indexer: **exit 0**, started at block 27,065,798 and ended at 27,071,156 (4,924 blocks of catch-up from receipts, the rest
from the live stream), 5,359 blocks written to the log, 5 segments sealed, `dropped` 0, `gaps` 0, 0 reducer errors, 0
undecodable, `states_equal` true, 9 history snapshots. The builder indexed each newly sealed segment and its `inex` range
1 to 7 s after the segment's file appeared (the clock of a file is a second; the interval is 10 s), 0.4 to 1.0 s of work each, and the
reader process saw each new coverage on its next refresh. The builder exited 0 on SIGTERM with its report (`blocks`
73,369, 976 s). Both were stopped. `index check` of the grown store: **0 differences** over 73,369 blocks (10,704,334 `acct`, 11,562,648
`txh`, 971,206 `kind`, 38 `addr`).

This run was made before the fixes of section 10, which are covered by unit tests and not by another 15-minute run.

## 7. Query times

From a separate reader process on the store of section 3 (`risex-index` read-only; the files are in the operating system's cache),
microseconds unless said otherwise. Cold is the first pass of a fresh process, warm the same queries again; p50 / p99.
Opening the store: 38 ms.

| Query | Cold | Warm |
|---|---|---|
| account's newest 100, 10 busiest | 36 / 95 | 22 / 38 |
| account's newest 100, 1,000 drawn uniformly | 5 / 24 | 5 / 22 |
| account's newest 100, 1,000 drawn by activity | 16 / 25 | 17 / 27 |
| the same and the 100 transactions read from the log (100 queries), ms | **53 / 130** | 53 / 119 |
| transaction hash present, candidates only (1,000) | 12 / 56 | 5 / 18 |
| the same and the full hash checked in the log (100), ms | **75 / 99** | 76 / 102 |
| transaction hash absent (1,000) | 2 / 13 | 2 / 20 |
| `blocks_with`, rarest kind, whole range (1,000) | 1.4 / 1.8 | 1.4 / 1.4 |

The store answers in microseconds; what an API answer costs is the segment it reads (about 75 ms to decompress one, as in
`2026-11-state-engine.md` section 2). Plan 19 should keep decompressed segments in a small cache.

## 8. Inexact marks

**None to count.** `inex` covers `27,032,811` to `27,052,809`, `27,052,811` to `27,065,178` and (in the live copy) `27,065,180` to
`27,070,179`, and holds 0 entries: the reducer reported no inexact position in 37,367 blocks of replay. That agrees
with every `inexact.jsonl` of the runs of plans 15 to 17 (all empty) and with the shadow replay of the 1,000 recorded blocks (`inexact: {}`). So
there was nothing to confirm against `risex-audit history state-at`. The mechanism is proven on a fixture only (the history and
index tests make the reducer report a resting-gap on known transactions and check position, user, market, reason, coverage at a stop, resume, and
that nothing is claimed outside a state range). Whether real data ever produces them, and in what mix, is not known from this data.

## 9. Old blocks

1,000 blocks at 9,000,000 fetched with `risex-indexer backfill --once` (48 s, 20.6 blocks a second; 96,160 transactions, 339,343 logs, 8.7 MB),
then indexed: 247,347 logs decode (72.9 %), 91,996 do not (27.1 %: `0xf7b18698…` 91,819 and `0x52a57fd6…` 177, exactly the numbers of plan 17
section 8). Of all logs, 139,964 (41.2 %) name an account, none of them names an account only by address; 46,519 name an address no registration in
the segment resolves (the same `OrderWithClientId` logs). `kind` finds the undecodable ones like any other: `index check` compared
`blocks_with` for all 11 kinds, the two unknown among them, **0 differences**; `acct` 91,829, `txh` 96,160, `kind` 6,697, `pend` 46,519 entries,
2,384 bytes a block against 8,671 for the log.

## 10. Two defects the proof found

Both are fixed and covered by a test that failed first (commit `6bc7942`).

- The builder never flushed. A planned call in its last step did not land, so a build left its tables in RocksDB's write-ahead log; the
  data was safe, a `stat` of a finished build undercounted its bytes, and a stop left work for the next open. `a_finished_build_leaves_every_table_in_files`.
- **A long-lived reader went stale after the writer flushed.** A secondary instance keeps what it replayed from the writer's log in memory,
  and a key written again (the coverage of a table is, every batch) hides the newer value in the flushed file until the reader opens again.
  The coverage a reader reported was older than the store's. `refresh` now opens the reader again when the set of the writer's table files has
  changed (about 40 ms; in three builder passes 33 of 80 refreshes did) and otherwise only reads the log.
  `a_new_builder_version_rebuilds_and_is_not_covered_meanwhile` caught it.
  The cost for plan 19 then: `refresh` takes `&mut self`, so the service must hold its reader behind a lock it can take briefly.
  The 40 ms is an open with no write-ahead log to replay. An open replays the log the writer keeps, and a builder pass kept all of it, because
  the coverage table never fills a write buffer: for a pass over `mainnet-r6` stopped after 20, 30 and 45 s (phase 3, round 11), an open took
  1.1 to 1.3 s and 570 MB to 1.3 GB for the 263 to 575 MB of log kept. The writer now caps its log at 64 MB (68 to 128 MB kept; an open of a
  store whose writer had stopped took 0.13 to 0.31 s and 292 to 675 MB, medians of three; the 33 reopens of a reader that followed three
  builder passes, the writer running, took 193 ms at the median and 678 ms at the longest; the cap bounds the log replayed, not the time; the
  pass is as fast), and `Index::reopened` lets the service open the new reader under the read lock requests share, and take the write lock for
  the swap and for the in-place catch-up only: no request waits for an open, except a retried one (`Source::retrying`), which runs a reopen or
  waits for the refresher's, and a request waits for a catch-up 2.0 ms at the median and 157 ms at the longest (47 catch-ups timed in three
  builder passes, the reader refreshing every 2 s). In three other passes with `/v1/status` polled every 50 ms the slowest request was 102,
  156 and 128 ms; in three more with the base binaries, which open the store under the write lock, 1,386 to 1,483 ms.

## 10b. What the whole-branch review added

A fresh reviewer read the branch (no Critical finding). Fixed, each with a test that failed first: a reader no longer trusts coverage written by another
builder version; `refresh` also reopens when the store was deleted and built again (`IDENTITY` changed); `inex` is dropped and rebuilt when an anchor arrives
inside what it covers (the live indexer registers its own snapshot as an anchor at every start); a failure of the inexact pass (an unreadable anchor) is a warning
and no longer stops the other tables. Not fixed, on purpose: `index check` does not look at `inex` (it would need a second replay, and `inex` has no
real data to check, section 8), and a change of the reducer, the ABI or `named` needs `BUILDER_VERSION` raised by hand (now said at the constant).

## 11. Not slower

`risex-audit shadow --snapshot recordings/replay-26946853/start.snap --dir .../blocks --from 26946853 --to 26947852`, the 1,000
blocks (238,778 transactions), `main` (`73d892e`, built from a clean export into its own target directory) against the branch, both
release builds, medians of `apply_micros_total` over 15 runs, microseconds, minimum to maximum. Load average 8 to 9 (other work on the
machine).

| Set | `main` | Branch | Branch over `main` |
|---|---|---|---|
| A, `main` first in each pair | 115,559 (102,667 to 132,615) | 116,379 (101,205 to 123,585) | +0.7 % |
| B, branch first in each pair | 117,416 (101,863 to 126,883) | 114,876 (100,892 to 139,901) | -2.2 % |

The signs differ and both are inside the spread of either set. `git diff main` over `crates/risex-state`, `bin/risex-indexer/src/follow.rs` and
`run.rs` is empty, so no live run was made: the live loop is the code of `main`. (The one shared routine that changed,
`apply_block`, now calls `apply_block_reporting`: the shadow replay above goes through it.)

## 12. Not covered

- The older range and the registry's first block: no segment of it was built, so the effect of resolving addresses oldest first on the
  real data is the 36 registrations and the anchor measurement of section 4 only.
- Inexact marks on real data (section 8).
- A kill of the builder inside a single `write` is RocksDB's atomic batch, not a thing the tests inject; the kills above fall between writes
  or inside the replay, and a store killed in the middle of a write was never seen half-written.
- The standing run of section 6 predates the two fixes; the readers' reopen after a flush has a unit test and, over `mainnet-r6`, a timing (section 10's 33 reopens) but no comparison of what they read.
- A purge of the operating system's file cache needs `sudo`: "cold" means a fresh process, not cold disk.
- The size of the index at 19 million blocks, and a bulk load from sorted files: projected, not run.
- `risex-indexer index` is glue (signals and a thread) and has no unit test of its own; sections 3 and 6 are its proof.

## 13. Reproduce

```bash
cargo build --release -p risex-indexer -p risex-audit          # RocksDB builds with no environment variable (.cargo/config.toml)
risex-indexer index --log DIR --once                             # or without --once, standing
risex-audit index stat --log DIR
risex-audit index check --log DIR --accounts 200 --hashes 2000 --misses 100   # exits 1 on any difference
risex-audit index account --log DIR --address 0x... --with-txs
risex-audit index tx --log DIR --hash 0x...
```
