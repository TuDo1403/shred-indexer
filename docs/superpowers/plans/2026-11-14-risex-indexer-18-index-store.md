# Index Store Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Find things in the event log without scanning it: an account's transactions, a transaction by its hash, the blocks that hold an event kind, and the positions the reducer could not make exact.

**Architecture:** A new crate, `risex-index`, keeps derived tables in one embedded key-value store under `<log dir>/index/`. A standing builder, `risex-indexer index`, reads sealed segments and writes each segment's entries and its coverage in one atomic batch, so the store is always exact for the ranges it says it covers. Everything in it can be deleted and rebuilt from the log. Readers (the API of plan 19) open it read-only from another process. The engine, RocksDB or redb, is chosen by measurement in Task 1 and only the winner is built on. This is step 4 of `docs/superpowers/specs/2026-11-13-history-design.md`.

**Tech Stack:** Rust 1.96 (edition 2024), `risex-log`, `risex-abi`, `risex-history`; one new dependency, the engine Task 1 picks (`rocksdb` or `redb`).

**Spec:** `docs/superpowers/specs/2026-11-13-history-design.md` (sections 6.3, 8, 10). Built on plans 15 to 17 (`docs/audit/2026-11-event-log.md`, `2026-11-state-engine.md`, `2026-11-backfill.md`).

## Global Constraints

- The log is the truth. An index entry that disagrees with the log is a bug in the index; nothing in this plan writes to segments, anchors or snapshots.
- An index answers only for block ranges its coverage lists. Entries and coverage for a segment are written in one atomic batch; a kill at any moment leaves the store answering exactly for what its coverage says.
- The builder is a separate process. The follow loop and the reducer (`crates/risex-state`) are not changed. Proof that nothing got slower: 15 interleaved replays against `main` (median `apply_micros_total` not above beyond noise); if `git diff main` over `crates/risex-state`, `bin/risex-indexer/src/follow.rs` and `run.rs` is empty, no live run is needed, and say so.
- Install nothing (no `cargo install`, no brew, no `sudo`). If RocksDB does not build with what the machine has, that is a result: record why, and redb is the engine.
- No trait over two engines survives Task 1. The measurement code is throwaway; the crate is written against one engine.
- `cargo test --workspace` passes; `cargo clippy --workspace --all-targets -- -D warnings` is clean.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.
- Data: `/Users/tudo/repo/rise/risex-indexer/data/mainnet` (about 69,000 blocks, 26,996,811 to 27,065,797, one range, anchors at 27,032,810, 27,052,810 and 27,065,179). Work on a copy (`data/index-work`: links to the segments, the anchors and snapshots copied); do not write into `data/mainnet` and fetch nothing more from the chain except the small samples the tasks name.

## The tables

Numbers are big-endian so that byte order is numeric order. A **position** is `(block: u32, tx_index: u16)`; block numbers pass `u32` in 136 years and a block has held at most a few hundred transactions (the builder errors, it does not truncate, if a block has more than 65,535).

| Table | Key | Value | Why this shape |
|---|---|---|---|
| `acct` | `user: u32, block: u32, tx: u16` | `kinds: u8` count of the account's logs in that transaction | An account's timeline is one prefix scan. One entry per account per transaction, not per log: a timeline reads the transaction from the log anyway, and per-log entries would be several KB a block. |
| `addr` | `address: 20 bytes` | `user: u32` | Events name accounts by address, by user id, or inside an order id; the timeline is keyed by user id. |
| `txh` | first 8 bytes of the transaction hash | `block: u32, tx: u16` (a list, if two hashes share a prefix) | The log already stores the full hash. A lookup reads the candidate from the log and compares all 32 bytes. |
| `kind` | first 4 bytes of `topic0`, `block: u32` | `count: u16` of such logs in the block | "Where does this event occur" at block granularity. Per-log entries for events that occur in every block (oracle updates, orders) would outweigh the log. Unknown topics are indexed the same way, so old-version events are found too. |
| `inex` | `user: u32, block: u32, tx: u16, market: u16` | the reason, as the reducer names it | The inexact marks of design 6.2, deferred from plan 17. Written only for ranges that have state. |
| `cov` | table name | the block ranges it covers, and the builder version that wrote them | An index answers only inside these. |

Two departures from the design's wording, both mine: the kind index is per block, not per log position, and the account index is per transaction. Both keep a cursor that is a position in the log, which is what the API needs.

An event is listed under every account it names: an address field, a user id field, or the user inside an order id (`RestingOrderId`). The function that says which accounts an event names is one exhaustive `match` over `risex_abi::Event`'s variants with no wildcard arm, so a new event in the ABI does not compile until someone decides what it names.

## Review Focus

1. A transaction that names the same account in several logs gives one `acct` entry with the count; a transaction that names two accounts gives one entry under each. A log that does not decode (an old-version event) adds to `kind` under its topic and to nothing else, and is counted in the report.
2. An account first seen by address before the event that gives it a user id (or a segment indexed before the segment that registers it, since the backfill writes newest first): its entries are not lost. Whatever the order segments are indexed in, the finished index is the same as one built oldest first.
3. Two segments that overlap (plan 17): each block is indexed once; coverage is by block range, not by file.
4. A kill between two batches, and a kill inside one: on restart the builder indexes what coverage lacks and the final content equals an uninterrupted build's.
5. A builder version change: the table's old entries are not mixed with new ones. The table is dropped and rebuilt, and until its coverage returns, readers get "not covered", not stale answers.

---

### Task 1: Choose the engine by measurement

Throwaway code in the scratchpad or a `benches/` file that is deleted before the commit. Results go to `docs/audit/2026-11-index-store.md` section 1.

- [ ] **Step 1:** Generate the entries of the `acct`, `txh` and `kind` tables for all blocks of `data/index-work` once, into memory or a flat file (a first cut of the "which accounts does an event name" function is enough here; say what share of logs it could not attribute).
- [ ] **Step 2:** Load them into RocksDB (zstd compression, prefix bloom on `acct`) and into redb. Record for each: whether it builds here without installing anything, clean build time added, load time (blocks per second), size on disk per block and per table after compaction, and query time cold (fresh process) and warm, p50 and p99 over 1,000 queries each: an account's newest 100 transactions (accounts drawn by activity: the 10 busiest, 100 at random), a transaction hash that exists, one that does not.
- [ ] **Step 3: Two processes.** While a writer process keeps adding batches, a second process opens the store read-only and queries it: does it work, and how soon does it see a new batch (RocksDB secondary instance with catch-up; redb's file lock). The design runs the builder and the API as separate processes that share a directory; an engine that cannot do this would force them into one process. Record what each engine allows.
- [ ] **Step 4: Decide, by this rule.** RocksDB, unless (a) it does not build here, or (b) its total size is less than 1.5 times smaller than redb's and its query times are not better, and redb passes step 3. Write the table and the decision. If redb wins but cannot be read by a second process while written, say what that costs plan 19 (the builder would run inside the API process) before going on.
- [ ] **Step 5: Commit** the results document only (`docs(audit): the index store's engine, measured`).

### Task 2: The store and what an event names

**Files:**
- Create: `crates/risex-index/{Cargo.toml,src/lib.rs,src/keys.rs,src/names.rs,src/store.rs}`; add to the workspace
- Test: `crates/risex-index/tests/{keys.rs,names.rs,store.rs}`

**Interfaces:**

```rust
pub const BUILDER_VERSION: u32 = 1;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos { pub block: u32, pub tx: u16 }

// names.rs
pub enum Named { Address(Address), User(u32) }
/// Every account `event` names: address fields, user id fields, the user of an order id.
pub fn named(event: &risex_abi::Event) -> SmallList<Named>;     // any small inline list; no new dependency for it
/// `Some((address, user))` when the event is the one that gives an address its user id.
pub fn registers(event: &risex_abi::Event) -> Option<(Address, u32)>;

// store.rs
pub struct Index { /* the engine */ }
impl Index {
    pub fn open(dir: &Path) -> Result<Self, IndexError>;            // the builder's handle
    pub fn open_read_only(dir: &Path) -> Result<Self, IndexError>;  // any number of readers, other processes
    pub fn refresh(&self) -> Result<(), IndexError>;                // a reader catches up with the writer
    pub fn coverage(&self, table: Table) -> Result<Vec<(u64, u64)>, IndexError>;
    pub fn user_of(&self, address: Address) -> Result<Option<u32>, IndexError>;
    /// The account's transactions, newest first when `newest_first`, starting after `cursor`, at most `limit`.
    pub fn account_txs(&self, user: u32, cursor: Option<Pos>, newest_first: bool, limit: usize)
        -> Result<Vec<(Pos, u8)>, IndexError>;
    /// Candidates only: the caller compares the full hash in the log.
    pub fn tx_candidates(&self, hash: B256) -> Result<Vec<Pos>, IndexError>;
    pub fn blocks_with(&self, topic0: B256, from: u64, to: u64, limit: usize) -> Result<Vec<(u64, u16)>, IndexError>;
    pub fn inexact(&self, user: u32, from: u64, to: u64) -> Result<Vec<InexactMark>, IndexError>;
}
pub enum IndexError { NotCovered { table: Table, block: u64 }, /* engine, corrupt, version */ }
```

A query whose range is not wholly inside the table's coverage is `NotCovered` naming the first block outside it; it is never a short answer.

- [ ] **Step 1: Failing tests.** Key round trips and ordering (`acct_keys_sort_by_user_then_position`); `named` for one event of each shape (an address field; a user id field; an order id; an event with a maker's settlement; an oracle update names nobody); `registers` for the registry event; `a_query_outside_coverage_is_not_covered`; `account_txs_pages_with_a_cursor_both_ways` (three pages equal one big page); `two_hashes_with_one_prefix_are_both_candidates`.
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement. `named` and `registers` are exhaustive matches with no wildcard arm.
- [ ] **Step 4:** Tests pass. **Commit** (`feat(index): the index store, its keys, and the accounts an event names`).

### Task 3: The builder

**Files:**
- Create: `crates/risex-index/src/build.rs`, `bin/risex-indexer/src/index.rs`
- Modify: `bin/risex-indexer/src/main.rs` (subcommand), `bin/risex-audit/src/main.rs` and a new `bin/risex-audit/src/index.rs` (`index stat`, `index check`, `index account`, `index tx`)
- Test: `crates/risex-index/tests/build.rs`, `bin/risex-audit/tests/index.rs`

**Interfaces:**

```rust
#[derive(Default, Serialize)]
pub struct BuildReport { pub blocks: u64, pub txs: u64, pub logs: u64, pub undecodable: u64,
    pub unattributed: u64,          // logs that decode and name an address with no user id known yet (see below)
    pub acct: u64, pub txh: u64, pub kind: u64, pub seconds: u64, pub remaining_blocks: u64 }

/// Indexes every block the log holds in sealed segments and `cov` lacks, one batch per segment
/// (entries + coverage together). Tables whose stored builder version differs are dropped first.
pub fn build(log: &Path, once: bool, idle: Duration, stop: &AtomicBool) -> Result<BuildReport, IndexError>;
```

Addresses and user ids (Review Focus 2). An entry is keyed by user id, but a segment may name an address whose registration lies in an older segment not indexed yet. Such entries go under a pending table keyed by address (`pend: address, block, tx`); when `addr` gains that address, its pending entries move to `acct` in the same batch. `acct` coverage for a range is claimed only together with its entries, pending or not, and `account_txs` for a user reads `acct` only; the report's `unattributed` is what is still pending. When the log reaches back to the registry's first block, pending is empty. (My call: the alternative, refusing to index a segment until all older ones are, would make the index useless while a backfill runs newest first.) Before that, an account's timeline lacks transactions that named it only by an address not yet resolved, and `index stat` says how many are pending.

Sealed segments only: the open segment is not indexed, so the index trails the head by up to one segment (1,000 blocks). The API of plan 19 covers that tail by reading the open segment directly. (My call.)

Commands: `risex-indexer index --log <dir> [--once] [--idle 60]`; `risex-audit index stat --log <dir>` (coverage, entries and bytes per table, pending); `risex-audit index account --log <dir> (--address A | --user N) [--limit N]`; `risex-audit index tx --log <dir> --hash H`; `risex-audit index check --log <dir> [--accounts N] [--hashes N]` (Task 5's comparison against a scan).

- [ ] **Step 1: Failing tests,** on small hand-built logs: `one_entry_per_account_per_transaction` and `an_undecodable_log_counts_under_its_topic_only` (Review Focus 1); `newest_first_equals_oldest_first` (index segments in both orders, dump both stores, equal; includes an address used before its registration) (Review Focus 2); `overlapping_segments_index_each_block_once` (Review Focus 3); `a_kill_between_batches_resumes_to_the_same_content` and `a_failed_batch_leaves_coverage_unchanged` (a write error injected mid-batch) (Review Focus 4); `a_new_builder_version_rebuilds_and_is_not_covered_meanwhile` (Review Focus 5); `a_second_run_does_nothing`; `the_open_segment_is_not_indexed`.
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests pass, workspace tests and clippy clean. **Commit** (`feat(index): build the account, transaction-hash and event-kind indexes from the log`).

### Task 4: Inexact marks

**Files:**
- Modify: `crates/risex-history/src/{apply.rs,engine.rs}`, `crates/risex-index/src/build.rs`, `bin/risex-indexer/src/index.rs`
- Test: `crates/risex-history/tests/`, `crates/risex-index/tests/build.rs`

`apply_block` takes the reducer's inexact reports off the state and drops them. Add a form that returns them, each with its transaction index, and leave `apply_block` as it is (it calls the new one and discards). The builder, for ranges that `History::state_ranges` lists, replays from the range's anchor (or the nearest history snapshot at or before the first block it lacks) and writes `inex`; its coverage is its own. It makes no chain call: it replays only inside ranges that a checked run already covered.

- [ ] **Step 1: Failing tests:** `apply_block_reports_inexact_with_its_transaction` (a fixture transaction that produces one); `apply_block_is_unchanged` (same state, same errors as before for the plan 16 fixture); `inex_is_written_only_inside_state_ranges`; `inex_coverage_stops_at_a_stop`; `inex_resumes_from_a_snapshot` (second run replays only past what it covered).
- [ ] **Step 2:** Run them; they fail.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests pass, workspace tests and clippy clean. **Commit** (`feat(index): the positions the reducer could not make exact`).

### Task 5: Mainnet data

All on `data/index-work`. Results to `docs/audit/2026-11-index-store.md`.

- [ ] **Step 1: Build.** `risex-indexer index --once`: blocks per second, the report, size per table and per block (`index stat`), against the log's own size for the same blocks. Project a day and a year at this activity.
- [ ] **Step 2: The index equals a scan.** `risex-audit index check`: for 200 accounts (the 20 busiest and 180 at random) the full list of `account_txs` equals a scan of every block of the log, decoding and applying `named` and the final address table; for 2,000 transaction hashes drawn from the log, `index tx` finds the right position, and for 100 random hashes it finds nothing; for every topic, the sum of `kind` counts equals the scan's count; the totals of entries equal the scan's totals. **0 differences** is the proof. Report pending entries (expected: more than zero, since this log does not reach the registry's first block) and say plainly what that means for a timeline here.
- [ ] **Step 3: Rebuild and kill.** Delete the index, build again: the dump equals the first build's. Build a third time, `kill -9` at a random moment, restart: the dump equals again.
- [ ] **Step 4: While the log grows.** Run the standing builder (no `--once`) while a live indexer writes the same log for 15 minutes (a copy of the directory that the indexer may write; start it from the newest snapshot): each newly sealed segment is indexed within the idle interval, the indexer's run exits 0, and a reader process opened read-only sees the new coverage after `refresh`.
- [ ] **Step 5: Query times,** from a separate reader process, cold and warm, p50 and p99 over 1,000 each: an account's newest 100 transactions (busiest accounts and random ones), the same plus reading those transactions from the log (the cost a user of the API sees), a transaction by hash including the full-hash check, and `blocks_with` for a rare event over the whole range.
- [ ] **Step 6: Inexact marks.** Count by reason and by market over the state ranges; pick 5 and confirm each against `risex-audit history state-at` at that transaction (the position is one the reducer reports as inexact there).
- [ ] **Step 7: Old blocks.** Fetch 1,000 blocks at 9,000,000 with `risex-indexer backfill --once` into a scratch log (42 s in plan 17) and index them: what share of logs is attributed to an account, which topics are unknown, and that `kind` finds them.
- [ ] **Step 8: Not slower.** The 15 interleaved replays against `main`; state whether the live-path files differ.
- [ ] **Step 9:** Write the results document (engine; build and size; equals a scan; rebuild and kill; while the log grows; query times; inexact marks; old blocks; not slower; not covered; reproduce). Update the design's section 6.3 where the tables differ from its wording, and section 12. **Commit.**

## Not in this plan

- The HTTP API (plan 19), and reading the open segment's tail for the newest blocks.
- Attributing a taker's fill to its makers at the moment of the take (design 6.3: a derived table that needs the reducer).
- Any analysis table (liquidation timing, suspicion rules).
- Bulk loading the older range from sorted files, and the index's size at 19 million blocks: measured here per block, projected, not run.
- Decoding old-version events with older ABIs.
