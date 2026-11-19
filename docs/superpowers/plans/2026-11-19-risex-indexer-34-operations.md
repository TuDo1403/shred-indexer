# Operations (convergence phase 6) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The indexer can be run as a service by someone who did not write it: its numbers and its health are readable while it runs, it ships as an image with a dashboard and alerts, and there is a run book.

**Architecture:** The service already counts everything; most of it only reaches a log line every 60 s and a report at exit. A shared `Status` value collects what is already in atomics and, at the status tick the pending thread already has, a copy of what only that thread owns. A small listener on the main runtime renders it as Prometheus text and a health verdict. Nothing is added per shred or per transaction. Packaging is a Dockerfile, a compose file with Prometheus and Grafana provisioned from files in the repository, and one environment file per deployment.

**Tech Stack:** Rust 1.96, tokio (`net` is already enabled through the stream), Prometheus text format written by hand, Docker and compose, Grafana provisioning files.

**Spec:** `docs/superpowers/specs/2026-11-17-convergence-design.md` (section 3 rules; phase 6 row at line 157).

## Global Constraints

- Nothing new per shred, per transaction or per seal on the pending thread. The only addition there is at the existing status tick (`bin/risex-indexer/src/drive.rs:109-110`), and only when `--metrics` is given.
- With `--metrics` absent the service behaves exactly as today: same log lines, same report, same exit codes. `alloc-count` equal to `origin/main`; any commit touching `crates/*/src` or `bin/*/src` states the before and after.
- No new dependency in `Cargo.lock`. No HTTP framework and no metrics crate: the listener answers `GET` on a `tokio::net::TcpListener`, and the text format is written by hand. `tracing-subscriber`'s `json` feature would bring a new crate and is out.
- The listener is a trust boundary: default bind `127.0.0.1`; a request is read with a size cap of 4,096 bytes and a 2 s timeout; anything but `GET /metrics`, `GET /healthz` gets 404 or 400 and the connection is closed; no request can make the process allocate without bound, block a runtime worker, or stop the run. At most 16 connections are served at once; more are dropped.
- Metric names are an interface: a test lists every name and type, so a rename is deliberate. Names follow `shred_indexer_<what>_<unit>` with `_total` for counters.
- No invented chain data. Only `config/mainnet.toml` exists; no testnet or staging addresses are written. Other environments get a template and instructions.
- Source lines are a ratchet: a rise needs `Lines-Added: <n> <reason>` with the true number (the spec expects about +250; this plan expects about +400).
- Existing tests are not changed, weakened or removed.
- CI runs `typos`, `cargo machete`, `cargo deny`, a doc build with warnings as errors.
- Commits: Conventional Commits, first line at most 100 characters (count it), unsigned, no attribution lines, new commits only, no history rewriting of any kind, never `.serena/`. No push, merge or pull request without the owner. Install nothing; Docker 29 is present on this machine and may be used to build and run locally; no image is pushed anywhere. `data/mainnet` is never written.
- Out of scope, decided: JSON log output; a licence file (the owner's choice); the conservation residual (it needs a chain read per check and belongs to the consumer feed's projector); a fast check of account equity (see Task 4 for the slow one); pruning code (Task 7 measures and proposes only); a live latency round (needs a quiet host); testnet, staging and shadow deployments beyond the template; Tempo traces.

## Review Focus

1. A slow or hostile client on the metrics port: a connection that sends nothing, sends one byte per second, sends 10 MB, or opens 10,000 connections. The run must not notice. Each is a test.
2. The status copy made at the tick holding a lock the listener also takes: the pending thread must never wait on the listener. The copy is built outside the lock and swapped in; the test holds the reader's lock for a second and asserts the tick did not wait.
3. A health verdict that says healthy while the run is condemned, stopped, or the monitor is dead, or says unhealthy during a normal catch-up at start. Each state is a test.
4. A counter that goes backwards across a scrape (a `store` of a smaller value, a reset at reconnect such as `connection_bytes`): exposed as a gauge, not a counter.
5. An alert that fires on every restart or during every catch-up, so nobody trusts it. Each rule has a `for:` duration and the write-up says what a normal start looks like on each.

---

### Task 0: Baseline

- [ ] `alloc-count`, the test name list and `scripts/check-loc.sh` table from `origin/main`; the exact status line of one short `run` against the recorded fixtures (so Task 1 can show it unchanged).

### Task 1: A status value readable while the run goes on

**Files:** Create `bin/risex-indexer/src/status.rs`; modify `drive.rs` (the tick), `pending.rs` (the `extra` closure), `run.rs`, `main.rs`, `drive/fetch.rs` (expose the `FetchStats` handle), `lib.rs`. Test: `bin/risex-indexer/tests/status.rs`.

```rust
/// What the run knows about itself, readable from another task. Built from handles that are already shared
/// and from one copy the pending thread makes at its status tick.
pub struct Status { /* Arc handles: StreamStats, Progress, LogStats source, monitor Live, FetchStats; ticked: Mutex<Arc<Ticked>> ; started: Instant */ }
/// Owned by the pending thread; copied at the tick.
pub struct Ticked {
    pub at: Instant, pub blocks: u64, pub pending_tip: u64, pub next_sealed: u64,
    pub orderer: risex_order::Stats, pub stream_gaps: u64, pub seconds_since_shred: u64,
    pub sealed_backlog: usize, pub sealed_backlog_max: usize,
    pub receipts_since_shreds: u64, pub pending_errors: u64,
    pub applied: Histogram,              // shred_to_applied, cumulative
    pub markets: u32, pub markets_without_mark: u32,   // Task 4
    pub monitor_dead: Option<usize>,
}
impl Status { pub fn tick(&self, t: Ticked); pub fn read(&self) -> Snapshot; }
```

- [ ] Test first: a `Status` whose reader holds the `ticked` lock for 1 s; `tick` returns in under 50 ms (it builds the `Arc<Ticked>` first and only swaps a pointer under the lock, or uses `try_lock` and skips the tick: pick one, state it).
- [ ] The tick: when a `Status` is present the interval is 5 s for the copy, and the existing log line stays at every twelfth tick (60 s) with the same fields in the same order. Without `--metrics` nothing changes and no `Ticked` is built.
- [ ] `Histogram` gets a read-only way to its buckets for Task 2: `pub fn buckets(&self) -> impl Iterator<Item = (u64 /* upper bound, µs */, u64 /* count */)>` in `crates/risex-monitor/src/latency.rs`, with a test that the counts sum to `count`.
- [ ] The run's status line under test is byte-equal to Task 0's (same fields, same order).
- [ ] Commit `feat(indexer): the run's counters are readable while it runs` with `Lines-Added`.

### Task 2: The metrics text

**Files:** Create `bin/risex-indexer/src/metrics.rs` (pure: `Snapshot -> String`). Test: `bin/risex-indexer/tests/metrics.rs`.

Metrics (counter unless said): stream `malformed`, `rpc_errors`, `first_copies`, `first_copies_differing`, gaps, `connection_bytes` (gauge), seconds since the last shred (gauge); orderer `shred_txs`, `seals_from_shreds`, `seals_from_receipts`, `rollbacks`, `completed_blocks`, `broken_blocks`, `timestamp_mismatches`; blocks sealed, `pending_tip`, `next_sealed`, `cleared` (gauges), `stopped` and `condemned` (gauges 0/1 with the block as a second gauge); sealed backlog and its maximum (gauges); fetch `timeouts`, `errors`, stalled seconds maximum (gauge); log `written`, `dropped`, `skipped_known`, `segments_sealed`, `gaps`, `failed`; monitor `queue_overflows`, `shard_overflows`, `shard_resets`, `suspect_periods`, dead (gauge 0/1); pending reducer errors; markets and markets without a mark (gauges); uptime seconds (gauge); a build info gauge with the package version and `CONTRACTS_TAG` as labels.

- [ ] `shred_indexer_shred_to_applied_seconds` as a Prometheus histogram: cumulative `le` buckets at powers of two from 8 µs to 4 s (the 256 internal buckets folded down), `_sum` omitted is not allowed by the format, so keep a running sum of microseconds in `Histogram` only if it already has one; otherwise expose `_count` and buckets and say in the HELP line that the sum is not kept (check what Prometheus requires: `_sum` and `_count` are expected; if `Histogram` has no sum, add a `sum_us: u64` field updated in `record`, one add per sample, and state its cost on the gate).
- [ ] Tests: the output parses line by line as the text format (name, optional labels, value; `# HELP` and `# TYPE` before each family; no duplicate family); a table test lists every metric name and type; bucket counts are non-decreasing and the last equals `_count`; a `Snapshot` with every field zero renders.
- [ ] Commit `feat(indexer): the status as Prometheus text`.

### Task 3: Health, and the listener

**Files:** Create `bin/risex-indexer/src/serve.rs`; modify `main.rs` (`RunArgs`: `--metrics <addr>`, optional; `--health-shred-silence <seconds>`, default 30), `status.rs` (the verdict). Test: `bin/risex-indexer/tests/serve.rs`.

```rust
pub enum Health { Ok, Starting { behind: u64 }, Unhealthy(Vec<&'static str>) }
impl Snapshot { pub fn health(&self, limits: &Limits) -> Health; }
pub async fn serve(listener: TcpListener, status: Arc<Status>, limits: Limits, stop: impl Future<Output = ()>);
```

Unhealthy when any holds: stopped; condemned; a monitor shard dead; the event log failed; no tick for 30 s (the pending thread is stuck); no shred for the silence limit while sealed blocks advance; the sealed fetch stalled over 60 s. Starting (still 200) while the run is in catch-up from an old snapshot. `/healthz` answers 200 with `ok` or `starting`, 503 with the reasons one per line.

- [ ] Health tests, one per state, on built `Snapshot`s: healthy; catch-up is `Starting`; each unhealthy reason alone; two reasons together list both.
- [ ] Listener tests on `127.0.0.1:0`: `GET /metrics` 200 with `text/plain; version=0.0.4`; `GET /healthz` 200 and 503; another path 404; a `POST` 405; a request of 10 MB is cut at 4,096 bytes and closed; a client that sends nothing is closed at 2 s; 100 idle connections do not stop a 101st real one beyond the cap's wait, and none of this delays `Status::tick` (measured in the test).
- [ ] The listener is spawned in `main.rs::run` on the main runtime, bound before the run starts (a bind failure is an error at start, not a warning), and ends with the run's stop. It is not started for `follow`, `backfill`, `index`.
- [ ] Commit `feat(indexer): a metrics and health endpoint, off unless asked for` with `Lines-Added`.

### Task 4: Two of the owner's three invariants

"Oracle down", "equity never below zero", "conservation residual" (out of scope, see Global Constraints).

**Files:** Modify `bin/risex-indexer/src/pending.rs` (the `extra` path feeding `Ticked`), `bin/risex-indexer/src/sealed/snapshots.rs`, `status.rs`, `metrics.rs`. Tests beside.

- [ ] Oracle: at the tick, on the pending state, count seeded markets and those whose `State::prices(market)` is `None`. A loop over the markets (tens), every 5 s. Gauges `markets` and `markets_without_mark`. Test: a state with one market whose feeds are older than their maximum age counts 1.
- [ ] Equity: the sealed side already clones the state for the periodic snapshot and writes it on the blocking pool (`sealed/snapshots.rs:29-57`). In that same blocking task, on that same clone, run `risex_views::sweep` and count accounts whose `Balances.collateral` is below zero and accounts whose verdict is `Unknown`; store both and the block in atomics on `Status`. Gauges `accounts_negative_collateral`, `accounts_unknown`, `accounts_checked_block`. This is as old as the last periodic snapshot (every `--snapshot-every` blocks) and costs nothing on either loop; say so in the HELP text and the run book. Test: a state with one account below zero counts 1; the snapshot written is byte-equal to one written without the count.
- [ ] `alloc-count` equal (the gate's cases do not run the snapshot path; state that, and time the snapshot task before and after on the replay fixture).
- [ ] Commit `feat(indexer): markets without a mark and accounts below zero as gauges`.

### Task 5: What an operator cannot see today

**Files:** Modify `bin/risex-indexer/src/{main,run,pending}.rs`. Tests in `tests/run.rs` style (new tests only).

- [ ] A dead monitor shard is logged where it is detected: `error!("monitor shard {shard} ended: its verdicts stopped")` at the detection in `pending.rs` (today it is only the run's error text).
- [ ] The run's report is also written to `--out/report.json`, at the end and also when the run ends in an error after it started (with what is known: the sealed side's report so far and an `error` field). Today an error prints no report. Stdout output is unchanged.
- [ ] `bin/risex-indexer/DESIGN.md` lines that no longer match the code (`:140` pending reducer errors are logged at warn; `:167`, `:264-265` `cleared` does not advance after a cause under `continue`): corrected.
- [ ] Commit `fix(indexer): a dead shard is logged and an ended run always leaves its report`.

### Task 6: Image, compose, dashboard, alerts

**Files:** Create `Dockerfile`, `.dockerignore`, `deploy/compose.yaml`, `deploy/env/mainnet.env`, `deploy/env/example.env`, `deploy/prometheus/prometheus.yml`, `deploy/prometheus/alerts.yml`, `deploy/grafana/provisioning/{datasources,dashboards}/*.yaml`, `deploy/grafana/dashboards/shred-indexer.json`.

- [ ] `Dockerfile`: two stages. Build: `rust:1.96-bookworm` with `clang`, `libclang-dev`, `cmake`; `cargo build --release --locked -p risex-indexer -p risex-audit`. Run: `debian:bookworm-slim` with `ca-certificates`, a non-root user, both binaries, `config/` and `audit/roots.toml`, `audit/layout/`; `ENTRYPOINT ["shred-indexer"]`; a `HEALTHCHECK` is left to compose. `.dockerignore` keeps `target/`, `data/`, `.git`, `docs/`, `fixtures/` out.
- [ ] `deploy/compose.yaml`: the indexer (command built from the env file: `run --config ... --ws ... --rpc ... --log /data/log --out-snapshot /data/state.snap --out /data/out --monitor --monitor-out /data/out/verdicts.jsonl --metrics 0.0.0.0:9184 ...`), one named volume for `/data`, a healthcheck on `/healthz`, `stop_grace_period: 90s` (the drain is up to 60 s), `restart: on-failure` with exit code 2 excluded in words in the run book (a stop on a cause must not restart into the same cause: use `restart: "no"` and say why); Prometheus scraping the indexer every 5 s; Grafana with the datasource and the dashboard provisioned. The metrics port is published on localhost only.
- [ ] `deploy/env/mainnet.env`: the public mainnet URLs the docs already use, `config/mainnet.toml`, the data volume name. `deploy/env/example.env`: every variable with a comment; the head of the file lists what a new environment needs (a config file with its chain id and addresses, `versions.toml` entries, roots and layout for its contracts version, its URLs, its own volume), and says none exists yet for testnet, staging or shadow.
- [ ] `alerts.yml`, each with `for:` and a one-line description of what to do: health endpoint down or unhealthy 1 m; no shred for 30 s while blocks seal; stream disconnect rate; rollbacks over a rate; stopped; condemned; sealed backlog over half the queue 2 m; sealed fetch errors rate; event log dropped or failed; snapshot failures; monitor overflow or reset rate; monitor dead; markets without a mark over 0 for 1 m; accounts with negative collateral over 0; the equity check older than 30 m.
- [ ] Dashboard: rows for the stream, the orderer (seals from shreds against receipts, rollbacks), latency (shred to applied p50, p99 by `histogram_quantile` over `rate`), the sealed side, the event log, the monitor, the invariants. Every panel's query uses a metric the name test of Task 2 lists (a script or test greps the dashboard and the rules for metric names and fails on one that does not exist).
- [ ] Local proof with Docker: `docker build` succeeds (record the time and the image size); `docker compose --env-file deploy/env/mainnet.env config` is valid; `promtool check rules` and `check config` run from the Prometheus image against the two files. Bring the stack up against mainnet for 10 minutes only if a state snapshot to start from is available as a copy (never `data/mainnet` itself); if not, say so and stop at the build and config checks.
- [ ] Commit `build: an image, a compose stack, a dashboard and alert rules`.

### Task 7: Run book and README

**Files:** Create `docs/operations.md`; modify `README.md` (a "Run" section pointing to it), `docs/architecture.md` section 11 (what is now built).

- [ ] `docs/operations.md`: first start (bootstrap with `risex-audit bootstrap`, its 15 to 25 minutes, the anchor, the run command); what must exist on disk; the data directory layout; the flags that matter; restart after a crash, after exit 2, after exit 3, after a condemnation under `--on-error continue` (from the code, not from the stale DESIGN lines); exit codes; the metrics, each with what a bad value means; the alerts, each with the first thing to check; the log lines to search for; log targets (the `risex_reducer` and `risex_monitor` targets since phase 4); how to add an environment; a contracts upgrade (an undecodable log stops the run; what to regenerate).
- [ ] Disk growth, measured not guessed: sizes of `segments/`, `snapshots/`, `anchors/`, `index/` per 1,000 blocks from the existing development log (read only), and what could be pruned safely by hand (which history snapshots, which anchors). No pruning code.
- [ ] Commit `docs: how to run, watch and restart the indexer`.

### Task 8: Proof and write-up

**Files:** Create `docs/audit/2026-11-operations.md`.

- [ ] `cargo fmt --all --check`, clippy with `-D warnings`, `cargo nextest run --workspace`, doc tests, doc build with warnings as errors, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main`, `scripts/check-file-length.sh`, the commit check.
- [ ] `alloc-count` through `scripts/check-gate.sh`; `risex-audit shadow` against `origin/main`: 0 different fields. A run over the recorded fixtures with and without `--metrics`: same final state, same report apart from nothing; the status line unchanged.
- [ ] One run with `--metrics` scraped every second by `curl` in a loop for its whole length, plus the hostile-client tests of Task 3 against the real binary: the run's result is unchanged.
- [ ] Write-up: every metric and where its number comes from; what health checks; what the two invariant gauges can and cannot see and how old they are; what was built but not run (the stack against mainnet, alerts firing for real); what is still not built (JSON logs, licence, pruning, the residual, other environments, a live latency round); the image size and build time.
- [ ] Fresh-context whole-branch review with the Review Focus list, then its fixes.
- [ ] Commit `docs(audit): the operations work and what was not run`.

## Expected gain

The numbers that today reach only a log line each minute and a report at exit are scrapeable every few seconds; a stuck, stopped or condemned run is visible to a health check within 30 s; the service starts from one compose command. No speed change is expected: nothing is added per shred, and the gate must show it.
