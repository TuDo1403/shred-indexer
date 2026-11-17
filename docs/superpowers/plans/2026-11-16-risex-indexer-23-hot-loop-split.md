# Hot Loop Split Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The loop that applies shreds to the pending state does nothing else: sealed blocks are applied, checked and saved by a second side, and the loop runs on a thread of its own together with the shred socket.

**Architecture:** Today `run` (`bin/risex-indexer/src/run.rs`) keeps a `Follower<Reducer>`: one loop applies every transaction twice (to pending when its shred comes, to sealed when its block seals), copies the sealed state for every snapshot, and awaits an RPC call when a market opens. This plan cuts `run` into two halves joined by one bounded channel. The **pending side** owns the orderer, the pending `Reducer` and the monitor, and on a seal only sends the `Arc<Block>` it already holds. The **sealed side** owns the sealed `Reducer` and everything that happens per sealed block (the event log, stop causes, the grid check, snapshots, history). A rollback asks the sealed side for a copy through the same channel, so the copy is of exactly the block before. The two halves are plain futures: joined on one task they behave as today's loop (this is what the existing tests run, on their paused clock); in the binary the pending half runs on its own OS thread with a current-thread runtime, and the shred stream is started on that runtime, so a shred is read, parsed, ordered and applied on one thread.

**Tech Stack:** Rust 1.96 (edition 2024), tokio (already a dependency: `mpsc`, `oneshot`, `runtime::Builder`), `risex-order`, `risex-state`, the `risex-indexer` binary. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` section 5 ("One writer", "No I/O on the reducer thread", "Snapshotting runs on another thread") and section 9 (the measured latencies). The numbers this plan argues from: `docs/audit/2026-11-refactor.md` section 8 (`on_seal` 207 µs at p50 and 767 to 1,151 µs at p99; `shred_handover` 12 to 17 µs at p50 and 143 to 351 µs at p99), `docs/audit/2026-11-tail.md` (`snapshot_copy` 3.2 to 8.5 ms; stalls of 50 to 70 ms in which the loop's thread was not running), and the open Task 5.8 of `docs/superpowers/plans/2026-11-15-risex-indexer-19-refactor.md` ("Poll the stream future on the loop's own task").

**Depends on:** `main` at `40ab287`. Plan 22's branch (`tudo/loop-cost-a12872`) is not merged and touches `run.rs` (19 lines) and `monitor.rs`: if it merges first, merge `main` into the working branch; do not rebase.

## Global Constraints

- **The same states.** For every input, the sealed state, the pending state at the end, the reducer's error and inexact counts, the stop cause and the event log's blocks are what `main` produces. `Follower<Reducer>` stays in `risex-order` untouched and is the reference the new tests compare with. `STATE_REVISION` and `SCHEMA_VERSION` stay.
- **Every existing test passes with its assertions unchanged.** Only the helpers that build `RunOptions` or call `run` may change, and only to pass the new arguments. A test whose assertion has to change is a finding to report, not an edit to make.
- **A sealed block is never dropped.** The channel to the sealed side is bounded and the pending side waits when it is full.
- **Nothing new on the pending side's loop.** No lock, no allocation per transaction, no clock read that is not there today.
- **Each change is measured on its own** (interleaved A/B of two executables, before and after alternating, medians of 5 to 7 rounds; this machine drifts 5 to 7 % between hours). A live comparison is made only on a healthy link: first time three `eth_blockNumber` calls; above 0.3 s each, record it and do not decide from that hour.
- Install nothing (no `cargo install`, no brew, no `sudo`). `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all --check`, `scripts/check-file-length.sh` (800 lines) and `scripts/check-commits.sh main..HEAD` pass.
- Data: `/Users/tudo/repo/rise/risex-indexer/data/mainnet` is never written; work on a copy.
- Commits: Conventional Commits (first line at most 100 characters), unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## Targets

| | Now (source) | Target |
|---|---|---|
| A seal on the pending loop (`latency.on_seal`), p50 / p99 | 207 / 767 to 1,151 µs (refactor audit, section 8) | under 20 µs / under 100 µs |
| Copy of the sealed state on the pending loop | 3.2 to 8.5 ms every 600 blocks (`snapshot_copy`) | none |
| The grid check of a new market on the pending loop | up to 10 s (`GRID_TOTAL`) | none |
| A rollback (`latency.on_rollback`) | 3.3 ms (spec, section 9) | under 10 ms |
| `shred_handover`, p50 / p99 (Task 4) | 12 to 17 / 143 to 351 µs | under 5 µs / under 50 µs |
| `shred_to_applied`, p50 / p99, live | 29 to 47 / 319 to 703 µs | p50 not above the control's; p99 below it |

If a target is not reached, say what was reached and what the remainder is made of.

## Review Focus

1. **A rollback while the sealed side is behind.** The copy must be the sealed state after exactly the blocks sent before the request, never an earlier or later one. Test in Task 2.
2. **A stop cause found late.** The sealed side finds the cause after the pending side has gone on: no later block may be applied to the sealed state or pushed to the event log, the end block is the cause's block, and no snapshot is written. Test in Task 2.
3. **One side dies.** A panic or an error on either side ends the run with that error, the event log writer is still finished, and nothing waits for ever. Tests in Tasks 2 and 3.
4. **The stop signals cross a thread.** `stop` and `hurry` reach the pending thread; a signal sender that is dropped is never read as a stop. Test in Task 3.
5. **The sealed side is slow.** The channel fills: the pending side waits, no block is lost or reordered, and the report says how far behind the sealed side got. Test in Task 2.
6. **Fetches stay off the pending thread.** A block's receipts are megabytes of JSON; the fetch and `Ahead`'s read-ahead tasks must run on the main runtime, not on the pending thread's. Test in Task 3.

---

## File structure

| File | Responsibility after this plan |
|---|---|
| `bin/risex-indexer/src/sealed.rs` (new) | The sealed side: `ToSealed`, `SealedSide` and its `run`. Everything today's `run` closure does in its `Ordered::Seal` branch moves here unchanged in order. |
| `bin/risex-indexer/src/pending.rs` (new) | The pending side: `PendingSide`, its `run` (calls `drive`), `PendingEnd`, and the thread it runs on. |
| `bin/risex-indexer/src/run.rs` | `RunPaths`, `RunOptions`, `RunReport`, `BookConfigs`, the checks before the start, and `run`, which builds the two sides and joins them. |
| `bin/risex-indexer/src/drive.rs` | Unchanged except one parameter: the runtime the sealed fetch is spawned on. |
| `bin/risex-indexer/src/reducer.rs`, `crates/risex-state/src/state.rs` | `restore`, taking the copy by value. |
| `bin/risex-indexer/src/main.rs` | Starts the shred stream through a closure `run` calls on the pending thread. |

---

### Task 1: The baseline, offline

No product code. Results to `docs/audit/2026-11-hot-loop-split.md` section 1.

**Files:** Create `bin/risex-indexer/tests/seal_cost.rs`.

- [ ] **Step 1: The harness.** A test `the_cost_of_a_seal_on_the_loop`, `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` in real time (a later task gives the run a thread with a clock of its own, which a paused test clock does not reach), that reads a log directory from `RISEX_LOG_DIR` and a block count from `RISEX_BLOCKS` (default 2,000), and returns at once without them, as `tests/monitor_log.rs` does. It replays that many sealed blocks through `run` with every block's shreds delivered before its receipts (build one shred per transaction from the sealed block with the builders in `tests/common/mod.rs`), `snapshot_every: 600`, no monitor, and prints `latency.on_tx`, `latency.on_seal`, `latency.on_rollback` and `snapshot_copy` as JSON. Three more variables, each off when unset: `RISEX_OUT` keeps the final snapshot at that path; `RISEX_EXPECT` asserts that the final state equals the state of the snapshot at that path (`risex_store::read(..).1`, compared as states); `RISEX_ALTER_EVERY=n` swaps the first two log-bearing transactions in the shreds of every n-th block that has two, so that block rolls back (a transaction dropped from the end would be completed from the receipts, not rolled back).
- [ ] **Step 2:** Run it on a copy of `data/mainnet` on `main`, five rounds: `RISEX_LOG_DIR=<copy> cargo test --release -p risex-indexer --test seal_cost -- --nocapture`. Record the medians. Expected: `on_seal` p50 in the hundreds of microseconds, `snapshot_copy` in milliseconds.
- [ ] **Step 3: Commit** (`test(indexer): the cost of a seal on the follow loop`).

### Task 2: Two halves joined by a channel

**Files:**
- Create: `bin/risex-indexer/src/sealed.rs`, `bin/risex-indexer/src/pending.rs`, `bin/risex-indexer/tests/split.rs`
- Modify: `bin/risex-indexer/src/run.rs` (the body of `run`), `bin/risex-indexer/src/lib.rs` (two `mod` lines), `bin/risex-indexer/src/reducer.rs`, `crates/risex-state/src/state.rs`, `bin/risex-indexer/src/main.rs` (one field), the `RunOptions` literals in `bin/risex-indexer/tests/`

**Interfaces (produces):**

```rust
// crates/risex-state/src/state.rs
/// As `restore_from`, taking `other` by value: no second copy.
pub fn restore(&mut self, other: Self);

// bin/risex-indexer/src/reducer.rs
/// The sealed side's copy becomes this pending state after a rollback (see `State::restore`).
pub fn restore(&mut self, from: Self);

// bin/risex-indexer/src/sealed.rs
pub(crate) enum ToSealed {
    /// The next sealed block, in chain order.
    Block { block: Arc<Block>, from_shreds: bool },
    /// Answer with a copy of the sealed side after every block sent before this.
    Copy(oneshot::Sender<Reducer>),
}
pub(crate) struct SealedSide<'a, G> { /* reducer, paths, options, books: &'a G, log, header, report */ }
impl<G: BookConfigs> SealedSide<'_, G> {
    /// Ends when the channel closes (the pending side ended) or when the run ends itself: a stop cause with
    /// `OnError::Stop`, or a stop that could not be recorded. Returning drops `from`, which is how the
    /// pending side learns of it. The report holds every field today's seal branch sets.
    pub(crate) async fn run(self, from: mpsc::Receiver<ToSealed>) -> SealedEnd;
}
pub(crate) struct SealedEnd {
    pub reducer: Reducer,
    /// Block, hash and timestamp of the last block applied.
    pub end: (u64, B256, u64),
    pub report: RunReport,
    /// Why the stop could not be recorded: the run's error.
    pub stop_error: Option<eyre::Report>,
    pub log: Option<LogHandle>,
}

// bin/risex-indexer/src/pending.rs
pub(crate) struct PendingSide { /* reducer, monitor: Option<Monitor>, to: mpsc::Sender<ToSealed> */ }
impl PendingSide {
    pub(crate) async fn run<B: BlockSource + Send + 'static>(
        self, start: u64, shreds: mpsc::Receiver<StreamItem>, sealed: B, poll: Duration,
        stop: impl Future<Output = ()>, hurry: impl Future<Output = ()>,
    ) -> eyre::Result<PendingEnd>;
}
pub(crate) struct PendingEnd {
    pub followed: FollowReport,
    pub reducer: Reducer,
    pub pending_errors: u64,
    pub monitor: Option<MonitorReport>,
    /// The most messages that waited for the sealed side when one more was sent.
    pub sealed_backlog_max: u64,
}

// bin/risex-indexer/src/run.rs
pub struct RunOptions { /* ... */ pub sealed_queue: usize }   // main.rs: const SEALED_QUEUE: usize = 1_024
pub struct RunReport { /* ... */ pub sealed_backlog_max: u64 }
```

What the pending side does per item, which is today's `on_item` without its seal branch:
- first, `if self.to.is_closed() { return Break }`: the sealed side ended the run. (It is seen at the next item, not at once: say so in a comment. A run with no shred and no sealed block arriving ends on the operator's signal, as a run on a dead link does today.)
- `Tx`: `reducer.apply`, the monitor's `after_tx`, the count and debug lines of pending errors: as today.
- `Seal`: `reducer.begin_block(number, timestamp)`, the monitor's `time_moved` and `sealed`, then `to.send(ToSealed::Block { .. }).await`; a send that fails is a `Break`. Record the backlog (`max_capacity() - capacity()`) before the send.
- `Rollback`: send `ToSealed::Copy`, await the answer, `reducer.restore(copy)`, the monitor's `rolled_back`. A send or an answer that fails is a `Break`.

`run` keeps its signature and everything before `Follower::new` (the chain and hash checks). It builds the channel with `options.sealed_queue`, both sides from `Reducer::new(state)` and its clone (the monitor is started on the pending one, as today), awaits `tokio::join!(pending.run(..), sealed.run(..))`, then does what it does today after `drive`: finish the log writer off the runtime before any error is returned, return `stop_error`, fill the report, write `errors.jsonl`, `inexact.jsonl` and the final snapshot. `states_equal` compares the two returned reducers' states.

- [ ] **Step 1: Failing tests** in `bin/risex-indexer/tests/split.rs`, with the state, block and shred builders `tests/run.rs` already has (move the shared ones to `tests/common/mod.rs`; do not copy them). Each is `#[tokio::test(start_paused = true)]`.

```rust
/// The sealed state the split writes is the reference follower's, rollback and completed block included.
async fn the_split_ends_where_the_follower_does() {
    // blocks: one sealed from shreds, one whose shreds disagree (a rollback), one completed from receipts,
    // one with a reducer error under OnError::Continue.
    let mut reference = Follower::new(Reducer::new(state()));
    for item in &ordered { reference.on(item); }          // `ordered`: the same shreds and blocks through an Orderer
    let report = run_over(..).await.unwrap();
    assert_eq!(risex_store::read(&paths.out_snapshot).unwrap().1, reference.sealed().state);
    assert!(report.states_equal);
    assert_eq!(report.reducer_errors, reference.sealed().errors);
    assert_eq!(report.stats.rollbacks, 1);
}

/// Review Focus 1: the sealed side is busy with block n (a new market whose grid check takes 5 s) when the
/// shreds of block n + 1 disagree with its receipts.
async fn a_rollback_waits_for_the_sealed_side() {
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.states_equal);
    assert_eq!(written_state, reference.sealed().state);
}

/// Review Focus 2: block n has a reducer error; blocks n + 1 and n + 2 are served at once.
async fn nothing_after_a_stop_cause_is_applied_or_logged() {
    assert_eq!(report.stopped_on.as_ref().map(|s| s.block), Some(N));
    assert_eq!(report.end_block, N);
    assert!(!paths.out_snapshot.exists());
    assert_eq!(report.log.as_ref().map(|l| l.written), Some(/* blocks up to and including N */));
}

/// Review Focus 5: `sealed_queue: 1`, a grid check of 5 s at the first block, 20 blocks.
async fn a_full_queue_makes_the_pending_side_wait() {
    assert_eq!(report.blocks, 20);
    assert_eq!(report.end_block, START + 19);
    assert!(report.sealed_backlog_max >= 1);
    assert_eq!(written_state, reference.sealed().state);
}

/// Review Focus 3: the source panics at block n (the `Panics` source of tests/follow.rs).
async fn a_failure_of_the_pending_side_is_the_run_s_error() {
    assert!(result.is_err());
    assert_eq!(log_blocks_on_disk, /* the blocks before n */);   // the writer was finished
}
```

  Use the field names `LogStats` and `risex_store::read` really have; the assertions above fix what is compared, not the spelling.
- [ ] **Step 2:** Run `cargo test -p risex-indexer --test split`. They fail to compile (`sealed_queue`, `sealed_backlog_max`).
- [ ] **Step 3: `State::restore` and `Reducer::restore`,** each with a unit test beside the existing `restore_from` test: after `a.restore(b.clone())`, `a == b` and `a.reporting()` is what it was before.
- [ ] **Step 4: `sealed.rs`.** Move the seal branch of today's closure into `SealedSide`, in today's order: apply the block to the reducer (`begin_block`, then every transaction), push to the log, set `end`, collect causes (undecodable logs, new reducer errors, the grid check), record the stop in the log directory, log the causes, end on a stop cause, the catch-up line, the history snapshot, the periodic snapshot. `Copy` answers with `self.reducer.clone()`; an answer nobody waits for is dropped silently. The snapshot writers (`spawn_write`, `write_snapshot`, `write_history_snapshot`, `reap`) move with it unchanged: the copy now happens here, off the pending loop.
- [ ] **Step 5: `pending.rs` and the new body of `run`,** as described above. `run` loses its `#[expect(clippy::too_many_lines)]`; if clippy still wants one on `SealedSide::run`, split the cause collection into a method, by job.
- [ ] **Step 6:** `cargo test --workspace`. Expected: the five new tests pass, and every existing test passes with unchanged assertions. Then clippy, fmt, `scripts/check-file-length.sh`.
- [ ] **Step 7: Measure.** Task 1's harness, interleaved with `main`'s executable, and with `RISEX_EXPECT` set to `main`'s final snapshot. Expected: equal states, `on_seal` p50 under 20 µs, `on_tx` unchanged beyond noise, `on_rollback` under 10 ms. Add `sealed_backlog_max` to what the harness prints. Say in the results what this number does and does not show: joined on one task, the sealed side's work still runs on the same thread between two items, so `on_seal` proves only that the work left the item's path; the loop is free of it from Task 3. Results to the audit document, section 2.
- [ ] **Step 8: Commit** (`refactor(indexer): the sealed side of a run takes its blocks over a channel`).

### Task 3: The pending side on its own thread

**Files:**
- Modify: `bin/risex-indexer/src/pending.rs`, `bin/risex-indexer/src/run.rs`, `bin/risex-indexer/src/drive.rs`, `bin/risex-indexer/src/follow.rs`, `bin/risex-indexer/src/main.rs`, the `drive(` call sites in `bin/risex-indexer/tests/follow.rs`
- Test: `bin/risex-indexer/tests/split_thread.rs`

**Interfaces:**
- Consumes: `PendingSide::run`, `PendingEnd`, `SealedSide::run` (Task 2).
- Produces:

```rust
// drive.rs: the sealed fetch is spawned on `fetch_on`, not on the runtime `drive` is polled by.
pub async fn drive<B: BlockSource + Send + 'static>(
    start: u64, shreds: mpsc::Receiver<StreamItem>, sealed: B, poll: Duration,
    fetch_on: &tokio::runtime::Handle,
    stop: impl Future<Output = ()>, hurry: impl Future<Output = ()>,
    on_item: impl AsyncFnMut(&Ordered, Option<Instant>) -> ControlFlow<()>,
) -> eyre::Result<FollowReport>;

// run.rs
pub struct RunOptions { /* ... */ pub pending_thread: bool }   // main.rs: true. Tests of Task 2 and before: false.

// pending.rs
/// Runs the pending side on a thread named "pending" with a current-thread runtime (`enable_all`), and
/// resolves when the thread ends. A panic there is an error here.
pub(crate) fn on_thread<B: BlockSource + Send + 'static>(
    side: PendingSide, start: u64, shreds: mpsc::Receiver<StreamItem>, sealed: B, poll: Duration,
    fetch_on: tokio::runtime::Handle,
    stop: oneshot::Receiver<()>, hurry: oneshot::Receiver<()>,
) -> impl Future<Output = eyre::Result<PendingEnd>>;
```

With `pending_thread`, `run` awaits `on_thread(..)` joined with a future that runs the sealed side and forwards the signals: when `stop` resolves it sends on the stop channel, when `hurry` resolves on the hurry channel, and it keeps both senders until the pending side has ended. On the pending thread a receiver whose sender was dropped never resolves (`if rx.await.is_err() { std::future::pending::<()>().await }`). The result of the thread comes back over a `oneshot`, so nothing blocks a runtime thread in `JoinHandle::join`. `fetch_on` is `Handle::current()`, taken in `run` before the thread starts; `follow::run` and the tests pass `&Handle::current()`.

- [ ] **Step 1: Failing tests** in `bin/risex-indexer/tests/split_thread.rs`, each `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` in real time with `pending_thread: true` and a `poll` of 5 ms.

```rust
/// The same blocks and shreds as `the_split_ends_where_the_follower_does`, both ways.
async fn a_threaded_run_ends_where_a_joined_one_does() {
    assert_eq!(threaded_state, joined_state);
    assert_eq!(threaded.stats, joined.stats);
    assert_eq!((threaded.reducer_errors, threaded.pending_errors), (joined.reducer_errors, joined.pending_errors));
    assert!(threaded.states_equal);
}

/// Review Focus 4: `stop` resolves after 200 ms; `hurry` is a future dropped without resolving.
async fn a_stop_reaches_the_pending_thread_and_a_dropped_hurry_does_not() {
    let report = tokio::time::timeout(Duration::from_secs(10), run(..)).await.unwrap().unwrap();
    assert_eq!(report.unsealed, None);
    assert!(report.states_equal);
}

/// Review Focus 3: the source panics at block n.
async fn a_panic_on_the_pending_thread_is_the_run_s_error() {
    let result = tokio::time::timeout(Duration::from_secs(10), run(..)).await.unwrap();
    assert!(result.is_err());
}

/// Review Focus 6: the source records `std::thread::current().name()` in every `block()` call.
async fn fetches_do_not_run_on_the_pending_thread() {
    assert!(!names.lock().unwrap().iter().any(|n| n.as_deref() == Some("pending")));
}
```

- [ ] **Step 2:** Run them; they fail to compile (`pending_thread`).
- [ ] **Step 3:** Implement `fetch_on` in `drive` (one line: `fetch_on.spawn(..)` in the `fetch_task` closure; `Ahead`'s own `tokio::spawn` then lands on the same runtime because it is called from inside that task), `on_thread`, the forwarding in `run`, `pending_thread: true` in `main.rs`. `drive` and `on_thread` now take eight arguments: each gets `#[allow(clippy::too_many_arguments)]` with the reason in a comment above it, as `run` has.
- [ ] **Step 4:** `cargo test --workspace`, clippy, fmt, file length. Run the four new tests 50 times in a loop: a hang or a failure in any round is a bug, not a flake.
- [ ] **Step 5: Measure, offline.** Give Task 1's harness `RISEX_PENDING_THREAD=1` (sets `pending_thread`). With it on and off, same executable, interleaved, and `RISEX_EXPECT` set: equal states; `on_tx` and `on_rollback` not worse beyond noise; and the time from a shred's delivery to its last transaction applied (`latency.shred_to_applied`) at p99 lower with the thread, since a seal no longer runs between two shreds. Results to the audit document, section 3.
- [ ] **Step 6: Commit** (`perf(indexer): the pending side of a run has a thread of its own`).

### Task 4: The shred stream on the pending thread

This is Task 5.8 of plan 19. It can only be judged live, so it is one commit that Task 6 keeps or reverts.

**Files:** Modify `bin/risex-indexer/src/run.rs` (`run`'s `shreds` parameter), `bin/risex-indexer/src/pending.rs` (`on_thread`), `bin/risex-indexer/src/main.rs` (`live` and its two callers), the `run(` call sites in `bin/risex-indexer/tests/`.

**Interfaces (produces):**

```rust
// run.rs: `shreds` is called once, on the runtime the pending side runs on, and gives the stream's
// receiver and a future that stops the stream, awaited on that same runtime after the pending side ends.
pub async fn run<B, S, C>(/* ..., */ shreds: S, /* ... */) -> eyre::Result<RunReport>
where
    B: BlockSource + Send + 'static,
    S: FnOnce() -> (mpsc::Receiver<StreamItem>, C) + Send + 'static,
    C: Future<Output = ()>;
```

`main.rs::live` returns such a closure instead of the receiver and `close`: inside it, the channel, `tokio::spawn(run_stream_with_stats(..))` and the `close` future that exist today. Tests pass `move || (rx, async {})`. The `follow` command, whose `follow::run` keeps taking a receiver, calls the closure itself on its own task and awaits the closing future after the run, as it awaits `close` today.

- [ ] **Step 1: Failing test** in `tests/split_thread.rs`:

```rust
/// The closure records the thread it is called on, and its closing future the thread it is awaited on.
async fn the_stream_is_started_and_closed_on_the_pending_thread() {
    assert_eq!(started_on.as_deref(), Some("pending"));
    assert_eq!(closed_on.as_deref(), Some("pending"));
}
```

- [ ] **Step 2:** Run it; it fails to compile. Implement; update the call sites.
- [ ] **Step 3:** `cargo test --workspace`, clippy, fmt, file length.
- [ ] **Step 4: Commit** (`perf(indexer): the shred stream is read on the pending thread`).

### Task 5: Snapshots written from the sealed state without a copy

Only after Task 3: with the pending side on its own thread, the sealed side can block on a write.

**Files:** Modify `bin/risex-indexer/src/sealed.rs`, `bin/risex-indexer/src/run.rs` (`RunReport`), `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (the two places that name `snapshot_copy`).

**Interfaces (produces):** `RunReport::snapshot_write: Summary` replaces `snapshot_copy` (the time of one periodic write, file sync included). `snapshots_written`, `snapshot_failures`, `history_snapshots_written` and `history_snapshot_failures` keep their meaning.

- [ ] **Step 1: Failing test** in `tests/split.rs`: `a_snapshot_is_of_the_block_it_is_named_for`: `snapshot_every: 3` and `history_every: 3` with a log directory, over 10 blocks; after the run, every history snapshot in the log directory and the final snapshot equal the reference follower's sealed state at the block in their header, `report.snapshots_written == 3`, `report.snapshot_failures == 0` and `report.snapshot_write.count == 3`. Fails to compile (`snapshot_write`).
- [ ] **Step 2:** In `SealedSide`, call `risex_store::write(.., &self.reducer.state)` and `risex_history::write_snapshot(.., &self.reducer.state)` directly, count and log the outcome as `spawn_write` did, and delete `spawn_write`, `write_snapshot`, `write_history_snapshot`, `reap`, the two task lists and the "a write still running" branch. A comment at the calls says why blocking is right here: this future is the only one the main thread polls, and the pending side is on another thread.
- [ ] **Step 3:** `cargo test --workspace`; the existing snapshot tests of `tests/run.rs` pass unchanged. Clippy, fmt, file length.
- [ ] **Step 4: Measure.** Task 1's harness: `snapshot_write` against the old `snapshot_copy`, and `sealed_backlog_max` (expected: single digits). Peak memory of a replay with `/usr/bin/time -l`, before and after. Results to the audit document, section 4. Keep the commit only if the backlog stays under 100 blocks on the mainnet copy.
- [ ] **Step 5: Commit** (`perf(indexer): periodic snapshots are written from the sealed state without a copy`).

### Task 6: Proof

Results to `docs/audit/2026-11-hot-loop-split.md` sections 5 to 7.

- [ ] **Step 1: Equality on mainnet.** On a copy of `data/mainnet`, the range 27,052,810 to 27,065,178 (`RISEX_BLOCKS=12369`): Task 1's harness built from `main` writes its final snapshot (`RISEX_OUT`); the branch's harness, with `RISEX_PENDING_THREAD=1` and without, runs with `RISEX_EXPECT` set to it. Equal states, and the same `reducer_errors`, `pending_errors`, `undecodable` and `inexact` in the three reports. 0 differences. (`risex-audit shadow` does not go through `run` and proves nothing here.)
- [ ] **Step 2: Rollbacks.** The same three runs with `RISEX_ALTER_EVERY=50`: the end state equals Step 1's, `stats.rollbacks` is the same in all three and above 100 (state the number), and `on_rollback` is under 10 ms at p99 on the branch.
- [ ] **Step 3: Live, if the link is healthy** (Global Constraints). After a fresh `bootstrap`, two interleaved pairs of `risex-indexer run --snapshot-every 600 --log <dir> --seconds 1320` from the same snapshot: the branch, then `main`'s binary. Table per run: exit code, blocks, seals from shreds and from receipts, errors, rollbacks, `states_equal`, log written and dropped, `sealed_backlog_max`, and `shred_queue`, `shred_handover`, `shred_to_applied`, `on_tx`, `on_seal` at p50, p99 and p99.9.
- [ ] **Step 4: Task 4's verdict.** A third pair with Task 4's commit reverted on a scratch branch. Keep Task 4 if `shred_handover` p50 is lower with it in both pairs and `shred_to_applied` p99 is not higher; otherwise revert it on the working branch and say so.
- [ ] **Step 5: The stalls.** By the method of `docs/audit/2026-11-tail.md`: take the slowest live calls of each run (`latency.slowest_tx`, `latency.slowest_seal`) and the slowest shreds (`latency.slowest`), and time the same transactions offline with `risex-audit shadow`. A call that took milliseconds live and microseconds offline is a stall of the thread. Count them, branch against control: whether the 50 to 70 ms stalls are still there. If they are, that is the evidence for pinning the thread; record it and stop.
- [ ] **Step 6:** If the link is degraded, record its timings, run Steps 1 and 2 only, and state plainly which targets are unproven.
- [ ] **Step 7:** Update the spec: section 5's diagram and "One writer" paragraph to the two sides as built, section 9 with the new figures. **Commit** (`docs(audit): the hot loop split's proof and timings`).

## Not in this plan

- **Pinning the pending thread to a core.** It needs a new dependency or `libc` calls and does nothing on macOS; Task 6 Step 5 produces the evidence that would justify it.
- **An undo journal instead of the second state.** A rollback's copy is rare (0 in the recent live runs) and now waits on nothing but the copy itself.
- **The monitor's cost on the pending loop** (plan 22). The monitor moves to the pending thread with the pending state and is otherwise untouched.
- **Splitting `drive`.** It gains one parameter and keeps its `#[expect]`.
- **Live metrics, a speed gate in CI, a state hash equal across machines** (the audit's findings 3, 4 and 6): separate plans.
