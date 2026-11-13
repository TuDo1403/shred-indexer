# Contract Mirror and Drift Check Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every formula the indexer reproduces from the contracts readable against the Solidity it came from, and make a contract upgrade tell us exactly which Rust functions to read again.

**Architecture:** Two things. (1) A mirror module in `risex-state`: one Rust function per Solidity function, with the contract's name and argument order, each carrying a machine-readable citation `@sol <file>:<line> <name>` at the pinned tag. Pure formulas move there; functions that mutate state or merge many Solidity functions stay where they are and gain the same citations. (2) A command, `risex-audit mirror`, that reads every citation, extracts the cited Solidity text from a contracts checkout at a revision, hashes it, and compares with a committed lock file: at the pinned tag it proves every citation points at what it says; at another revision it lists what moved, changed or disappeared. Nothing the reducer computes may change: the 1,000-block replay must end in the same state, at the same speed.

**Tech Stack:** Rust 1.96 (edition 2024), `std::process::Command` for `git show`, `alloy` primitives. No new dependency (a SHA-256 is already in the tree through alloy: `alloy::primitives::keccak256` is used for the hash instead, so nothing is added).

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`. Research the formulas were derived from: `docs/research/2026-11-settled-state-transitions.md` (R), `2026-11-mark-price-margin.md` (M), `2026-11-order-book-queue.md` (Q).

## Global Constraints

- The pin is `risex-contracts` tag `v0.1.30`, commit `17b73018dba1847c4c5b1399d4d12fbe06ca15dc`. Every line number is read with `git show v0.1.30:<path>`, never from the working tree (its HEAD is five commits later and lines have moved). The checkout is at `/Users/tudo/repo/rise/risex-contracts`; it is read only: no checkout, no build, no change there.
- Solady is not tracked in that repository: its file is read from disk at `dependencies/solady-0.1.26/src/utils/FixedPointMathLib.sol`.
- Behaviour does not change except where Task 4 says so. After every task: `cargo test --workspace` passes (586 before this plan), `cargo clippy --workspace --all-targets -- -D warnings` is clean, and the replay of `recordings/replay-26946853` ends in the same state as `main`'s binary (`risex-audit diff-snapshots`: 0 different).
- Speed must not get worse, and faster is better. After Task 2, after Task 4 and at the end: 15 interleaved replays of this branch and of `main` (`f5fa11f`); the branch's median `apply_micros_total` must not be above `main`'s. If it is above by any amount that repeats in a second set of 15, the plan does not go on until the cause is found and removed: profile the replay of both binaries with `/usr/bin/sample`, name the function whose share grew, and fix it there (a mirror function called across a crate or module boundary that is no longer inlined gets `#[inline]`; a `Result` introduced on a path that could not fail is removed again; a value passed by reference that was passed by value is passed by value). The results document records each such case: what was slower, by how much, why, and the fix. A move that cannot be made as fast as the code it replaces is not made, and the document says which and why.
- The indexer keeps its integer types and its error-on-overflow semantics. A mirror function returns `Result<_, MathError>` where the Solidity can revert; it never saturates where Solidity reverts.
- Rust names in the mirror are the Solidity names (`mulWad`, `skewSize`), so the modules carry `#![allow(non_snake_case)]`. Everything outside the mirror keeps Rust naming.
- Commits: Conventional Commits, unsigned (`git commit --no-gpg-sign`), no AI or tool attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`. Nothing is pushed or merged.

## The citation

One line of a doc comment, directly above the item it belongs to:

```
/// @sol src/libraries/exchanges/perps/engine/LibPerpsMarginMath.sol:173 skewSize
```

- `<file>` is relative to the contracts repository root. Inside a mirror module whose `//!` header has `@sol-file <file>`, the file may be left out: `/// @sol :173 skewSize`.
- `<line>` is the line of the `function` keyword (or of the constant, or `a-b` for a range such as a struct) at the pin.
- `<name>` is the Solidity identifier.
- An item may carry several `@sol` lines: every Solidity function it reproduces.
- A deliberate difference from the Solidity is stated on a line starting `/// Diverges:`.

## Review Focus

1. Two Solidity functions with the same name in one file (`leverageWad` at `:29` and `:39` of `LibPerpsPosition.sol`): the tool must take the one that starts at the cited line, not the first by name.
2. A change that only touches comments or whitespace in a cited function: reported as unchanged. A changed operator, constant or argument order: reported as changed.
3. A function that moved (other lines changed above it) but whose text is the same: reported as moved with its new line, not as changed and not as missing.
4. A citation whose line is not the start of the named item at the pin (an off-by-one, a stale number): the check at the pin fails and names the Rust item.
5. Argument order in a mirror function that differs from the Solidity where the arithmetic is symmetric (`fullMulDivUp(x, y, d)`): it computes the same number and silently breaks the correspondence. Each mirror function's parameters are in the Solidity order, and the test for each asymmetric one would fail if two were swapped.

---

### Task 1: `risex-audit mirror` and the lock file

**Files:**
- Create: `bin/risex-audit/src/mirror.rs`; modify `bin/risex-audit/src/{lib.rs,main.rs}` (a `Mirror(MirrorArgs)` command)
- Create: `audit/mirror.lock` (generated, committed; empty of entries until Task 2)
- Test: `bin/risex-audit/tests/mirror.rs`

**Interfaces:**
- `risex-audit mirror --contracts <dir> [--rev <rev>] [--write]`. `--rev` defaults to the lock's pinned commit. Scans `crates/risex-state/src` and `crates/risex-views/src` for `@sol` lines.
- `pub struct Citation { pub rust_file: String, pub rust_item: String, pub sol_file: String, pub lines: (u32, u32), pub name: String }`
- `pub fn citations(root: &Path) -> eyre::Result<Vec<Citation>>` — `rust_item` is the name of the next `fn`, `const`, `struct` or `enum` after the comment.
- `pub fn extract(source: &str, lines: (u32, u32), name: &str) -> Result<String, ExtractError>` — if the first cited line holds `function <name>` the text runs to the brace that closes the function; if it holds `<name>` otherwise (a constant) it is that statement up to `;`; a range `a-b` is those lines. `ExtractError::NotAt { line, name }` when the name is not on that line.
- `pub fn fingerprint(text: &str) -> String` — the first 16 hex digits of `keccak256` of the text with `//` and `/* */` comments removed and every run of whitespace collapsed to one space.
- `pub enum Status { Unchanged, Moved { line: u32 }, Changed, Missing }` and `pub fn compare(locked: &LockEntry, source_at_rev: Option<&str>) -> Status` — `Moved` when the text at the cited line differs or the name is not there, but exactly one item of that name in the file has the locked fingerprint.
- Lock file, one entry per line, sorted: `<sol_file>:<a>[-<b>] <name> <fingerprint> <rust_file>::<rust_item>`, under a header `# risex-contracts v0.1.30 17b73018dba1847c4c5b1399d4d12fbe06ca15dc`.
- Exit code: at the pinned revision, 0 only if every citation extracts and equals the lock and the lock has no entry without a citation; at another revision, 1 if anything is `Changed` or `Missing`. The report prints one row per entry that is not `Unchanged`, with the Rust item to read again.
- Reading a file: `git -C <dir> show <rev>:<file>`; for a path under `dependencies/` that git does not have, the file on disk.

- [ ] **Step 1: Write the failing tests** in `tests/mirror.rs`. The fixture is a temporary git repository the test creates (`git init`, one Solidity file, a commit and a tag, then a second commit); skip nothing: `git` is required on the machine.

```rust
const LIB: &str = r#"
library L {
    uint256 internal constant K = 58;

    /// first overload
    function f(uint256 a) internal pure returns (uint256) {
        return a + 1;
    }

    function f(uint256 a, uint256 b) internal pure returns (uint256) {
        if (a > b) { return a - b; }
        return b - a;
    }
}
"#;

#[test] fn extracts_the_overload_at_the_cited_line()          // Review Focus 1: lines 6 and 10 give different text
#[test] fn a_wrong_line_is_an_error_naming_the_item()         // Review Focus 4: extract(LIB, (7, 7), "f") -> NotAt
#[test] fn a_constant_is_one_statement()                      // extract(LIB, (3, 3), "K") == "uint256 internal constant K = 58;"
#[test] fn comments_and_spacing_do_not_change_the_fingerprint() // Review Focus 2
#[test] fn an_operator_changes_the_fingerprint()              // `a + 1` -> `a - 1`
#[test] fn a_function_pushed_down_is_moved_not_changed()      // Review Focus 3: second commit adds lines above; Status::Moved { line }
#[test] fn a_removed_function_is_missing()
#[test] fn citations_are_read_with_and_without_the_module_file() // a temp Rust tree with `//! @sol-file` and `/// @sol :6 f`
#[test] fn the_command_fails_at_the_pin_when_the_lock_differs() // run the binary: exit 1, the Rust item in the output
#[test] fn the_command_reports_drift_at_another_revision()      // exit 1, one `changed` row and one `moved` row
```

- [ ] **Step 2: Run them.** `rtk cargo test -p risex-audit --test mirror` — Expected: does not compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run the suite and clippy.**
- [ ] **Step 5: Commit.** `git commit --no-gpg-sign -m "feat(audit): check Solidity citations against a contracts revision"`

---

### Task 2: The mirror module, pure formulas

**Files:**
- Create: `crates/risex-state/src/sol.rs` and `crates/risex-state/src/sol/*.rs`, one file per Solidity library below
- Modify: `crates/risex-state/src/{lib.rs,math.rs,margin.rs,gaps.rs,ids.rs,oracle.rs,book.rs}` and every caller (`reduce.rs`, `taker.rs`, `projection.rs`, `position.rs`, `crates/risex-views/src/*.rs`, `bin/`), tests in `crates/risex-state/tests/`
- Modify: `audit/mirror.lock` (regenerated with `--write`)

Each row becomes one `pub fn` in the module named after its library, with the Solidity name, the Solidity argument order, the indexer's integer types, and its `@sol` line. The old function is removed and its callers call the mirror; where the old function did more than the formula (see "Splits"), the remainder stays and calls the mirror functions.

| Module (`@sol-file`) | Function @ line | From |
|---|---|---|
| `FixedPointMathLib` (`dependencies/solady-0.1.26/src/utils/FixedPointMathLib.sol`) | `mulWad` 64, `sMulWad` 79, `mulWadUp` 109, `divWad` 133, `fullMulDivUp` 548, `zeroFloorSub` 657, `avg` 1073 | `math.rs`; `saturating_sub` in `gaps.rs`; the average in `oracle.rs` |
| `LibConstant` (`src/libraries/misc/LibConstant.sol`) | `BPS_DENOMINATOR` 49, `LIQUIDATION_FEE_BPS` 52, `CLOSEOUT_MARGIN_FACTOR` 58 | `math.rs`, `margin.rs` |
| `LibPerpsFee` (`src/libraries/exchanges/perps/engine/LibPerpsFee.sol`) | `tradingFee` 21, `liquidationFee` 34 | `math.rs` |
| `LibOrderBookQuote` (`src/libraries/order-book/LibOrderBookQuote.sol`) | `quoteMakerFill` 24 | `math.rs::fill_quote` |
| `LibPerpsMarginMath` (`src/libraries/exchanges/perps/engine/LibPerpsMarginMath.sol`) | `adverseGap` 47, `executionLossReserve` 59, `isolatedFillCredit` 73, `unsettledUsdc` 114, `calculateFundingPayment` 130, `initialMargin` 145, `maintenanceMargin` 162, `skewSize` 173, `isolatedMarginBalance` 202 | `math.rs`, `margin.rs`, `gaps.rs` |
| `LibMarginTotals` (`src/libraries/exchanges/perps/engine/projection/LibMarginTotals.sol`) | `collateral` 29, `crossBalance` 40, `freeBalance` 63, `add` 74 | `margin.rs::{balances, Facts::add}` |
| `LibPerpsRiskResolution` (`src/libraries/exchanges/perps/engine/risk/LibPerpsRiskResolution.sol`) | `isUnhealthy` 62, `isInCloseout` 72 | `margin.rs::health` |
| `LibMarkPrice` (`src/libraries/oracles/LibMarkPrice.sol`) | `median3` 119 | `oracle.rs` |
| `LibTick` (`src/libraries/order-book/price-level-queue/LibTick.sol`) | `toPriceUnchecked` 38 | `ids.rs::tick_price` |
| `LibMathHelper` (`src/libraries/misc/LibMathHelper.sol`) | `toWad` 20 | `ids.rs::to_wad` |
| `LibStepMath` (`src/libraries/order-book/LibStepMath.sol`) | `intervalOverlap` 17, `saturatingSub` 27 | `book.rs::{overlap, live_frontier}` |

Before writing a module, read each function with `git show v0.1.30:<file>` and confirm the line; correct the table in the commit message if a line is off.

**Splits.** `margin.rs::balances` keeps its struct and calls `collateral`, `crossBalance`, `freeBalance`. `margin.rs::health` keeps the `Health` enum and calls `isUnhealthy`, `isInCloseout`. `margin.rs::isolated` calls `isolatedMarginBalance`, `maintenanceMargin`, `initialMargin`. `margin.rs::reserve` becomes `executionLossReserve`; the zero shortcut of `LibDeferredPortfolioProjection._orderReserve` stays in `market_facts` (Task 3 cites it). `gaps.rs::staged_gaps` calls `adverseGap`.

**Stated differences** (each a `/// Diverges:` line, none of them changed here): `toWad` takes the decimals where Solidity takes the token and reads them; `tradingFee`'s rate is `i32` where Solidity's is `int16`; `intervalOverlap`'s width is `u32` where Solidity's is `uint64`; `skewSize` adds and subtracts signed where Solidity branches on the sign and uses `dist`.

**Dead code.** `math.rs::raw_liquidation_fee` is called by no code in `src`. If `liquidationFee` has a caller after the move, keep it; if not, delete it with its tests and say so in the commit.

- [ ] **Step 1: Write the failing tests** in `crates/risex-state/tests/sol.rs`. Move the existing tests of each moved function with it (same values, new names), and add for Review Focus 5 one test per asymmetric function that fails if two arguments are swapped:

```rust
#[test] fn fullMulDivUp_divides_by_its_third_argument()       // (6, 7, 4) == 11, and != fullMulDivUp(6, 4, 7)
#[test] fn divWad_divides_its_first_by_its_second()           // (1e18, 4e18) == 0.25e18
#[test] fn zeroFloorSub_subtracts_its_second_from_its_first() // (5, 3) == 2, (3, 5) == 0
#[test] fn initialMargin_takes_size_price_leverage()          // values where swapping price and leverage differs
#[test] fn maintenanceMargin_takes_size_price_factor()
#[test] fn calculateFundingPayment_takes_size_last_accumulated() // sign flips if last and accumulated swap
#[test] fn skewSize_takes_position_buy_sell()                 // (10, 3, 8): buy and sell swapped gives another value
#[test] fn executionLossReserve_pairs_bid_with_buy_and_ask_with_sell()
#[test] fn isolatedFillCredit_takes_before_after_claim_gap()
#[test] fn quoteMakerFill_rounds_up_only_when_the_maker_sells()
#[test] fn intervalOverlap_takes_frontier_before_width()
#[test] fn toWad_scales_six_decimals_by_1e12()
```

- [ ] **Step 2: Run them.** Expected: does not compile.
- [ ] **Step 3: Implement,** one commit per module or per small group, callers updated in the same commit: `refactor(state): mirror <Library> from the contracts`.
- [ ] **Step 4: Lock.** `risex-audit mirror --contracts /Users/tudo/repo/rise/risex-contracts --write`, then the same without `--write`: exit 0.
- [ ] **Step 5: After the last module:** suite, clippy, replay end state equal to `main`'s. Commit the lock: `chore(audit): lock the mirror at v0.1.30`.

---

### Task 3: Cite the functions that stay where they are

**Files:**
- Modify (doc comments only): `crates/risex-state/src/{position.rs,taker.rs,projection.rs,margin.rs,oracle.rs,gaps.rs,reduce.rs,book.rs,book/settle.rs,book/query.rs}`, `crates/risex-views/src/{account.rs,market.rs}`; `audit/mirror.lock`

A function that mutates state, or that reproduces four or more Solidity functions as one algorithm, is not split. It gets one `@sol` line for every Solidity function it covers, so a change to any of them names it. Replace each existing prose reference (a bare name, a `file:line` in backticks) by `@sol` lines; keep the `R§`, `M§`, `Q§` section references beside them.

| Rust item | Covers (confirm each line at the pin) |
|---|---|
| `position.rs::Position::apply_fill` | `LibPerpsPosition.sol`: `leverageWad` 29, `applyFill` 101, `applyProjectedFill` 160, `_effectiveLeverage` 252, `_applyStorageTransition` 272; `LibPerpsMarket.sol`: `shiftOpenInterest` 170 |
| `taker.rs`: `Accumulated::settle`, `flip_state`, `trigger_step`, `slices`, `sliced_taker_fee`, `settle_placement` | `LibPerpsTradeSettlement.sol`: `onTakeLevel` 77, `flushPlacement` 263, `_settleAccumulated` 359, `_takerFlipState` 462, `_loadFlipBoundary` 512, `_settleSlices` 529, `_settleNextSlice` 555, `_settleSlice` 576 — each on the function that reproduces it |
| `projection.rs::project` | `LibDeferredMarketProjection.sol`: `_replay` 176, `_applyChunk` 246 |
| `margin.rs::market_facts` | `LibDeferredPortfolioProjection.sol`: `addMarket` 142, `_orderReserve` 201; struct `Facts`: `IPerpsAccount.sol:62-70` |
| `oracle.rs::Feed::price` | `LibStorkFeed.sol`: the two `getPrice` 274 and 282, `_orFallback` 370, `_fallback` 382, `_isFallbackOnly` 408, `_narrow` 431, `_validate` 452, `resolveMaxAge` 466, `_secondsToNs` 480; `DEFAULT_MAX_AGE_SECS`: `:28` |
| `oracle.rs::Oracle::prices` | `OraclePerps.sol`: `_median` 196; `LibMarkPrice.sol`: `impactPrices` 82 |
| `gaps.rs::staged_gaps`, `credit_maker_chunk` | `LibPerpsMargin.sol`: `_stage` 575, `_liveGaps` 609; `LibPerpsTradeSettlement.sol`: `_creditMakerFill` 236 |
| `reduce.rs::whole_steps`, the OTC quote, `UpdateLeverage` | `LibMatchingEngine.sol:339`; `LibPerpsOtc.sol:122`; `LibPerpsPosition.sol:220` |
| `book.rs::{rest, cancel, finalize_or_retain}`, `book/settle.rs::advance_segment`, `book/query.rs::fill_boundary` | `LibPriceLevelQueue.sol`: `add`, `advanceSegment` 448; `LibPriceLevelCompaction.sol`: `tryMakeRoom` 37, `trimTrailingTombstonesViaTree` 57; `LibOrderRemoval.sol`: `remove` 34, `finalizeOrRetain` 85; `OrderBookViews.sol`: `getCurrentFillBoundary` 58 |
| `risex-views`: `account.rs::stored`, `market.rs::size_until_price` | `CollateralManager.sol`: `_storedTotalTokenBalanceInUSDCByUserId` 559; `OrderBookViews.sol`: `getTotalSizeUntilPrice` 35 |

Each known difference becomes a `/// Diverges:` line on its item: the liquidation surcharge goes on the last slice where Solidity charges it per slice; `trigger_step` saturates at `u32::MAX` where Solidity reverts; `UpdateLeverage` rejects a fraction where Solidity truncates; `stored` sums the tokens that hold a balance where Solidity walks the supported tokens; `slices` recomputes quotes where Solidity takes the boundary's; `Feed::price` does not model the per-transaction pin.

- [ ] **Step 1:** Add the citations. Where a line in the table is wrong at the pin, the check of Step 2 says so: fix the citation, never the lock by hand.
- [ ] **Step 2:** `risex-audit mirror --write`, then the check: exit 0. Suite and clippy (no code changed: the replay comparison is not needed for this task).
- [ ] **Step 3: Commit.** `docs(state): cite every Solidity function the reducer and the views reproduce`

---

### Task 4: Arithmetic that can wrap where Solidity reverts

**Files:**
- Modify: the nine sites below; tests beside the function's existing tests

`U256` and `I256` operators wrap silently; Solidity 0.8 reverts. For each site either prove in a one-line comment that the operands' types bound the result below 2^256 (and leave the operator), or make it checked and return `MathError::Overflow`.

| Site | Expression |
|---|---|
| `crates/risex-views/src/account.rs:185` | `order_notional +=` |
| `crates/risex-state/src/margin.rs:94` | leverage times `WAD` |
| `position.rs:106` | leverage times `WAD` |
| `projection.rs:43` | steps times step size |
| `ids.rs:78` | tick times step price |
| `reduce.rs:932` | steps times step size |
| `taker.rs:108`, `:110` | the trigger-step arithmetic |
| `taker.rs:131` | an `I256` subtraction of cumulative fees |

Also: the taker rate at `reduce.rs:323` is an `i32` sum of the taker and the builder rate with no `int16` check, while `composite_rate` checks the same sum for `int16`. Read at the pin how the contract forms the rate it charges a taker with a builder; make the Rust check what the contract checks, with a `@sol` line, or state in a comment why no check applies.

- [ ] **Step 1:** For each site made checked, a test that the overflowing input is an error (write it first, watch it fail by wrapping).
- [ ] **Step 2: Implement.** Line numbers above are `main`'s; Tasks 2 and 3 will have moved them.
- [ ] **Step 3:** Suite, clippy, replay end state equal to `main`'s.
- [ ] **Step 4: Commit.** `fix(state): overflow is an error where the contract reverts`

---

### Task 5: Proof, the drift report, and the document

**Files:**
- Create: `docs/audit/2026-11-contract-mirror.md`
- Modify: `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (the mirror, the citation, the check, when to run it)

- [ ] **Step 1: The check at the pin.** `risex-audit mirror --contracts /Users/tudo/repo/rise/risex-contracts`: exit 0. Record the number of citations, of distinct Solidity functions, and of Rust items.
- [ ] **Step 2: A control.** In a scratch copy of one cited Solidity file's text (not in the contracts checkout), change one operator and feed it to `compare`: `Changed`. Or cite a wrong line in a scratch Rust file: the check names it. Record which control was run.
- [ ] **Step 3: The drift report against the contracts' HEAD** (`--rev 63c114efe`, five commits after the tag): the list of moved and changed functions with the Rust items to read again. For each `Changed` row, read the diff (`git -C <contracts> diff v0.1.30 63c114efe -- <file>`) and say in one line whether it changes what the Rust must compute. Change no Rust for it: HEAD is not deployed.
- [ ] **Step 4: Results unchanged and speed.** The replay's end state against `main`'s binary: 0 different. Fifteen interleaved replays of `main` and the branch: both medians, minimum and maximum of each, and the branch's median not above `main`'s (the constraint above says what to do if it is). Also the parse bench and the views bench, before and after: the views call the mirror too.
- [ ] **Step 5: What the contract could take from the Rust.** While porting, wherever the Rust computes the same result as the Solidity in a simpler or cheaper way, or the port exposes something in the Solidity that looks wasteful or fragile, note it. In the document, one table: the Solidity function and line, what it does today, what the Rust does instead, why the results are equal for every input (or the exact inputs where they are not), and what the contract would save or gain (fewer operations or storage reads, one code path in place of two, a revert that becomes impossible). Known candidates to examine, not to assume: `skewSize` branches on the sign and uses `dist` where signed addition gives the same maximum; the liquidation surcharge is charged per slice where one charge on the total is the same sum only if rounding allows it; `LibMathHelper.toWad` reads the token's decimals on every call; a quote recomputed per slice against one taken from the boundary; any formula evaluated twice in one transaction that the Rust evaluates once. For each, state plainly whether it is a proven equivalence, a suspected one, or not an improvement after all. Nothing in the contracts repository is changed: this is a list for the contracts team.
- [ ] **Step 6: Write the document:** the convention; the inventory (module, function, Solidity location); every `Diverges:` line; what Task 4 changed and what it proved safe; the drift report; what is not covered (the event decoding and the storage layout are checked by other tools; formulas that have no single Solidity function, such as the views' order notional, are listed).
  Add to it: the speed before and after with every slowdown found and its fix, and the table of Step 5.
- [ ] **Step 7: Commit.** `docs(audit): the contract mirror and its first drift report`

## Not in this plan

- Differential tests against the compiled bytecode.
- Sharing the mirror with `risex-liquidator`: its mirror is pinned to `v0.1.23-mainnet`, five of its seven cited files no longer exist at `v0.1.30`, and its fixed-point helpers saturate where these return an error.
- Rebuilding the ABI from the tag (`crates/risex-abi/abi/SOURCE` names the contracts' HEAD, not `v0.1.30`).
- Running the check in CI: there is no CI yet. The document says when to run it by hand: before and after every contract upgrade.
