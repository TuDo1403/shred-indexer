# risex-index: design

`risex-index` is a RocksDB store of lookups over the event log: an account's transactions, the candidate
positions of a transaction hash, the blocks that hold an event kind, and the positions the reducer could
not make exact. A builder fills it from the log's sealed segments. Everything in it is derived and can be
deleted and rebuilt (`src/lib.rs` header). It deliberately does not store events or transactions (a position
points into the log), does not index the open segment, does not write to segments, anchors or snapshots
(plan 18, Global Constraints), and does not answer for a block range outside a table's coverage where the
query takes a range. The system around it is described in
[`docs/architecture.md`](../../../docs/architecture.md), section 6.

## Boundaries

- **Depends on** (`Cargo.toml`): `rocksdb`; `rise-log` (`Reader`); `risex-abi` (`decode_raw`, `Event`);
  `rise-history` (`anchors_dir`, `Coverage`), `risex-dapp` (`history::History`, `apply_block_observed`); `risex-state` (`Inexact`, `Touched`, order id
  types); `risex-views` (`account_record`, `market_row`); `rise-store` (`read_compatible`, for an anchor's registry); `alloy` primitives, `serde`, `thiserror`, `tracing`.
- **Used by**: `bin/risex-indexer/src/main.rs` (the `index` subcommand runs `build::build` on a blocking
  task); `bin/risex-audit/src/index.rs` (`stat`, `account`, `tx`, `check`).
- **I/O and threads**: the crate starts no thread. One process writes through `Index::open`; any number of
  processes read through `Index::open_read_only`, a RocksDB secondary instance (`src/store.rs` header).
  `build_index` is a blocking loop on the caller's thread that sleeps between passes in steps of 100 ms.
  The store is in `<log>/index`; a reader keeps its bookkeeping in `<log>/index/secondary-<pid>-<n>`,
  removed when it is dropped.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | Exports, `BUILDER_VERSION`, `Pos`. |
| `src/keys.rs` | The key layout of each table and the functions that build and parse keys. |
| `src/names.rs` | `named`: which accounts an event names; `registers`: the event that gives an address its user id. |
| `src/store.rs` | `Index` (open, refresh, write, coverage, queries, drops, flush), `Batch`, `Table`, `IndexError`, `InexactMark`. |
| `src/build.rs` | `build`, `build_index`, `BuildReport`; the segment pass (`index_range`) and the inexact pass (`index_inexact`, `replay_inexact`). |

## Key types and functions

- `Pos { block: u32, tx: u16 }`: a transaction's position in the log.
- `Index::write(batch, covers)` writes the entries and merges the coverage in one atomic `WriteBatch`.
- `Index::coverage(table)` returns merged inclusive ranges, or nothing when another builder version wrote
  them.
- `Index::blocks_with(topic0, from, to, limit)` and `Index::inexact(user, from, to)` return
  `IndexError::NotCovered` naming the first block outside coverage unless `from..=to` lies inside one
  covered range.
- `Index::account_txs_in(user, from, to, cursor, newest_first, limit)` pages an account's transactions inside
  blocks `from..=to` and is `IndexError::NotCovered` unless the `acct` table covers the whole range; a cursor
  outside the range is clamped to its edge. `Index::tx_candidates_covered(hash)` returns the candidates with
  the `txh` table's covered ranges (`Candidates`), because a hash has no block to check: a miss proves
  absence only inside those ranges. A service uses these two.
- `Index::account_txs(user, cursor, newest_first, limit)` and `Index::tx_candidates(hash)` are the raw
  lookups the audit tools use: they return what the store holds and do not check coverage (the caller
  states `coverage` beside the answer, and compares the full hash in the log).
- `Index::user_of(address)`, `pending(address)`, `acct_count(user, pos)`: lookups the builder and the audit
  use.
- `Index::refresh(&mut self)`: a reader catches up with the writer.
- `Index::drop_stale()`, `drop_inex()`, `flush()`, `visit(name, f)`, `disk_bytes(name)`.
- `named(event, out)` and `registers(event)`.
- `build::build(log, once, idle, stop) -> BuildReport`.

## How it works

### Tables

One RocksDB with seven column families (`TABLES` in `src/store.rs`). Numbers in keys and values are
big-endian, so byte order is numeric order (`src/keys.rs`).

| Table | Key | Value |
|---|---|---|
| `acct` | user `u32`, block `u32`, tx `u16` (10 bytes) | `u8`: the account's logs in that transaction, capped at 255 |
| `addr` | address (20 bytes) | user `u32` |
| `txh` | first 8 bytes of the transaction hash, block `u32`, tx `u16` (14 bytes) | empty |
| `kind` | first 4 bytes of topic0, block `u32` (8 bytes) | `u16`: logs of that kind in the block |
| `inex` | user `u32`, block `u32`, tx `u16`, market `u16`, reason `u8` (13 bytes) | empty |
| `pend` | address (20 bytes), block `u32`, tx `u16` (26 bytes) | per log that names the address: `n u8`, then `n` users `u32` the same log named |
| `cov` | table id `u8` (`acct` 0, `txh` 1, `kind` 2, `inex` 3) | builder version `u32`, then pairs `from u64`, `to u64` |

The `inex` reason codes are 1 `TakerFlip`, 2 `IsolatedMakerCredit`, 3 `RestingGap` (`reason_code` in
`src/build.rs`). Every family is zstd-compressed. `acct`, `txh`, `kind`, `inex` and `pend` have a fixed
prefix extractor (4, 8, 4, 4 and 20 bytes) with a prefix bloom filter (`cf_options`, `descriptors`).

### The build loop

1. `drop_stale` removes the tables whose stored coverage carries another builder version.
1b. `seed_from_anchor`, at the start of every pass: when the newest anchor is not the one last read by this
   process, its registry (`State::accounts()`) is read into `addr` in one batch that also moves the entries
   pending under those addresses (`adopt`). An address the store already holds with another user id is
   `IndexError::RegistryConflict` naming both ids and where each came from; an anchor that cannot be read is a
   `warn!` and the addresses come from events only. `anchor_registry` and `newest_anchor` are public so that
   `risex-audit index check` expects the same table.
2. The sealed segments are listed (`Reader::sealed`). For each, the parts the `acct` coverage lacks are
   indexed by `index_range`, one atomic write per part.
3. `index_range` reads the blocks once. Each log is decoded with `decode_raw`; a log that does not decode is
   counted and appears under its topic in `kind` only. `named` lists the accounts; `registers` collects
   registrations.
4. Registrations are applied first: `addr` is written for an address the store does not know, and its pending
   entries move to `acct` in the same batch (`adopt`); an address known with another user id (an earlier
   event or an anchor) is `RegistryConflict`, never a silent choice.
5. For each transaction: one `txh` entry; one `acct` entry per named user with the count of its logs (a log
   that names one account twice counts once); for an address with no user id yet, a `pend` entry.
6. `Index::write` adds the coverage of `acct`, `txh` and `kind` for the range to the same batch.
7. `index_inexact` then replays, inside each state range and its sealed part, from
   `History::state_at(from - 1)` with `apply_block_observed`, writing `inex` marks, the stored changes of
   `history.rs` (`Recorder`, from the state's touched lists) and `inex` coverage in
   batches of 1,000 blocks (`INEX_BATCH`). The anchor's own block is excluded.
8. With `once`, or when `stop` is set, `finish` flushes the memtables and reports the blocks still
   uncovered. Otherwise the loop waits `idle` and lists again.

### Readers

A reader keeps what it replayed from the writer's write-ahead log in memory. `refresh` calls
`try_catch_up_with_primary` when the writer's set of `.sst` files and its `IDENTITY` file are unchanged, and
otherwise opens the secondary again (`Index::refresh` doc).

## Invariants

- The store answers for exactly what its coverage says after a kill at any moment: entries and coverage are
  one write (`Index::write`; `tests/build.rs`
  `a_failed_segment_leaves_the_rest_exactly_covered_and_a_rerun_completes`; audit section 5).
- A ranged query outside coverage is `NotCovered`, never a short answer (`Index::require`;
  `tests/store.rs` `a_query_outside_coverage_is_not_covered`).
- The finished store is the same whatever order segments are indexed in (`tests/build.rs`
  `newest_first_equals_oldest_first`).
- Overlapping segments index each block once: coverage is by block range (`tests/build.rs`
  `overlapping_segments_index_each_block_once`).
- A second run writes nothing (`tests/build.rs` `a_second_run_does_nothing`).
- The open segment is not indexed (`tests/build.rs` `the_open_segment_is_not_indexed`).
- Coverage written by another builder version is not trusted, by the builder or by a reader
  (`Index::coverage`; `tests/build.rs` `a_new_builder_version_rebuilds_and_is_not_covered_meanwhile`;
  `tests/store.rs` `a_reader_does_not_trust_coverage_written_by_another_builder_version`).
- `inex` is written only inside state ranges and its coverage stops at a stop (`tests/inexact.rs`
  `inex_is_written_only_inside_state_ranges`, `inex_coverage_stops_at_a_stop`).
- A finished build leaves every table in files (`tests/build.rs`
  `a_finished_build_leaves_every_table_in_files`).
- A block number above `u32`, a transaction index above `u16`, more than 65,535 logs of one kind in a block
  or more than 255 accounts in one log is `IndexError::Overflow`, not a truncated key (`src/build.rs`).
- Every ABI event is classified: `named` is an exhaustive `match` with no wildcard arm, so a new event does
  not compile until it is decided (`src/names.rs`).

## Decisions

- **RocksDB, not redb**, by the plan's rule: it builds on the machine and its tables were 4.5 times smaller
  after compaction; redb answered faster, and a redb reader could not open a file whose writer was killed
  ([`2026-11-index-store.md`](../../../docs/audit/2026-11-index-store.md) section 1). Costs stated there: a C++
  dependency, a longer clean build, a slower first open.
- **`txh` is keyed by hash prefix and position with an empty value**, not a prefix with a value list: two
  hashes that share a prefix are two keys, and a rebuilt segment writes the same keys (audit section 2;
  `src/keys.rs`). `inex` has the reason in its key for the same reason.
- **`acct` is one entry per account per transaction, `kind` one per block**: a timeline reads the
  transaction from the log anyway, and per-log entries for events in every block would outweigh the log
  (plan 18, "The tables").
- **Addresses without a user id wait in `pend`** and move when the registration is indexed. Not done:
  refusing to index a segment until all older ones are, which would make the index useless while a backfill
  runs newest first (plan 18, Task 3).
- **Sealed segments only**; the index trails the head by up to one segment (`src/build.rs` header;
  plan 18).
- **Contracts, tokens, fee recipients, signers and access-manager members are not named**: an address that
  can never resolve to a user id would sit among the pending entries for good (`src/names.rs` header).
- **A reader reopens when the writer's files changed or the store was rebuilt**, because a value in the
  reader's memory hides a newer flushed one (audit sections 10 and 10b).
- **A failure of the inexact pass is a warning** and does not stop the other tables; only an engine error
  ends the build (`build_index` comment; audit section 10b).
- **`inex` is dropped and rebuilt when an anchor arrives inside what it covers**, since the state engine
  then answers from an imported state there (`index_inexact` comment).
- **`BUILDER_VERSION` is raised by hand** with any change to the keys, to `named`, to the ABI or to the
  reducer (`src/lib.rs`; audit section 10b, "not fixed, on purpose").
- **A secondary keeps every file open** (`set_max_open_files(-1)`): it is told nothing when the writer's
  compaction removes one (`open_secondary` comment).
- The widths of the `txh` prefix (8 bytes) and the `kind` prefix (4 bytes) are stated in plan 18; why those
  widths is not recorded.

## Failure modes

| What happens | How it shows | What the caller does |
|---|---|---|
| A ranged query reaches outside coverage | `IndexError::NotCovered { table, block }` | Reports the range as not indexed; does not read it as empty. |
| Another builder version wrote the store | Coverage reads as empty; the builder drops and rebuilds | Readers get `NotCovered` until the build returns. |
| A segment cannot be read during a build | `IndexError::Log`; earlier writes and their coverage stand | Fix the log and run again; the build resumes at what coverage lacks. |
| The engine or the disk fails | `IndexError::Engine` or `Io` | The build ends; nothing half-written is covered. |
| A stored value does not parse | `IndexError::Corrupt(table)` | Delete the index and rebuild. |
| A number does not fit its key | `IndexError::Overflow(what)` | The build stops rather than truncate. |
| An anchor is unreadable, or history fails | A `warn!`; `acct`, `txh`, `kind` go on; `inex` is retried next pass; addresses come from events only until another anchor appears | Nothing for the other tables. |
| A registration disagrees with the index or an anchor | `IndexError::RegistryConflict { address, stored, found, origin }`; the build stops | Find which source is wrong; the registry never changes an id. |
| A reducer error inside the inexact replay | A `warn!`; `inex` covers up to the block before | `inexact` past it is `NotCovered`. |
| A long-lived reader does not call `refresh` | It answers from an older view | Call `refresh` before reading coverage. |

## Tests and proofs

- `tests/keys.rs`: key order and round trips.
- `tests/names.rs`: what one event of each shape names; only the registry event registers.
- `tests/store.rs`: coverage and `NotCovered`, merged ranges, paging with a cursor both ways, two hashes
  under one prefix, address resolution, a reader following the writer, another version, a rebuilt store.
- `tests/build.rs`: one entry per account per transaction, undecodable logs, order independence, overlap, a
  failed segment, a version change, idempotence, the open segment, the flush.
- `tests/anchor_addresses.rs`: an anchor resolves an address registered before the log, one that arrives later
  moves the pending entries, events and an anchor agree or are a named error, any order gives one store, no
  anchor means events only, a running builder sees a new anchor.
- `tests/coverage.rs`: the coverage-checked lookups `account_txs_in` and `tx_candidates_covered`.
- `tests/inexact.rs`: `inex` inside state ranges, at a stop, on resume, without an anchor, on a version
  change, when an anchor arrives, with an unreadable anchor.
- No benchmarks in this crate.
- [`docs/audit/2026-11-index-store.md`](../../../docs/audit/2026-11-index-store.md): `risex-audit index check`
  compares every entry of `acct`, `addr`, `pend`, `txh` and `kind` with a scan of the log, 0 differences
  (section 4); rebuild and `kill -9` (section 5); a growing log (section 6); sizes and query times
  (sections 3 and 7).
- Design: [plan 18](../../../docs/superpowers/plans/2026-11-14-risex-indexer-18-index-store.md).
- `tests/damaged.rs`: byte order of every key builder against the order of its parts; planted values that do not parse and keys of the wrong length are `IndexError::Corrupt`, never a panic. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

The crate has no `shortcut:` comment. From the code and the audit document:

- A timeline lacks transactions that name the account only by an address that neither a registration event
  in the log nor the newest anchor's registry resolves; those wait in `pend` (audit section 4, and the plan 37
  audit for what remains on mainnet data). A user id is given once and never reused
  (`AccountRegistry.getOrRegister`, contracts v0.1.30): the seeding relies on it, and a contracts version that
  changes it would make this wrong.
- Two registrations of one address with different user ids, from events or from an anchor, stop the build
  (`RegistryConflict`); before version 2 the first event stood silently.
- `account_txs` and `tx_candidates` stay raw (the audit tools and their tests rely on that); the checked
  forms are `account_txs_in` and `tx_candidates_covered`, and nothing stops a caller from using the raw ones.
- Two event kinds whose topic0 share their first 4 bytes share one `kind` entry and count (`index_range`).
- An `acct` count above 255 is stored as 255 (`index_range`).
- `index check` does not look at `inex`, and no real data produced an inexact mark, so the mechanism is
  proven on a fixture only (audit sections 8 and 10b).
- `refresh` takes `&mut self`, so a service must hold its reader behind a lock (audit section 10).
- A kill inside a single write relies on RocksDB's atomic batch and is not injected by a test; the readers'
  reopen after a flush has a unit test and no mainnet run (audit section 12).
- The older block range was not built; its size is a projection (audit sections 3 and 12).
- `index_range` and `named` exceed the function-length limit and carry an `expect` for it
  ([`2026-11-refactor.md`](../../../docs/audit/2026-11-refactor.md)).
