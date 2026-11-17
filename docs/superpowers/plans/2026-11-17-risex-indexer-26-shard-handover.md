# One Message per Shard per Flush Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Lower the time from a shred's arrival to its verdicts when shards run on threads, by sending a shard the updates of one flush as one queue message and by not waking a shard a flush gave nothing.

**Architecture:** `Fanout` keeps, per shard thread, the updates of the flush in progress and sends them as one `ToShard::Updates` when the flush's `Update::Commit` comes; a shard with no update gets no message. A shard thread that owes the consumer a full set no longer waits for its next commit to send it. The shard, the publisher and the verdict arithmetic do not change.

**Tech Stack:** Rust 1.96; `bin/risex-indexer` only (`src/monitor.rs`, `src/monitor/runner.rs`); `std::sync::mpsc`; no new dependency.

**Spec:** `docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md` (the monitor's contract) and the Design section below.

## Design

### What is known (`docs/audit/2026-11-flush-cost.md` §5, live, 2026-11-17)

- With two shards on threads, `shred_to_detected` is 39 µs at the median and `shred_to_verdict` 55 µs, with `check` under a microsecond: the hand-over to the shard thread is about 16 µs, as much as the whole `publish` (9 µs) and more than the check. At p99 it is the larger part of 1,535 µs.
- Today every update is its own queue message (`ToShard::Apply`) followed by `ToShard::Commit`, sent to every shard: a flush that touches one account wakes all shards, and a flush with `k` updates makes `k + 1` sends to a shard.
- Live flushes hold about one transaction (234,214 flushes for 226,793 transactions). 90 % of transactions are an order placed or cancelled (`2026-11-state-update-benchmark.md` §2), which touches one account and no market row.

### The change

1. **One message.** `ToShard::Updates { at, received, updates: Vec<Update> }`: the shard applies them in order and commits. `ToShard::Apply` and `ToShard::Commit` go.
2. **No message for nothing.** A shard whose buffer is empty at the flush's commit is not sent to, and a direct shard that was applied nothing is not committed. A commit with nothing applied finds nothing and delivers nothing, with one exception, handled in 3.
3. **An owed full set does not wait.** When the consumer's queue was full, the shard's `Outbox` is `behind` and today sends the full set at its next commit. Since a shard may now go unvisited, a shard thread that is `behind` waits for its next message with a timeout (100 ms) and tries the full set again when it expires.
4. **The queue's bound** (`--monitor-shard-queue`, `MonitorOptions::shard_queue`) counts flushes, not updates. Its overflow rule is unchanged: a full queue marks the shard behind, and it is reset and rebuilt.

### Approaches considered

- *A spinning shard thread* (no wake at all): removes the wake but burns a core per shard; not asked for, and this change is needed first either way.
- *A lock-free ring of updates*: the same message count as today with cheaper sends; the wake, not the send, is the cost.
- *Reusing the `Vec` of a flush* through a return channel: an allocation is tens of nanoseconds against a 16 µs hand-over. Not done; `// shortcut:` it.

## Global Constraints

- Exactness: after every flush the shards' units equal `risex_views::sweep`; no equality test is weakened or skipped.
- The loop never waits for a shard or for the consumer: every send is `try_send`.
- No change to `crates/`; no snapshot change.
- Speed must not regress with one direct shard (the default): the 15 interleaved replays against `main` and the monitor harness's mean per transaction at batch 3 and 32.
- `data/mainnet` is never written: work on a clone-on-write copy. `/Users/tudo/repo/rise/risex-contracts`, `/Users/tudo/repo/rise/risex-liquidator` and `/Users/tudo/repo/rise/risex-app-backend` are read only.
- Serena for code reads and edits, `rtk` for shell; call `activate_project` with the worktree's path first.
- Commits: unsigned (`--no-gpg-sign`), Conventional Commits, first line at most 100 characters, no AI or Claude attribution. Never commit `.serena/project.yml` or `.serena/.gitignore`. No push, no merge, no destructive git operation.
- Files stay under 800 lines. CI runs `typos`, which is not installed locally: no hyphenated coinages.
- Install nothing, no `sudo`. Usage: check `get_usage` and pause at 90 % of the 5-hour or the weekly window; no extra usage.
- If the change does not pay live, it is reverted and the audit document says so with its numbers.

## Review Focus

1. `Update::Reset` inside a message (a start, a rollback's republish): the shard's `rechecks` are still added to the worker's total before the reset empties it.
2. A publish that ends without `Update::Commit`: nothing may be left in a shard's buffer for the next flush to carry under the wrong `at` and `received`.
3. A rebuild (`ToShard::Batch`) queued behind buffered updates of the same shard: the order the shard sees is the order the publisher emitted.
4. A consumer queue that overflowed while every shard then goes quiet: the consumer still gets each shard's full set, within a second, with no further transaction.
5. A flush whose only update is a market row (an oracle write): every shard is sent to, since the row is for all of them.

---

### Task 1: One message per flush

**Files:**
- Modify: `bin/risex-indexer/src/monitor/runner.rs`, `bin/risex-indexer/src/monitor.rs`
- Test: `bin/risex-indexer/tests/monitor_shards.rs`

**Interfaces:**
- Produces: `ToShard::Updates { at: At, received: Option<Instant>, updates: Vec<Update> }` (replaces `Apply` and `Commit`); `Worker::pending: Vec<Update>`; `MonitorReport::shard_messages: u64` (messages sent to shard threads, a rebuild's `Batch` included); `Fanout` unchanged in what its callers pass.
- `Fanout::send_to` for a thread: `Update::Commit` sends `Updates` with the worker's `pending` (taken) by `try_send`, counts it, and on failure marks the worker behind as today; any other update is pushed to `pending`. A worker that is behind takes nothing and its `pending` is cleared.
- `impl Drop for Fanout`: `debug_assert!` that no worker has updates pending (Review Focus 2).
- `MonitorOptions::shard_queue` doc: "How many flushes a shard thread's queue holds before the loop drops one and marks it behind."

- [ ] **Step 1: Write the failing tests** in `monitor_shards.rs` (two shards on threads, `batch` 32, accounts chosen by user id so their shard is known):

```rust
#[test]
fn a_flush_is_one_message_to_a_shard() {
    // Three transactions that touch users 2 and 4 (shard 0 of 2) and write one market row, noted then flushed.
    let report = run(|monitor, state| { note_three(monitor, state); monitor.flush(state); });
    // Start: 2 batches. The flush: one message to each shard (the market row is for both).
    assert_eq!(report.shard_messages, 2 + 2, "{report:?}");
}

#[test]
fn a_rollback_republish_is_one_message_to_a_shard() {
    // Review Focus 1 and 3: units after `rolled_back` equal a fresh monitor's on the restored state, and
    // `rechecks` is not smaller than before the rollback.
}
```

- [ ] **Step 2: Run them**: compile failure (`shard_messages`).
- [ ] **Step 3: Implement.** `work` applies `Updates` in order (keeping the `Update::Reset` bookkeeping) and then `outbox.commit`. Carry a `// shortcut: a Vec is allocated per flush and shard; recycle it through a return channel if a profile shows it.`
- [ ] **Step 4: Run** `cargo nextest run -p risex-indexer`: pass. `a_shard_that_fell_behind_is_reset_and_equals_a_fresh_start` and `the_loop_does_not_wait_for_a_stopped_shard` must pass with their queue sizes re-read against the new unit (a flush); change a size only if the test no longer overflows, and say so in the commit body.
- [ ] **Step 5: Commit** `perf(indexer): a shard thread gets the updates of a flush as one message`.

### Task 2: No message for a shard the flush gave nothing

**Files:**
- Modify: `bin/risex-indexer/src/monitor/runner.rs`
- Test: `bin/risex-indexer/tests/monitor_shards.rs`

**Interfaces:**
- `Fanout::send_to`: on `Update::Commit`, a thread worker with empty `pending` is skipped; a direct shard is committed only if an update was applied to it since its last commit (`Direct::applied: bool`).
- `work`: `rx.recv()` when the outbox is not behind; `rx.recv_timeout(OWED_RETRY)` (`const OWED_RETRY: Duration = Duration::from_millis(100)`) when it is, and on timeout `outbox.full(&shard, at)` with the `at` of the last message. A disconnected queue ends the loop as today.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_flush_that_touches_one_shard_wakes_one_shard() {
    // One transaction touching user 2 (shard 0 of 2), no market row.
    assert_eq!(report.shard_messages, 2 + 1, "{report:?}");
    // The units still equal the full pass.
}

#[test]
fn a_market_row_goes_to_every_shard() { /* Review Focus 5: an oracle write only: 2 + 2 */ }

#[test]
fn an_owed_full_set_reaches_the_consumer_without_another_transaction() {
    // Review Focus 4: consumer queue of 1 held by `hold` while two changes are published (the second overflows),
    // then released; with no further call into the monitor, within one second the consumer has taken a
    // `Message::Full` from the shard that overflowed (`report.consumed.full_sets >= 1` at finish, and the JSON
    // lines file holds it).
}
```

- [ ] **Step 2: Run them**: the first fails with `shard_messages` 4; the third fails (no full set until a later commit).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `cargo nextest run -p risex-indexer` and `cargo nextest run -p risex-indexer --run-ignored all monitor_shards monitor_batch`: pass.
- [ ] **Step 5: Commit** `perf(indexer): a flush wakes only the shards it has updates for`.

### Task 3: Proof and numbers

**Files:**
- Create: `docs/audit/2026-11-shard-handover.md`
- Modify: `docs/audit/2026-11-flush-cost.md` ("Not done": point here), `docs/health-detection.md` §4 and §7 and `docs/architecture.md` §9 where they name the hand-over as open, `scripts/charts.py` and `docs/img/shred-to-verdict.png` if the live figures change (redraw with `/Users/tudo/repo/rise/risex-indexer/.venv/bin/python scripts/charts.py`; install nothing)

- [ ] **Step 1: Equality.** The monitor against the full pass after every block over mainnet 27,052,810 to 27,065,178 on a copy of `data/mainnet`, 247 rollbacks (`RISEX_MONITOR_ROLLBACKS=50`), 1, 2 and 4 shards, and 2 shards with `RISEX_MONITOR_BATCH=32`: 0 differences each (`bin/risex-indexer/tests/monitor_log.rs`, as `2026-11-flush-cost.md` "Reproduce").
- [ ] **Step 2: No regression with one shard.** The same harness with `RISEX_MONITOR_NOCHECK=1`, batch 3 and 32, mean per transaction against `main`; 15 interleaved `risex-audit shadow` replays against `main`.
- [ ] **Step 3: Offline width.** `cargo bench -p risex-indexer --bench width` on `main` and on the branch: what the loop pays and the time until every shard has finished, 2, 4 and 8 threads.
- [ ] **Step 4: Live.** Fresh `risex-audit bootstrap`, then for 1,200 s at the same time: `main`'s binary and the branch's, each with `--monitor --shards 2`, and a second process of `main`'s binary with `--shards 2` as the control pair (three processes; add `--shards 4` for both if the machine holds five). Report for each: exit code, errors, rollbacks, `states_equal`, `shred_to_applied`, `shred_to_detected`, `shred_to_verdict`, `publish`, `check` at p50 / p90 / p99, flushes, `shard_messages`, and the hand-over (`shred_to_verdict` minus `shred_to_detected` minus `check`). The control pair gives the noise floor that plan 25 lacked.
- [ ] **Step 5: Verdict.** Targets: `shard_messages` per flush at most the shards the flush had updates for (from the counters); live `shred_to_verdict` at two shards lower at the median than `main`'s by more than the control pair differs, and not higher at p99 beyond it. Kept or reverted, with the numbers. State what the hand-over is now and whether the wake itself (a spinning shard) is the next question.
- [ ] **Step 6: Checks.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`, `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `scripts/check-file-length.sh`, `scripts/check-commits.sh origin/main..HEAD`.
- [ ] **Step 7: Commit** `docs(audit): the shard hand-over after one message per flush`. No push, no merge.
