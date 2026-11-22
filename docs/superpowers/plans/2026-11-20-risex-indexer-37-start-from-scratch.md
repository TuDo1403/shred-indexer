# Start From Scratch: `run --import` Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `shred-indexer run --import` on an empty disk imports the chain's state at the newest block, saves it, and goes on to catch up and follow shreds. Today that takes two commands: `risex-audit bootstrap` first, then `run --snapshot`.

**Architecture:** A new library crate, `risex-import`, takes the storage import out of `bin/risex-audit`: the `Storage` trait, `RpcStorage`, `MapStorage`, the book, oracle and gap readers, `import_state` and the retrying `Patient`. This repeats what plan 27 did for `risex-layout`. Nothing else is needed, because the layout, roots and decoders it reads are already in `risex-layout`. `risex-audit` re-exports the moved modules under their old paths. The indexer cannot depend on `risex-audit`, since `risex-audit` already depends on `risex-indexer`. `start.rs` gains `find_start`, which returns "nothing on disk" as `None`, not as an error. When that happens and `--import` was given, `main.rs::run` imports at the newest block of `--rpc`. It writes the state to `--out-snapshot`, then starts from that file through the existing start path, which also registers it as an anchor of `--log`.

**Tech Stack:** Rust 1.96, `alloy` (providers, `rpc-client` batches), `tokio` (multi-thread runtime; `RpcStorage` uses `block_in_place`), `clap`. No new package in `Cargo.lock`.

**Spec:** none. The decisions below were made in conversation on 2026-11-20 and are recorded here. Background: an import is about 30,400 HTTP requests and took 259 to 1,308 s (`docs/audit/2026-11-bootstrap-shadow.md` "Cost", `docs/audit/2026-11-monitor-loop-cost.md:267`). The chain makes 1.00 block/s (measured 2026-11-20 over 10,000 blocks), and catch-up runs at about 47 blocks/s (`docs/audit/2026-11-backfill.md:290`).

## Decisions

1. **Opt-in, not automatic.** Without `--import`, a run with nothing to start from fails exactly as it does today, with the same message. An automatic import of up to 20 minutes would hide a mistyped `--log` path. Deploy manifests that want a self-starting service set the flag.
2. **Only when nothing is on disk.** `--import` is ignored, with one `info` line, when an own snapshot or the log gives a state. If the log is there but cannot give a state (corrupt, a stop) and there is no own snapshot, the run fails as it does today. It does not import over a broken log; the operator moves the log aside first.
3. **Block:** the newest block `--rpc` reports (`eth_blockNumber`) when the import starts. Storage is read at that number, and the header (hash, timestamp) comes from the same endpoint. There is no `--import-rpc`: the public endpoint served storage 50,000 blocks back on 2026-11-20, and an import pins its block for at most about 1,300 blocks.
4. **Requires `--layout` and `--roots`**, the existing optional flags of `run`. Relayer fee tiers cannot be enumerated from storage, so `--relayers <file>` (requires `--import`) passes the same file `bootstrap` takes. Without it, one `warn` line says that relayer tiers were not imported. This is the limit `bootstrap` already documents (`bin/risex-audit/DESIGN.md:263`).
5. **A failed book refuses the start.** If `ImportReport::books_failed` is not empty, the run exits with an error naming each market and its reason, and writes no snapshot. `bootstrap` writes the snapshot and exits 1; the service must never run on a state missing a book.
6. **Saved before anything runs.** The imported state is written to `--out-snapshot`. Then `find_start(Some(out_snapshot), log)` loads it, which with `--log` registers it as an anchor. A crash during catch-up then restarts from that file or anchor and never imports again. `Start::from` is set to the new `StartFrom::Import`.

## Global Constraints

- Without `--import`, `run` is unchanged: same start, output, report and exit codes; the hot loop is not touched; CI's instruction gate is within its bound.
- `risex-audit bootstrap` behaves exactly as before: same snapshot bytes for the same block, same JSON report, same exit code. Its stderr progress lines become `tracing` lines (Task 1).
- Task 1 is a move. `scripts/check-move.sh origin/main` reports only three kinds of lines: visibility widened to `pub`, `Patient`'s constructor, and the new crate's `lib.rs` and re-exports. The commit body lists them.
- No existing test changes. The existing `choose_start` keeps its signature and message (`tests/start.rs:196` pins it).
- The new crate follows the house pattern: directory name equals package name, `publish.workspace = true`, `[lints] workspace = true`, a `DESIGN.md`, a row in `docs/architecture.md`, every public item documented. No file over 800 lines (`scripts/check-file-length.sh`). `cargo machete` and `cargo deny` stay clean.
- Commits: Conventional Commits, first line at most 100 characters, unsigned, no attribution lines, new commits only, never `.serena/`. A commit that raises `scripts/check-loc.sh` carries `Lines-Added: <n> <reason>`; expect about +250. No push, merge or pull request without the owner. `data/mainnet` is never written.
- Out of scope, decided: making the import faster (state-override reader, a pair scan from events, more concurrency), an import from a block other than the newest, a separate import endpoint, importing over a broken log.

## Review Focus

1. **`--import` with a state on disk:** an import must never happen, and above all must never overwrite `--out-snapshot` while an own snapshot or the log has a newer state. Pinned by Task 2's test `import_is_not_reached_when_a_start_is_found` and by Task 3's restart run.
2. **A failed book:** no snapshot file, no anchor, a non-zero exit naming the market. Test: `a_failed_book_writes_nothing`.
3. **A crash between writing the snapshot and registering the anchor:** with `--snapshot` set to the `--out-snapshot` path (the documented deployment), the next start takes the own snapshot and registers it then. With `--log` alone it imports again, which is correct but slow. Stated in `bin/risex-indexer/DESIGN.md`.
4. **The node stops answering mid-import:** `Patient` retries for up to an hour, then the run exits non-zero having written nothing. No partial state is ever saved, because `import_state` returns the whole state or an error.
5. **The block's state pruned on `--rpc` during the import:** the reads fail, `Patient` retries them, and the final error names the block. `DESIGN.md` says to point `--rpc` at an archive node if the endpoint prunes.

---

### Task 0: Baseline

- [ ] On `origin/main`, record `cargo nextest list --workspace` (the test names) and `scripts/check-loc.sh` in the ledger `docs/audit/2026-11-start-from-scratch.md`. The ledger is created here and filled in during Task 3.

### Task 1: Move the import into `risex-import`

**Files:**
- Create `crates/risex-import/{Cargo.toml,DESIGN.md,src/lib.rs}`.
- Move `bin/risex-audit/src/import.rs` → `crates/risex-import/src/import.rs`, as is.
- Move from `bin/risex-audit/src/bootstrap.rs` → `crates/risex-import/src/state.rs`: `CHUNK`, `BootstrapCtx`, `ImportReport`, `Tracked`, `slot`, `words`, `fee_tiers`, `import_state`, `Patient`. `BootstrapArgs` and `run` stay in the audit.
- Move from `bin/risex-audit/src/ctx.rs` → `crates/risex-import/src/ns.rs`: the ten namespace constants, `key`, `signed`. `VerifyCtx` and `ChainArgs` stay.
- Move `retry` from `bin/risex-audit/src/chain.rs` → `crates/risex-import/src/import.rs`. Its other caller, `replay.rs:234`, imports it from there.
- Modify these so that every existing path still resolves (`tests/bootstrap.rs:12` uses `risex_audit::bootstrap::{BootstrapCtx, ImportReport, import_state}`, `:549` uses `risex_audit::import::RpcStorage`):
  - `bin/risex-audit/src/lib.rs`: `pub use risex_import::import;` in place of `pub mod import;`.
  - `bootstrap.rs`: `pub use risex_import::state::{BootstrapCtx, ImportReport, import_state};`.
  - `ctx.rs`: `pub(crate) use risex_import::ns::{…};`.
  - `chain.rs`: `pub(crate) use risex_import::import::retry;`.
  - The audit and workspace `Cargo.toml`, and `docs/architecture.md`.

**Interfaces (produced):**
```rust
// risex_import::import — unchanged items, now pub where they were pub(crate):
pub trait Storage { fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>>; }
pub struct RpcStorage; pub struct MapStorage(pub BTreeMap<(Address, U256), U256>); pub struct ImportCtx<'a>;
pub async fn retry<T, F, Fut>(call: F) -> eyre::Result<T>;
// risex_import::state
pub struct BootstrapCtx<'a>; pub struct ImportReport;
pub fn import_state(storage: &mut impl Storage, ctx: &BootstrapCtx<'_>) -> eyre::Result<(State, ImportReport)>;
pub struct Patient;  // retries a read for up to an hour, 30 s apart
impl Patient { pub fn new(rpc: Url, block: u64) -> Self; pub const fn requests(&self) -> u32; }
impl Storage for Patient;
// risex_import::ns
pub const TRADING_ACCOUNT: &str; /* … the other nine … */ pub fn key(n: u64) -> Step<'static>; pub fn signed(raw: U256, bytes: u32) -> i128;
```
Dependencies of the crate: `alloy` (features `std`, `providers`, `provider-http`, `rpc-client`), `eyre`, `futures-util`, `risex-config`, `risex-layout`, `risex-state`, `serde`, `tokio`, `tracing`, `url`.

- [ ] Move the code. In `Patient::words`, replace the two `eprintln!` with `tracing::warn!` (the retry) and `tracing::info!` (progress every 100,000 words), using the same fields.
- [ ] `cargo nextest run --workspace`: the same test names as Task 0, all pass. `bin/risex-audit/tests/{bootstrap,import}.rs` pass unchanged through the re-exports.
- [ ] `scripts/check-move.sh origin/main`: only the line kinds allowed in Global Constraints. `cargo machete`, `cargo deny check`, `cargo doc --no-deps` (warnings as errors), `scripts/check-file-length.sh`.
- [ ] `DESIGN.md` of the new crate: what moved and why (the indexer imports, and the audit cannot be its dependency), its boundaries, and that it never traces. Update the `bin/risex-audit/DESIGN.md` boundary rows.
- [ ] Commit `refactor(import): the storage import is a crate the indexer can link` with the check-move output in the body.

### Task 2: `run --import`

**Files:**
- Create `bin/risex-indexer/src/import.rs` and the test `bin/risex-indexer/tests/import.rs`.
- Modify `bin/risex-indexer/src/start.rs` (`find_start`, `StartFrom::Import`), `src/lib.rs`, `src/main.rs` (`RunArgs`, `run`), `Cargo.toml` (`risex-import`; move `risex-layout` from dev to normal dependencies), `DESIGN.md`, and `README.md` if it names the two-step start.

**Interfaces:**
- Consumes: `risex_import::{import::{Storage, ImportCtx}, state::{BootstrapCtx, ImportReport, import_state, Patient}}`.
- Produces:
```rust
// start.rs
pub enum StartFrom { Own, History, Import }
/// The state on disk to start from; `Ok(None)` when there is none: no readable own snapshot and the log
/// absent, empty of state, or not given. A log that cannot give a state, with no own snapshot, is `Err`
/// with today's message.
pub fn find_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Option<Start>>;
pub fn choose_start(own: Option<&Path>, log: Option<&Path>) -> eyre::Result<Start>; // find_start, None → today's error
// import.rs
pub struct ImportAt { pub chain_id: u64, pub block: u64, pub hash: B256, pub timestamp: u64 }
/// Imports the state at `at`, refuses it when a book failed, writes it to `out_snapshot`, and starts from it
/// through `find_start(Some(out_snapshot), log)` (which registers it as an anchor of `log`).
pub fn import_start(storage: &mut impl Storage, ctx: &BootstrapCtx<'_>, at: ImportAt,
                    out_snapshot: &Path, log: Option<&Path>) -> eyre::Result<(Start, ImportReport)>;
/// `Err` naming each market whose book failed, and why.
pub fn refuse_failed_books(report: &ImportReport) -> eyre::Result<()>;
pub enum Next { Start(Start), Import, Fail(String) }
/// What `run` does with what `find_start` found and whether `--import` was given.
pub fn start_or_import(found: Option<Start>, import: bool) -> Next;
```
`choose_start`'s `bail!` text becomes `fn nothing_to_start_from(why: &str) -> String`, used by both functions, with the text byte for byte as today.

- [ ] Tests in `tests/start.rs` (new tests only): `find_start_with_nothing_on_disk_is_none` (`find_start(None, None)` and `find_start(Some(missing), Some(log_without_anchor))` are `Ok(None)`); `find_start_with_a_broken_log_and_no_snapshot_is_an_error`.
- [ ] Tests in `tests/import.rs`, with `MapStorage` of an empty chain (every slot zero: 0 users, 0 markets) and the layout files `risex-audit`'s tests use (`audit/roots.toml`, `audit/layout/layout.json`):
  - `imports_writes_and_anchors`: run `import_start` with a log dir that does not exist yet (a fresh disk; `add_anchor` creates it). It returns `from == StartFrom::Import` and `header.block == at.block`. `risex_store::read(out_snapshot)` equals the returned state, with `at`'s hash and timestamp. `Coverage::load(log).unwrap().anchors() == [at.block]`, read as `tests/start.rs::anchors` reads it.
  - `without_a_log_it_writes_only_the_snapshot`.
  - `a_failed_book_writes_nothing`: `refuse_failed_books(&ImportReport { books_failed: vec![(3, "why".into())], ..Default::default() })` is an `Err` containing `market 3` and `why`. `import_start` calls it before `risex_store::write`; the step's reviewer checks that order.
  - `import_is_not_reached_when_a_start_is_found`: `start_or_import(Some(start), true)` and `(Some(start), false)` give `Next::Start`. `(None, true)` gives `Import`. `(None, false)` gives `Fail` with today's message (it contains `risex-audit bootstrap`).
- [ ] Run them: they fail (no `find_start`, no `import_start`).
- [ ] Implement `find_start`, `choose_start` over it, `StartFrom::Import` (and its arm wherever `StartFrom` is matched: `rtk rg "StartFrom::"`), `refuse_failed_books`, `import_start` and `start_or_import`.
- [ ] `main.rs`, in `RunArgs`:
  - `--import` (`requires_all = ["layout", "roots"]`) and `--relayers <file>` (`requires = "import"`).
  - `snapshot` becomes `required_unless_present_any = ["log", "import"]`.
  - In `run`, replace the `choose_start` call with `find_start` + `start_or_import`. On `Import`:
    1. `info!(block, rpc, "nothing to start from: importing the chain's state")`.
    2. Read `eth_blockNumber` from the `provider` already built, then the header with `RpcSource::block`.
    3. Load `Roots` and `Layout` from `--roots` and `--layout`, and the tokens with `risex_config::load_tokens(&args.config)`.
    4. Build `BootstrapCtx` as `bootstrap::run` does, with storage `Patient::new(args.rpc.clone(), block)`.
    5. Call `import_start` on the runtime thread, as `bootstrap::run` does: `RpcStorage` blocks with `block_in_place`, which needs the multi-thread runtime that `#[tokio::main]` gives.
    6. `info!(block, users, markets, positions, books, requests, seconds, "imported")`.
    7. Without `--relayers`, `warn!("no --relayers: relayer fee tiers are not imported")`.
- [ ] `cargo nextest run --workspace`; `shred-indexer run --import` without `--layout` is a clap error; clippy and doc as in Task 1.
- [ ] `DESIGN.md`: replace "deliberately does not import state from the chain" with the `--import` behaviour, Decisions 1–6 in one paragraph, and Review Focus 3 and 5 as operator notes. Add the `--import` row to the endpoint table (`eth_blockNumber` and `eth_getStorageAt` batches on `--rpc`).
- [ ] Commit `feat(run): --import starts from the chain's state when nothing is on disk` with `Lines-Added`.

### Task 3: Live proof and write-up

Endpoints as in `docs/audit/2026-11-monitor-loop-cost.md`. Every run writes under a fresh temporary directory, never `data/mainnet`.

- [ ] **Run 1, from scratch:** `shred-indexer run --import --log $T/log --out-snapshot $T/out.snap --out $T/out --config config/mainnet.toml --layout audit/layout/layout.json --roots audit/roots.toml --rpc <rpc> --ws <ws> --seconds 900`. Record from the log: the import block B, its seconds and requests, the time from process start to `caught up: shreds seal blocks from here`, and the exit report (exit 0, reducer errors 0, `states_equal` true).
- [ ] **Correctness:** `risex-audit bootstrap --block B --rpc https://archive.rpc.risechain.com … --out $T/ref.snap`, then `risex-audit diff-snapshots` between it and the anchor of block B in `$T/log`. Expect **0** differences in every table.
- [ ] **Run 2, restart with the flag:** the same command again. It must not import: `starting state chosen` comes from `Own` or `History` within about 2 s, and there is no `importing` line.
- [ ] **Run 3, no flag, empty dir:** exits non-zero with today's "nothing to start from" message.
- [ ] Write `docs/audit/2026-11-start-from-scratch.md`: the commands, the table of times (import, catch-up, total to shreds), the diff result, the three runs' exit codes, and what was not measured.
- [ ] Commit `docs(audit): run --import from an empty disk, timed and compared`.
