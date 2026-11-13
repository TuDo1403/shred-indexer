# Latency Measurement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Measure, on mainnet, how long the live indexer takes from a shred arriving on the socket to the pending state holding it, where that time goes, and what a view refresh costs, so the next plan optimises the stage that dominates and not a guess.

**Architecture:** A fixed-size histogram in microseconds lives in `bin/risex-indexer`. `follow::drive` already owns the loop that takes shreds and sealed blocks and calls the consumer, and every shred already carries the `Instant` it was read from the socket, so all stage timings are taken there and reach `follow` and `run` through the report. View and state-copy costs are measured offline by a criterion bench over a real snapshot. Nothing is exported and nothing is optimised in this plan.

**Tech Stack:** Rust 1.96 (edition 2024), tokio, `std::time::Instant`, serde, criterion 0.7 (dev-dependency, already used by `risex-abi`).

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`

## Global Constraints

- Edition 2024, `rust-version = "1.96.0"`; workspace lints stay clean under `cargo clippy --workspace --all-targets -- -D warnings` (`unwrap_used` is denied, `missing_docs` warns).
- No new runtime dependency. The only dependency change is `criterion = "0.7"` and `risex-store` as dev-dependencies of `risex-views`.
- The measurement is always on: no flag. Its cost on the apply path is two `Instant::now()` calls per orderer item and one array increment; no allocation, no lock, no log line per sample.
- The reducer (`risex-state`) is not touched and gets no timing code.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Chain data: subgraph first, then `https://archive.rpc.risechain.com`; no chunked log scans over the public RPC.
- Nothing is pushed, merged or published.

## Review Focus

1. A shred that releases no transaction in its loop turn (the orderer holds it, or it carries none) must record no sample; it is counted in `shreds_untimed`, never as 0 µs.
2. A loop turn started by a sealed block, a gap or the status tick must not record a shred sample from an earlier turn's receive time.
3. Shreds taken before the first block seals from shreds (catch-up) must not be sampled: they wait behind receipts by design and would hide the live figures.
4. A duration above the histogram's range, or of zero, must land in a bucket without an index out of range, and `max_us` must keep the true value.
5. A run that never timed anything (stream closed, or stopped during catch-up) must still write a report: every summary is zeros, no division by zero.

Each of the five has its test in Task 1 or Task 2.

---

### Task 1: The histogram

**Files:**
- Create: `bin/risex-indexer/src/latency.rs`
- Modify: `bin/risex-indexer/src/lib.rs` (add `pub mod latency;`)

**Interfaces:**
- Produces:
  - `pub struct Histogram` (`Debug`, `Clone`), `impl Default`
  - `pub fn record(&mut self, took: Duration)`
  - `pub fn quantile_us(&self, per_mille: u32) -> u64` (nearest rank; the bucket's upper bound, never above `max_us`; 0 when empty)
  - `pub fn summary(&self) -> Summary`
  - `#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)] pub struct Summary { pub count: u64, pub p50_us: u64, pub p90_us: u64, pub p99_us: u64, pub p999_us: u64, pub max_us: u64 }`

Bucket layout, fixed so two runs are comparable: 256 `u64` counters over whole microseconds. A value below 8 has its own bucket (index = value). From 8 up, with `e = 63 - v.leading_zeros()` and `sub = (v >> (e - 3)) & 7`, the index is `8 * (e - 2) + sub`, clamped to 255. That is eight buckets per power of two (at most 12.5 % wide) up to about 4.7 hours. The upper bound of bucket `i >= 8` is `((8 + i % 8) << (i / 8 - 1)) + (1 << (i / 8 - 1)) - 1`; the last bucket has no upper bound and reports `max_us`.

- [ ] **Step 1: Write the failing tests** in a `#[cfg(test)] mod tests` of `latency.rs`:

```rust
#[test]
fn empty_summary_is_zeros() {
    assert_eq!(Histogram::default().summary(), Summary::default());
}

#[test]
fn values_below_eight_are_exact() {
    let mut h = Histogram::default();
    for us in [0, 1, 7] {
        h.record(Duration::from_micros(us));
    }
    assert_eq!((h.quantile_us(1), h.quantile_us(500), h.quantile_us(1000)), (0, 1, 7));
}

#[test]
fn quantiles_are_within_an_eighth_above_the_true_value() {
    let mut h = Histogram::default();
    for us in 1..=1000 {
        h.record(Duration::from_micros(us));
    }
    let s = h.summary();
    assert_eq!((s.count, s.max_us), (1000, 1000));
    for (got, exact) in [(s.p50_us, 500), (s.p90_us, 900), (s.p99_us, 990)] {
        assert!(got >= exact && got * 8 <= exact * 9, "{got} for {exact}");
    }
    assert_eq!(s.p999_us, 1000); // capped at the largest value recorded
}

#[test]
fn a_value_beyond_the_range_is_kept_as_the_maximum() {
    let mut h = Histogram::default();
    h.record(Duration::from_secs(48 * 3600));
    let s = h.summary();
    assert_eq!((s.count, s.max_us, s.p50_us), (1, 48 * 3600 * 1_000_000, 48 * 3600 * 1_000_000));
}
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-indexer latency` — Expected: does not compile (`Histogram` not found).
- [ ] **Step 3: Implement `Histogram` and `Summary`** as specified above.
- [ ] **Step 4: Run them.** `rtk cargo test -p risex-indexer latency` — Expected: 4 passed.
- [ ] **Step 5: Commit.** `git add bin/risex-indexer/src/latency.rs bin/risex-indexer/src/lib.rs && git commit --no-gpg-sign -m "feat(indexer): microsecond histogram with fixed buckets"`

---

### Task 2: Stage timings in the follow loop

**Files:**
- Modify: `bin/risex-indexer/src/follow.rs` (`drive`, `FollowReport`)
- Modify: `bin/risex-indexer/src/run.rs` (`RunReport`, `run`)
- Test: `bin/risex-indexer/tests/follow.rs`, `bin/risex-indexer/tests/run.rs` (the scripted stream and sealed source of `tests/common/mod.rs`)

**Interfaces:**
- Consumes: `latency::{Histogram, Summary}` from Task 1; `StreamItem::Shred { shred, recv }` (`recv` is the `Instant` the frame was read; for a held `(block, 0)` shred it is the first copy's).
- Produces, in `follow.rs`:

```rust
/// Where the time of the live path went. Microseconds; only shreds taken after catch-up are sampled.
#[derive(Debug, Default, Clone, Serialize)]
pub struct LatencyReport {
    /// Socket read to the loop taking the shred: parse, the `(block, 0)` hold, the channel.
    pub shred_queue: Summary,
    /// The same, for shreds with index 0 only: they are the ones the stream may hold back.
    pub shred_queue_first: Summary,
    /// Socket read to the pending state holding every transaction the shred released.
    pub shred_to_applied: Summary,
    /// One consumer call for a pending transaction.
    pub on_tx: Summary,
    /// One consumer call for a sealed block: the sealed apply and everything the consumer does at a seal.
    pub on_seal: Summary,
    /// One consumer call for a rollback: the copy of the sealed state over the pending one.
    pub on_rollback: Summary,
    /// Shreds taken after catch-up that released no transaction in their turn, so were not timed.
    pub shreds_untimed: u64,
    /// The slowest `shred_to_applied` samples, slowest first, at most 16.
    pub slowest: Vec<SlowShred>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SlowShred { pub block: u64, pub shred_idx: u32, pub txs: u32, pub queue_us: u64, pub total_us: u64 }
```

  - `FollowReport` gains `pub latency: LatencyReport`.
  - `RunReport` gains `pub latency: LatencyReport` (copied from the follow report) and `pub snapshot_copy: Summary` (the `follower.sealed().state.clone()` handed to a periodic snapshot write).
  - The 60-second `following` line gains `applied_p50_us` and `applied_p99_us` (of `shred_to_applied` so far).

Rules the implementation must keep:

- "After catch-up" is `orderer.stats().seals_from_shreds != 0`, the test `receipts_after_catch_up` already uses.
- `shred_queue` (and `shred_queue_first` for index 0) is sampled for every shred the orderer takes after catch-up, when the loop takes it from the channel.
- A turn's `shred_to_applied` sample is taken after the `out.drain(..)` loop, only if that turn's item was a shred the orderer took and the drain handed at least one `Ordered::Tx` to the consumer. Transactions a later shred releases are timed against that later shred: say so in the field's doc comment.
- `on_tx`, `on_seal`, `on_rollback` time the `on_item(&item).await` call by item kind, in every phase (catch-up included: they do not depend on the stream).
- `slowest` is kept sorted with a plain insert into a `Vec` capped at 16.

- [ ] **Step 1: Write the failing tests.** In `tests/follow.rs`, using the existing scripted helpers:

```rust
// Review Focus 1, 2, 3 and the counts of each stage.
#[tokio::test]
async fn stages_are_sampled_once_per_item_after_catch_up() {
    // Script: block N from receipts only; then blocks N+1, N+2 and N+3 each as two shreds with one
    // log-bearing transaction plus one shred without transactions, each then sealed from shreds.
    // Catch-up ends when N+1 seals, so N+1's own shreds are not sampled: N+2 and N+3 are.
    let report = /* drive the script with a consumer that counts items */;
    let l = &report.latency;
    assert_eq!(l.shred_to_applied.count, 4);      // the four sampled shreds that released a transaction
    assert_eq!(l.shred_queue.count, 6);           // every shred taken after catch-up
    assert_eq!(l.shred_queue_first.count, 2);     // one index-0 shred per sampled block
    assert_eq!(l.shreds_untimed, 2);              // the two empty shreds
    assert_eq!(l.on_tx.count, 6);                 // every pending transaction, N+1's included
    assert_eq!(l.on_seal.count, 4);               // every sealed block, catch-up included
    assert_eq!(l.on_rollback.count, report.stats.rollbacks);
    assert_eq!(l.slowest.len(), 4);
    assert!(l.slowest.windows(2).all(|w| w[0].total_us >= w[1].total_us));
}

#[tokio::test]
async fn shreds_taken_during_catch_up_are_not_sampled() {
    // Script: shreds of block N arrive, block N seals from receipts because one shred is missing
    // (a rollback), and the run stops before any block seals from shreds.
    assert_eq!(report.latency.shred_to_applied, Summary::default());
    assert_eq!(report.latency.shreds_untimed, 0);
}

#[tokio::test]
async fn a_slow_consumer_shows_in_the_shred_time() {
    // Same live script, the consumer sleeps 5 ms (std::thread::sleep) on every Ordered::Tx.
    assert!(report.latency.on_tx.p50_us >= 5_000);
    assert!(report.latency.shred_to_applied.p50_us >= 5_000);
    assert!(report.latency.slowest[0].total_us >= report.latency.slowest[0].queue_us);
}
```

  In `tests/run.rs`:

```rust
// Review Focus 5.
#[tokio::test]
async fn a_run_that_timed_nothing_still_reports() {
    // The stream closes at once; one block is applied from receipts; stop.
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(json["latency"]["shred_to_applied"]["count"], 0);
    assert_eq!(json["latency"]["on_seal"]["count"], 1);
}

#[tokio::test]
async fn a_periodic_snapshot_times_its_copy() {
    // snapshot_every = 1 over three sealed blocks.
    assert!(report.snapshot_copy.count >= 1);
}
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-indexer --test follow --test run` — Expected: do not compile (`latency` field not found).
- [ ] **Step 3: Implement** the fields, the timing in `drive`, the copy in `run`, and the two `following` fields.
- [ ] **Step 4: Run the suite.** `rtk cargo test --workspace` — Expected: all pass (550 before this plan, plus the 9 new). `rtk cargo clippy --workspace --all-targets -- -D warnings` — Expected: no issues.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(indexer): time each stage of the live path"`

---

### Task 3: View and state-copy costs on a real snapshot

**Files:**
- Create: `crates/risex-views/benches/views.rs`
- Modify: `crates/risex-views/Cargo.toml` (`[dev-dependencies] criterion = "0.7"`, `risex-store.workspace = true`; `[[bench]] name = "views"`, `harness = false`)

**Interfaces:**
- Consumes: `risex_store::read(&Path) -> Result<(Header, State), StoreError>`, `risex_views::{sweep, account_view, market_view, unhealthy}`.

The bench reads the snapshot named by the environment variable `RISEX_SNAPSHOT`. Without it, it prints `RISEX_SNAPSHOT not set: nothing measured` and returns, so a plain `cargo bench` does not fail. Five functions:

| Name | What runs |
|---|---|
| `sweep` | `sweep(&state)` |
| `sweep_unhealthy` | `unhealthy(&sweep(&state))` |
| `account_view_widest` | `account_view(&state, user)` for the user with the most markets in one `sweep`, found once outside the timed loop |
| `market_view_all` | `market_view(&state, m)` for every market of the state |
| `state_clone` | `state.clone()`: the cost of one rollback and of one periodic snapshot copy |

- [ ] **Step 1: Write the bench** and the manifest entries.
- [ ] **Step 2: Check it builds and skips.** `rtk cargo bench -p risex-views --bench views --no-run` — Expected: builds. `rtk cargo bench -p risex-views --bench views` without the variable — Expected: the skip line, exit 0.
- [ ] **Step 3: Commit.** `git commit --no-gpg-sign -m "bench(views): sweep, one account, markets and the state copy on a snapshot"`

---

### Task 4: Mainnet measurement and the results document

**Files:**
- Create: `docs/audit/2026-11-latency.md`
- Modify: `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (where the run report is described: name the latency fields and what each one covers)

- [ ] **Step 1: Bootstrap** a fresh snapshot with `risex-audit bootstrap` on the archive endpoint (17 to 25 minutes), as plans 7 and 9 did.
- [ ] **Step 2: Run** `risex-indexer run` from it for 30 minutes after the `caught up` line, with `--snapshot-every 600`, release build, nothing else using the link. Stop it with SIGTERM. Expected: exit 0, `reducer_errors` 0, `states_equal` true. If the report is not ok because the stream was starved, say so and run once more at another hour; do not present a starved run as the measurement.
- [ ] **Step 3: Record the conditions** of that half hour: transactions per second in shreds, bytes per second of the stream, rollbacks, blocks from receipts after catch-up, and this machine's measured link speed.
- [ ] **Step 4: Run the bench** on the snapshot the run left: `RISEX_SNAPSHOT=<file> rtk proxy cargo bench -p risex-views --bench views`.
- [ ] **Step 5: Write `docs/audit/2026-11-latency.md`:**
  1. One table: every `LatencyReport` summary and `snapshot_copy`, with count, p50, p90, p99, p99.9 and max.
  2. The bench's five numbers, with the account and leg counts of the snapshot.
  3. The 16 slowest shreds, and for each what the loop was doing while it waited (a seal, a rollback, a snapshot copy, the index-0 hold), read from the log by time.
  4. What dominates the median and what dominates the tail, each as a share of `shred_to_applied`.
  5. What is not in these numbers: the time from the sequencer executing a transaction to the frame reaching this machine (a shred carries only the block's timestamp in whole seconds), the time a consumer takes to read a view, and any host other than this one.
  6. A ranked list of what to change next, each with the number that justifies it, or "nothing: it is already below X" where that is the finding.
- [ ] **Step 6: Commit.** `git commit --no-gpg-sign -m "docs(audit): latency of the live path on mainnet"`

## Not in this plan

- Any optimisation: incremental views, an undo journal in place of the state copy, a shorter index-0 hold.
- Export to Tempo, Prometheus or anything else. The numbers are in the report and the log.
- A run from a host near the sequencer.
