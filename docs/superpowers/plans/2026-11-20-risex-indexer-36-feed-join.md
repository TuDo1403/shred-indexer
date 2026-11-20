# The Consumer Feed, Second Slice: Joining Late Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A consumer can start at any time, and recover after being lapped, without restarting the indexer, and without adding work per transaction or per commit on the pending thread.

**Architecture:** The sealed side writes a full set (every market row and every active account's record, from its own sealed state at block B, in the ring's frame format) to a file beside the ring every few blocks. The ring's header grows a circular index of recent block starts, written by the pending thread once per block. A reader joins by loading the newest full set, applying it to a fresh `Shard`, and following the ring from the first indexed block above B.

**Tech Stack:** Rust 1.96; `crates/risex-feed`, `crates/risex-monitor`, `bin/risex-indexer`, `bin/risex-watch`; no new dependency.

**Spec:** `docs/superpowers/specs/2026-11-18-consumer-feed-design.md`, section 12 (this slice), with sections 3 to 5 and 11.

## Global Constraints

- Nothing new per transaction or per commit on the pending thread. Per block: at most three relaxed word stores and one `Release` store into the mapped header, no allocation. `alloc-count` equal to `origin/main` on every existing case; `feed_write` gains the per-block stores and must stay inside its gate.
- Without `--feed` the service is unchanged (status line, report, exit codes). With `--feed` and no reader joining, a reader that starts with the indexer gets exactly the frames it gets today.
- A join never guesses. Every way it cannot be exact (the full set is of another run; the indexed position is already overwritten; no index entry above B yet; the file is damaged) waits for the next file or entry, or returns an error; none applies a partial state.
- The ring format version goes from 1 to 2 (the header grows). A version 1 reader gets `Unsupported` on a version 2 ring; a version 1 ring of the same size is retired and replaced by `Writer::create` as today. The frame format does not change; its golden bytes stay as they are.
- The full-set file has its own magic, version, the ring's run id, the block B, the frame count, the frames, and a checksum over all of it. It is written to a temporary name, synced, renamed, and the directory synced. A reader verifies the checksum and the run id before using it.
- Each behaviour starts with a failing test. No existing test is changed, weakened or removed, except: construction sites of `RunOptions` / `MonitorOptions` that gain a field, and `crates/risex-feed/tests/ring.rs` where it reads the version 1 header layout (state each change).
- Source lines are a ratchet: every commit that raises `scripts/check-loc.sh` carries `Lines-Added: <n> <reason>`. Expect about +800.
- Commits: Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines, new commits only, no history rewriting, never `.serena/`. No push, merge or pull request without the owner. Install nothing; Docker may be used locally. `data/mainnet` is never written.
- Out of scope, decided: a join over the network (the relay, later); a full set from the pending state; `Event` and `Level` frames; the live latency comparison (needs a quiet host).

## Review Focus

1. The cut. The index entry for a block must be stored before the first frame of that block's transactions is written, and only when the pending thread starts a block with a higher number than the last entry. Seal, time-moved and rollback frames carry older `At`s and come after newer blocks' frames: they must not create entries. Test with the real monitor at a seal while pending is ahead, and at a rollback.
2. The doubt at join. A reader that joins while the pending state is suspect must start suspect. The doubt is recorded in each index entry; test a join between a `Suspect` and its `Settled`.
3. A reader reading an index entry while the writer overwrites it (the index is circular): the entry is read with the same copy-then-recheck rule as frames (a sequence word per entry, or the entry's block read before and after), and a torn entry is never used.
4. The full set and the ring from different runs: the indexer restarted between the file and the ring. The run id check refuses it.
5. A joined reader against one that followed from the start: equal, except on accounts whose sealed record at B differs from what the pending side last published for them. The test computes that set directly and asserts the differences are exactly those, then reports them by cause.
6. Watcher state after a join: `feed-watch`'s below-zero set and lag must not report every account already below zero as a new crossing, and the join commit must not count as lag.

---

### Task 0: Baseline

- [ ] `alloc-count`, the test name list, `scripts/check-loc.sh` from `origin/main`.
- [ ] Measure on the replay fixture's state, release build: `State::clone`, `Publisher::new(1).start` over the clone into encoded frames, and the encoded size. These set the default interval; record them in the ledger.

### Task 1: The block index in the ring header

**Files:** Modify `crates/risex-feed/src/ring.rs`, `crates/risex-feed/DESIGN.md`. Tests: `crates/risex-feed/tests/ring.rs` (new tests; the header-layout helper updated for version 2), `crates/risex-feed/tests/ring_model.rs` (a new model for the index).

Header version 2: words 0 to 3 as today, `written` on its own line as today, then `INDEX_ENTRIES = 1024` entries of four words each: `seq` (odd while being written), `block`, `position`, `doubt` (the open `Suspect`'s `At` packed as `block << 32 | tx`, or `u64::MAX` for none; `tx` fits in 32 bits). `HEADER_WORDS` grows accordingly; `create` sizes the file from it.

```rust
impl Writer {
    /// Records that the pending state starts applying `block` here. Ignored unless `block` is above the last one recorded.
    pub fn block_starts(&mut self, block: u64, doubt: Option<At>);
}
pub struct Entry { pub block: u64, pub position: u64, pub doubt: Option<At> }
impl Reader {
    /// The first recorded entry whose block is above `after`, if the index still holds one.
    pub fn entry_after(&self, after: u64) -> Result<Option<Entry>, ReadError>;
    /// A reader positioned at `entry.position`; `TooLate` if that position is already overwritten.
    pub fn at(path: &Path, entry: &Entry) -> Result<Self, ReadError>;
}
```

- [ ] Tests first: entries recorded and found; a block not above the last is ignored; the index wraps (1,025 blocks) and the oldest entry is gone; `entry_after` with no higher entry is `None`; a reader `at` an entry reads exactly the frames pushed after it; an entry whose position is overwritten gives `TooLate`; a version 1 file gives `Unsupported`; a version 1 file of the same path and size is replaced by `create`.
- [ ] Model (`stateright`): a writer updating an entry (seq odd, fields, seq even) against a reader reading it: the reader never returns a torn entry. The variant without the second seq read must find a counterexample.
- [ ] Commit `feat(feed): an index of block starts in the ring's header` with `Lines-Added`.

### Task 2: The monitor records block starts

**Files:** Modify `crates/risex-monitor/src/{monitor.rs,monitor/feed.rs}`, `crates/risex-gate/src/lib.rs` (the `feed_write` case records a block start per block, as the monitor does). Tests: `crates/risex-monitor/tests/feed.rs` (new tests).

- [ ] Where the pending thread starts a new block (`Monitor::before_tx`, where it already flushes on a block change), and only when the block is above the last recorded, call `block_starts(block, trust.suspect())` before any frame of that block is written. Seal, time-moved, settled and rollback paths record nothing.
- [ ] Tests first (Review Focus 1 and 2): over the replay fixture with the real `Monitor`, pending ahead of a seal and a rollback injected, every index entry's position is the position of a frame boundary, every frame after it is either of its block or later, or a seal, time or rollback frame; an entry recorded during a doubt carries it.
- [ ] `alloc-count` equal on the old cases; `feed_write` reported.
- [ ] Commit `feat(monitor): the feed's index of block starts`.

### Task 3: The full-set file

**Files:** Create `crates/risex-feed/src/full.rs`; modify `bin/risex-indexer/src/{sealed.rs,sealed/snapshots.rs,options.rs,main.rs}` (`--feed-full-every <blocks>`, default from Task 0, about 10, `requires = "feed"`), the `RunOptions` construction sites. Tests: `crates/risex-feed/tests/full.rs`, `bin/risex-indexer/tests/feed_full.rs`.

```rust
pub struct FullSet { pub run: u64, pub block: u64, pub frames: Vec<Frame> }
/// Writes every market row and active account's record of `state`, as of `block`, for the ring `run`.
pub fn write_full(path: &Path, run: u64, block: u64, state: &State) -> io::Result<u64 /* bytes */>;
pub fn read_full(path: &Path) -> Result<FullSet, ReadError>;
pub fn full_path(ring: &Path) -> PathBuf;   // "<ring>.full"
```

- [ ] `write_full` runs `Publisher::new(1).start` over `state` and encodes each update; the file layout is in Global Constraints. `read_full` checks magic, version and checksum before decoding any frame.
- [ ] Tests first: round trip; a flipped byte anywhere is refused; a truncated file is refused; a file of another run is returned with its run id (the caller refuses it).
- [ ] The sealed side: a counter of sealed blocks like `since_snapshot`; every `feed_full_every` blocks and not condemned, clone the state on the sealed task and write on a blocking thread through the same `spawn_write` pattern, one at a time (skip when the previous is unfinished, count skips). Counters on `Status`: `feed_full_written_total`, `feed_full_skipped_total`, `feed_full_failures_total`, `feed_full_block`; the metric-name test and `scripts/check-metrics.sh` updated.
- [ ] Test: a run with `--feed` over the fixture leaves a full set whose block is the last multiple seen, whose records equal `Publisher::start` over the sealed state at that block; a condemned run writes no new file.
- [ ] Commit `feat(indexer): the sealed side writes the feed's full set` with `Lines-Added`.

### Task 4: Joining

**Files:** Modify `crates/risex-feed/src/mirror.rs`. Tests: `crates/risex-feed/tests/join.rs`, `crates/risex-monitor/tests/feed.rs` (new tests).

```rust
pub enum Opened { FromStart, Joined { block: u64, missed_commits: Option<u64> } }
impl Mirror {
    /// From the ring's first frame if it is still there, else by joining.
    pub fn open(path: &Path, wake: bool) -> Result<Self, ReadError>;         // behaviour extended, signature kept
    /// Joins from the newest full set of the ring's run; waits up to `patience` for a usable file and entry.
    pub fn join(path: &Path, wake: bool, patience: Duration) -> Result<Self, ReadError>;
    pub const fn opened(&self) -> &Opened;
}
```

- [ ] Join: read the full set; refuse another run; `entry_after(B)`; if none or `TooLate`, wait and retry with a newer file until `patience`; apply the full set to a fresh `Shard`, then the entry's doubt as `Suspect`, then one `Commit` whose changes are discarded (as the monitor does at start); then a reader `at` the entry.
- [ ] `Mirror::step` on `Lapped` returns the error as today; rejoining is the caller's choice (the watcher does it, Task 5).
- [ ] Tests first (Review Focus 4 and 5): with the real `Monitor` and the sealed side's full set over the fixture and the mainnet range if present: a reader joined at many points (after every 50 blocks) and stepped to the end equals a reader that followed from the start, after every later block, except on the accounts whose sealed record at B differs from the pending side's last published record, which the test computes and lists with the cause; a join during a doubt starts suspect; a full set of another run is refused; a join whose entry was overwritten waits for the next file.
- [ ] Commit `feat(feed): a reader joins late from the full set and the block index`.

### Task 5: The watcher joins and rejoins

**Files:** Modify `bin/risex-watch/src/{main.rs,watch.rs}`. Tests: `bin/risex-watch/tests/watch.rs` (new tests).

- [ ] `feed-watch` opens with `Mirror::open` (joins when late) and, on `Lapped`, rejoins and writes one line `{"rejoined":{"block","missed_commits"}}`, unless `--no-rejoin` is given (then it exits 1 as today). After a join the below-zero set is seeded from the joined state without lines, and the join's commit is not a lag sample (Review Focus 6).
- [ ] Process test: start `feed-watch` after the opening set has been overwritten; it joins and its later verdict lines equal those of a watcher that started with the ring. A watcher slowed until lapped rejoins and goes on.
- [ ] Commit `feat(watch): join late and rejoin after a lap`.

### Task 6: Packaging and documents

**Files:** `deploy/compose.yaml` (the watch service's comment and restart policy; no state volume needed, the full set lives beside the ring on the feed volume), `docs/operations.md` (the feed section: joining, the new flag, counters, what "waits" means), `crates/risex-feed/DESIGN.md`, `bin/risex-watch/DESIGN.md`, `bin/risex-indexer/DESIGN.md`, `docs/architecture.md`, the spec's section 12 (mark what is built).

- [ ] Correct the earlier statement that a lapped or late reader needs an indexer restart.
- [ ] State the condition under which joining cannot succeed: the sealed side trailing the pending side by more than the ring holds (it may trail by up to the sealed queue of 1,024 blocks), and what the operator sees (the reader keeps waiting; `feed_full_block` far behind).
- [ ] `docker build`, `docker compose config`.
- [ ] Commit `docs: joining the feed late`.

### Task 7: Proof and write-up

**Files:** Create `docs/audit/2026-11-feed-join.md`.

- [ ] fmt, clippy with `-D warnings`, `cargo nextest run --workspace` (under 3 minutes), doc tests, doc build with warnings as errors, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-file-length.sh`, `scripts/check-metrics.sh`, the commit check.
- [ ] `alloc-count` through `scripts/check-gate.sh`; `risex-audit shadow` against `origin/main`: 0 different fields.
- [ ] Mainnet range (a copy), 27,052,810 to 27,065,178 with rollbacks: joins at regular points equal the from-start reader except the listed accounts; report how many, by cause, and how long each stays different.
- [ ] Join time measured: reading and applying the full set, then catching up to the head, at the default flush.
- [ ] Write-up: what joining guarantees and what it does not; the differences found and why; the cost on each side; what is not shown (live latency; a join on the live chain unless a snapshot copy near the tip is available).
- [ ] Fresh-context whole-branch review with the Review Focus list, then its fixes.
- [ ] Commit `docs(audit): joining the feed late, what it guarantees and what it costs`.

## Expected gain

A consumer can be started, restarted or recover from a lap at any time, within about one full-set interval (about 10 s) plus tens of milliseconds, without touching the indexer. The pending thread pays three word stores per block.
