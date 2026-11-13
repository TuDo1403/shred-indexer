# First-Shred Hold and Queue Stage Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Remove the two delays plan 10 measured on the live path, each only after one more measurement says what causes it: the hold of a block's first shred (9.2 ms median, 100 ms at p99) and the queue stage (83 % of the median, 90 % of p99, cause unknown).

**Architecture:** Measure, decide by fixed rules, change, measure again. Tasks 1 and 2 add the missing counters and timestamps (copies of a first shred, parse time, hand-over time, time the sealed fetch keeps the loop). Task 3 runs mainnet once and a parse bench, and writes down which rules fired. Task 4 makes the changes the rules allow. Task 5 runs mainnet again with the changed binary and compares. Correctness rests on what already holds: pending is checked against every sealed block, so a wrong early delivery costs a rollback, never a wrong sealed state.

**Tech Stack:** Rust 1.96 (edition 2024), tokio, serde / serde_json, criterion 0.7 (dev-dependency), the `Histogram` of `bin/risex-indexer/src/latency.rs`.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`. Baseline: `docs/audit/2026-11-latency.md`.

## Global Constraints

- Edition 2024, `rust-version = "1.96.0"`; `cargo clippy --workspace --all-targets -- -D warnings` stays clean (`unwrap_used` denied, `missing_docs` warns).
- No new runtime dependency. `criterion = "0.7"` becomes a dev-dependency of `risex-source`.
- The reducer (`crates/risex-state`) and the orderer's rules (`crates/risex-order`) are not changed. A sealed block still decides.
- Every change of Task 4 is made only if its rule in Task 3 fired, and the results document says which did and did not.
- No log line per shred. New counters go to the report and the 60-second `following` line.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Chain data: subgraph first, then `https://archive.rpc.risechain.com`; no chunked log scans over the public RPC.
- Nothing is pushed, merged or published.

## Review Focus

1. A second copy of a `(block, 0)` shred that arrives when the first was already delivered and nothing else came between: it must be dropped without a gap, and counted (`first_copies`, and `first_copies_differing` when its content is not the first's).
2. A second copy that arrives after shred 1 of the same block: today that is a `ShredIdx` gap and breaks the block. It must stay exactly that; delivering the first copy at once must not turn it into a silent drop or a double apply.
3. A frame that is valid JSON but not a shred notification (the subscribe acknowledgement, an `error` object, a notification without `params.result`): after the single-pass parse it must be classified as before (`rpc_errors`, `malformed`, or ignored), never delivered and never counted as malformed when it was ignored before.
4. The sealed fetch on its own task: when the run stops, is dropped, or the consumer breaks, the task must end and hand back or drop the source; no fetch may outlive `drive`, and a panic in it must surface as an error of `drive`, not a hang.
5. A run with the hold at zero in which a first shred is replaced by a differing copy: pending must roll back at the seal and end equal to sealed.

Each has its test in Task 1, 2 or 4.

---

### Task 1: Count the copies, time the parse, count the bytes (stream side)

**Files:**
- Modify: `crates/risex-source/src/shred/stream.rs` (`StreamStats`, `StreamItem::Shred`, `Feed`)
- Modify: `crates/risex-source/src/shred/wire.rs` (derive `PartialEq`, `Eq` on `Shred`, `ShredTx`, `Tx`, `Receipt`, `Log`, `AccountChange`)
- Modify: every constructor of `StreamItem::Shred` (`bin/risex-indexer/tests/common/mod.rs`, `tests/follow.rs`, `tests/run.rs`, `crates/risex-order/tests/common/mod.rs` if it builds one, `bin/risex-indexer/src/tail.rs`, `src/follow.rs`)
- Test: a new `#[cfg(test)] mod tests` in `stream.rs`. The stream has no tests today and no socket is needed: build a `Feed` over an `mpsc::channel`, call `Feed::on_text(text, recv, &stats)` (and `flush`) with JSON text frames, and read what the channel received. A helper `frame(block, idx, txs) -> String` builds a notification (`{"jsonrpc":"2.0","method":"eth_subscription","params":{"subscription":"0x1","result":{…}}}`); `connection_bytes` is counted in `on_text`.

**Interfaces:**
- Produces:
  - `StreamItem::Shred { shred: Shred, recv: Instant, parsed: Instant }` — `parsed` is taken when the frame has become a `Shred`, before any hold.
  - `StreamStats` gains `pub first_copies: AtomicU64` (a `(block, 0)` frame whose key equals the held or the last delivered shred's), `pub first_copies_differing: AtomicU64` (of those, the ones not equal to the copy they repeat, compared with `==` on `Shred`), `pub connection_bytes: AtomicU64` (text bytes received on the current connection; reset at connect).
  - At `Disconnected` the stream logs one `info!` line: `bytes`, `seconds` of the connection that ended.
- To compare a repeat with a copy already delivered, `Feed` keeps the last delivered `(block, 0)` shred (one clone per block, of the first shred only).

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test]
async fn a_repeated_first_shred_is_counted_and_dropped() {
    // Frames: (7,0) A; (7,0) A again; (7,1). dup_hold = 0.
    // Delivered: (7,0), (7,1); no Gap.
    assert_eq!((first_copies, first_copies_differing), (1, 0));
}

#[tokio::test]
async fn a_differing_copy_is_counted_as_differing() {
    // Frames: (7,0) with one transaction; (7,0) with two; (7,1). dup_hold = 100 ms and dup_hold = 0.
    // With the hold: the second copy is the one delivered. Without: the first is.
    assert_eq!((first_copies, first_copies_differing), (1, 1)); // both ways
}

#[tokio::test]
async fn a_first_shred_repeated_after_shred_one_is_still_a_gap() {
    // Frames: (7,0); (7,1); (7,0). Both holds.
    // Delivered: (7,0), (7,1), Gap { reason: ShredIdx }, (7,0). Counters unchanged by the late copy.
}

#[tokio::test]
async fn parsed_is_not_before_recv_and_bytes_are_counted() {
    // Two frames of known length; after them connection_bytes == their summed length,
    // and every delivered shred has parsed >= recv.
}
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-source` — Expected: do not compile (`parsed`, `first_copies` not found).
- [ ] **Step 3: Implement** the derives, the field, the counters and the disconnect line; update every `StreamItem::Shred` constructor and pattern.
- [ ] **Step 4: Run the suite.** `rtk cargo test --workspace` — Expected: all pass (559 before this plan plus 4). Clippy clean.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(source): count copies of a first shred, time the parse, count connection bytes"`

---

### Task 2: Split the queue stage and time the sealed fetch (loop side)

**Files:**
- Modify: `bin/risex-indexer/src/follow.rs` (`drive`, `LatencyReport`, `FollowReport`)
- Modify: `bin/risex-indexer/src/run.rs` (`RunReport`: copy the new fields)
- Modify: `bin/risex-indexer/src/main.rs` (pass the stream's `StreamStats` counters into the report where `run` and `follow` build it)
- Test: `bin/risex-indexer/tests/follow.rs`

**Interfaces:**
- Consumes: `StreamItem::Shred { recv, parsed, .. }`, `StreamStats::{first_copies, first_copies_differing}` (Task 1), `latency::{Histogram, Summary}`.
- Produces, in `LatencyReport`:
  - `pub shred_parse: Summary` — `recv` to `parsed`, every shred taken after catch-up.
  - `pub shred_handover: Summary` — `parsed` to the loop taking the shred, shreds with index other than 0 only (a first shred's hand-over is its hold, already in `shred_queue_first`).
  - `pub fetch_poll: Summary` — the duration of each poll of the sealed fetch future inside the loop's `select!`, whole run.
  - `pub fetch_poll_total_us: u64` — their sum.
- `FollowReport` and `RunReport` gain `pub first_copies: u64` and `pub first_copies_differing: u64`.
- `fetch_poll` is taken by a private wrapper in `follow.rs`: `struct Timed<F> { inner: Pin<Box<F>>, polls: Histogram, total: Duration }` implementing `Future` by timing `inner.as_mut().poll(cx)`. No new dependency.

- [ ] **Step 1: Write the failing tests** in `tests/follow.rs`:

```rust
#[tokio::test]
async fn parse_and_handover_are_sampled_after_catch_up() {
    // The live script of plan 10's first latency test (N from receipts; N+1..N+3 from shreds).
    let l = &report.latency;
    assert_eq!(l.shred_parse.count, 6);     // every shred taken after catch-up
    assert_eq!(l.shred_handover.count, 4);  // those with an index other than 0
}

#[tokio::test]
async fn a_slow_sealed_source_shows_in_fetch_poll() {
    // A scripted sealed source whose `block` blocks its thread for 5 ms (std::thread::sleep) before answering.
    assert!(report.latency.fetch_poll.max_us >= 5_000);
    assert!(report.latency.fetch_poll_total_us >= 5_000 * report.blocks);
}
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-indexer --test follow` — Expected: do not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite.** `rtk cargo test --workspace`; clippy. Expected: all pass, clean.
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(indexer): split the queue stage and time the sealed fetch in the loop"`

---

### Task 3: Parse bench, mainnet run A, and the decisions

**Files:**
- Create: `crates/risex-source/benches/shred_parse.rs`; modify `crates/risex-source/Cargo.toml` (`criterion = "0.7"` dev-dependency, `[[bench]] name = "shred_parse"`, `harness = false`)
- Create: `crates/risex-source/benches/frames/` — 200 consecutive raw text frames recorded from the mainnet stream, one per line in `frames.jsonl` (record them with a ten-line ignored test or example that writes what the socket sends; they are public chain data)
- Create: `docs/audit/2026-11-first-shred-and-queue.md` (sections 1 and 2 now, the rest in Task 5)

The bench parses the recorded frames three ways and reports time per frame:

| Name | What runs |
|---|---|
| `two_pass` | today's `on_text` parse: `serde_json::from_str::<Value>`, then `Shred::deserialize(result)` |
| `one_pass` | `serde_json::from_str::<Frame>` where `Frame { error: Option<IgnoredAny>, params: Option<Params> }` and `Params { result: Shred }` |
| `one_pass_no_state` | the same with `state_changes` read as `IgnoredAny` |

- [ ] **Step 1: Record the frames and write the bench.** `rtk cargo bench -p risex-source --bench shred_parse` — Expected: three numbers.
- [ ] **Step 2: Bootstrap and run A.** `risex-audit bootstrap` on the archive endpoint, then a release `risex-indexer run --snapshot-every 600` for 20 minutes after `caught up`, stopped with SIGTERM. Expected: exit 0, 0 reducer errors, `states_equal` true, the stream not starved (blocks from receipts after catch-up under 10 %); otherwise say so and run again.
- [ ] **Step 3: Write sections 1 and 2** of the results document: run A's conditions and its full latency table, the three bench numbers, the copy counters, each disconnect's `bytes`, and the table below filled in.

**The rules.** Each is decided from run A and the bench, and written down with its number:

| # | Change | Made when |
|---|---|---|
| R1 | Parse a frame in one pass | Always: it is the same result with less work. The bench says how much |
| R2 | Do not parse `state_changes` in `run` and `follow` | `one_pass_no_state` is at least 30 % faster than `one_pass` |
| R3 | Run the sealed fetch on its own task | `fetch_poll.max_us` is 500 or more (one poll alone can explain a p99 wait), or `fetch_poll_total_us` is over 1 % of the run's wall time |
| R4 | Deliver a block's first shred at once (`dup_hold` default 0) | `first_copies_differing` is 0 over run A, or under 0.5 % of the blocks sealed after catch-up |
| R5 | Nothing about the hold | R4's condition fails: then the section says how often copies differ and what differs, and the hold stays |

If neither `shred_parse` nor `shred_handover` nor `fetch_poll` explains `shred_queue` at p99 (their p99 values are each under a quarter of it), say so plainly; the remaining candidate is the wake of the loop's task and it is not chased in this plan.

- [ ] **Step 4: Commit.** `git commit --no-gpg-sign -m "bench(source): shred frame parse; docs(audit): run A and the decisions"` (two commits if the frames and the document are easier to review apart).

---

### Task 4: The changes the rules allow

**Files:**
- Modify: `crates/risex-source/src/shred/stream.rs` (R1, R2, R4), `crates/risex-source/src/shred/wire.rs` (R2)
- Modify: `bin/risex-indexer/src/follow.rs` (R3), `bin/risex-indexer/src/main.rs` (R2, R4: what `run` and `follow` pass)
- Test: the `tests` module of `stream.rs` (Task 1), `bin/risex-indexer/tests/follow.rs`, `tests/run.rs`

**Interfaces** (each only if its rule fired):
- R1: `Feed::on_text` deserializes `Frame` once. Classification is unchanged: an `error` member counts `rpc_errors`; no `params` is ignored; a text that is not JSON, or a `params.result` that is not a shred, counts `malformed`.
- R2: `StreamConfig` gains `pub skip_state_changes: bool` (default `false`; `run` and `follow` set `true`, `tail` leaves it). A private `ShredNoState` in `stream.rs` reads the same fields with `state_changes: IgnoredAny` and converts into a `Shred` with an empty map.
- R3: `drive` requires `B: BlockSource + Send + 'static` and keeps the fetch as a `tokio::task::JoinHandle<(B, Block)>`; the handle is aborted when `drive` returns for any reason, and a `JoinError` that is a panic becomes `drive`'s error. `fetch_poll` then measures the poll of the handle (expected: microseconds).
- R4: `StreamConfig::new` sets `dup_hold` to `Duration::ZERO`. The field and the hold code stay, with a comment naming run A's count, so the hold can be set again from configuration.

- [ ] **Step 1: Write the failing tests** for the rules that fired:

```rust
// R1 (Review Focus 3): the three non-shred frames, and a shred frame, classified as before.
#[tokio::test]
async fn frames_are_classified_as_before_the_single_pass() {
    // subscribe ack {"jsonrpc":"2.0","id":1,"result":"0x1"}: ignored, malformed stays 0
    // {"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"x"}}: rpc_errors == 1
    // {"jsonrpc":"2.0","method":"eth_subscription","params":{"result":{"blockNumber":"zz"}}}: malformed == 1
    // "not json": malformed == 2
    // a recorded shred frame: delivered, equal to what the two-pass parse gave
}

// R2: with skip_state_changes the delivered shred equals the full one except that state_changes is empty.

// R3 (Review Focus 4)
#[tokio::test]
async fn the_fetch_task_ends_with_the_run() {
    // A sealed source that never answers and sets a flag in its Drop. Stop the run with `stop` then `hurry`.
    // After drive returns, the flag is set.
}

#[tokio::test]
async fn a_panic_in_the_sealed_source_is_an_error_not_a_hang() {
    // A sealed source whose `block` panics. drive returns Err within the test's timeout.
}

// R4 (Review Focus 5), in tests/run.rs
#[tokio::test]
async fn a_first_shred_replaced_by_a_differing_copy_rolls_back_and_ends_equal() {
    // Stream (hold 0): (N,0) with a transaction the sealed block does not hold; then the sealed block.
    assert_eq!(report.stats.rollbacks, 1);
    assert!(report.states_equal);
    assert_eq!(report.reducer_errors, 0);
}
```

- [ ] **Step 2: Run them.** Expected: each fails for the missing change (R1's passes on classification and fails only if the implementation is wrong: write it first and keep it as the regression test).
- [ ] **Step 3: Implement** R1, then each other rule that fired, one commit per rule:
  - `perf(source): parse a shred frame in one pass`
  - `perf(source): skip state changes the indexer does not read`
  - `perf(indexer): fetch sealed blocks on their own task`
  - `perf(source): deliver a block's first shred at once`
- [ ] **Step 4: Run the suite.** `rtk cargo test --workspace`; clippy. Expected: all pass, clean.

---

### Task 5: Mainnet run B and the comparison

**Files:**
- Modify: `docs/audit/2026-11-first-shred-and-queue.md` (sections 3 to 6)
- Modify: `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (the stream's hold, where the sealed fetch runs, the new report fields)

- [ ] **Step 1: Run B.** From a snapshot (run A's end snapshot if it is still close to the tip, else a fresh bootstrap): 30 minutes after `caught up`, SIGTERM. Expected: exit 0, 0 reducer errors, `states_equal` true, stream not starved.
- [ ] **Step 2: Check correctness again.** A fresh `risex-audit bootstrap` at run B's end block and `risex-audit diff-snapshots` against run B's end snapshot. Expected: 0 different. (The hold and the fetch task change what pending sees and when; the sealed state must not notice.)
- [ ] **Step 3: Write sections 3 to 6:**
  3. Run B's conditions and latency table beside run A's and plan 10's, same columns. State the activity of each (transactions per second, stream MB/s): a comparison across runs is only as good as that.
  4. Per rule: the number before and after. For R4: `shred_queue_first` p50, p90, p99, and the rollback rate (rollbacks per sealed block) of A and B; a higher rate in B is reported with its cause from the log.
  5. Disconnects: every one in runs A and B with its `bytes`, and whether they sit near 2^31. Observation only.
  6. What is still not explained or not measured, and the next ranked list.
- [ ] **Step 4: Commit.** `git commit --no-gpg-sign -m "docs(audit): the first shred and the queue stage after the changes"`

## Not in this plan

- Incremental views, an undo journal, any change to the reducer or the orderer.
- Acting on the 2^31 disconnect: it is only observed here.
- Compression or another transport for the shred stream; a host near the sequencer.
- Export to Tempo or Prometheus.
