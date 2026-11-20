# The Consumer Feed, First Slice: a Shared-Memory Ring of the Monitor's Updates Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Another process on the same host can follow every update the liquidatable monitor publishes, hold every account's risk record in its own memory, and compute the same verdicts, without the indexer knowing it exists or ever waiting for it.

**Architecture:** A new library crate, `risex-feed`, holds the frame format, a single-writer ring in a memory-mapped file, a reader, and a mirror that feeds frames to the existing `Shard`. The monitor writes each update once into the ring at the one place every emission already passes on the pending thread. A small binary, `feed-watch`, is the first consumer.

**Tech Stack:** Rust 1.96, `memmap2` 0.9 (new; MIT OR Apache-2.0; its only dependency, `libc`, is already locked), `std::sync::atomic` over the mapping, `proptest` and `stateright` (dev, already in the tree).

**Spec:** `docs/superpowers/specs/2026-11-18-consumer-feed-design.md`, sections 3 to 5 and section 11 (the decisions for this slice).

## Global Constraints

- Without `--feed` the service is unchanged: same updates to the shards, same output, same report, same exit codes; `alloc-count` equal to `origin/main` on the ten existing cases and CI's instruction gate within its bound on them. The only cost allowed when the feed is off is one branch on an `Option` per update.
- With `--feed`: the writer never blocks, never allocates, never reads anything a reader wrote, and cannot fail the run. A problem with the ring after start (a frame too large) is counted and marked in the ring; it does not stop the indexer.
- All access to the mapped memory goes through `AtomicU64` (data words `Relaxed`, the published counter `Release` / `Acquire`), so two processes reading and writing the same words is defined behaviour. `unsafe` exists in exactly one module, `crates/risex-feed/src/map.rs`, to turn the mapping into `&[AtomicU64]`; each `unsafe` block has a `// SAFETY:` comment; the crate root has `#![deny(unsafe_code)]` with one `#[allow]` on that module.
- The format is an interface: little-endian, fixed layout written by hand, a version in the header; a reader refuses a version or a magic number it does not know. A golden-bytes test pins the encoding of each frame kind.
- A reader that attaches after the opening set has been overwritten, is lapped, or sees another run id returns an error and stops. No resync in this slice.
- Only the publisher's emission stream goes to the ring, each update once, in order: the start stream, then what passes `Fanout::send`. The per-shard recovery traffic (`recover`: `Reset` and `republish` for one shard) never does.
- Each behaviour starts with a failing test. No existing test is changed, weakened or removed (construction sites of `MonitorOptions` gain one field: that is the only edit allowed in existing test files).
- Source lines are a ratchet: every commit that raises `scripts/check-loc.sh` carries `Lines-Added: <n> <reason>` with the true number. Expect about +900.
- New crate and binary follow the house pattern: directory name equals package name, `publish.workspace = true`, `[lints] workspace = true`, a `DESIGN.md`, rows in `docs/architecture.md`, every public item documented (the doc build has warnings as errors).
- `memmap2` is the only new package in `Cargo.lock`. `cargo machete` and `cargo deny` run in CI: no unused dependency.
- Commits: Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines, new commits only, no history rewriting of any kind, never `.serena/`. No push, merge or pull request without the owner. Install nothing; Docker is present and may be used locally. `data/mainnet` is never written.
- Out of scope, decided: late join and resync (the snapshot service, next slice); the `Event`, `Level` and `Seal` message classes; the relay (WebSocket, gRPC); a wake-up call across processes (a reader spins or polls); removing the in-process shards; Windows.

## Review Focus

1. A torn read taken for a whole frame: the writer wraps and overwrites words while a reader copies them. The reader's check after the copy must make this impossible; the test is a writer at full speed with a checksum in every frame and readers of several speeds, plus a model of the rule.
2. A reader that is lapped and does not notice, so its mirror silently diverges. Every lapping path returns the error; no path resynchronises by guessing.
3. A ring file left by an earlier run: a reader must not attach to stale contents (the run id changes and the counter restarts), and the writer must not trust anything in an existing file.
4. A hostile or broken reader: it can only read. The file is opened read-only by readers; nothing a reader does can reach the writer. A truncated or resized file under the writer must not be undefined behaviour (the writer maps a file it created and sized, and holds it open; state in `DESIGN.md` what an operator must not do).
5. The union of per-shard streams used instead of the emission stream: the reader would see broadcasts N times and a recovery `Reset` that wipes it. The test runs 4 shards with a forced shard reset and compares the reader with the monitor.
6. A frame larger than the maximum (an account in more markets than the format allows): the writer writes a `Lost` marker instead, counts it, and every reader stops with an error rather than mirror a state missing an account.

---

### Task 0: Baseline, and the dependency

- [ ] `alloc-count`, the test name list, `scripts/check-loc.sh` table from `origin/main`.
- [ ] `cargo metadata` after adding `memmap2 = "0.9"` to `[workspace.dependencies]`: the only new package is `memmap2`; its licence is in `deny.toml:15-27`. Record in the ledger.

### Task 1: The frame format

**Files:** Create `crates/risex-feed/{Cargo.toml,DESIGN.md,src/lib.rs,src/frame.rs}`. Test: `crates/risex-feed/tests/frame.rs`. Dependencies: `alloy` (primitives), `risex-state`, `risex-views`.

```rust
/// What a frame carries: one update of the publisher's stream, or a marker of the feed itself.
pub enum Frame { Update(risex_views::Update), Commit { at: At, wall_ns: u64 }, Lost }
pub const MAX_LEGS: usize = 256;                 // 60 + 230 * 256 = 58,940 payload bytes
pub const MAX_FRAME: usize = 59_008;             // header + largest payload, rounded up to 8
pub fn encode(frame: &Frame, out: &mut [u64; MAX_FRAME / 8]) -> Result<usize /* words */, TooLarge>;
pub fn decode(words: &[u64]) -> Result<Frame, Malformed>;
```

Layout: frame header one word (`len_words: u32`, `kind: u8`, three zero bytes); payload little-endian, `Option` and `Result` as a tag byte and full width, fields in declaration order (`RiskRecord`: user, address, active, stored, leg count as `u16`, legs; `Leg`: market, margin mode, input tag, `LegInput`: `Position`, pnl, buy, sell, order notional, `Gaps`; `MarketRow`: market, mark, accumulated funding, maintenance factor, has book). `Update::Commit` is not written as an `Update`: the writer turns it into `Frame::Commit` with the position and the wall clock.

- [ ] Property test (proptest): `decode(encode(f)) == f` over generated frames with 0 to 256 legs and every `Option` / `Result` / enum arm; a strategy counter asserts each `Unknown` variant, both margin modes and each frame kind occurred.
- [ ] Golden test: one fixed frame of each kind against committed bytes (hex in the test), so a change of layout is deliberate.
- [ ] `encode` of a record with 257 legs is `TooLarge`. `decode` of arbitrary words never panics; of a valid frame with one bit flipped is `Malformed` or a frame that re-encodes to those words.
- [ ] `encode` allocates nothing (asserted with the counting allocator pattern of `crates/risex-gate/src/count.rs`, in a test of its own process, or by encoding into the fixed array only: state which).
- [ ] Commit `feat(feed): the frame format of the monitor's updates` with `Lines-Added`.

### Task 2: The ring

**Files:** Create `crates/risex-feed/src/{map.rs,ring.rs}`. Tests: `crates/risex-feed/tests/ring.rs`, `tests/ring_model.rs` (dev-dependencies `proptest`, `stateright`, `tempfile`).

Header (words): magic `b"RISEFEED"`, version 1, capacity in words (a power of two), run id (random at creation), then on its own cache line `written: AtomicU64`, the count of data words ever written. Data: `capacity` words. A frame never straddles the end as a split: the writer pads to the end with a zero-length filler frame and starts at word 0 (so a frame is always contiguous).

```rust
pub struct Writer { /* map, capacity, written (local copy) */ }
impl Writer {
    /// Creates or replaces the file at `path`, sized for `capacity_bytes` (rounded up to a power of two, at least 4 * MAX_FRAME).
    pub fn create(path: &Path, capacity_bytes: u64) -> io::Result<Self>;
    pub fn push(&mut self, frame: &Frame) -> Pushed;   // never blocks, never allocates
    pub fn written_words(&self) -> u64;
}
pub enum Pushed { Written, TooLarge /* a Lost frame was written instead */ }

pub struct Reader { /* map (read-only), run id, position */ }
pub enum ReadError { Lapped { at: u64, written: u64 }, TooLate, OtherRun, Malformed, Lost, Io(io::Error) }
impl Reader {
    /// Attaches at the first frame. `TooLate` if the opening frames are already overwritten.
    pub fn open(path: &Path) -> Result<Self, ReadError>;
    /// The next frame, or `None` when the reader has caught up.
    pub fn next(&mut self, scratch: &mut Vec<u64>) -> Result<Option<Frame>, ReadError>;
}
```

The rule. Writer: store the frame's words, then `written.store(new, Release)`. It writes at most `MAX_FRAME / 8` words past the published counter. Reader at position `p`: load `w0 = written` (`Acquire`); if `w0 == p` nothing is new; if `w0 - p > capacity - MAX_FRAME/8` it is lapped; copy the header word and then the frame's words; load `w1`; if `w1 - p > capacity - MAX_FRAME/8` discard and it is lapped; else the copy is whole. Run id is checked on every `next` that finds something new.

- [ ] Tests first: write then read back n frames; a wrap at every offset (frames of every length around the end); a reader opened before any write gets `None`; `TooLate` once `written > capacity - MAX_FRAME/8`; a file from an earlier run reopened by a new `Writer` has a new run id and an old `Reader` gets `OtherRun`; a reader of a file with a wrong magic or version errors; `TooLarge` leaves a `Lost` frame that a reader returns as `ReadError::Lost`.
- [ ] Concurrency test: one writer thread pushing frames whose payload carries a running checksum, as fast as it can, 2 s; readers that spin, that sleep 1 ms every frame, that sleep 50 ms every 1,000 frames: every frame a reader returns is whole and in order, and a reader that falls behind gets `Lapped` (asserted to occur for the slow one, and not for the spinner unless the machine stalls it: record what happened).
- [ ] Model (`stateright`): a ring of 8 words, frames of 1 to 3 words, a writer and a reader interleaved at every word store and load; property: `next` never returns a frame the writer did not write whole. A variant with the second check removed must fail (kept as a test that asserts the checker finds a counterexample).
- [ ] `map.rs`: the only `unsafe`. The mapping is created by the writer with `set_len` then `MmapMut`; a reader maps read-only. State in the SAFETY comments why `&[AtomicU64]` over a shared mapping is sound (alignment of the mapping, length a multiple of 8, the file is not truncated while mapped because the writer holds it and readers map it read-only; what happens if an operator truncates it: a bus error, documented).
- [ ] Commit `feat(feed): a single-writer ring in a mapped file, and a reader that knows when it is lapped` with `Lines-Added`.

### Task 3: The mirror

**Files:** Create `crates/risex-feed/src/mirror.rs`; modify `crates/risex-views/src/shard.rs` (two read accessors). Tests: `crates/risex-feed/tests/mirror.rs`, `crates/risex-views/tests/` for the accessors.

```rust
// risex-views, Shard:
pub fn record(&self, user: u32) -> Option<&RiskRecord>;
pub fn row(&self, market: u16) -> Option<&MarketRow>;

// risex-feed:
pub struct Mirror { /* reader, shard: Shard, scratch, changes */ }
pub enum Step<'a> { Idle, Applied, Committed { at: At, wall_ns: u64, changes: &'a [Change] } }
impl Mirror {
    pub fn open(path: &Path, wake: bool) -> Result<Self, ReadError>;
    pub fn step(&mut self) -> Result<Step<'_>, ReadError>;
    pub fn shard(&self) -> &Shard;
}
```

- [ ] Accessor tests in `risex-views` (a record set then read back; a market row; unknown ids are `None`).
- [ ] Mirror test: a `Publisher` and an in-process `Shard` driven over the replay fixture (`risex_testkit::replay_fixture`), every emission also pushed to a ring; a `Mirror` stepped to idle after every block: `mirror.shard().units()` equals the in-process shard's, and the changes of each commit are equal. The first commit of the opening set reports every unhealthy unit, as a fresh shard does.
- [ ] Commit `feat(feed): a mirror that applies the ring to a shard` with `Lines-Added`.

### Task 4: The monitor writes the ring

**Files:** Modify `crates/risex-monitor/src/{monitor.rs,monitor/runner.rs}`, `crates/risex-monitor/Cargo.toml`, `bin/risex-indexer/src/main.rs` (`--feed <path>`, `--feed-size <bytes>`, default 64 MiB, both `requires = "monitor"`), the `MonitorOptions` construction sites (one new field, `feed: Option<(PathBuf, u64)>`). Tests: `crates/risex-monitor/tests/feed.rs`, `bin/risex-indexer/tests/feed.rs`.

- [ ] Tests first, in `risex-monitor`: a `Monitor` with a feed over the replay fixture, at 1, 2 and 4 shards, wake on and off, with a rollback every n blocks (the `monitor_log.rs` injection pattern, copied into this new test, not changed there): after every block a `Mirror` stepped to idle has units equal to `Monitor::units()`. With 4 shards and a shard forced behind and reset (`shard_hold`): still equal (Review Focus 5). A record of 300 legs pushed through the fan-out: the run goes on, `feed_lost` is 1, the mirror returns `ReadError::Lost`.
- [ ] The writer lives in the `Monitor`; it is created in `Monitor::start` before the start publish (a failure to create the file is an error at start). The start stream is written from the start closure, each emission once, before routing. After that, `Fanout::send` writes each update once before routing (`Fanout` borrows the writer with the runners). `Update::Commit` becomes `Frame::Commit { at: fanout.at, wall_ns }` with one `SystemTime::now()` per commit. `recover` writes nothing.
- [ ] Counters on `Live`: `feed_frames`, `feed_words`, `feed_lost`; in `MonitorReport`; in the status line only when a feed is on (so the line without a feed is byte-equal to today's: the existing test of that must still pass).
- [ ] Without a feed: the existing suite passes unchanged and `alloc-count` on the ten cases is equal.
- [ ] Commit `feat(monitor): every update is also written to the feed, when one is asked for` with `Lines-Added`.

### Task 5: Metrics and the gate

**Files:** Modify `bin/risex-indexer/src/{status.rs,metrics.rs}`, `bin/risex-indexer/tests/metrics.rs` (the name list gains three), `docs/operations.md`, `crates/risex-gate/{src/lib.rs,benches/instructions.rs,tests/cases.rs,DESIGN.md}`, `scripts/gate-thresholds.json`, and the "ten cases" mentions (`docs/architecture.md`, `docs/benchmarking.md`, the gate's `Cargo.toml` description).

- [ ] `shred_indexer_feed_frames_total`, `shred_indexer_feed_words_total`, `shred_indexer_feed_lost_total`; `scripts/check-metrics.sh` passes.
- [ ] Gate case `feed_write`: `monitor_replay` with every emission also pushed to a `Writer` on a file under `std::env::temp_dir()` named with the process id (the gate has no `tempfile`; remove the file in the case's end). Gate case `feed_read`: a ring filled in setup by that replay, the run steps a `Mirror` to the end. Both run on the calling thread.
- [ ] Record: `feed_write` against `monitor_replay` in allocations (expected equal: the writer allocates nothing) and, in CI, instructions: the difference is the writer's cost per pass. `feed_read` allocations.
- [ ] `tests/cases.rs` count 10 to 12; thresholds entries for the two; they are new cases, which the gate passes as "new".
- [ ] Commit `test(gate): the cost of writing and of reading the feed` and `feat(indexer): the feed's counters as metrics`.

### Task 6: The first consumer

**Files:** Create `bin/risex-watch/{Cargo.toml,DESIGN.md,src/main.rs,src/watch.rs}` with `[[bin]] name = "feed-watch"`. Tests: `bin/risex-watch/tests/watch.rs`.

`feed-watch --feed <path> [--spin | --poll-us <n>, default 200] [--out <file>]`: follows the ring and writes one JSON line per change at each commit: `{"at":{"block","tx"},"user","address","market","verdict","balance","margin","lag_us"}` for a unit whose verdict changed (from the shard's `Change`s), and `{"at",...,"user","address","market","below_zero":true|false}` when an account's Cross balance or an Isolated position's balance crosses zero. `lag_us` is the reader's wall clock minus the commit's `wall_ns`.

Below zero is computed in `watch.rs` (pure): after each commit, for every account that had a record in the commit and every account currently in `shard.units()`, `risex_views::verdicts(record, table, ..)` gives each unit's balance; a set of (user, market) below zero is kept and its transitions are the lines. (A healthy account cannot be below zero, and an unhealthy one is in `units()`, so a mark move that takes an account below zero is seen.)

- [ ] Tests first, on `watch.rs` with built records and rows: a unit that turns liquidatable gives one line; a balance that crosses below zero by a mark move with no record gives a line; back above gives a line; nothing changes gives nothing.
- [ ] A process test: the test writes a ring with a `Publisher` over the fixture, runs the built `feed-watch` (`env!("CARGO_BIN_EXE_feed-watch")`) against it with `--poll-us`, ends the ring with a stop file or a line count, and compares the verdict lines with the in-process shard's changes.
- [ ] Exit codes: 0 on a clean end (the writer's run ended: detect by a `--until-idle-ms` test flag or a signal; state which), 1 on `Lapped`, `TooLate`, `OtherRun`, `Lost`, `Malformed`, each with a one-line reason on stderr.
- [ ] Commit `feat(watch): a consumer that reports health changes and accounts below zero from the feed` with `Lines-Added`.

### Task 7: Packaging and documents

**Files:** Modify `Dockerfile` (build and copy `feed-watch`), `deploy/compose.yaml` (a tmpfs volume `feed` mounted in the indexer and in a new `watch` service; `--feed=/feed/updates.ring`), `deploy/env/{mainnet,example}.env`, `docs/operations.md`, `docs/architecture.md`, `crates/risex-monitor/DESIGN.md`, `bin/risex-indexer/DESIGN.md`, the spec's section 11 (mark what is built).

- [ ] `crates/risex-feed/DESIGN.md`: the format, the rule and why it is sound, what a reader may assume, what an operator must not do (truncate or replace the file under a running writer; put it on a network file system), sizing (bytes per second seen on the mainnet replay and so how many seconds of history 64 MiB holds).
- [ ] `docs/operations.md`: the flag, the counters, how to run `feed-watch`, what its exit codes mean, that a reader must start with the indexer in this slice.
- [ ] `docker build` succeeds; `docker compose config` valid. Bring the two containers up only if a snapshot copy is available to start from; otherwise stop at the build and say so.
- [ ] Commit `build: the feed volume and the watch service` and `docs: the feed and its first reader`.

### Task 8: Proof and write-up

**Files:** Create `docs/audit/2026-11-feed-ring.md`.

- [ ] `cargo fmt --all --check`, clippy with `-D warnings`, `cargo nextest run --workspace` (time recorded; under 3 minutes), doc tests, doc build with warnings as errors, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-file-length.sh`, `scripts/check-metrics.sh`, the commit check.
- [ ] `alloc-count` through `scripts/check-gate.sh`: the ten old cases ok, the two new ones reported. `risex-audit shadow` against `origin/main`: 0 different fields.
- [ ] The mainnet proof, if the data is present (a copy): the `monitor_log.rs` range of earlier phases (27,052,810 to 27,065,178, with rollbacks) at 1, 2 and 4 shards with a feed, a `Mirror` compared with `Monitor::units()` after every block: 0 differences. Record frames and bytes per block and per second, the largest frame, and the ring history that 64 MiB gives.
- [ ] Two processes for real: `shred-indexer run --monitor --feed` over a recorded range (or live for 10 minutes if a snapshot copy allows) with `feed-watch --spin` and `feed-watch --poll-us 200` beside it: their verdict lines equal `--monitor-out`'s; `lag_us` p50, p99 and maximum for each, with the machine's load at the time stated. This is a first look, not the latency acceptance.
- [ ] Write-up: what is published and what is not; the rule and its tests and model; the writer's cost (allocations now, instructions when CI runs); the reader's lag as first seen; every limit of this slice; **what is not shown**: the live cost of the writer on the pending thread, which needs `scripts/live-compare.sh` on a quiet host, ring on against ring off.
- [ ] Fresh-context whole-branch review with the Review Focus list, then its fixes.
- [ ] Commit `docs(audit): the feed's first slice, what it costs and what is not yet shown`.

## Expected gain

A consumer on the same host learns of a health change a few microseconds after the in-process monitor does (the gap is the reader's wake-up, to be measured), with every account's record in its own memory, and adding a second or a tenth consumer costs the indexer nothing. The writer's cost on the pending thread is expected to be a copy per update with no allocation; that is a claim for the gate and, later, for a live comparison to confirm or refute.
