# The index store

Plan 18 (`docs/superpowers/plans/2026-11-14-risex-indexer-18-index-store.md`), step 4 of
`docs/superpowers/specs/2026-11-13-history-design.md`. RISE mainnet, chain id 4153, contracts v0.1.30.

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
