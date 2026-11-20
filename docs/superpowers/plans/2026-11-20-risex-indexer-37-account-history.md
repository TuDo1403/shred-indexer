# Account History API Implementation Plan (plan 37)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A read-only HTTP service that answers, for audit: every transaction an account took part in, what each of those transactions did, and what the account's state was at any sealed block or after any transaction, from the event log, the index store and the state engine, exactly or not at all.

**Architecture:** This revises plan 21 (`docs/superpowers/plans/2026-11-15-risex-indexer-21-api.md`, on hold), narrowed to account history and brought up to today's code. A new crate, `risex-api`, holds the read logic over three read-only handles (the log `Reader`, the index opened read-only, the state engine `History`); it has no HTTP in it. The HTTP side is a subcommand of the service binary, `shred-indexer api`, built on the hardened listener the operations work already has (`bin/risex-indexer/src/serve.rs`: request size cap, read timeout, connection cap), extended with a small router. Every answer says what block it is as of and what is covered; a question outside coverage is refused, never guessed.

**Tech Stack:** Rust 1.96, `risex-log`, `risex-index`, `risex-history`, `risex-views`, `risex-abi`, `tokio` (already in the tree). No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-13-history-design.md` sections 6.4 and 8; the endpoint semantics, error codes, cursor rules and Review Focus of plan 21, which this plan keeps except where it says otherwise; `docs/superpowers/specs/2026-11-18-consumer-feed-design.md` (account history is tier 2: sealed data, not the ring).

## What changed since plan 21, and what this plan decides

- **Narrowed.** Kept: `/healthz`, `/v1/status`, `/v1/accounts/{id}/txs`, `/v1/txs/{hash}`, `/v1/state/accounts/{id}`. Left for a statistics plan: `/v1/events` (logs of one kind over a range) and `/v1/state/markets/{market}`.
- **No `axum`.** Plan 21 added it; the operations work since built a listener by hand with the caps a network port needs, and the convergence rules ask that a dependency earn its place. Five `GET` routes with simple query values do not. (My call; if the routes grow past about ten, revisit.)
- **The binary is `shred-indexer`**, the reducer is `risex-reducer`, the monitor `risex-monitor`; the gates of the convergence program apply (`scripts/check-loc.sh`, `check-file-length.sh`, `check-metrics.sh`, `crates/risex-gate`, `typos`, `cargo machete`, `cargo deny`, a doc build with warnings as errors).
- **Coverage is still the caller's job in two index lookups.** `Index::account_txs` and `Index::tx_candidates` (`crates/risex-index/src/store.rs:474`, `:511`) answer what the store holds and leave coverage to the caller; `blocks_with` and `inexact` check it themselves. The read layer checks the `acct` and `txh` tables' coverage before using them (Task 1), and a test proves an uncovered range is refused.
- **Addresses from an anchor are still not learned** (plan 21 Task 1): the builder resolves an address only from a registration event in the log. Kept as Task 2.
- **Performance rules.** The service is a separate process that only reads files: it cannot slow the indexer's loop except through the machine (CPU, disk, page cache). The proof is a live run beside it against a control, as plan 21 says, plus the gate unchanged (nothing in the indexer changes).

## Global Constraints

- Read-only. No file is opened for writing, no chain call is made, and no request can change a file. The service works with the indexer and the index builder running, stopped or killed.
- Exact or refused: an answer comes only from ranges the log, the index table or the state engine covers; outside them the answer is `not_covered` with the ranges that are. Inside them it equals what `risex-audit` gives for the same question.
- Bounded work per request: page limit (default 50, at most 500), a cap on cold segments decompressed per request (default 4, then a partial page with a cursor), a request timeout (10 s), a cap on concurrent state replays (over it: `503` with `Retry-After`). Memory of the segment cache is bounded in bytes.
- The listener keeps the operations listener's protections: default bind `127.0.0.1`, request size cap, read timeout, connection cap, any other method or path refused; tested with the hostile clients the operations work used.
- No authentication, quotas, TLS or CORS: a reverse proxy does those.
- Each behaviour starts with a failing test. No existing test is changed or weakened.
- Source lines are a ratchet: commits that raise `scripts/check-loc.sh` carry `Lines-Added: <n> <reason>`.
- New crate follows the house pattern (`publish.workspace`, `[lints] workspace = true`, `DESIGN.md`, a row in `docs/architecture.md`, every public item documented).
- Commits: Conventional Commits, first line at most 100 characters, unsigned, no attribution lines, new commits only, no history rewriting, never `.serena/`. No push, merge or pull request without the owner. Install nothing; no `sudo`. `data/mainnet` is never written: build the index and serve from a copy (`data/api-work`).
- Out of scope: the newest seconds not yet sealed (pending data, which would come from `Event` frames on the feed later); websockets or push; the two endpoints left for statistics; analysis endpoints.

## The endpoints

As plan 21 "The endpoints", for the five kept: all `GET`, JSON; amounts and any integer that can pass 2^53 as decimal strings; `as_of { block, tx? }` on every answer; cursors are log positions (`block:tx`); a transaction's logs carry `log_index`, `address`, `name` (or `null` when the ABI does not decode it), `fields` when decoded, and raw `topics` and `data` always. Errors `400 bad_request`, `404 not_found` (with coverage), `404 not_covered` (with the first block outside and the covered ranges), `503 busy`, `504 timeout`.

`/v1/state/accounts/{id}?block&tx` answers `risex_views::account_view` as of the end of `block` (or after transaction `tx`), with the account's inexact marks from the index's `inex` table for that block.

## Review Focus

Plan 21's five, unchanged in substance: (1) the open segment's tail is part of every answer, and a page crossing from the tail into the index neither repeats nor skips, also when the segment seals between pages; (2) a cursor is a position, the next page starts strictly after it, and a cursor outside coverage is `not_covered`; (3) an address the index cannot resolve is `404 not_found` with its pending count, not an empty timeline; (4) state before an anchor, in a gap, at or after a stop, or past the head is `not_covered`; (5) a slow or huge request cannot hurt others or the machine. Added:

6. A table whose coverage is behind the log (the builder is catching up): an account's timeline answers only the covered part plus the tail, and says the gap, rather than returning a timeline with a hole that looks complete.

---

### Task 0: Baseline

- [ ] Test name list, `scripts/check-loc.sh` table, `alloc-count` from `origin/main`.
- [ ] Prepare `data/api-work`: segments linked, anchors, snapshots and `coverage.json` copied from `data/mainnet`; `shred-indexer index --log data/api-work --once`; record `risex-audit index stat` (coverage per table, pending address entries).

### Task 1: Coverage in the two index lookups

**Files:** `crates/risex-index/src/store.rs`; tests `crates/risex-index/tests/` (new file).

- [ ] Failing tests: `account_txs` over a range the `acct` table does not cover is `IndexError::NotCovered`; `tx_candidates` when the `txh` table does not cover the whole log answers with the covered ranges alongside, so a miss is not reported as "no such transaction".
- [ ] Give both lookups the shape `blocks_with` and `inexact` have (a `from`/`to` checked with `require`), or return the coverage with the answer; pick the one that keeps existing callers (`bin/risex-audit/src/index/*.rs`) unchanged in behaviour, and update `crates/risex-index/DESIGN.md` "Known limits".
- [ ] Commit `fix(index): account and hash lookups answer only inside coverage`.

### Task 2: Addresses from an anchor

As plan 21 Task 1, unchanged: confirm in the contracts at `v0.1.30` (read only) that a user id is assigned once and never reused, citing the function, or stop the task; failing tests (`an_anchor_resolves_an_address_registered_before_the_log`, `a_registration_event_and_an_anchor_agree`, `…_disagreeing_is_an_error_naming_both`, `seeding_is_the_same_whatever_order_segments_arrive_in`, `no_anchor_means_events_only`); implement with `BUILDER_VERSION` raised; on `data/api-work` record pending entries before and after and `index check` at 0 differences. Commit `feat(index): learn addresses from an anchor`.

### Task 3: The read layer

**Files:** create `crates/risex-api/{Cargo.toml,DESIGN.md,src/lib.rs,src/source.rs,src/cache.rs,src/json.rs}`; modify `crates/risex-abi` only if decoded fields need a serialisable view (prefer a hand-written conversion in `json.rs` over deriving on generated types); tests `crates/risex-api/tests/`.

Interfaces as plan 21 Task 2, minus `events` and `market_state`:

```rust
pub struct Limits { page_default, page_max, cold_segments_per_request, segment_cache_bytes, heavy_concurrency, request_timeout, refresh_every }
pub struct Source { /* swapped set of Reader, Index (read-only), History; segment cache; counters */ }
impl Source {
    pub fn open(dir: &Path, limits: Limits) -> Result<Self, ApiError>;
    pub fn status(&self) -> Status;
    pub fn account_txs(&self, id: AccountId, q: PageQuery) -> Result<Page<TxOut>, ApiError>;
    pub fn tx(&self, hash: B256) -> Result<TxOut, ApiError>;
    pub fn account_state(&self, id: AccountId, at: Point) -> Result<AccountStateOut, ApiError>;
}
pub enum ApiError { BadRequest(String), NotFound { .. }, NotCovered { block: u64, covered: Vec<(u64, u64)> }, Busy, Timeout, Internal(String) }
```

- [ ] Failing tests, on small hand-built directories: plan 21's list for these three lookups (tail, pages across tail and index, sealing between pages, cursors both orders, cursor outside coverage, unresolved address, state not covered in each of the four ways, a `tx` past the last is the whole block, cold-segment cap, cache bytes, all 32 bytes of a hash compared, undecodable log with raw bytes, amounts as strings, a refresh seen while a request in flight keeps its set); plus Review Focus 6.
- [ ] Implement; tests pass; workspace tests and clippy clean.
- [ ] Commit `feat(api): the read layer for account history` with `Lines-Added`.

### Task 4: The service

**Files:** create `bin/risex-indexer/src/api.rs`; modify `bin/risex-indexer/src/{main.rs,serve.rs}` (share the listener's accept loop, caps and request reading between the metrics endpoint and the API, without changing the metrics endpoint's behaviour); tests `bin/risex-indexer/tests/api.rs`.

- [ ] `shred-indexer api --log <dir> [--listen 127.0.0.1:8080]` plus one flag per `Limits` field; stops cleanly on SIGTERM. Handlers run the read layer on the blocking pool under the timeout; state requests take a permit or answer `503`. A request slower than 1 s is logged at `warn` with path, segments opened and blocks replayed; `/v1/status` carries counts per endpoint and per error code. A hand-written `openapi.json` is served at `/openapi.json`.
- [ ] Failing tests through a real socket on `127.0.0.1:0`: each endpoint's exact JSON; each error code; every route is in `openapi.json` and the reverse; malformed id, cursor or range is `400`; a limit above the maximum is clamped and said; the request over the heavy cap is `503` with `Retry-After`; one over its time is `504`; the operations listener's hostile-client tests pass against this listener too; the metrics endpoint's existing tests pass unchanged.
- [ ] Commit `feat(indexer): the account history service` with `Lines-Added`.

### Task 5: Mainnet data, and the write-up

On `data/api-work`; results to `docs/audit/2026-11-account-history.md`. Stop every process started.

- [ ] Equal to the audit tools, 0 differences: 200 accounts' full timelines (20 busiest, 180 at random) paged in 50s both ways against `risex-audit index account`; 2,000 transaction hashes against `risex-audit index tx`, and 100 random hashes `404`; account state for 50 accounts at three points (a block end, mid-block, the head) against `risex_views` on `risex-audit history state-at`.
- [ ] Equal to the chain: 50 accounts' state at one past block against the contracts' views on the archive node, with the comparison `risex-audit views` makes.
- [ ] Every refusal of the Review Focus against the real directory, answers recorded.
- [ ] Latency and bounds: per endpoint p50 / p99 / max at concurrency 1, 16, 64, cold and warm; peak memory against the cache budget; share of `503`; segments per page on average; the sparse-account and longest-replay cases.
- [ ] Beside the indexer: a live indexer writing the log, the index builder, and the service under concurrency-16 load for 20 minutes, against a control run of the indexer alone in the same hour (link measured first); the indexer exits 0; answers include blocks within seconds of the indexer's head. Then the builder and the indexer killed with `kill -9`: the service keeps answering and `/v1/status` shows the head stopped.
- [ ] `alloc-count` and `risex-audit shadow` against `origin/main`: unchanged.
- [ ] Checks: fmt, clippy `-D warnings`, nextest, doc tests, doc build with warnings as errors, bench build, `check-loc.sh`, `check-file-length.sh`, `check-metrics.sh`, the commit check.
- [ ] Document: `docs/operations.md` (running the service, its flags, a `curl` per endpoint, what each refusal means), `docs/architecture.md`, the design's section 6.4 with the endpoints as built; mark plan 21 superseded by this plan.
- [ ] Fresh-context whole-branch review with the Review Focus list, then its fixes.
- [ ] Commit `docs(audit): the account history service, what it answers and what it refuses`.

## Expected gain

An auditor asks one service for an account's full history and its state at any sealed point, and gets an exact answer or a stated refusal, without touching the indexer. The newest seconds that are not sealed yet are not in it; that tail is the feed's `Event` frames, later.
