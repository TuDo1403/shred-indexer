# Mark Price, Resting Gaps and Margin Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Mirror the contract's mark price and resting gaps from events, make the Isolated maker credit exact, and
compute the contract's margin numbers, each proven against RISE mainnet.

**Architecture:** A pure oracle module in `risex-state` keeps the five evented inputs of the mark and computes it
for a block timestamp. The reducer applies oracle events, recomputes a resting gap at each resting `PlaceOrder`
from the mark and the order-book mirror, and uses the stored gap for the Isolated credit at maker settlement and in
projection. Margin is a set of pure functions over inputs the mirror already holds. `risex-audit` imports the
oracle and gap start state from storage and extends `replay` to carry and compare them.

**Tech Stack:** Rust, alloy (`sol!`, `U256`/`I256`), the existing `risex-abi`, `risex-source`, `risex-state`,
`risex-audit` crates. No new dependency.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (sections 3, 3a, 15).
**Research:** `docs/research/2026-11-mark-price-margin.md`, cited below as M§x. Every formula in this plan is from
it; read M§2, M§4, M§5 and M§6 before Task 1. R and Q are the two earlier research documents.

**Branch:** `feat/mark-margin`, cut from `feat/queue-mirror`.

## Global Constraints

- Contracts v0.1.30 only. Formulas are bit-exact: integer arithmetic, the rounding direction M states, checked
  overflow returning `MathError::Overflow`.
- Oracle "bps" are parts per 10,000; fee and band "bps" stay parts per 1,000,000 (M§1).
- No `eth_call` and no clock in `risex-state`. The block timestamp is an input (`State::begin_block`).
- Never guess: a value the mirror cannot determine is reported through `Inexact`, not approximated.
- `risex-state` stays pure: no I/O, no async, no new dependency.
- Serena for code, `rtk` for shell. Commits unsigned (`git commit --no-gpg-sign`), Conventional Commits, no AI
  attribution of any kind. Never commit `.serena/project.yml` or `.serena/.gitignore`.
- Historical chain data: subgraph first, then `https://archive.rpc.risechain.com`. No log scans on the public RPC.

## Decisions already made

- The premium EMA sample (`expWad`, M§2.4) is not ported. The stored value is in `PerpsPremiumEmaUpdated`, and the
  mark does not need the sample. `lastPremiumUpdate` and the mark-oracle config are not mirrored.
- Impact prices are taken from `PerpsImpactPricesUpdated`; the impact walk is not ported.
- The halt logic is not modelled; `FeedHaltUpdated` is applied.
- Margin is delivered as pure functions. Folding a whole account from `State` belongs to the views plan, because
  replay does not carry settled state between transactions.
- A book error or an oracle checkpoint error means the mirror diverged; the consumer stops and re-seeds (spec
  section 15). The reducer does not try to continue exactly.

## Review Focus

1. A Stork observation exactly at its age limit: `timestampNs + limit * 1e9 == now * 1e9` is fresh, one
   nanosecond older is stale and the fallback is served. Test in Task 1.
2. A resting buy placed while the account has no resting sell overwrites the ask gap with 0, and a fully filled
   GTC order writes nothing. Tests in Task 3.
3. A market whose oracle state or gaps were never seeded: the gap write and every later credit of that account
   are reported `Inexact`, not computed from zero. Tests in Tasks 3 and 4.
4. A user's own order removed earlier in the same transaction (expiry cleanup, self-trade, or an explicit cancel)
   that empties its side before a resting placement: reported, not guessed (M§4.5). Test in Task 3.
5. A halted or unbound feed gives "no mark", and a view that reverts at that block must agree. Tests in Tasks 1
   and 7.

---

### Task 1: Oracle model

**Files:**
- Create: `crates/risex-state/src/oracle.rs`
- Modify: `crates/risex-state/src/lib.rs` (add `pub mod oracle;`)
- Test: `crates/risex-state/tests/oracle.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const DEFAULT_MAX_AGE_SECS: u16 = 150;
  pub const MAX_PRICE: U256; // 2^88 - 1
  #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
  pub struct Feed {
      pub stork_value: I256, pub stork_timestamp_ns: u64,
      pub fallback_price: U256, pub fallback_timestamp_ns: u64,
      pub max_age_secs: u16, pub halted: bool, pub fallback_only: bool,
  }
  impl Feed { pub fn price(&self, now: u64) -> Option<U256>; }
  #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
  pub struct MarketOracle {
      pub impact_bid: U256, pub impact_ask: U256, pub premium_ema: i128,
      pub index_feed: Option<B256>, pub mark_feed: Option<B256>, // price ids
  }
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub struct Prices { pub index: U256, pub mark: U256, pub bid: U256, pub ask: U256 }
  #[derive(Default, Clone, Debug)]
  pub struct Oracle { /* feeds by price id, markets by id */ }
  impl Oracle {
      pub fn feed(&self, id: &B256) -> Option<&Feed>;
      pub fn feed_mut(&mut self, id: B256) -> &mut Feed;          // inserts a default
      pub fn market(&self, id: u16) -> Option<&MarketOracle>;
      pub fn market_mut(&mut self, id: u16) -> &mut MarketOracle; // inserts a default
      pub fn prices(&self, market: u16, now: u64) -> Option<Prices>;
  }
  pub fn median3(a: U256, b: U256, c: U256) -> U256;
  ```
- `Feed::price` is M§2.2 without the transaction pin. `Oracle::prices` is M§2.3; `None` when the market or either
  feed is unknown or unbound, or either feed has no price. `bid`/`ask` are the normalized ones (0 reads as index).

- [ ] **Step 1: Write the failing tests** in `crates/risex-state/tests/oracle.rs`. `e18(n)` is `n * 10^18`.

  | Test | Setup | Assert |
  |---|---|---|
  | `fresh_stork_is_served` | value `100e18`, `stork_timestamp_ns = 850e9`, `max_age_secs = 0`, `now = 1000` | `Some(100e18)` |
  | `stork_one_nanosecond_past_the_limit_falls_back` | same, timestamp `849_999_999_999`, fallback `99e18` at `990e9` | `Some(99e18)` |
  | `stale_stork_and_stale_fallback_is_no_price` | as above, fallback at `1` | `None` |
  | `configured_age_replaces_the_default` | `max_age_secs = 10`, timestamp `989e9`, no fallback | `None`; with `990e9` `Some` |
  | `halted_feed_has_no_price` | fresh Stork, `halted`, `fallback_only` both true | `None` |
  | `fallback_only_ignores_stork` | fresh Stork `100e18`, `fallback_only`, fallback `99e18` fresh | `Some(99e18)` |
  | `non_positive_or_oversized_value_is_invalid` | value `0`, `-1`, `2^88`, no fallback | `None` each; `2^88 - 1` is `Some` |
  | `mark_is_the_median` | `I = 100e18`, ema `+1e18`, bid `99e18`, ask `102e18`, `E = 100.2e18` | mark `100.5e18`, index `100e18` |
  | `empty_impact_side_reads_as_index` | same with bid `0` | mark `101e18`, `bid == 100e18` |
  | `negative_premium_floors_at_zero` | ema `-200e18`, bid `99e18`, ask `102e18` | mark `100.2e18` |
  | `impact_mid_is_floored` | bid `1`, ask `2` wei, `I = E = 10`, ema `0` | mark `10`, and `median3(10, 1, 10) == 10`; a second case `I = E = 1`, ema 0 gives mark `1` |
  | `unbound_feed_is_no_mark` | market with `index_feed = None` | `prices` is `None` |

- [ ] **Step 2: Run** `rtk cargo test -p risex-state --test oracle`. Expected: FAIL to compile, `oracle` not found.
- [ ] **Step 3: Implement `oracle.rs`.** Feeds in a `HashMap<B256, Feed>`, markets in a `HashMap<u16, MarketOracle>`.
  Freshness is compared in nanoseconds in `u128`. `p1 = max(index + premium_ema, 0)` in `I256`.
- [ ] **Step 4: Run** the same command. Expected: PASS, 12 tests.
- [ ] **Step 5: Commit** `feat(state): oracle feeds and the mark price`.

### Task 2: Oracle events in the reducer

**Files:**
- Modify: `crates/risex-state/src/state.rs` (`Contracts` gains `oracle`, `stork`; `State` gains `oracle`, `now`)
- Modify: `crates/risex-state/src/reduce.rs`
- Modify: every constructor of `Contracts` (`rtk rg -n "Contracts \{" crates bin`), filled from
  `Emitters::address("oracle")` / `("stork")` in the audit tool
- Test: `crates/risex-state/tests/reduce_oracle.rs`, helpers in `tests/common/mod.rs`

**Interfaces:**
- Consumes: Task 1.
- Produces:
  ```rust
  impl State {
      pub fn begin_block(&mut self, timestamp: u64);
      pub const fn oracle(&self) -> &Oracle;
      pub fn oracle_mut(&mut self) -> &mut Oracle;      // seeding
      pub fn prices(&self, market: u16) -> Option<Prices>; // oracle.prices(market, now)
  }
  pub enum ReduceError { /* existing */ MarkCheckpoint { market: u16, mirrored: Option<Prices>, mark: U256, index: U256 } }
  ```
- Event handling, each only from its own emitter (the Stork contract for `ValueUpdate`, the oracle for the rest).
  Find the exact variant names in `risex-abi` (`rtk rg -n "<EventName>" crates/risex-abi`):

  | Event | Effect |
  |---|---|
  | `ValueUpdate(id, timestampNs, quantizedValue)` | set the feed's Stork observation |
  | `FallbackPriceUpdated(priceId, price, timestampNs)` | set the fallback |
  | `FeedHaltUpdated`, `FeedFallbackOnlyUpdated` | set the flag |
  | `FeedConfigured(priceId, config)` | set `max_age_secs` |
  | `PerpsFeedsConfigured(marketId, markPriceId, indexPriceId)` | bind both feeds |
  | `PerpsImpactPricesUpdated(marketId, bid, ask)` | set both |
  | `PerpsPremiumEmaUpdated(marketId, premiumEma)` | set |
  | `OracleData(marketId, markPrice, indexPrice)` | checkpoint: if `prices(market)` is `Some` and differs in mark or index, return `MarkCheckpoint`. If it is `None` because the market was never seeded, `Applied::Ignored` |

  `OracleData` distinguishes "never seeded" from "seeded, no price": the first is when the market or one of its
  bound feeds is absent from the maps. A seeded market with no price at an `OracleData` log is a `MarkCheckpoint`.

- [ ] **Step 1: Write the failing tests.** `mark_follows_the_events`: bind feeds, two `ValueUpdate`s, impact and
  EMA events with the Task 1 `mark_is_the_median` numbers, `begin_block(1000)`, assert `prices(1).mark ==
  100.5e18`. `oracle_data_checkpoint_passes` and `oracle_data_checkpoint_fails` (`markPrice` off by 1 wei returns
  `MarkCheckpoint`). `oracle_data_before_any_seed_is_ignored`. `value_update_from_another_contract_is_ignored`
  (emitter is not Stork: state unchanged). `stale_feed_after_a_later_block` (`begin_block(1001)` with a Stork
  stamp of `850e9` and no fallback: `prices` is `None`).
- [ ] **Step 2: Run** `rtk cargo test -p risex-state --test reduce_oracle`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.** Follow the emitter-guard pattern already in `State::apply`.
- [ ] **Step 4: Run** `rtk cargo test -p risex-state`. Expected: PASS, all existing tests still green.
- [ ] **Step 5: Commit** `feat(state): apply oracle events and check OracleData`.

### Task 3: Resting gaps

**Files:**
- Create: `crates/risex-state/src/gaps.rs`
- Modify: `crates/risex-state/src/ids.rs` (`RestingOrderId::new(side, owner, slot)`), `book/query.rs`,
  `state.rs`, `reduce.rs`, `lib.rs`
- Test: `crates/risex-state/tests/gaps.rs`, `crates/risex-state/tests/reduce_gaps.rs`

**Interfaces:**
- Consumes: `State::prices` (Task 2), the book mirror.
- Produces:
  ```rust
  #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
  pub struct Gaps { pub bid: u128, pub ask: u128 }
  /// M§4.3. `buy`/`sell` are the account's resting sizes before the order; only "zero or not" is read.
  pub fn staged_gaps(stored: Gaps, has_buy: bool, has_sell: bool, side: Side, price: U256, mark: U256)
      -> Result<Gaps, MathError>;
  impl Book { pub fn resting_steps(&self, user: u32, side: Side) -> u64; } // open steps, reduce-only included
  impl State {
      pub fn seed_gaps(&mut self, market: u16, user: u32, gaps: Gaps);
      pub fn set_gaps_complete(&mut self, market: u16); // an account with no entry has zero gaps
      pub fn gaps(&self, market: u16, user: u32) -> Option<Gaps>; // None = unknown
  }
  pub enum Inexact { /* existing */ RestingGap }
  ```
- `resting_steps` looks up the 256 possible slots of `(side, user)` in the order map; it must not scan every order.
- Reducer rule at a `PlaceOrder` whose id is resting, owner `u`, market `m` (M§4.5):
  1. `mark = prices(m)`, `stored = gaps(m, u)`, `B`/`S` from `book(m).resting_steps` **excluding the order just
     rested**. The reducer applies the gap rule before it calls `Book::rest`, or subtracts the order's own steps.
  2. If the mark is `None`, the gaps are unknown, or the market has no book: mark `(m, u, RestingGap)` and set the
     account's gaps to unknown (remove the entry and remember it in an `unknown` set that wins over
     `set_gaps_complete`).
  3. If an earlier `CancelOrder` in this transaction removed an order of `u` in `m` on a side that is now empty and
     whose stored gap is non-zero: same as 2. This is the one case where M§4.5's add-back could change the result,
     and it is not derivable from logs alone.
  4. Otherwise store `staged_gaps(...)`.
  A non-resting `PlaceOrder` writes nothing. `RestingGapsBackfilled(account, marketId, gaps)` from the perps
  manager assigns the struct and clears "unknown".
- The tx-scoped set for rule 3 is cleared in `end_tx`.

- [ ] **Step 1: Write the failing tests** in `tests/gaps.rs`, mark `100e18` unless stated:

  | Test | Input | Result |
  |---|---|---|
  | `first_buy_above_the_mark_sets_bid_and_clears_ask` | stored `(5e18, 7e18)`, no sizes, buy at `103e18` | `(3e18, 0)` |
  | `existing_buys_keep_the_larger_gap` | stored `(5e18, 7e18)`, `has_buy`, buy at `103e18` | `(5e18, 0)` |
  | `sell_below_the_mark_ratchets_ask` | stored `(0, 1e18)`, `has_sell`, sell at `98e18` | `(0, 2e18)` |
  | `buy_below_the_mark_on_an_empty_side_lowers_bid_to_zero` | stored `(5e18, 0)`, buy at `99e18` | `(0, 0)` |
  | `other_side_with_size_is_kept` | stored `(0, 7e18)`, `has_sell`, buy at `101e18` | `(1e18, 7e18)` |

  and in `tests/reduce_gaps.rs`: `resting_order_writes_the_gap` (seeded oracle, book and zero gaps; a resting buy at
  3 above the mark; `gaps` is `Some((3e18, 0))`), `fully_filled_order_writes_nothing`,
  `unseeded_oracle_marks_the_gap_inexact` (then `gaps` is `None` although the market is complete),
  `own_cancel_that_empties_a_side_with_a_gap_is_inexact`, `own_cancel_with_a_zero_gap_is_exact`,
  `backfill_assigns_and_clears_unknown`, `resting_steps_counts_reduce_only_and_ignores_other_users`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-state --test gaps --test reduce_gaps`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test -p risex-state`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(state): resting gaps from the placement mark`.

### Task 4: The Isolated maker credit

**Files:**
- Modify: `crates/risex-state/src/gaps.rs` (`isolated_fill_credit`), `reduce.rs` (maker chunk path, currently
  marks `Inexact::IsolatedMakerCredit` near `reduce.rs:315`), `projection.rs`
- Modify: callers of `project` (`rtk rg -n "project\(" crates bin`)
- Test: `crates/risex-state/tests/gaps.rs`, `tests/reduce_fills.rs`, `tests/projection.rs`

**Interfaces:**
- Produces:
  ```rust
  /// M§4.8: ceil(gap * kept / 1e18); kept is |size_after| on a flip, else claim_size; 0 on a close or a zero gap.
  pub fn isolated_fill_credit(size_before: i128, size_after: i128, claim_size: U256, gap: u128)
      -> Result<U256, MathError>;
  pub fn project(stored: Position, chunks: &[ProjectedChunk], step_size: u64, step_price: u64,
      max_leverage: u8, gaps: Option<Gaps>) -> Result<Projected, MathError>;
  pub struct Projected { /* existing */ pub credit_unknown: bool }
  ```
- Reducer: at a maker chunk of an Isolated position, after `apply_fill`, read `gaps(m, u)`. `Some`: add the credit
  to `isolated_balance` with `to_uint112`, and do not mark `IsolatedMakerCredit`. `None`: keep today's behaviour.
  The gap side is the maker's side (`bid` when the maker bought).
- `project` applies the same credit per chunk when the position is Isolated; with `gaps == None` and an Isolated
  position with at least one chunk it sets `credit_unknown`.

- [ ] **Step 1: Write the failing tests.**

  | Test | Input | Credit |
  |---|---|---|
  | `increase_credits_the_chunk` | before `1e18`, after `1.5e18`, claim `0.5e18`, gap `2e18` | `1e18` |
  | `credit_rounds_up` | before `0`, after `5e17`, claim `5e17`, gap `3` | `2` |
  | `flip_credits_the_new_leg_only` | before `-1e18`, after `2e18`, claim `3e18`, gap `2e18` | `4e18` |
  | `close_credits_nothing` | before `1e18`, after `0`, claim `1e18`, gap `2e18` | `0` |
  | `partial_reduction_credits_the_chunk` | before `2e18`, after `1e18`, claim `1e18`, gap `2e18` | `2e18` |

  In `reduce_fills.rs`: `isolated_maker_chunk_with_a_known_gap_is_exact` (isolated balance grows by `1e18`,
  `inexact()` is empty) and `isolated_maker_chunk_with_an_unknown_gap_is_reported` (existing behaviour, renamed
  if a test already covers it). In `projection.rs`: `projection_adds_the_credit_per_chunk` (two chunks, sum of
  both credits) and `projection_without_gaps_flags_the_credit`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-state`. Expected: FAIL to compile (`project` arity, missing fn).
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(state): exact Isolated maker credit in settlement and projection`.

### Task 5: Margin

**Files:**
- Create: `crates/risex-state/src/margin.rs`; modify `lib.rs`, `state.rs` (`Market` gains
  `maintenance_margin_factor: U256`, set from `OpenMarket` / `UpdateMarketConfig` in `reduce.rs`; update every
  `Market { .. }` constructor and the verifier's market seeding in `bin/risex-audit/src/verify.rs`)
- Test: `crates/risex-state/tests/margin.rs`

**Interfaces:**
- Produces (M§5.1, 5.2, 5.4):
  ```rust
  pub const CLOSEOUT_MARGIN_FACTOR: u128 = 666_666_666_666_666_666;
  pub struct MarketInput {
      pub position: Position,        // projected, leverage already effective
      pub pnl: I256,                 // realized by the pending chunks
      pub buy: U256, pub sell: U256, // effective resting sizes, WAD
      pub order_notional: U256,      // ordinary orders only
      pub gaps: Gaps, pub mark: U256, pub accumulated_funding: i128,
      pub maintenance_margin_factor: U256,
  }
  #[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
  pub struct Facts { pub pnl: I256, pub funding: I256, pub unsettled: I256,
      pub usage: U256, pub im: U256, pub mm: U256, pub position_mm: U256 }
  pub fn market_facts(m: &MarketInput) -> Result<Facts, MathError>; // Cross fills funding/unsettled/im/mm/position_mm, Isolated fills usage; pnl always
  impl Facts { pub fn add(&mut self, other: &Facts) -> Result<(), MathError>; }
  pub struct Balances { pub collateral: I256, pub cross_balance: I256, pub free_cross: U256 }
  pub fn balances(stored: I256, total: &Facts) -> Result<Balances, MathError>;
  pub struct Isolated { pub balance: I256, pub mm: U256, pub im: U256 }
  pub fn isolated(m: &MarketInput) -> Result<Isolated, MathError>;
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub enum Health { Healthy, Liquidatable, Closeout }
  pub fn health(balance: I256, margin: U256) -> Result<Health, MathError>;
  pub fn skew(size: i128, buy: U256, sell: U256) -> Result<U256, MathError>;
  pub fn reserve(gaps: Gaps, buy: U256, sell: U256) -> Result<U256, MathError>;
  ```
- [ ] **Step 1: Write the failing tests.** Base case: Cross, size `2e18`, quote `-150e18`, leverage 10,
  `last_funding = 0`, `accumulated_funding = 3e18`, mark `100e18`, buy `1e18`, sell `5e18`, gaps `(1e18, 0)`,
  factor `75e18`.

  | Test | Assert |
  |---|---|
  | `skew_takes_the_worse_side` | `skew == 3e18`; with size `-2e18`: `max(1e18, 7e18) == 7e18` |
  | `reserve_rounds_each_side_up` | gaps `(3, 3)`, buy `5e17`, sell `5e17`: `4` |
  | `cross_facts` | `im == 31e18`, `mm == 4e18`, `position_mm == 2_666_666_666_666_666_667`, `unsettled == 50e18`, `funding == 6e18`, `usage == 0` |
  | `isolated_usage` | same input, Isolated, `isolated_balance = 20e18`, `order_notional = 400e18`: `usage == 20e18 + 40e18 + 1e18`, `im == mm == 0` |
  | `isolated_position` | Isolated as above: `balance == 20e18 + 50e18 - 6e18`, `mm == 2_666_666_666_666_666_667`, `im == 20e18` |
  | `balances_follow_the_fold` | stored `100e18`, facts of `cross_facts` with `pnl = 5e18`: `collateral == 99e18`, `cross_balance == 149e18`, `free_cross == 118e18` |
  | `free_cross_floors_at_zero` | stored `-200e18`: `free_cross == 0` |
  | `health_thresholds` | margin `9e18`: balance `9e18` Healthy; `9e18 - 1` Liquidatable; `5_999_999_999_999_999_995` Liquidatable; `5_999_999_999_999_999_994` Closeout; margin `0`, balance `0` Healthy |

- [ ] **Step 2: Run** `rtk cargo test -p risex-state --test margin`. Expected: FAIL to compile.
- [ ] **Step 3: Implement** with `full_mul_div_up`, `s_mul_wad`, `mul_wad_up` from `math.rs`.
- [ ] **Step 4: Run** `rtk cargo test --workspace`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(state): margin facts, balances and the liquidation predicate`.

### Task 6: Import the oracle and the gaps; verify the gap per transaction

**Files:**
- Modify: `bin/risex-audit/src/locate.rs` (a step for a fixed-size array element if `Step` lacks one: element `i`
  of a fixed array is at `slot + i * element_slots`), `import.rs`, `verify.rs`
- Test: `bin/risex-audit/tests/locate.rs`, `tests/import.rs`, `tests/verify.rs`

**Interfaces:**
- Consumes: `Storage`, `ImportCtx`, `locate`, `extract` (existing); `Oracle`, `Gaps`.
- Produces:
  ```rust
  /// Every market's two oracle words, each bound feed's price id and policy word, and its Stork word (M§2.1, 6.1).
  pub fn import_oracle(storage: &mut impl Storage, ctx: &ImportCtx<'_>, oracle: Address, stork: Address,
      markets: u16) -> eyre::Result<Oracle>;
  /// The non-zero `restingGaps` of users `1..=users` in one market (M§4.1).
  pub fn import_gaps(storage: &mut impl Storage, ctx: &ImportCtx<'_>, market: u16)
      -> eyre::Result<Vec<(u32, Gaps)>>;
  ```
- Stork's value word is `keccak256(id ‖ 3)`: low 64 bits `timestampNs`, the rest `quantizedValue` (M§2.9). A feed's
  `max_age_secs` comes from the policy word, not from the market's read limit.
- Verifier: seed `gaps(m, u)` from the pre-state word of `TradingAccount[m][u].restingGaps` for every
  (market, user) the transaction's events name, and compare `restingGaps.bid` / `.ask` after the transaction when
  the mirror's value is known. Add the member to `in_scope` so an unchecked write shows as uncovered.

- [ ] **Step 1: Write the failing tests.** `locate.rs`: `fixed_array_element_is_offset_by_its_size` (oracle market
  1 price word is root + 2, EMA word root + 3). `import.rs` with `MapStorage`: `oracle_import_reads_market_and_feeds`
  (one market bound to two feeds; assert `prices(1, now)` equals the Task 1 median case),
  `halted_feed_imports_as_halted`, `gaps_import_skips_zero_slots` (three users, one non-zero: one entry, bid in
  the low 128 bits). `verify.rs`: `isolated_maker_credit_fixture_is_exact`: record one of the
  `IsolatedMakerCredit` transactions of market 1 (makers `0x960` and `0xaf6`, see
  `docs/audit/2026-11-reducer-verification.md`; `risex-audit verify` lists them in its verdicts) as `fixtures/verify/isolated_credit/{receipt,pre,diff}.json` the way the
  existing fixtures were recorded; assert no mismatch, `inexact` empty, and `position.isolatedUsdcBalance` among
  the compared fields.
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and `rtk cargo clippy --workspace --all-targets`. Expected: PASS,
  no warnings.
- [ ] **Step 5: Mainnet smoke test** (`#[ignore]`, run by hand): import the oracle at block 26,812,400 and assert
  `prices(1, timestamp)` equals `getPerpsPrices(1)` at that block, and `import_gaps(1)` contains user 2400 with
  `bid == 1_924_585_085_587_971_880` (M§4.1).
- [ ] **Step 6: Commit** `feat(audit): import oracle state and resting gaps, verify gaps per transaction`.

### Task 7: Replay with the mark, the gaps and margin, and the mainnet run

**Files:**
- Modify: `bin/risex-audit/src/replay.rs`, `verify.rs` (`verify_tx` takes one carried struct instead of `books`)
- Create: `docs/audit/2026-11-mark-margin-verification.md`
- Modify: spec section 15
- Test: `bin/risex-audit/tests/replay.rs`

**Interfaces:**
- Produces:
  ```rust
  /// What replay carries from one transaction to the next.
  pub struct Carried { pub books: BTreeMap<u16, Book>, pub oracle: Oracle,
      pub gaps: BTreeMap<(u16, u32), Gaps>, pub gaps_complete: BTreeSet<u16>, pub gaps_unknown: BTreeSet<(u16, u32)> }
  ```
  `verify_tx(..., carried: &mut Carried, timestamp: u64)` moves these into the fresh `State`, calls
  `begin_block(timestamp)`, and moves them back. `risex-audit verify` passes an empty `Carried` and the
  timestamp of the transaction's block (from the block header; replay has it in the recorded envelope).
- Replay additions:
  1. At the start block: `import_oracle` for all markets, `import_gaps` for each listed market, mark those
     markets complete.
  2. Every transaction is applied with its block's timestamp. A `MarkCheckpoint` error is written to
     `mark-errors.jsonl` and counted; the run continues with the oracle as it is.
  3. Count transactions that carry a `ValueUpdate` and, after it, any oracle-reading event (`PlaceOrder`,
     `OracleData`, `SnapshotPremiumIndex`): the pin corner of M§2.2. Report the count.
  4. At the end block: a second `import_gaps` per listed market, compared with the carried gaps
     (`gaps-diff.jsonl`: market, user, mirrored, stored); `prices(m)` for every market against
     `getPerpsPrices(m)` at that block, a reverting view matching `None`; `import_oracle` again and a field
     comparison with the carried oracle.
  5. Margin sample: every user holding an order in a listed book whose `getActiveMarkets` is a subset of the
     listed markets, at most 200 users. Build each `MarketInput` from `getPosition`, the carried gaps, the book
     (`resting_steps * step_size`; `order_notional` as the per-order floors of M§5.7 over ordinary orders), the
     mark from the carried oracle, `accumulated` and the config from views; compare `im`, `mm`, `unsettled`,
     `usage` with `getTotalCrossInitialMargin`, `getTotalCrossMaintenanceMargin`, `getTotalCrossUnsettledUsdc`,
     `getTotalIsolatedMarginUsage`, and `cross_balance` with `getCrossMarginBalance(getTotalTokenBalanceInUSDC)`.
     Write `margin.jsonl`.
- Totals printed: `OracleData` checkpoints passed and failed, gap writes applied, gap writes inexact, gaps
  differing at the end, Isolated credits applied, `IsolatedMakerCredit` remaining, marks equal to the view, margin
  users compared and numbers differing.

- [ ] **Step 1: Write the failing tests** in `tests/replay.rs`: `carried_oracle_survives_between_transactions`
  (two synthetic transactions: the first sets a Stork value, the second's `OracleData` passes),
  `gap_diff_reports_a_differing_side`, `mark_checkpoint_error_does_not_drop_the_oracle`.
- [ ] **Step 2: Run** `rtk cargo test -p risex-audit --test replay`. Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** `rtk cargo test --workspace` and `rtk cargo clippy --workspace --all-targets`. Expected: PASS.
- [ ] **Step 5: Commit** `feat(audit): replay the mark, the gaps and margin`.
- [ ] **Step 6: Mainnet run** in the background, output to the session scratchpad:

  ```bash
  cargo run --release -p risex-audit -- replay --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --dir recordings --from 26708334 --to 26708573 --market 1 --market 2 --market 16 --market 12 --market 17 --market 47 --out <scratchpad>/replay5
  ```

  Expected if the model is right: 0 failed checkpoints (about 24,000 `OracleData`), 0 gaps differing, 0
  `IsolatedMakerCredit` (20 in plan 4), 0 settled mismatches, every mark equal to its view, 0 margin numbers
  differing. Any other outcome is triaged with `superpowers:systematic-debugging` and fixed with a failing test
  first; if it cannot be resolved, it is reported with the evidence and the comparison is not weakened.
- [ ] **Step 7: Write `docs/audit/2026-11-mark-margin-verification.md`** in the shape of
  `docs/audit/2026-11-queue-verification.md`: the result table with the real numbers, what the window exercised
  and what it did not (fallback and halted feeds, a gap lowered to zero, post-only batches, Isolated margin,
  liquidation predicates), defects found, the verdict on M's open questions 1 to 14, the reproduce command, and
  the limits. Update spec section 15: close what closed, keep what did not.
- [ ] **Step 8: Commit** `docs(audit): mark, gap and margin verification against mainnet`.

## Out of this plan

- A second recorded window chosen to contain a budget-stopped settlement, a reduce-only adjustment and a
  liquidation in a mirrored market, and the differential fuzz against real bytecode (spec section 12).
- Folding a whole account's margin from live state, and the liquidatable-accounts view: the views plan.
- Shred timestamps (M open question 3): the shred-source plan.
- The premium EMA sample, the impact walk, the halt logic, risk resolution, takeover and ADL gates.
