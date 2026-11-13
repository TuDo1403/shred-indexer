# Event Log and Live Writer Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep every sealed block's tracked logs in an append-only, compressed, immutable log on disk, written by the live indexer without slowing it, and prove that a replay from that log gives the state the live indexer had.

**Architecture:** A new crate, `risex-log`, owns the format: an open segment the writer appends block records to and syncs, sealed into a compressed immutable segment every 1,000 blocks. The live indexer hands each sealed block, as a shared pointer, to a writer thread through a bounded queue and never waits for it; a full queue or a failed disk leaves a gap in the log, not a pause in the indexer. `risex-audit` gains commands to pack recorded blocks into a log, report a log's coverage and size, and replay from a log. This is step 1 of `docs/superpowers/specs/2026-11-13-history-design.md`; the state engine, backfill, indexes and API are later plans.

**Tech Stack:** Rust 1.96 (edition 2024), `zstd` (new dependency), `alloy` primitives, `std::thread`, tokio `mpsc`.

**Spec:** `docs/superpowers/specs/2026-11-13-history-design.md` (sections 5, 6.1, 7, 8). It extends `2026-11-10-risex-indexer-design.md`.

## Global Constraints

- The live path is not slower. Before and after, on the same machine with nothing else running: 15 interleaved replays of `recordings/replay-26946853` (the branch's median `apply_micros_total` not above `main`'s), and a 20-minute mainnet run with the log on, every latency stage beside the last run's (`docs/audit/2026-11-build-and-profile.md` section 4). A slowdown that repeats in a second measurement stops the plan until its cause is found (profile with `/usr/bin/sample`) and removed.
- The indexer never waits for the log: no disk call, no compression and no blocking send on the follow loop's thread.
- Only sealed blocks are written. Nothing of the pending state.
- A segment, once sealed, is never modified. A sealed segment is written to a temporary name, synced, and renamed into place.
- The log stores logs as the chain gave them: no decoding in `risex-log`.
- One new dependency: `zstd`. No other.
- `cargo test --workspace` passes (count on `main` before this plan, plus the new tests); `cargo clippy --workspace --all-targets -- -D warnings` is clean.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## Review Focus

1. A crash in the middle of an append: the last record of the open segment is torn. On the next start every whole record before it is kept, the torn one is cut off, and the block it belonged to is written again when the indexer re-applies it.
2. A restart from a snapshot older than the log's end: the indexer re-applies blocks the log already holds. They must not be written twice, and the log must not get a false gap.
3. A full queue or a writer that has stopped (disk full, I/O error): the follow loop goes on at full speed, the dropped blocks are counted and named in one warning per gap, and the segment after the gap starts at the first block written again.
4. A sealed segment whose bytes were damaged: reading it is an error that names the segment; it is never returned as shorter or empty data.
5. A transaction that has logs but none of a tracked contract, and a block with no stored transaction at all: the first is not stored, the second is stored as a block with zero transactions, so that coverage has no hole and the block's hash and timestamp are kept.

---

### Task 1: Sealed blocks carry the sender and the chain's log index

**Files:**
- Modify: `crates/risex-source/src/lib.rs` (`TxLogs`), `crates/risex-source/src/rpc.rs` (`txs_from_receipts`), `crates/risex-source/src/record.rs`, `crates/risex-order/src/orderer.rs` (`tx_logs`, `Ordered::Seal`), every constructor of `TxLogs` (`bin/risex-audit/src/{verify.rs,collect.rs}`, the test helpers in `crates/risex-order/tests/common/mod.rs`, `bin/risex-indexer/tests/`), every consumer of `Ordered::Seal`
- Test: `crates/risex-source/tests/rpc_source.rs`, `crates/risex-order/tests/seals.rs`

**Interfaces:**
- `TxLogs` gains `pub from: Address` (the transaction's sender; `Address::ZERO` when the source does not carry it) and `pub first_log_index: u32` (the chain's `logIndex` of the transaction's first log; 0 when it has none or the source does not carry it). The chain log index of `logs[i]` is `first_log_index + i`: a receipt's logs are consecutive.
- From receipts both are exact (`from`, `logs[0].logIndex`). From shreds `from` is `transaction.from` or zero, and `first_log_index` is 0: pending is never stored.
- `Ordered::Seal { block: Arc<Block>, from_shreds: bool }`: the orderer wraps the sealed block once, so a consumer can share it without copying its logs.
- The orderer compares shreds with a sealed block by hash and logs only (`log_bearing`, `ids`); the new fields must not enter that comparison.

- [ ] **Step 1: Write the failing tests:**

```rust
// rpc_source.rs: a receipts fixture with two transactions, the second with logs at logIndex 3 and 4.
#[test] fn receipts_give_the_sender_and_the_first_log_index()   // (from == receipt.from, first_log_index == 3)
#[test] fn a_receipt_whose_logs_are_not_consecutive_is_malformed() // logIndex 3 then 5 -> SourceError::Malformed

// seals.rs
#[test] fn a_block_seals_from_shreds_though_shreds_carry_no_log_index() // sealed first_log_index 7, shred 0: Seal { from_shreds: true }
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-source -p risex-order` — Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(source): a sealed transaction carries its sender and first log index"`

---

### Task 2: The log format

**Files:**
- Create: `crates/risex-log/{Cargo.toml,src/lib.rs,src/record.rs,src/segment.rs,src/open.rs,src/reader.rs}`; add `risex-log` and `zstd` to the workspace dependencies
- Test: `crates/risex-log/tests/{record.rs,segment.rs,open.rs,reader.rs}`

**Interfaces:**

```rust
/// One block as the log holds it.
pub struct LoggedBlock { pub number: u64, pub hash: B256, pub timestamp: u64, pub txs: Vec<LoggedTx> }
/// A transaction with at least one log of a tracked contract.
pub struct LoggedTx { pub tx_index: u32, pub tx_hash: B256, pub from: Address, pub logs: Vec<LoggedLog> }
pub struct LoggedLog { pub log_index: u32, pub address: Address, pub topics: Vec<B256>, pub data: Bytes }

impl LoggedBlock {
    /// Keeps the logs whose address is in `tracked`, and the transactions that have one.
    pub fn from_block(block: &Block, tracked: &[Address]) -> Self;
    /// The reducer's input: transactions in order, each with its stored logs.
    pub fn to_block(&self) -> Block;
}

pub struct Meta { pub chain_id: u64, pub contracts: String, pub tracked: Vec<Address> }

pub fn encode(block: &LoggedBlock, tracked: &[Address], out: &mut Vec<u8>);
pub fn decode(bytes: &[u8], tracked: &[Address]) -> Result<LoggedBlock, LogError>;

/// The open segment: `<dir>/open.rxl`.
pub struct OpenSegment { /* file, meta, first, next */ }
impl OpenSegment {
    /// Opens or creates it. Whole records are kept; a torn or damaged tail is cut off.
    pub fn open(dir: &Path, meta: &Meta) -> Result<Self, LogError>;
    pub fn range(&self) -> Option<(u64, u64)>;
    /// Appends `block`, which must be `last + 1` (or anything when empty), and syncs the data to disk.
    pub fn append(&mut self, block: &LoggedBlock) -> Result<(), LogError>;
    /// Writes `<dir>/segments/<first>-<last>.rxl` from the records, compressed at `level`, and removes the open file.
    pub fn seal(self, level: i32) -> Result<PathBuf, LogError>;
}

pub struct Reader { /* dir, meta of each segment */ }
impl Reader {
    pub fn open(dir: &Path) -> Result<Self, LogError>;
    /// Inclusive ranges the log holds, merged where they touch, ascending. The open segment counts up to its last whole record.
    pub fn coverage(&self) -> Vec<(u64, u64)>;
    /// The blocks of `from..=to` in order. A block the log lacks is `LogError::Gap { block }`.
    pub fn blocks(&self, from: u64, to: u64) -> impl Iterator<Item = Result<LoggedBlock, LogError>>;
}

pub enum LogError { Io(..), Gap { block: u64 }, OutOfOrder { expected: u64, got: u64 }, Damaged { path: PathBuf, why: String }, Meta { path: PathBuf, why: String } }
```

Byte layout, little-endian, fixed here so that two builds agree:

- **Block record:** `number u64`, `hash [32]`, `timestamp u64`, `txs u32`; per transaction `tx_index u32`, `tx_hash [32]`, `from [20]`, `logs u16`; per log `log_index u32`, `address u8` (its index in the segment's tracked list), `topics u8`, each topic `[32]`, `data_len u32`, data.
- **Open segment:** a header (`"RXLO"`, `format u16 = 1`, `chain_id u64`, `contracts` as `u8` length and bytes, `tracked` as `u16` count and `[20]` each), then records, each `len u32`, `check [4]` (the first four bytes of `keccak256` of the record), the record.
- **Sealed segment:** `"RXLS"`, `format u16 = 1`, the same meta, `first u64`, `last u64`, `raw_len u64`, `body_len u64`, the body (the block records one after another, zstd-compressed as one frame), then `keccak256` of everything before it, `[32]`.
- A log's contract is stored as its index in the tracked list, so a log of an address outside the list cannot be encoded: `from_block` has already dropped it.

- [ ] **Step 1: Write the failing tests:**

```rust
// record.rs
#[test] fn a_block_survives_encode_and_decode()                  // two txs, logs with 0 to 4 topics, empty and 300-byte data
#[test] fn from_block_keeps_only_tracked_logs_and_their_transactions() // Review Focus 5, first half
#[test] fn a_block_with_no_tracked_log_is_a_block_with_no_transactions() // Review Focus 5, second half; round-trips
#[test] fn to_block_gives_the_reducers_input()                   // tx_index, hash, from, first_log_index = first stored log's index
#[test] fn a_record_cut_short_is_damaged_not_a_shorter_block()

// open.rs
#[test] fn appended_blocks_are_read_back_after_reopen()
#[test] fn a_torn_tail_is_cut_off_and_the_rest_kept()            // Review Focus 1: truncate the file inside the last record
#[test] fn a_flipped_byte_in_the_last_record_cuts_it_off()
#[test] fn a_block_out_of_order_is_refused()                     // append 5 then 7 -> OutOfOrder
#[test] fn an_open_segment_of_another_chain_or_list_is_refused() // LogError::Meta

// segment.rs
#[test] fn a_sealed_segment_reads_back_the_same_blocks()
#[test] fn a_flipped_byte_in_a_sealed_segment_is_an_error_naming_it() // Review Focus 4
#[test] fn sealing_leaves_no_open_file_and_no_temporary_file()

// reader.rs
#[test] fn coverage_merges_touching_segments_and_the_open_one()  // 0-999, 1000-1999, open 2000-2004 -> [(0, 2004)]
#[test] fn a_missing_range_is_a_gap()                            // 0-999 and 2000-2999: blocks(0, 2999) errs Gap { block: 1000 }
#[test] fn blocks_span_segments_in_order()
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-log` — Expected: does not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(log): append-only segments of sealed blocks"`

---

### Task 3: The writer thread and the live indexer

**Files:**
- Create: `crates/risex-log/src/writer.rs`
- Modify: `bin/risex-indexer/src/run.rs` (`RunOptions`, `RunReport`, the seal branch of `run`), `bin/risex-indexer/src/main.rs` (`--log <dir>`, `--log-segment-blocks`, `--log-queue`), `bin/risex-indexer/Cargo.toml`
- Test: `crates/risex-log/tests/writer.rs`, `bin/risex-indexer/tests/run.rs`

**Interfaces:**

```rust
pub struct WriterConfig { pub dir: PathBuf, pub meta: Meta, pub segment_blocks: u64 /* 1_000 */, pub queue: usize /* 600 */, pub level: i32 }

/// The loop's end of the writer. Cloning is not needed: one loop, one handle.
pub struct LogHandle { /* tokio::sync::mpsc::Sender<Arc<Block>>, counters */ }
impl LogHandle {
    /// Never blocks. `false` when the block was not taken: the queue is full or the writer has stopped.
    pub fn push(&self, block: Arc<Block>) -> bool;
    pub fn stats(&self) -> LogStats;
    /// Ends the queue and waits for the writer to drain and sync what it holds.
    pub fn finish(self) -> LogStats;
}
#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct LogStats { pub written: u64, pub dropped: u64, pub skipped_known: u64, pub segments_sealed: u64, pub gaps: u64, pub failed: bool }

/// Starts the writer on its own OS thread (not a runtime worker: it syncs to disk).
pub fn spawn(config: WriterConfig) -> Result<LogHandle, LogError>;
```

Writer rules:

- A block whose number the log already covers is skipped and counted in `skipped_known` (Review Focus 2).
- A block that does not continue the open segment (`last + 1`) seals the open segment short, starts a new one at that block, and counts a gap.
- After `segment_blocks` blocks the open segment is sealed and a new one started.
- On an I/O error the writer logs it once at `error!`, sets `failed`, and stops taking blocks; every later `push` returns `false`. The indexer goes on.
- `push` returning `false` increments `dropped`. The loop logs one `warn!` when a run of drops begins (`first` block) and one when the next block is taken again (`blocks` dropped).
- `run`: when `options.log` is set, the seal branch calls `push(Arc::clone(block))` after the sealed state has applied the block and before anything else of that branch; at the end of the run it calls `finish` after the last block is pushed and before the final snapshot is written. `RunReport` gains `pub log: Option<LogStats>`. A run whose log dropped blocks or failed still exits as it would have: the log is not part of `ok()`.

- [ ] **Step 1: Write the failing tests:**

```rust
// writer.rs
#[test] fn pushed_blocks_are_in_the_log_after_finish()            // 2,500 blocks, segment_blocks 1,000: two sealed, open 2000-2499
#[test] fn blocks_the_log_already_holds_are_skipped()             // Review Focus 2: push 0..10, finish; spawn again, push 5..15: coverage (0, 14), skipped_known 5, gaps 0
#[test] fn a_jump_starts_a_new_segment_and_counts_a_gap()         // push 0..5 then 9..12: segments 0-4 and open 9-11, gaps 1
#[test] fn a_full_queue_drops_without_blocking()                  // Review Focus 3: queue 2, a sink that blocks; 100 pushes return within 50 ms, dropped > 0
#[test] fn a_failed_disk_stops_the_writer_and_not_the_caller()    // the directory removed under it: failed == true, later pushes false, no panic

// run.rs
#[tokio::test] async fn a_run_with_a_log_writes_every_sealed_block() // 5 scripted blocks: report.log.written == 5, Reader::coverage == [(start, start + 4)]
#[tokio::test] async fn a_run_restarted_from_its_snapshot_leaves_no_gap_and_no_duplicate() // run 5 blocks, run again from the first run's start snapshot over 8 blocks: coverage one range, skipped_known 5
#[tokio::test] async fn a_stalled_log_does_not_delay_the_loop()      // a writer whose sink blocks: the run still applies every block and ends with states_equal; log.dropped > 0
```

  The blocking sink is injected for tests through a `#[doc(hidden)] pub fn spawn_with(config, sink: impl FnMut(&LoggedBlock) -> Result<(), LogError> + Send + 'static)` that `spawn` calls with the real one.

- [ ] **Step 2: Run them.** Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(indexer): write sealed blocks to the event log off the loop"`

---

### Task 4: Pack, inspect and replay from a log; choose the compression level

**Files:**
- Create: `bin/risex-audit/src/log.rs`; modify `bin/risex-audit/src/{lib.rs,main.rs,shadow.rs}`, `bin/risex-audit/Cargo.toml`
- Create: `docs/audit/2026-11-event-log.md` (sections 1 and 2)
- Test: `bin/risex-audit/tests/log.rs`

**Interfaces:**
- `risex-audit log pack --config <toml> --dir <recorded blocks> --from <a> --to <b> --log <dir> [--level <n>] [--segment-blocks <n>]`: reads recorded blocks and writes them through `OpenSegment`, sealing as the writer does.
- `risex-audit log stat --log <dir>`: prints as JSON the coverage, the gaps between the first and last block, the number of segments, bytes on disk, bytes per block, and stored transactions and logs.
- `risex-audit shadow` takes `--log <dir>` in place of `--dir`: the same replay, with blocks from `Reader::blocks(..).map(to_block)`.

- [ ] **Step 1: Write the failing test:** pack the repository's recorded fixture blocks into a log, replay with `shadow --log` and with `shadow --dir` from the same snapshot, and assert the two end snapshots are equal with `diff_states`; `log stat` reports one range and zero gaps.
- [ ] **Step 2: Run it.** Expected: does not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Measure** on `recordings/replay-26946853/blocks` (1,000 blocks) and write sections 1 and 2 of the document:
  - For zstd levels 1, 3, 9, 15 and 19: bytes per block of the sealed segment, the time to seal it, and the time to read and decode all 1,000 blocks. Beside them, the bytes per block of the raw records, and of the transaction hashes alone (they do not compress).
  - **The level kept as the default:** the highest of those whose seal of 1,000 blocks takes under 2 seconds on one core. Sealing happens once per 1,000 blocks on the writer thread, so that is under 0.2 % of one core.
  - `shadow --log` against `shadow --dir` over the same 1,000 blocks: wall time of each, ten runs, and `apply_micros_total` (which must be the same work). The end states equal (`diff-snapshots`: 0 different).
- [ ] **Step 5: Commit.** `feat(audit): pack, inspect and replay from an event log` and `docs(audit): size and read speed of the event log`.

---

### Task 5: Proof on mainnet

**Files:**
- Modify: `docs/audit/2026-11-event-log.md` (sections 3 to 5), `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (sections 3 and 10: the decision is reversed, with a pointer to the history design)

- [ ] **Step 1: The replay is not slower.** Fifteen interleaved replays (`shadow --dir`) of `main`'s binary and the branch's: both medians, minimum and maximum. `TxLogs` grew by two fields; if the branch's median is above `main`'s and a second set confirms it, find why before going on.
- [ ] **Step 2: A mainnet run with the log on.** A fresh `risex-audit bootstrap`, then `risex-indexer run --snapshot-every 600 --log <dir>` for 20 minutes after `caught up`, SIGTERM. Keep the start snapshot. Expected: exit 0, 0 reducer errors, `states_equal` true, `log.dropped` 0, `log.failed` false.
- [ ] **Step 3: The log is complete.** `risex-audit log stat`: one range from the first applied block to the last, no gap. Bytes per block and per day at this run's activity.
- [ ] **Step 4: A replay from the log is the live state.** `risex-audit shadow --snapshot <start snapshot> --log <dir>` over the run's whole range, then `risex-audit diff-snapshots` against the run's end snapshot. Expected: 0 different.
- [ ] **Step 5: A restart.** Start the run again from its end snapshot with the same `--log`, for 2 minutes, stop it; then once more from the *start* snapshot for 2 minutes. Expected each time: one range in `log stat`, no gap, and `skipped_known` equal to the blocks re-applied.
- [ ] **Step 6: Write sections 3 to 5:** the latency table beside the last run's with the activity of each (and that one run cannot show a few microseconds); the log's completeness, size and the replay proof; the restart; what is not covered (a real disk stall on mainnet: proven by test only; backfill; reading while writing from another process).
- [ ] **Step 7: Commit.** `docs(audit): the event log on mainnet`

## Not in this plan

- History snapshots, `state_at`, start-up from the log (plan 16).
- Backfill and gap filling (plan 17), indexes (plan 18), the API (plan 19).
- A reader in another process that follows the open segment while it is written.
- Recompressing or moving old segments.
