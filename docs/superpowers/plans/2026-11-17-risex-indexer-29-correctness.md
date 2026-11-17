# Correctness Fixes (Convergence Phase 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Close the defects the 2026-11-17 reviews found: places where the indexer can report an untrusted state as trusted, lose a recorded stop, or stop producing verdicts with no sign.

**Architecture:** Eleven small, independent fixes, each proven by a test that fails first. None changes the reducer's arithmetic or the monitor's verdict arithmetic. Each adds a check or a report where there was a silent path; the lines added are stated per commit with the `Lines-Added:` trailer of plan 28.

**Tech Stack:** Rust 1.96; `risex-views`, `risex-store`, `risex-history`, `risex-log`, `risex-source`, `risex-abi`, `bin/risex-indexer`; no new dependency.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` §9 (the defects), §3 (the rules), §4 (the invariant register).

## Global Constraints

- **None of these was reproduced.** Each task begins by writing the test that shows the defect. If the test cannot be made to fail because the defect is not real, the task ends there: record what you tried and why it does not occur, and change no code.
- One commit per fix, with `Lines-Added: <n> <reason>`. No refactoring rides along (rule 1).
- After the last task: the monitor's equality (the fixture after every transaction; mainnet 27,052,810 to 27,065,178 with 247 rollbacks at 1, 2 and 4 shards) is 0 differences, and plan 28's gate passes with no `Perf-Accepted` trailer except where a task says one is expected.
- Run after plan 27 and plan 28 are merged (`git fetch origin && git merge origin/main` first); several tasks touch `pending.rs`, `sealed.rs`, `monitor.rs` and `stream.rs`.
- `data/mainnet` is never written; `/Users/tudo/repo/rise/risex-contracts` is read only (read `v0.1.30` with `git show` or `git archive`, never check it out). `crates/risex-source/src/shred/stream.rs` and `wire.rs`: additions only.
- Serena for code, `rtk` for shell. Commits unsigned, Conventional Commits, first line at most 100 characters, no AI or Claude attribution; never `.serena/` files; no push, no merge. `typos` runs in CI: no hyphenated coinages. Install nothing. Usage: pause at 90 % of the 5-hour or weekly window.

## Review Focus

1. A shard rebuilt while the state is suspect, then a rollback that settles it: the rebuilt shard must end trusted, exactly as a shard that was never behind.
2. A run with `--on-error continue` that never has a cause: it writes snapshots exactly as today.
3. A legitimate first start (no previous block hash known) and a start from a snapshot: the parent check has something to compare with, or says plainly that the first block is unchecked.
4. A shard thread that panics while its queue is also full: reported as dead, not retried as full.
5. Two processes on one data directory where the first died without releasing: an operating-system lock is released by death; no stale lock file can block a restart.

---

### Task 1: A rebuilt shard is told the doubt

**Files:** `crates/risex-views/src/publish.rs` (`republish`), `bin/risex-indexer/src/monitor.rs` (`recover`, `stopped`); test `bin/risex-indexer/tests/monitor_shards.rs`

**Interfaces:** `Publisher::republish(&mut self, state: &State, shard: usize, suspect: Option<At>, emit: Emit<'_>)`: emits `Update::Suspect(at)` after the records and before the `Commit` when `suspect` is `Some`. `Monitor::stopped` and `Monitor::recover` pass `self.suspect`; a shard that was behind when `stopped` ran is told at its rebuild.

- [ ] **Step 1: Failing test** `a_shard_rebuilt_during_a_doubt_still_reports_it`: two shards on threads, `shard_hold` held; a transaction noted with `errors = true` (a suspect period begins) and enough flushes to overflow shard 0's queue; release; drive `flush` until `shard_resets >= 1`; then the consumer's last message from shard 0 has `suspect == Some(at)`. Second test: the same, then `rolled_back`: both shards end with `suspect == None` and units equal to a fresh monitor's (Review Focus 1). Run: the first fails with `suspect: None`.
- [ ] **Step 2:** Implement. **Step 3:** `cargo nextest run -p risex-indexer -p risex-views`. Commit `fix(monitor): a shard rebuilt during a doubt is told the state is suspect`.

### Task 2: An untrusted state is not saved, and not called settled

**Files:** `bin/risex-indexer/src/sealed.rs`, `run.rs`, `pending.rs`; tests `bin/risex-indexer/tests/run.rs`, `monitor_split.rs`

**Interfaces:** `sealed::Progress` gains `condemned: Option<(u64, u32)>`, set at the first cause when the run goes on (`OnError::Continue`); `cleared` stops advancing from that block. `SealedSide` writes no periodic, history or final snapshot once condemned and logs one `warn!` saying so. The pending side, on seeing `condemned`, tells the monitor `stopped(at)` once (suspect, never settled).

This reverses a ruling of `docs/audit/2026-11-hot-loop-split.md` §8 ("with `--on-error continue`, a block with causes still advances `cleared`"). Say so in the commit body and add a dated line to that document.

- [ ] **Step 1: Failing tests:** with `OnError::Continue` and a block that has a reducer error on the sealed side: no snapshot file exists at the end and `snapshots_written == 0` after the cause (today one is written); the monitor's consumer receives a suspect at the cause and no later settled. With `OnError::Continue` and no cause: snapshots as before (Review Focus 2). Run: the first two fail.
- [ ] **Step 2:** Implement. **Step 3:** Tests. Commit `fix(indexer): a state the run counted a cause against is neither saved nor called settled`.

### Task 3: One contracts commit for the ABI, the layout and the mirror

**Files:** `crates/risex-abi/abi/SOURCE`, `crates/risex-abi/abi/risex_events.json` (only if it differs), a new test in `crates/risex-abi/tests/` or `bin/risex-audit/tests/`

- [ ] **Step 1: Failing test** `the_abi_the_layout_and_the_mirror_name_one_contracts_commit`: reads `crates/risex-abi/abi/SOURCE`, the commit in `audit/layout/SOURCE` and the one `audit/mirror.lock` and `audit/roots.toml` record, and asserts they are equal. Run: fails (`63c114efe` against `17b73018d`).
- [ ] **Step 2:** Find out which is right. `17b73018d` is the tag `v0.1.30`. Export that tag with `git -C /Users/tudo/repo/rise/risex-contracts archive v0.1.30` into a scratch directory, run what `scripts/sync-abi.sh` runs against the export, and compare the result with the committed `risex_events.json`.
  - Identical events: only `SOURCE` was stale. Update it.
  - Different events: stop. Report the difference event by event (added, removed, changed fields) and whether any differing event occurs in `fixtures/replay` or the recorded mainnet scans (`docs/audit/2026-11-event-completeness.md`); change nothing else.
- [ ] **Step 3:** Commit `fix(abi): the ABI is pinned to the commit the layout and the mirror are`.

### Task 4: A sealed block must follow the one before it

**Files:** `crates/risex-source/src/rpc.rs` (carry the header's `parentHash`), `crates/risex-source/src/lib.rs` (`Block::parent_hash: Option<B256>`, `None` for sources that do not know it), `bin/risex-indexer/src/drive.rs` or `sealed.rs` (the comparison), `crates/risex-log` only if `LoggedBlock::from_block` must ignore the new field; tests `crates/risex-source/tests/rpc_source.rs`, `bin/risex-indexer/tests/run.rs`

**Interfaces:** the sealed side keeps the hash of the last block applied (it already has `end: (number, hash, timestamp)`, and the snapshot header gives the starting one). A block whose `parent_hash` is `Some` and differs is a stop cause of a new kind (`reorg`), always a stop whatever `--on-error` says, with the two hashes in the log line and in `coverage.json`. The event log's record format does not change.

- [ ] **Step 1: Failing tests:** a source that serves block `n+1` with a `parent_hash` that is not block `n`'s hash ends the run with the new cause at `n+1` and writes no snapshot; a source with `parent_hash: None` runs as today; the first block after a snapshot is compared with the snapshot header's hash (Review Focus 3). Run: fail to compile.
- [ ] **Step 2:** Implement. **Step 3:** Tests; plan 28's gate (`orderer`, `reduce_*` unchanged). Commit `fix(indexer): a sealed block that does not follow the last one stops the run`.

### Task 5: Overflow checks in release, if the gate allows

**Files:** `Cargo.toml` (`[profile.release]`), `docs/audit/2026-11-correctness.md`

- [ ] **Step 1:** Set `overflow-checks = true`. Run plan 28's `alloc-count` and, on Linux CI through a pushed branch if the user pushes one, the instruction gate; locally the criterion `reduce` `replay/all` and `risex-views` `monitor` benches, 12 interleaved rounds against `main`.
- [ ] **Step 2: Decide.** If every case is within the gate: keep it. If only the pure crates' cases move: set it per package for `risex-state`, `risex-views`, `risex-order` (`[profile.release.package.<name>]`) and measure again. If it cannot be kept within the gate anywhere: revert, and record the cost per case. A panic it would introduce is a crash where today there is a silent wrap: list, from `rg`, the unchecked `+=`/`-=`/`+`/`-` sites in the three pure crates that carry state (the review named `book.rs:130,385,503,691`, `settle.rs:158,162`, `risk.rs:134`, `totals.rs:171`, `account.rs:198`) and say for each why it cannot overflow or change it to a checked operation returning the crate's error.
- [ ] **Step 3:** Commit `build: integer overflow is checked in release` or `docs(audit): overflow checks cost more than the gate allows`.

### Task 6: A dead shard, a dead consumer and a failed write are reported

**Files:** `bin/risex-indexer/src/monitor/runner.rs`, `monitor/consumer.rs`, `monitor.rs`, `run.rs`; tests `bin/risex-indexer/tests/monitor_shards.rs`, `monitor.rs`

**Interfaces:**
- `Fanout::send_to`: `TrySendError::Disconnected` marks the worker `Dead` (not `behind`), counted in `MonitorReport::shards_dead`; `Monitor::dead(&self) -> bool`.
- `Outbox::push`: `Disconnected` sets `consumer_gone` (reported as `MonitorReport::consumer_gone`).
- `consume`: a failed `writeln!` or flush increments `ConsumerReport::write_errors`, logs the first at `error!`, and the consumer keeps taking messages; the writer is flushed after each message.
- `Monitor::finish`: a shard or consumer thread that panicked makes `MonitorReport::panicked` non-zero instead of zero counts.
- The pending side checks `monitor.dead()` after each flush and ends the run with an error naming the shard; `RunReport::ok()` is false when `shards_dead`, `consumer_gone`, `write_errors` or `panicked` is non-zero.

- [ ] **Step 1: Failing tests:** a shard thread made to panic (a test hook that panics on a marked update) is reported dead within one flush and the run ends with an error, where today the loop retries for ever (Review Focus 4); a consumer whose output is a file opened read-only counts `write_errors` and the run's report is not `ok`; a message is on disk before the next one is taken (read the file while the consumer is held). Run: fail.
- [ ] **Step 2:** Implement. **Step 3:** Tests; the gate's `monitor_replay` and `flush_widest` within bounds. Commit `fix(monitor): a dead shard, a dead consumer and a failed write end the run instead of silence`.

### Task 7: Stops and snapshots survive power loss; one process per directory

**Files:** `crates/risex-store/src/lib.rs` (`write`, a `pub fn sync_dir`), `crates/risex-history/src/files.rs` (`write_whole`), `crates/risex-history/src/coverage.rs` (`Coverage::load` sorts the stops and rejects two for one block), `crates/risex-log/src` (uses the same `sync_dir` if that removes its own copy without a new dependency edge; otherwise leave it), a lock in `bin/risex-indexer/src/run.rs`, `backfill.rs` and the index builder; tests in each crate

**Interfaces:** `risex_store::sync_dir(dir: &Path) -> io::Result<()>`; `risex_store::write` and `files::write_whole` call it after the rename. `pub struct DirLock(File)` with `DirLock::acquire(dir: &Path) -> Result<Self, LockError>` using `File::try_lock` on `<dir>/LOCK` (an operating-system lock, released when the process dies: Review Focus 5); held by `run --log`, `backfill` and `index` for the directory they write, and by `run` for the directory of `--out-snapshot`.

- [ ] **Step 1: Failing tests:** `Coverage::load` of a file whose stops are out of order returns them sorted and `state_ranges` uses the earliest (today: the first in the file); a second `DirLock::acquire` on a held directory is an error and succeeds after the first is dropped; a test of `write` cannot observe a directory sync, so assert through a small seam: `write` takes the sync as the last step of a private function whose steps are recorded in a test double (`[create, write, sync_file, rename, sync_dir]`). Run: fail.
- [ ] **Step 2:** Implement. **Step 3:** Tests. Commit `fix(store): renames are followed by a directory sync, stops are read in order, a data directory has one writer`.

### Task 8: A damaged record in the middle of the open segment is not a torn tail

**Files:** `crates/risex-log/src/open.rs`, `error.rs`; test `crates/risex-log/tests/` (the open-segment tests)

**Interfaces:** `OpenSegment::open` truncates only when the first record that is not whole is the last thing in the file: no whole record follows it. If a whole, checksummed record is found after it (scan forward from each later offset a record header could start at; state in the doc comment how the scan is bounded), the open fails with `LogError::DamagedOpen { at: u64, whole_after: u64 }` and nothing is truncated. A truncation of a torn tail logs one `warn!` with the bytes cut.

- [ ] **Step 1: Failing tests:** an open segment of five records with one byte flipped in the second: `open` is an error and the file is unchanged (today: three synced blocks are cut silently); a segment whose last record is half written: truncated to four records as today, and the reader's coverage is those four; every truncation point of a three-record file (a loop over each byte length) reopens to a prefix that lacks at most the last record. Run: the first fails.
- [ ] **Step 2:** Implement. **Step 3:** `cargo nextest run -p risex-log`. Commit `fix(log): damage inside the open segment is an error, only a torn tail is cut`.

### Task 9: The sealed fetch is not starved, and a stop is not held by a stuck sealed side

**Files:** `bin/risex-indexer/src/drive.rs`, `pending.rs`; tests `bin/risex-indexer/tests/follow.rs`, `split_thread.rs`

**Interfaces:** in `drive`'s `select!`, after `FAIR_AFTER: usize = 64` consecutive shreds taken without the sealed arm being polled, the sealed arm is polled once before the next shred. In `PendingSide`, `to.send(block)` is raced with `hurry`: on hurry the loop ends as a drain that timed out, and the unsent block is counted as unsealed.

- [ ] **Step 1: Failing tests:** a shred source that is never empty and a sealed source that has a block ready: the block is sealed within 64 shreds (today: never, while shreds keep coming); a sealed side held for ever and a stop followed by a hurry: the run ends within a second with the block reported unsealed (today: it waits). Run: fail (use a timeout so the failure is a test failure, not a hang).
- [ ] **Step 2:** Implement. **Step 3:** Tests; one round of plan 28's `scripts/live-compare.sh` against `main` (this is the shred path): no difference shown, or within the control pair. Commit `fix(indexer): seals are fetched under a constant stream of shreds, and a hurry ends a wait on the sealed side`.

### Task 10: The reasons are logged

**Files:** `crates/risex-source/src/shred/stream.rs` (additions only), `bin/risex-indexer/src/drive.rs`, `pending.rs`, `monitor.rs`; tests where a reason can be asserted

**Interfaces:** `StreamItem::Disconnected { reason: String }` carrying the connect, subscribe, read or timeout error as text (with any URL userinfo and query removed); `drive` logs it at `warn!` once per disconnection. The `following` line that `drive` logs every 60 s gains the monitor's `queue_overflows`, `shard_overflows`, `shard_resets`, `suspect_periods` and the sealed channel's depth, passed by a closure so `drive` does not depend on the monitor. Pending reducer errors are logged at `warn!` for the first of each block and counted for the rest.

- [ ] **Step 1: Failing tests:** a stream pointed at a port that refuses gives a `Disconnected` whose reason names the refusal; a URL with a token in its query never appears in the reason. Run: fail to compile.
- [ ] **Step 2:** Implement. **Step 3:** Tests. Commit `feat(indexer): a disconnection says why, and the status line carries the monitor's counters`.

### Task 11: Two invariants checked in release

**Files:** `crates/risex-views/src/risk.rs` (`verdicts_from`), `publish.rs` (`time_moved`); tests `crates/risex-views/tests/risk.rs`, `monitor_batch.rs`

**Interfaces:** `verdicts_from` with `units.len() != record.legs.len()` leaves the Cross unit `Unknown` and returns (no partial sum); `Publisher::time_moved` calls `flush` first (free when nothing is noted). The `debug_assert`s stay as documentation of the caller's duty.

- [ ] **Step 1: Failing tests** (run with `--release` as well, since the asserts fire in debug): a record with three legs and two units gives an `Unknown` Cross unit; `time_moved` with a note outstanding publishes the note's account before the rows. Run in release: fail.
- [ ] **Step 2:** Implement. **Step 3:** Tests in both profiles; the gate. Commit `fix(views): a short unit list and a note at a time move are handled in release`.

### Task 12: Proof and the write-up

**Files:** `docs/audit/2026-11-correctness.md`; `docs/superpowers/specs/2026-11-17-convergence-design.md` (§4: raise the levels this plan reached; §9: mark each defect fixed, not real, or left with its reason); the `DESIGN.md` "Failure modes" and "Known limits" of the crates touched

- [ ] **Step 1:** Per task: was the defect real (the failing test's output), the fix, the lines added, and what it leaves open.
- [ ] **Step 2:** The monitor's equality runs of the Global Constraints; `risex-audit shadow` over the recorded window against `main` (same end snapshot); plan 28's gate table; `scripts/check-loc.sh origin/main` (the rise equals the sum of the trailers).
- [ ] **Step 3:** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `scripts/check-file-length.sh`, `scripts/check-commits.sh origin/main..HEAD`.
- [ ] **Step 4:** Commit `docs(audit): the correctness fixes, which defects were real and what each cost`. No push, no merge.
