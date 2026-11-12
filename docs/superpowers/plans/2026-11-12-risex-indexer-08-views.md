# Account and Market Views Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Answer from local state, for any account or market, what the risk bot reads from the chain today:
collateral, margin, balances, health, prices and book depth, each proven equal to the contract's views for every
account on mainnet.

**Architecture:** A new pure crate `risex-views` holds read functions over `&State`. An account view folds the
account's markets with plan 5's margin functions, taking positions, pending chunks, orders, gaps, marks and funding
from the mirrored state. A sweep computes every account in one pass. `risex-audit views` compares a snapshot's
views with the chain's views at the snapshot's block through Multicall3.

**Tech Stack:** Rust 2024, alloy 2, the existing crates. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` sections 5, 6, 12.
**Research:** `docs/research/2026-11-mark-price-margin.md` section 5 (M§5.1 the fold, 5.2 balances, 5.4 the
liquidation condition, 5.7 order notional, 5.8 the views), and Q§4 for projection.

**Branch:** `feat/views`, cut from `tudo/bootstrap-5d40e8` once plan 7 is finished there.

## What the risk bot reads today

From a survey of `risex-risk-bot`, branch `tudo/riskbot-rust` (crate `riskbot/`). The bot is a monitor and a
tester of the backend's risk resolver; it sends no liquidation. Its reads that local state can answer:

| Bot read (per account or market) | Cadence today | Answered by |
|---|---|---|
| `getTotalTokenBalanceInUSDC`, `getActiveMarkets` | hot set every 15 s, all accounts every 600 s | `AccountView.collateral`, `.markets` |
| `getTotalCrossMaintenanceMargin`, `getCrossMarginBalance` | same, non-flat accounts; every block for a watched victim (about 1.2 s per round trip) | `AccountView.total.mm`, `.balances.cross_balance`, `.cross_health` |
| `getPosition`, `getTotalOpenOrders` | per slot, per order decision | `MarketLeg.position`, `.buy`, `.sell` |
| Isolated health, computed in the bot from position, mark and funding | per decision | `MarketLeg.isolated`, `.isolated_health` |
| `getMarkPrice`, `getIndexPrice`, external mark | every 5 s | `MarketView.prices`, `.external_mark` |
| `getFundingPayments`, `getMarketConfig` | per decision | `MarketView.funding`, the `Market` config |
| `getBestPrice`, `getTotalSizeUntilPrice` | per order | `MarketView.best_bid`, `.best_ask`, `size_until_price` |

Not answered by this plan, because the state does not mirror them: `getEpochsBehind` (the expiry queue),
withdrawal rate-limit buckets, access-control reads, the XLP sidecar, token balances outside the collateral
manager.

## Global Constraints

- `risex-views` is pure: no I/O, no async, no clock. It reads `&State` and never writes it.
- Formulas are plan 5's (`risex_state::margin`, `project`); this plan adds no margin arithmetic of its own.
- Never guess: a number that depends on something the state does not know (no mark, no book, unknown gaps) is
  `None`, and the view says why.
- The comparison is against the chain's views at one block, through Multicall3 with `allowFailure`. This is the
  audit tool; nothing at runtime calls the chain.
- Serena for code, `rtk` for shell. Commits unsigned (`git commit --no-gpg-sign`), Conventional Commits, no AI
  attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.

## Decisions in this plan

1. **Views are computed on demand from the state**, not kept incrementally from deltas as spec section 6
   sketches. A full sweep of every account is one pass; Task 4 measures how long it takes on mainnet state. An
   incremental index is added only if that number is too slow for the bot's 1-second block.
2. **Collateral is valued 1:1 in USDC.** Mainnet has one collateral token. The contract's valuation of other
   tokens is not ported; an account holding a second token gets `collateral: None`.
3. **How a consumer reaches the state at runtime is not in this plan.** The bot lives in another repository, on
   another edition and toolchain (edition 2021, Rust 1.94.1 pinned in its Dockerfile; this workspace needs 1.96).
   Linking, the handle to the live state, and replacing the bot's reads are its own piece of work once these
   views are proven.

## Review Focus

1. An account with a position in a market whose book failed to import: its order sizes are unknown, so its
   initial and maintenance margin are `None`, not computed with zero orders. Test in Task 1.
2. An account with pending maker chunks: the views use the projected position and the profit realized by the
   chunks, as the contract's views do. Test in Task 1.
3. A market with no mark at this timestamp (stale feed): every account with a Cross position there has no Cross
   margin, and an account without one is unaffected. Test in Task 1.
4. An account that is flat everywhere with collateral only: healthy, margin zero, and present in the sweep. Test
   in Task 2.
5. A level that holds orders of both sides must not make the best bid cross the best ask by construction: best
   prices come from open orders' own sides. Test in Task 3.

---

### Task 1: The account view

**Files:**
- Create: `crates/risex-views/Cargo.toml`, `src/lib.rs`, `src/account.rs`; root `Cargo.toml`
- Modify: `crates/risex-state/src/book/query.rs` (`Book::user_orders`), `state.rs` (`State::tokens`)
- Test: `crates/risex-views/tests/account.rs`, `tests/common/mod.rs`

**Interfaces:**
- Consumes: `margin::{MarketInput, Facts, Balances, Isolated, Health, market_facts, balances, isolated, health}`,
  `project`, `Book::projected_chunks`, `State::{position, market, book, gaps, prices, balance, markets}`.
- Produces:
  ```rust
  impl Book {
      /// The user's resting orders, both sides: at most 512 map lookups, no scan of the book.
      pub fn user_orders(&self, user: u32) -> impl Iterator<Item = (RestingOrderId, &Order)> + '_;
  }
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum Unknown { NoMark, NoBook, NoGaps, Projection, OtherCollateral }
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct MarketLeg {
      pub market: u16,
      pub position: Position,            // projected, effective leverage
      pub buy: U256, pub sell: U256,     // effective resting sizes, WAD; 0 when the market has no book
      pub order_notional: U256,          // ordinary orders only (M§5.7)
      pub facts: Option<Facts>,          // None when an input is unknown
      pub isolated: Option<Isolated>,    // Some only for an Isolated position with a mark
      pub isolated_health: Option<Health>,
      pub unknown: Option<Unknown>,
  }
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct AccountView {
      pub user: u32,
      pub markets: Vec<MarketLeg>,       // active markets, ascending id
      pub stored: Option<I256>,          // stored collateral, WAD
      pub total: Option<Facts>,          // None when any leg's facts are unknown
      pub balances: Option<Balances>,
      pub cross_health: Option<Health>,  // health(cross_balance, total.mm)
  }
  /// `markets` are the markets to fold; `account_view` finds them itself.
  pub fn fold_account(state: &State, user: u32, markets: &[u16]) -> AccountView;
  pub fn account_view(state: &State, user: u32) -> AccountView;
  ```
- A market is active for a user when the stored position's size is not zero, or the user has a resting order in
  that market's book, or the user has a pending chunk there.
- Per leg: `chunks = book.projected_chunks(user)`; `project(stored, chunks, .., gaps)` gives the position and the
  realized profit; `buy`/`sell` are `resting_steps * step_size`; `order_notional` is the sum over the user's
  orders that are not reduce-only of `floor(open_steps * step_size * tick_price / 1e18)`; the mark is
  `state.prices(market)`; funding is the market's accumulated value.
- `Unknown` per leg, first that applies: `NoBook` (the market has no book and the stored position is not zero, or
  nothing else is known about its orders), `Projection` (`projected_chunks` or `project` failed, or the credit is
  unknown), `NoGaps` (`state.gaps` is `None` and the leg has resting size), `NoMark`.
- A leg with `NoGaps` and zero resting size uses zero gaps: the reserve multiplies the gap by the size.

- [ ] **Step 1: Write the failing tests.** `common/mod.rs` builds a state with market 1 (step size `1e15`, step
  price `1e17`, max leverage 20, factor `75e18`), a book, a seeded oracle whose mark is `100e18`, accumulated funding
  0, and complete gaps. Numbers reuse plan 5's base case without its funding.

  | Test | Setup | Assert |
  |---|---|---|
  | `cross_account_with_orders` | Cross, size `2e18`, quote `-150e18`, leverage 10, buys `1e18`, sells `5e18` resting, gaps `(1e18, 0)`, collateral `100e18` | `total.im == 31e18`, `total.mm == 4e18`, `total.unsettled == 50e18`, `balances.cross_balance == 150e18`, `cross_health == Healthy` |
  | `below_maintenance_is_liquidatable` | same, collateral `-47e18` | `cross_balance == 3e18`, `cross_health == Liquidatable` |
  | `closeout_band` | same, collateral `-48e18` | `cross_balance == 2e18`, `cross_health == Closeout` |
  | `pending_chunks_are_projected` | a maker order with one pending chunk that opens `1e18` long at tick 1000 | the leg's `position.size == 1e18`, and `total.pnl` equals `project`'s |
  | `isolated_position` | Isolated, isolated balance `20e18`, otherwise the base case | `isolated.balance == 70e18`, `isolated.mm == 2_666_666_666_666_666_667`, `isolated_health == Healthy`, `total.usage` set, `total.mm == 0` |
  | `market_without_a_book_is_unknown` | non-zero position, no book | leg `unknown == NoBook`, `total == None`, `cross_health == None` |
  | `stale_mark_is_unknown` | `begin_block` past the feed's age | leg `unknown == NoMark`, `total == None` |
  | `unknown_gaps_with_resting_size` | gaps set unknown, one resting order | `unknown == NoGaps` |
  | `unknown_gaps_without_orders_use_zero` | gaps set unknown, no order | `facts` is `Some` |
  | `flat_account_has_no_legs` | collateral only | `markets.is_empty()`, `total == Some(Facts::default())`, `cross_health == Healthy` |
  | `reduce_only_order_counts_in_size_not_notional` | one reduce-only sell of `1e18` | `sell == 1e18`, `order_notional == 0` |

  (`closeout_band`: the threshold is `trunc(4e18 * 666666666666666666 / 1e18) = 2_666_666_666_666_666_664`, and
  `2e18` is below it.)
- [ ] **Step 2: Run** `rtk cargo test -p risex-views --test account`. Expected: FAIL to compile (crate missing).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(views): account margin and health from local state`.

### Task 2: The sweep

**Files:**
- Create: `crates/risex-views/src/sweep.rs`
- Test: `crates/risex-views/tests/sweep.rs`

**Interfaces:**
- Produces:
  ```rust
  /// Every account that has a position, an order, a pending chunk or a collateral balance, ascending user id.
  pub fn sweep(state: &State) -> Vec<AccountView>;
  /// The accounts of a sweep that are not healthy: (user, market for an Isolated position or None for Cross, health).
  pub fn unhealthy(views: &[AccountView]) -> Vec<(u32, Option<u16>, Health)>;
  ```
- One pass builds each user's active markets: iterate `state.positions()` (non-zero size), every book's orders
  (owner), and every book's `projected_fills()` (owner); then `fold_account` per user. The sweep must not call
  `account_view` per user, which would probe every market for every user.

- [ ] **Step 1: Write the failing tests.** `sweep_equals_account_view_for_every_user` (a state with five users
  across two markets: for each, the sweep's entry equals `account_view`), `flat_account_with_collateral_is_swept`,
  `account_with_only_an_order_is_swept`, `unhealthy_lists_cross_and_isolated` (one Cross account below
  maintenance, one Isolated position in closeout, one healthy: two rows, the Isolated one with its market).
- [ ] **Step 2: Run** `rtk cargo test -p risex-views --test sweep`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test -p risex-views`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(views): sweep every account in one pass`.

### Task 3: The market view

**Files:**
- Create: `crates/risex-views/src/market.rs`
- Test: `crates/risex-views/tests/market.rs`

**Interfaces:**
- Produces:
  ```rust
  #[derive(Debug, Clone, PartialEq, Eq)]
  pub struct MarketView {
      pub market: u16,
      pub prices: Option<Prices>,          // index, mark, impact bid and ask
      pub external_mark: Option<U256>,     // the mark feed's price
      pub funding: Funding, pub open_interest: u128,
      pub best_bid: Option<U256>, pub best_ask: Option<U256>, // price WAD of the best level with open depth
  }
  pub fn market_view(state: &State, market: u16) -> Option<MarketView>;
  /// Open size, WAD, on `side` at prices at least as good as `price` (the contract's `getTotalSizeUntilPrice`).
  pub fn size_until_price(state: &State, market: u16, side: Side, price: U256) -> Option<U256>;
  ```
- "Open depth" is the open steps of the orders resting on that side at the level, pending fills excluded. Read
  the contract's `getBestPrice` and `getTotalSizeUntilPrice` at v0.1.30 for the exact inclusive bound and rounding
  before writing the tests' expected values for `size_until_price`.

- [ ] **Step 1: Write the failing tests.** `best_prices_come_from_open_orders` (bids at ticks 990 and 995, asks at
  1005 and 1010: best bid `99.5e18`, best ask `100.5e18`), `fully_matched_level_is_not_best` (the bid at 995 is
  fully taken but unsettled: best bid is `99e18`), `level_with_both_sides_does_not_cross`,
  `size_until_price_sums_levels_to_the_bound`, `market_without_a_book_has_no_best_price` (`prices` still `Some`),
  `unknown_market_is_none`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-views --test market`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and `rtk cargo clippy --workspace --all-targets`. Expected:
  PASS, no warnings.
- [ ] **Step 5: Commit** `feat(views): market prices, funding and book depth`.

### Task 4: Compare with the chain's views, and the record

**Files:**
- Create: `bin/risex-audit/src/views.rs`; modify `main.rs`, `lib.rs`, `Cargo.toml` (`risex-views`)
- Create: `docs/audit/2026-11-views-verification.md`; modify spec sections 6 and 15
- Test: `bin/risex-audit/tests/views.rs`

**Interfaces:**
- Consumes: `risex_store::read`, `sweep`, `market_view`, the `view` helpers already in `replay.rs`.
- Produces: `risex-audit views --config --snapshot <file> --rpc <url> --out <dir>`. At the snapshot's block, in
  Multicall3 batches of at most 250 calls (the bot's limit under a 50M `eth_call` gas cap), for every swept
  account: `getTotalTokenBalanceInUSDC`, `getActiveMarkets`, `getTotalCrossInitialMargin`,
  `getTotalCrossMaintenanceMargin`, `getTotalCrossUnsettledUsdc`, `getTotalIsolatedMarginUsage`, then
  `getCrossMarginBalance` with the collateral just read; for every market: `getPerpsPrices`,
  `getPerpsExternalMarkPrice`, `getBestPrice` both sides, `getFundingPayments`.
  ```rust
  #[derive(Debug, Serialize)]
  pub struct ViewRow { pub kind: &'static str, // "account" or "market"
      pub key: u32, pub field: &'static str, pub local: String, pub chain: String }
  #[derive(Debug, Default, Serialize)]
  pub struct ViewsReport { pub accounts: u64, pub accounts_unknown: BTreeMap<&'static str, u64>,
      pub numbers_compared: u64, pub numbers_different: u64, pub markets: u16, pub market_numbers_different: u64,
      pub unhealthy_local: u64, pub unhealthy_chain: u64, pub active_bits_lagging: u64,
      pub sweep_ms: u64 }
  /// Pure: one account's view against the decoded chain answers.
  pub fn compare_account(view: &AccountView, chain: &ChainAccount) -> Vec<ViewRow>;
  ```
- Rules: an account whose view has an `Unknown` is counted by reason and not compared on the numbers that are
  `None`; collateral is compared whenever `stored` and the profit are known. A view that reverts on chain for a
  market (no mark) must meet `prices == None`. The active-market bitmap may hold a bit for a market the view does
  not consider active (it lags); count those, and report as a difference only a market the view has and the
  bitmap lacks. `sweep_ms` is the wall time of `sweep` alone on the loaded state.
- Health is compared as the bot derives it: `getCrossMarginBalance < getTotalCrossMaintenanceMargin` against
  `cross_health != Healthy`.

- [ ] **Step 1: Write the failing tests** for `compare_account`: `equal_numbers_give_no_rows`,
  `different_maintenance_margin_is_named`, `unknown_leg_is_not_compared`, `lagging_active_bit_is_not_a_difference`,
  `missing_active_bit_is_a_difference`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit --test views`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and clippy. Expected: PASS, no warnings.
- [ ] **Step 5: Commit** `feat(audit): compare local views with the contract's views`.
- [ ] **Step 6: Mainnet runs**, in the background, files in the session scratchpad. Three snapshots, each
  compared at its own block against the archive RPC:
  1. a fresh `risex-audit bootstrap` at block 26,708,573;
  2. the state carried over the recorded window: `bootstrap` at 26,708,333, then `shadow` to 26,708,573;
  3. the end snapshot of a new `risex-indexer run` of at least 600 seconds from a fresh bootstrap at the latest
     block: views of a state that was followed live.

  Expected if the views are right: 0 numbers different in all three; unknown accounts only for the reasons the
  import reported (markets whose book failed). Differences are triaged with `superpowers:systematic-debugging`
  and fixed with a failing test first; one that cannot be resolved is reported with its evidence, and the
  comparison is not weakened.
- [ ] **Step 7: Write `docs/audit/2026-11-views-verification.md`**: the three reports (accounts, numbers compared
  and different, unknown by reason, unhealthy accounts on both sides, lagging bits, sweep time), which cases the
  three states contained and which they did not (unhealthy accounts, Isolated positions, pending chunks at the
  compared block, a stale mark), the table "What the risk bot reads today" with each row marked proven or not,
  and the reproduce commands. Update spec section 6 (views are computed on demand, with the measured sweep time)
  and section 15.
- [ ] **Step 8: Commit** `docs(audit): views against the contract's views on mainnet`.

## Out of this plan

- The runtime handle to the live state and the risk bot's integration (another repository, another toolchain).
- Incremental views driven by deltas, an L2 depth feed, a network API.
- `getEpochsBehind`, rate-limit buckets, valuation of collateral tokens other than USDC.
- The zero price, risk-resolution planning, takeover and ADL gates.
