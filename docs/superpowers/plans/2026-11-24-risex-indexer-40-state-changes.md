# Stored State Changes Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `GET /v1/state/accounts/{id}?block=&tx=` answers from stored per-transaction changes in a few index lookups, instead of a replay of up to 3,600 blocks, with the same answer the replay gives.

**Architecture:** The index builder already replays the log from the anchors, transaction by transaction, for the `inex` table. In the same replay, the monitor's `Publisher` names after each transaction the accounts and markets whose margin inputs may have changed. The builder writes their new values, keyed by entity and transaction position, but only where the value differs from the last one written. The value at a point is then the newest stored value at or before it: one reverse seek per entity. An account's view is the join of its price-independent record and the market rows at that point. `account_view` itself is rebuilt as that join, so the two cannot disagree. Nothing changes on the live loop.

**Tech Stack:** Rust workspace (`risex-*` crates), `RocksDB` through the existing `risex-index` store, `bincode` with `serde` (both already workspace dependencies).

**Spec:** No separate design doc. The binding sources are:
- the design agreed in conversation on 2026-11-23/24: reth's change-set model, keyed by `(block, transaction index)`, written by the index builder off the live path;
- plan 37's measurements in `docs/audit/2026-11-account-history.md`. A state query replays for 270 ms at the median (one client). 7 permits serve about 25 a second, and at 16 clients 993 of 1,000 requests were refused with `503`.

## Facts (from reading `main` at `bef13da`)

- **Replay pass:** `crates/risex-index/src/build.rs` `replay_inexact` starts from `history.state_at(from - 1, None)`. It applies each block with `risex_history::apply_block_reporting`, writes `inex` marks and coverage under `Table::Inex` in batches of `INEX_BATCH = 1_000` blocks, and stops its coverage at the first reducer error. `index_inexact` drops `inex` (`Index::drop_inex`) when a new anchor lands inside its coverage.
- **Per-group versioning:** `Index::drop_stale` drops tables by group (pass tables, then `inex`) when the coverage's stamped version differs from `BUILDER_VERSION` (now 2).
- **Store limits:**
  - `store.rs` is 782 lines; files must stay ≤800, so new store code goes in a new file.
  - Column families are listed in `descriptors()` with a fixed prefix length for the bloom filter, and `TABLES` lists their names.
- **Split already in place:** `crates/risex-views/src/risk.rs` splits an account's margin inputs into a price-independent `RiskRecord` (`record_with`) and per-market `MarketRow` (`market_row`: mark at the state's block time, accumulated funding, maintenance factor, `has_book`). `crates/risex-views/src/publish.rs` `Publisher` decides which records and rows to re-gather from `State::take_touched` and is proven against the full pass (monitor tests). It emits `Update::Record`/`Update::Market` and only emits a row that differs from the last one. `Publisher::time_moved` re-checks every market when only the time moved.
- **What the view adds:** `account_view` (`crates/risex-views/src/account.rs:84`) also lists every market **without a book** as a leg of every account. For a leg whose inputs are unknown, it keeps the position, buy, sell and order notional as `gather` left them. A `RiskRecord` keeps neither, so the history store needs its own record type. `RiskRecord` stays unchanged, because the monitor runs on the follow loop.
- **API:** `crates/risex-api/src/source.rs` `account_state`:
  - takes a heavy permit (`work.heavy()`), calls `history.state_at(block, tx)`, then `risex_views::account_view`;
  - returns `as_of {block, tx: the asked tx}`, the block's hash and timestamp, `replay {from, blocks}` and `inexact`.
- **The open segment is not indexed:** the index trails the head by up to one segment (1,000 blocks). Points there keep the replay.
- **Touched reporting:** it is turned on with `State::report_touched(true)` and drained with `State::take_touched_into`.

## Global Constraints

- **Speed:** must not regress. Nothing new on the shred/pending path. `RiskRecord`, `record_with`, `Publisher` and `fold_with` keep their behaviour. `alloc-count` must equal `origin/main` within the gate's slack.
- **Commits:**
  - unsigned (`git commit --no-gpg-sign`), Conventional Commits, first line ≤100 characters (`scripts/check-commits.sh`);
  - no AI or Claude attribution anywhere;
  - never `git add -A` or `git commit -a`, and never commit `.serena/`.
- **Git:** no destructive git operations and no pushing. Stop after committing on the branch.
- **Data:** never write `data/mainnet`; work on copies (segments may be hard links, as plan 37 did). `/Users/tudo/repo/rise/argocd` and `/Users/tudo/repo/rise/risex-contracts` are read-only.
- **Proofs:**
  - No test weakened. Behaviour-preserving parts prove identity: `risex-audit shadow` over `fixtures/replay` gives 0 errors and 0 different fields.
  - Source lines are ratcheted (`scripts/check-loc.sh`, with a `Lines-Added: <n> <reason>` trailer).
  - Files stay ≤800 lines (`scripts/check-file-length.sh`). `scripts/check-metrics.sh` passes.
- **Not available locally:** `typos` (no invented plurals), `cargo machete` and `cargo deny`; CI runs them.
- **Install nothing and no sudo.** No new crates. `serde` and `bincode` are already workspace dependencies; adding them to `risex-views` and `risex-index` must not add a package to `Cargo.lock`.
- **Usage:** stop and wait at ≥90 % of the 5-hour or the weekly window; never use extra usage.

## Review Focus

1. **A point before a block's first stored transaction:** `(B, t)` where `t` is below the index of B's first logged transaction. That state is the end of B-1 plus B's time move, which moves every mark. Test: `a_point_before_the_first_tx_sees_the_time_move` (Task 3).
2. **A reducer error inside a chunk:** changes written for the failing block must not stay in the store past the coverage, or a later re-replay that writes other entities leaves stray values. Test: `a_reducer_error_leaves_no_changes_past_coverage` (Task 3).
3. **An account untouched since an older state range:** after a gap or a stop, a new anchor starts a new range. The newest stored value before the point may then belong to the old range and must not be used. Test: `a_value_from_an_older_range_is_not_used` (Task 2).
4. **A market without a book at the point:** `account_view` makes it a leg of every account, and the records do not follow that. The API must answer by replay. Test: `a_bookless_market_falls_back_to_replay` (Task 4).
5. **An address asked about before it registered,** or a user with no stored record. The answer must be the replay's (`404` with the same text), never an empty account. Test: `an_account_without_a_stored_record_falls_back_to_replay` (Task 4).

---

### Task 0: Baseline

**Files:**
- Create: `docs/audit/2026-11-state-changes.md`, the write-up. This task fills its section 1.

- [ ] **Step 1: Record the baseline on `origin/main`.**
  - fmt, clippy (`-D warnings`), `cargo nextest run --workspace -j 4` and the doc build with `-D warnings`;
  - `scripts/check-loc.sh origin/main`, `check-file-length.sh` and `check-metrics.sh`;
  - `alloc-count` per `scripts/check-gate.sh`, keeping its JSON.
- [ ] **Step 2: Make the mainnet working copy.**
  Copy `data/mainnet/log` the way plan 37 made `data/api-work-sealed`: segments as hard links, anchors, snapshots, the open segment and `coverage.json` as copies. Delete its `index` directory.
  Record the block range, the number of sealed segments and the log's bytes per 1,000 blocks.
- [ ] **Step 3: Time today's builder on that copy.**
  Run `shred-indexer index --log <copy> --once` (release build). Record the total time and the replay pass's blocks per second (its `indexed inexact positions` log lines).
- [ ] **Step 4: Measure today's state queries.**
  Run `KINDS=state CONCS="1 16 64" scripts/api-latency.sh <copy> <out>` with the defaults. Record its table; it is the "before" of Task 5.
- [ ] **Step 5: Commit** the write-up section (`docs(audit): state changes baseline`).

### Task 1: The account record and the view as a join

**Files:**
- Modify: `crates/risex-views/src/account.rs` (`fill`, `account_view`), `crates/risex-views/src/risk.rs` (serde derives on `LegInput`, `MarketRow`), `crates/risex-views/src/lib.rs` (exports), `crates/risex-views/Cargo.toml` (`serde.workspace = true`, `features = ["derive"]` as other crates use it).
- Test: `crates/risex-views/tests/account.rs`

**Interfaces:**
- Produces, in `risex_views`:
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct LegRecord { pub market: u16, pub position: Position, pub buy: U256, pub sell: U256, pub order_notional: U256, pub input: Result<LegInput, Unknown> }`. The four leg fields hold what `gather` left in the `MarketLeg`, also when it failed.
  - `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AccountRecord { pub user: u32, pub address: Option<Address>, pub stored: Option<I256>, pub legs: Vec<LegRecord> }`.
  - `pub fn account_record(state: &State, user: u32) -> AccountRecord`. It selects markets the way `account_view` does today (a position with a size, the user's orders, or no book) and gathers with `running_totals = false`.
  - `pub fn view_of(record: &AccountRecord, row: impl Fn(u16) -> Option<MarketRow>) -> AccountView`.
  - `Serialize, Deserialize` on `LegInput`, `MarketRow` and `Unknown`.
- `account_view(state, user)` becomes `view_of(&account_record(state, user), |m| market_row(state, m))`.
- `fill` is split into `gather` and `fn finish_leg(leg: &mut MarketLeg, input: &LegInput, row: Option<&MarketRow>) -> Result<(), Unknown>`.
  - It keeps the current error order: no row is `NoBook`; no mark is `NoMark`; `market_facts` failing is `Projection` with `facts` still `None`; `isolated` failing is `Projection` with `facts` already set.
  - Both `fold_with` and `view_of` call it, so the leg arithmetic exists once.

- [ ] **Step 1: Write the failing tests** in `crates/risex-views/tests/account.rs`:
  - `view_of_the_record_equals_the_view`: for every user of the replay fixture's end state (`risex_testkit::replay_state`), `view_of(&account_record(&s, u), |m| market_row(&s, m)) == account_view(&s, u)`;
  - `a_record_survives_bincode`: `bincode` serde round trip of every user's record gives the same value (`bincode::serde::encode_to_vec`/`decode_from_slice` with `bincode::config::standard()`, as `risex-store` does);
  - `an_unknown_leg_keeps_its_gathered_position`: a user with an Isolated position whose credit is unknown (`isolated_unknown`). Its `LegRecord.input` is `Err(Unknown::Credit)` and its `position.size` equals the projected size.
- [ ] **Step 2: Run** `cargo nextest run -p risex-views --test account`. Expected: FAIL to compile (`account_record` not found).
- [ ] **Step 3: Implement** the interfaces above in `account.rs`.
- [ ] **Step 4: Run** `cargo nextest run -p risex-views` and `cargo nextest run --workspace -j 4`. Expected: all pass, with no existing test edited.
- [ ] **Step 5: Prove identity.**
  - `risex-audit shadow` over `fixtures/replay`: 0 errors and 0 different fields.
  - `alloc-count` equal to the baseline.
- [ ] **Step 6: Commit** `refactor(views): an account's view is its record joined with the market rows`, with a `Lines-Added` trailer.

### Task 2: Four history tables in the index

**Files:**
- Create: `crates/risex-index/src/history.rs`
- Modify: `crates/risex-index/src/keys.rs`, `crates/risex-index/src/store.rs` (`TABLES`, the name constants, `descriptors()`, `drop_stale`'s replay group, `drop_inex`), `crates/risex-index/src/lib.rs` (`mod history`, exports, `BUILDER_VERSION = 3` with a doc line saying why), `crates/risex-index/Cargo.toml` (`bincode.workspace = true`, `risex-views.workspace = true`)
- Test: `crates/risex-index/tests/history.rs`

**Interfaces:**
- Consumes: `AccountRecord`, `LegRecord` and `MarketRow` from Task 1.
- Produces:
  - **Keys** in `keys.rs` (big-endian, position last; add them to the module's table):

    | Table | Key | Prefix length | Function |
    |---|---|---|---|
    | `hacc` | user `u32`, then pos | 4 | `pub fn hacc(user: u32, pos: Pos) -> [u8; 10]` |
    | `hleg` | user `u32`, market `u16`, then pos | 6 | `pub fn hleg(user: u32, market: u16, pos: Pos) -> [u8; 12]` |
    | `hmkt` | market `u16`, then pos | 2 | `pub fn hmkt(market: u16, pos: Pos) -> [u8; 8]` |
    | `hblk` | block `u32` | none | `pub fn hblk(block: u32) -> [u8; 4]` |

  - **Values:**
    - `hacc` holds `bincode(AccountHead)`, where `#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)] pub struct AccountHead { pub address: Option<Address>, pub stored: Option<I256>, pub markets: Vec<u16> }`, the record without its legs, markets ascending;
    - `hleg` holds `bincode(LegRecord)`;
    - `hmkt` holds `bincode(MarketRow)`;
    - `hblk` holds the 32-byte hash then the timestamp as `u64` big-endian.

    Each value is the entity's value **after** the position. The newest key at or before a point is the value at that point.
  - **Writes:** `impl Batch<'_>`: `pub fn head(&mut self, user: u32, pos: Pos, head: &AccountHead)`, `pub fn leg(&mut self, user: u32, pos: Pos, leg: &LegRecord)`, `pub fn row(&mut self, pos: Pos, row: &MarketRow)`, `pub fn header(&mut self, block: u32, hash: &B256, timestamp: u64)`.
  - **Reads:** `impl Index`. Each reverse-seeks to the key of `at` and takes the first entry with the same prefix; an entry whose position is below `since` counts as absent.
    - `pub fn record_at(&self, user: u32, at: Pos, since: Pos) -> Result<Option<AccountRecord>, IndexError>`: the head, then one leg per listed market. A listed market with no leg at or after `since` is `IndexError::Corrupt("hleg")`.
    - `pub fn rows_at(&self, at: Pos, since: Pos) -> Result<Vec<MarketRow>, IndexError>`: every market with a row, found by skipping from one market prefix to the next.
    - `pub fn header(&self, block: u64) -> Result<Option<(B256, u64)>, IndexError>`.
    - None of them checks coverage; the caller does (Task 4).
  - **Coverage and drops:** the four tables are part of the replay group. Coverage is `Table::Inex`, whose doc says so, and `drop_inex` and `drop_stale`'s `inex` branch drop them with `inex`.
  - Every read checks key length with `whole`, as the other tables do.

- [ ] **Step 1: Write the failing tests** in `crates/risex-index/tests/history.rs`, on a temporary `Index`:
  - `the_newest_value_at_or_before_a_point_is_read`: head and leg written at `(10,0)`, `(10,5)` and `(12,2)`. Reads at `(10,4)`, `(11,MAX)` and `(12,2)` return the first, second and third values, and a read at `(9,MAX)` returns `None`;
  - `a_value_from_an_older_range_is_not_used`: a head at `(10,0)`, read at `(20,0)` with `since = (15, u16::MAX)`, is `None`;
  - `rows_at_reads_every_market`: rows for markets 1, 2 and 57 at different positions; `rows_at` returns all three, each the newest at or before the point;
  - `a_listed_leg_that_is_missing_is_corrupt`: a head listing market 3 and no `hleg` entry gives `Err(IndexError::Corrupt("hleg"))`;
  - `drop_inex_drops_the_history_tables`: after `drop_inex`, every read returns `None` and `coverage(Table::Inex)` is empty.
- [ ] **Step 2: Run** `cargo nextest run -p risex-index --test history`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4: Run** `cargo nextest run -p risex-index`. Expected: all pass; `store.rs` stays ≤800 lines.
- [ ] **Step 5: Commit** `feat(index): tables of an account's and a market's values by transaction`, with a `Lines-Added` trailer.

### Task 3: The builder writes the changes in its replay

**Files:**
- Modify: `crates/risex-history/src/apply.rs`, `crates/risex-index/src/build.rs` (`replay_inexact`, `BuildReport`), `crates/risex-index/src/history.rs` (the recorder)
- Test: `crates/risex-index/tests/history.rs`, `crates/risex-history/tests/` (where `apply_block_reporting` is tested now)

**Interfaces:**
- Consumes: Task 1's `account_record` and `market_row`, Task 2's `Batch` writes, and `risex_views::publish::{Publisher, Update, At}`.
- Produces:
  - In `apply.rs`: `pub fn apply_block_observed(state: &mut State, block: &Block, mut observe: impl FnMut(&mut State, Option<&TxLogs>)) -> BlockReport`.
    - It calls `observe(state, None)` once, after the block's time is set and before its first transaction. With no transaction, that is after `apply_block_with` returns.
    - It calls `observe(state, Some(tx))` after each transaction's apply, `opened_markets` and `take_inexact`.
    - `apply_block_reporting(state, block, None)` becomes `apply_block_observed(state, block, |_, _| {})` with the same `upto = None` behaviour. Its existing callers with `upto` keep the current code.
  - In `history.rs`: `pub(crate) struct Recorder`. It holds a `Publisher::new(1)`, the last written value per head, leg and row (`HashMap`s), and a per-block buffer of writes.
    - `fn start(&mut self, state: &mut State, at: Pos, write: bool)`: turns on `report_touched`, runs `Publisher::start`, seeds the last-written maps from what it emits, and buffers those writes only when `write`.
    - `fn time_moved(&mut self, state: &State, pos: Pos)` and `fn after_tx(&mut self, state: &mut State, pos: Pos)`. They drive `Publisher::time_moved` and `Publisher::after_tx` (`errors = false`) with an `emit` that collects users and rows.
    - **What they write:** for each user, `account_record` split into a head and legs, writing only what differs from the last written; for each row, the row when it differs.
    - `fn commit(&mut self, batch: &mut Batch<'_>)` moves the block's buffer into the batch; `fn discard(&mut self)` drops it.
  - **Positions:**
    - the time move of block B is written at `Pos { block: B, tx: 0 }`, and a transaction at its own index (a transaction at index 0 overwrites the same key, which is right: its state includes the time move);
    - the full publish at a range's start is written at `Pos { block: from - 1, tx: u16::MAX }`.
  - **`replay_inexact`:**
    - It writes the full publish only when `from - 1` is not in `coverage(Table::Inex)`, that is when `from - 1` is an anchor.
    - It writes `header(block, hash, timestamp)` for each replayed block.
    - It calls `recorder.commit` after a block with no reducer error and `recorder.discard` before the early return on one, so nothing past the coverage is written.
  - `BuildReport` gains `changes: u64` (head, leg and row writes) and `change_bytes: u64` (their encoded value bytes).

- [ ] **Step 1: Write the failing tests:**
  - in `crates/risex-history/tests/`, `observe_sees_the_time_before_the_first_tx`: with a two-transaction block, the observer is called with `None` first, when the state's block time already equals the block's timestamp and no transaction is applied, then with each transaction;
  - in `crates/risex-index/tests/history.rs`, on a copy of `fixtures/replay` built with `build(.., once = true, ..)`:
    - `stored_view_equals_replayed_view`: for 500 points drawn with a fixed seed across the covered blocks (both `tx` given and whole blocks), and for every user with a record at that point, `view_of(record_at, rows_at)` equals `account_view(&history.state_at(block, tx)?.state, user)`. `header(block)` also equals the state engine's hash and timestamp;
    - `a_point_before_the_first_tx_sees_the_time_move`: a block whose first logged transaction has index > 0, asked at `tx = 0`, gives rows equal to the replay's;
    - `a_build_in_two_parts_stores_the_same_changes`: build stopped after half the segments, then resumed, gives the same reads at 200 seeded points as one build;
    - `a_reducer_error_leaves_no_changes_past_coverage`: on a log with a recorded stop (as `tests/inexact.rs` makes one), no `hacc`, `hleg`, `hmkt` or `hblk` key lies past `coverage(Table::Inex)` (`Index::visit`).
- [ ] **Step 2: Run** them. Expected: FAIL to compile (`apply_block_observed` not found).
- [ ] **Step 3: Implement** the interfaces above.
- [ ] **Step 4: Run** `cargo nextest run --workspace -j 4`. Expected: all pass, including the existing `inexact.rs`.
- [ ] **Step 5: Measure on the mainnet copy.**
  Delete the copy's `index`, then rebuild with `--once` (release). Record:
  - the total time and the replay pass's blocks per second, against Task 0;
  - `changes`, `change_bytes`, and `index stat`'s bytes per table per 1,000 blocks.

  **Stop and report** if either holds:
  - the four tables take more than 2× the log's own bytes per 1,000 blocks;
  - the replay pass is slower than 20× real time (one block a second is real time).
- [ ] **Step 6: Commit** `feat(index): the replay pass stores each transaction's account and market changes`, with a `Lines-Added` trailer.

### Task 4: The API answers from the stored changes

**Files:**
- Modify: `crates/risex-api/src/source.rs` (`account_state`), `bin/risex-indexer/src/openapi.json` (`replay`: `blocks` is 0 when answered from stored changes)
- Test: `crates/risex-api/tests/source.rs`

**Interfaces:**
- Consumes: Task 2's `record_at`, `rows_at` and `header`, and Task 1's `view_of`.
- Produces: `fn stored_state(&self, id: AccountId, at: Point) -> Result<Option<AccountStateOut>, ApiError>` in `source.rs`. It returns `Some` only when all of these hold:
  - the range of `at.block` in `self.set.state` has `anchor < at.block`;
  - `coverage(Table::Inex)` covers `at.block`;
  - `header(at.block)` exists;
  - no row in `rows_at` has `has_book == false`;
  - `record_at` is `Some` with `address == Some(_)`;
  - for `AccountId::Address(a)`, `index.user_of(a)` gives the user and the record's address is `a`.

  It uses `pos = Pos { block, tx: at.tx.map_or(u16::MAX, |t| u16::try_from(t).unwrap_or(u16::MAX)) }` and `since = Pos { block: range.anchor, tx: u16::MAX }`. The answer is the same `AccountStateOut`:
  - `as_of` echoes `at`;
  - `replay = Replay { from: at.block, blocks: 0 }`;
  - `view = account_view_json(&view_of(..))`;
  - `inexact` is computed as today.

  `account_state` calls it after the `User(0)` check and **before** `work.heavy()`; `None` falls through to today's replay unchanged.

- [ ] **Step 1: Write the failing tests** in `crates/risex-api/tests/source.rs`, on the fixture service the file already builds, with the index built:
  - `a_stored_answer_equals_the_replayed_answer`: for 100 seeded `(user, point)` pairs, the answer with the index equals the answer with the index's replay tables dropped (`drop_inex`), except `replay`. Its `replay.blocks` is 0;
  - `a_stored_answer_takes_no_heavy_permit`: with every heavy permit held, a covered point is answered `200`, not `503`;
  - `a_bookless_market_falls_back_to_replay`: a point where the fixture's state has a market without a book (build one from `tests/common` if the fixture has none) gives `replay.blocks > 0`, or `from` below the point;
  - `an_account_without_a_stored_record_falls_back_to_replay`: an address not registered at the point gets the same `404` body as before.
- [ ] **Step 2: Run** `cargo nextest run -p risex-api --test source`. Expected: the first two FAIL.
- [ ] **Step 3: Implement** `stored_state` and the call.
- [ ] **Step 4: Run** `cargo nextest run --workspace -j 4`. Expected: all pass.
- [ ] **Step 5: Commit** `feat(api): an account's state at a covered point is read, not replayed`, with a `Lines-Added` trailer.

### Task 5: Audit command, proof and write-up

**Files:**
- Create: `bin/risex-audit/src/index/history.rs`
- Modify: `bin/risex-audit/src/index.rs` (`IndexCommand::History(HistoryArgs)`), `docs/audit/2026-11-state-changes.md`

**Interfaces:**
- Produces: `risex-audit index history --log <dir> [--samples 2000] [--seed 1]`.
  - It draws points across `coverage(Table::Inex)` (whole blocks and `tx` points) and users with a record there.
  - For each, it compares `view_of(record_at, rows_at)` with `account_view(state_at(..).state)` and `header` with the state engine's hash and timestamp.
  - It prints one JSON line per difference and a summary `{samples, compared, fell_back, different}`, and exits 1 on any difference.

- [ ] **Step 1: Write the command,** with its test in the file's `#[cfg(test)]` on a copy of `fixtures/replay`. Expected: `different = 0`.
- [ ] **Step 2: Check fixtures and mainnet.**
  - On `fixtures/replay`: `risex-audit index history --samples 5000`. Expected: `different = 0`.
  - On the mainnet copy: `--samples 10000`. Expected: `different = 0`, with `fell_back` reported and explained (accounts without records, and bookless points if any).
- [ ] **Step 3: Load test.**
  Rerun Task 0 Step 4 on the copy, with its index built. Expected: warm p50 under 10 ms at 1 client for covered points, and no `503` at 16 clients.
  Record cold and warm tables beside Task 0's, and the share of samples that fell back to replay.
- [ ] **Step 4: Gates.**
  - fmt, clippy, nextest, doc build;
  - check-loc (sum the `Lines-Added` trailers), file length, metrics, commits;
  - `alloc-count` equal to the baseline; `risex-audit shadow` over `fixtures/replay`: 0 and 0;
  - `cargo bench --no-run`.
- [ ] **Step 5: Final review** of the whole branch per the executing skill. Fix Critical and Important findings each with a failing test first.
- [ ] **Step 6: Finish the write-up and commit.**
  The write-up covers:
  - what is stored and why new values, not reth's old values (one seek per entity instead of two);
  - bytes per day at mainnet's rate;
  - the builder's speed before and after, and the rebuild time that `BUILDER_VERSION = 3` costs once;
  - the load tables, the audit numbers, and what still replays: the open segment, the anchor block, bookless points and accounts without records.

  Commit as `docs(audit): stored state changes: equality, size, builder speed and the state query load`.

## Not in this plan

- Pruning old changes or a retention window: every change is kept.
- Answering the open segment's points from the live state.
- Faster log segments (smaller compression frames); that is plan 41.
- The S3 copy of immutable files.
