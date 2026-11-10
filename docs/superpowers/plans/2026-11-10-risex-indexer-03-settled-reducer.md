# RISEx Indexer, Plan 3: Settled-State Reducer and Per-Transaction Verification

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A pure Rust reducer that reproduces the contracts' stored positions, collateral balances, open interest,
funding state, fee tiers and account registry from events, and a harness that proves it against mainnet one
transaction at a time.

**Architecture:** `crates/risex-state` holds the arithmetic, the state and `apply(event)`. It does no I/O. The
harness lives in `bin/risex-audit`: for one mainnet transaction it loads the storage the transaction read (its
pre-state), seeds the reducer with the entities the events name, applies the events in log order, and compares
every in-scope field with the storage the transaction wrote. No bootstrap and no local EVM are needed, and every
sampled transaction is an independent test.

**Tech Stack:** Rust 2024, alloy 2 (`U256`, `I256`, primitives), the workspace from plans 1 and 2.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md`. The formulas come from
`docs/research/2026-11-settled-state-transitions.md` (called **R** below, cited as R§2.0 and so on). R travels with
this plan: where a step says "per R§x", that section is the specification, with its `file:line` anchors into
contracts v0.1.30.

## Global Constraints

- Contracts version: v0.1.30 only (live on mainnet from block 26,616,862). Transactions before that block are not
  valid test inputs.
- `risex-state` is pure: no I/O, no async, no clocks, no floats, no `unsafe`. Integer arithmetic only, with the
  widths and rounding of R§1.3. Overflow that the contract would revert on is an error, never a wrap.
- "Bps" is parts per 1,000,000. Funding values are plain WAD `int128`. `matchedSize` and `claimSize` are WAD
  sizes (R summary, R§1.1).
- Not handled exactly in this plan, by design (they need the order-book queue or the mark price, plans 4 and 5):
  a taker level that flips a position (R§5.1) and the Isolated maker credit (R§2.2 step 3). The reducer must
  detect each, report it, and mark the affected position inexact. It must never apply a guess silently.
- `risex-audit` remains verification tooling and may call `debug_traceTransaction`. `risex-state` must not depend
  on `risex-audit` or `risex-source`.
- Workspace lints, toolchain, alloy version as before. Commits: Conventional Commits, unsigned
  (`git commit --no-gpg-sign`), no AI attribution. Branch `feat/settled-reducer` from `feat/event-audit`.

## Review Focus

1. Truncation toward zero on negative values (`sMulWad`, the trading fee): `-1.5` becomes `-1`, not `-2`. Tests in
   Task 1.
2. A fill applied to a flat position still advances `lastFundingPayment` (R§2.0 step 2). Test in Task 3.
3. A short bought exactly to zero versus a long sold exactly to zero in the taker flip test (R§2.1): the first
   counts as a flip, the second does not. Test in Task 4.
4. A transaction ending with a taker accumulator that never saw its `PlaceOrder`: an error, not a dropped fill.
   Test in Task 4.
5. An event from the right ABI but the wrong contract (an unrelated emitter): ignored, state unchanged. Test in
   Task 4.

---

## File structure

```
crates/risex-state/Cargo.toml
crates/risex-state/src/lib.rs        module list, re-exports
crates/risex-state/src/math.rs       WAD helpers, fee, funding payment, initial margin, fill quote
crates/risex-state/src/ids.rs        Side, order-id accessors, tick price, token-to-WAD
crates/risex-state/src/position.rs   Position, MarginMode, FillOutcome, apply_fill
crates/risex-state/src/state.rs      State, Market, User, Contracts, lookups
crates/risex-state/src/reduce.rs     apply(log address, event), taker accumulator, Applied, Inexact, ReduceError
bin/risex-audit/src/locate.rs        field path -> storage slot (forward use of the layout)
bin/risex-audit/src/verify.rs        pre-state seeding, comparison, the `verify` command
docs/audit/2026-11-reducer-verification.md   results (Task 8)
```

---

### Task 1: Arithmetic

**Files:**
- Create: `crates/risex-state/Cargo.toml`, `src/lib.rs`, `src/math.rs`
- Test: `crates/risex-state/tests/math.rs`

**Interfaces:**
- Produces (all in `risex_state::math`; `MathError::Overflow` wherever the contract's checked math would revert):

```rust
pub const WAD: u128 = 1_000_000_000_000_000_000;
pub const BPS_DENOMINATOR: i64 = 1_000_000;

pub fn mul_wad(x: U256, y: U256) -> Result<U256, MathError>;        // floor(x*y/1e18)
pub fn mul_wad_up(x: U256, y: U256) -> Result<U256, MathError>;     // ceil(x*y/1e18)
pub fn s_mul_wad(x: I256, y: I256) -> Result<I256, MathError>;      // trunc toward zero
pub fn div_wad(x: U256, y: U256) -> Result<U256, MathError>;        // floor(x*1e18/y); y == 0 is an error
pub fn full_mul_div_up(x: U256, y: U256, d: U256) -> Result<U256, MathError>;  // ceil(x*y/d), 512-bit product
pub fn trading_fee(quote: U256, fee_ppm: i32) -> Result<I256, MathError>;      // quote*ppm/1e6, trunc toward zero
pub fn raw_liquidation_fee(quote: U256) -> Result<U256, MathError>;            // floor(quote*10_000/1_000_000)
pub fn funding_payment(size: i128, last: i128, accumulated: i128) -> Result<I256, MathError>;  // s_mul_wad(accumulated-last, size); the subtraction is checked int128
pub fn initial_margin(size: U256, price: U256, leverage_wad: U256) -> Result<U256, MathError>; // full_mul_div_up
pub fn fill_quote(maker_side: Side, size: U256, price: U256) -> Result<U256, MathError>;       // Sell: mul_wad_up, Buy: mul_wad; must fit uint128
```

`Side` is defined in Task 2's `ids.rs`; create that file's enum in this task so `fill_quote` compiles.

- [ ] **Step 1: Create the branch and crate.** `git switch -c feat/settled-reducer`. The crate depends on `alloy`
  (workspace, features `std`) and `thiserror`, and has `proptest` as a dev-dependency.

- [ ] **Step 2: Write the failing tests** in `tests/math.rs`

```rust
#[test] fn mul_wad_floors()      { assert_eq!(mul_wad(u(3), u(500_000_000_000_000_000)).unwrap(), u(1)); }      // 1.5 -> 1
#[test] fn mul_wad_up_ceils()    { assert_eq!(mul_wad_up(u(3), u(500_000_000_000_000_000)).unwrap(), u(2)); }   // 1.5 -> 2
#[test] fn mul_wad_up_exact()    { assert_eq!(mul_wad_up(u(2), u(WAD)).unwrap(), u(2)); }
#[test] fn s_mul_wad_truncates_toward_zero() {
    assert_eq!(s_mul_wad(i(-3), i(500_000_000_000_000_000)).unwrap(), i(-1));   // -1.5 -> -1
    assert_eq!(s_mul_wad(i(3), i(-500_000_000_000_000_000)).unwrap(), i(-1));
    assert_eq!(s_mul_wad(i(3), i(500_000_000_000_000_000)).unwrap(), i(1));
}
#[test] fn div_wad_floors()      { assert_eq!(div_wad(u(1), u(3)).unwrap(), u(333_333_333_333_333_333)); }
#[test] fn div_wad_by_zero_errs(){ assert!(div_wad(u(1), u(0)).is_err()); }
#[test] fn full_mul_div_up_uses_a_wide_product() {
    // (2^255 * 4) / 2^255 = 4: the product overflows 256 bits, the result does not.
    let big = U256::from(1) << 255;
    assert_eq!(full_mul_div_up(big, u(4), big).unwrap(), u(4));
    assert_eq!(full_mul_div_up(u(10), u(1), u(3)).unwrap(), u(4));               // 3.33 -> 4
}
#[test] fn trading_fee_truncates_toward_zero_and_is_per_million() {
    assert_eq!(trading_fee(u(1_000_001), 5).unwrap(), i(5));                     // 5.000005
    assert_eq!(trading_fee(u(1_000_001), -5).unwrap(), i(-5));                   // rebate
    assert_eq!(trading_fee(u(1_999_999), -1).unwrap(), i(-1));                   // -1.999999 -> -1
}
#[test] fn raw_liquidation_fee_is_one_percent_floored() { assert_eq!(raw_liquidation_fee(u(199)).unwrap(), u(1)); }
#[test] fn funding_payment_matches_r_1_3() {
    assert_eq!(funding_payment(2 * W, W, 3 * W / 2).unwrap(), i(W));             // (1.5-1)*2 = 1
    assert_eq!(funding_payment(-3, 0, (W / 2)).unwrap(), i(-1));                 // -1.5 -> -1
}
#[test] fn funding_payment_checks_the_int128_subtraction() { assert!(funding_payment(1, i128::MIN, 1).is_err()); }
#[test] fn initial_margin_ceils() {
    // ceil(1e18 * (100e18+1) / 20e18) = 5e18 + 1
    assert_eq!(initial_margin(u(WAD), u(100 * WAD + 1), u(20 * WAD)).unwrap(), u(5 * WAD + 1));
}
#[test] fn fill_quote_rounds_by_maker_side() {
    let half = u(500_000_000_000_000_000);
    assert_eq!(fill_quote(Side::Sell, u(3), half).unwrap(), u(2));
    assert_eq!(fill_quote(Side::Buy, u(3), half).unwrap(), u(1));
}
#[test] fn fill_quote_must_fit_uint128() { assert!(fill_quote(Side::Buy, U256::MAX >> 64, u(WAD) << 64).is_err()); }

proptest! {
    // Each helper against arbitrary-precision arithmetic written the long way (U512 or num-bigint in the test).
    #[test] fn mul_wad_matches_reference(x in any::<u128>(), y in any::<u128>()) { /* floor */ }
    #[test] fn mul_wad_up_matches_reference(x in any::<u128>(), y in any::<u128>()) { /* ceil */ }
    #[test] fn s_mul_wad_matches_reference(x in any::<i128>(), y in any::<i128>()) { /* trunc toward zero */ }
}
```

`u`, `i` build `U256` / `I256`; `W = WAD as i128`.

- [ ] **Step 3: Run and see them fail.** `cargo test -p risex-state`.
- [ ] **Step 4: Implement `math.rs`.** Use alloy's widening multiplication for the products; do not approximate
  with `u128`.
- [ ] **Step 5: Run and see them pass**, then `cargo clippy -p risex-state --all-targets -- -D warnings`.
- [ ] **Step 6: Commit.** `feat(state): WAD arithmetic matching the contracts' rounding`

---

### Task 2: Ids and units

**Files:** Create `crates/risex-state/src/ids.rs`. Test: `crates/risex-state/tests/ids.rs`.

**Interfaces** (bit layouts per R§1.4, conversions per R§1.2):

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side { Buy = 0, Sell = 1 }
impl Side { pub const fn opposite(self) -> Self; }

/// A 56-bit wide order id: bit 0 resting flag, bit 1 side, bits 2..=33 owner.
pub struct WideOrderId(pub u64);
impl WideOrderId { pub const fn is_resting(self) -> bool; pub const fn side(self) -> Side; pub const fn owner(self) -> u32; }
/// A 40-bit resting order id: bit 0 side, bits 1..=32 owner, bits 33..=39 slot.
pub struct RestingOrderId(pub u64);
impl RestingOrderId { pub const fn side(self) -> Side; pub const fn owner(self) -> u32; pub const fn slot(self) -> u8; pub const fn widen(self) -> WideOrderId; }

pub fn tick_price(tick: u32, step_price: u64) -> U256;                       // tick * stepPrice, exact
pub fn to_wad(raw_amount: U256, decimals: u8) -> Result<U256, MathError>;    // floor(raw * 1e18 / 10^decimals)
```

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn wide_id_fields() {
    // owner 0x883, side Sell, resting, slot 5
    let id = WideOrderId((5u64 << 34) | (0x883u64 << 2) | (1 << 1) | 1);
    assert_eq!((id.owner(), id.side(), id.is_resting()), (0x883, Side::Sell, true));
}
#[test] fn resting_id_fields_and_widen() {
    let r = RestingOrderId((5u64 << 33) | (0x883u64 << 1) | 1);
    assert_eq!((r.owner(), r.side(), r.slot()), (0x883, Side::Sell, 5));
    assert_eq!(r.widen().0, (r.0 << 1) | 1);
    assert_eq!((r.widen().owner(), r.widen().side()), (0x883, Side::Sell));
}
#[test] fn ephemeral_wide_id_is_not_resting() { assert!(!WideOrderId(0x883 << 2).is_resting()); }
#[test] fn owner_uses_all_32_bits() { assert_eq!(WideOrderId((u32::MAX as u64) << 2).owner(), u32::MAX); }
#[test] fn tick_price_is_exact() { assert_eq!(tick_price(208_490, 10_000_000_000_000), U256::from(2_084_900_000_000_000_000u128)); }
#[test] fn usdc_to_wad() { assert_eq!(to_wad(U256::from(1_500_000), 6).unwrap(), U256::from(1_500_000_000_000_000_000u128)); }
#[test] fn to_wad_floors_above_18_decimals() { assert_eq!(to_wad(U256::from(19), 19).unwrap(), U256::from(1)); }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Check against mainnet.** In a test, decode the fixture block (`fixtures/26708390.json`) with
  `risex-abi` (dev-dependency) and assert that for the transaction
  `0x675357510d13e83dd318d99cb64f53e032abca33d1b993587b582b8ebd7c6540` the `PlaceOrder` event's order id has owner
  `0x883`, the user the plan 2 fixture shows that transaction writing.
- [ ] **Step 6: Commit.** `feat(state): order id and unit conversions`

---

### Task 3: `apply_fill`

**Files:** Create `crates/risex-state/src/position.rs`. Test: `crates/risex-state/tests/apply_fill.rs`.

**Interfaces:**

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum MarginMode { #[default] Cross = 0, Isolated = 1 }

/// One stored position, field for field as the contract keeps it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Position {
    pub size: i128, pub quote: i128, pub last_funding: i128,
    pub leverage: u8,                 // 0 = unset: the market's max leverage applies
    pub margin_mode: MarginMode,
    pub isolated_balance: u128,       // uint112 on chain; values above 2^112-1 are an overflow error
}

/// What one fill did beyond the position itself.
#[derive(Debug, PartialEq, Eq)]
pub struct FillOutcome {
    pub pnl: I256,                    // to be added to the owner's collateral when non-zero
    pub open_interest_before: u128,   // abs(old size)
    pub open_interest_after: u128,    // abs(new size)
}

impl Position {
    /// `LibPerpsPosition.applyFill` (R§2.0), in the same order of operations. On error the position is unchanged.
    pub fn apply_fill(&mut self, funding: i128, size: U256, quote: U256, fees: I256, side: Side, max_leverage: u8)
        -> Result<FillOutcome, MathError>;
}
```

- [ ] **Step 1: Write the failing tests.** `W = 1e18`. Each asserts the whole resulting `Position` and the outcome.

| Test | Before (size, quote, last_funding, lev, mode, iso) | Call (funding, S, Q, fees, side, max_lev) | After | pnl |
|---|---|---|---|---|
| `opens_long_from_flat` | 0, 0, 0, 0, Cross, 0 | 5, 2W, 200W, 1W, Buy, 20 | 2W, −201W, 5, 0, Cross, 0 | 0 |
| `partial_reduction_realizes_nothing` | 2W, −201W, 5, … | 5, 1W, 110W, 0, Sell, 20 | 1W, −91W, 5 | 0 |
| `close_realizes_the_residual_quote` | 1W, −91W, 5, … | 5, 1W, 120W, 2W, Sell, 20 | 0, 0, 5 | 27W |
| `flip_realizes_the_closed_leg` | 1W, −100W, 0, 0, Cross, 0 | 0, 3W, 330W, 0, Sell, 20 | −2W, 220W, 0 | 10W |
| `flip_reseeds_isolated_margin` | 1W, −100W, 0, 10, Isolated, 7W | same | −2W, 220W, 0, 10, Isolated, 22W | 10W |
| `close_clears_isolated_margin` | 1W, −91W, 0, 10, Isolated, 9W | 0, 1W, 120W, 0, Sell, 20 | 0, 0, 0, 10, Isolated, 0 | 29W |
| `isolated_open_uses_max_leverage_when_unset` | 0, 0, 0, 0, Isolated, 0 | 0, 1W, 100W+1, 0, Buy, 20 | 1W, −(100W+1), 0, 0, Isolated, 5W+1 | 0 |
| `isolated_reduction_leaves_margin` | 2W, −200W, 0, 10, Isolated, 20W | 0, 1W, 100W, 0, Sell, 20 | 1W, −100W, 0, 10, Isolated, 20W | 0 |
| `funding_is_settled_into_quote` | 2W, −200W, 1W, … Cross | 3W/2, 1W, 100W, 0, Buy, 20 | 3W, −301W, 3W/2 | 0 |
| `funding_truncates_toward_zero` | −3, 0, 0, … Cross | W/2, 3, 0, 0, Buy, 20 | 0, 0, W/2 | 1 |
| `flat_position_still_advances_funding` | 0, 0, 7, … | 9, 1W, 100W, 0, Buy, 20 | 1W, −100W, 9 | 0 |

Also: `open_interest_before` / `_after` equal `abs` of the old and new size in every row;
`overflow_leaves_the_position_unchanged` (a quote of `2^127` on a Buy makes `quote` overflow `int128`: `Err`, and
the position compares equal to its copy taken before).

- [ ] **Step 2: Run, fail.**
- [ ] **Step 3: Implement** in R§2.0's seven steps, computing into locals and assigning to `self` only at the end.
  The flip test is `old_size * new_size < 0` on the wide values; the Isolated-increase test is
  `abs(old) < abs(new)`.
- [ ] **Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): apply_fill, the position transition`

---

### Task 4: State and the fill events

**Files:** Create `crates/risex-state/src/{state,reduce}.rs`. Test: `crates/risex-state/tests/reduce_fills.rs`.
`risex-state` depends on `risex-abi` for the decoded event types.

**Interfaces:**

```rust
// state.rs
pub struct Contracts { pub perps_manager: Address, pub orders_manager: Address, pub collateral_manager: Address,
                       pub fee_manager: Address, pub funding: Address, pub account_registry: Address }
pub struct Market { pub step_size: u64, pub step_price: u64, pub max_leverage: u8, pub quote_token: Address,
                    pub open_interest: u128, pub funding: Funding }
#[derive(Default)] pub struct Funding { pub accumulated: i128, pub current_rate: i128, pub last_updated_at: u32 }
pub struct State { /* contracts; markets by id; users by id; address -> user id; token decimals */ }
impl State {
    pub fn new(contracts: Contracts) -> Self;
    pub fn market(&self, id: u16) -> Option<&Market>;          pub fn set_market(&mut self, id: u16, m: Market);
    pub fn position(&self, market: u16, user: u32) -> Position; // default (flat) when absent
    pub fn set_position(&mut self, market: u16, user: u32, p: Position);
    pub fn balance(&self, token: Address, user: u32) -> I256;   pub fn set_balance(&mut self, token: Address, user: u32, v: I256);
    pub fn user_id(&self, account: &Address) -> Option<u32>;    pub fn register(&mut self, account: Address, user: u32);
    pub fn set_token_decimals(&mut self, token: Address, decimals: u8);
    /// Positions the reducer could not compute exactly, with why. Cleared by `set_position`.
    pub fn inexact(&self) -> &[(u16, u32, Inexact)];
}

// reduce.rs
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Inexact { TakerFlip, IsolatedMakerCredit }
#[derive(Debug, PartialEq, Eq)]
pub enum Applied { Changed, Ignored }      // Ignored: not an event this reducer acts on, or the wrong emitter
#[derive(Debug, thiserror::Error)]
pub enum ReduceError { Math(#[from] MathError), UnknownMarket(u16), UnknownAccount(Address),
                       UnknownTokenDecimals(Address), DanglingTakerFill { market: u16, user: u32 } }
impl State {
    /// Applies one decoded log. `emitter` is the log's address: an event is acted on only when it comes from the
    /// contract that owns it.
    pub fn apply(&mut self, emitter: &Address, event: &risex_abi::Event) -> Result<Applied, ReduceError>;
    /// Call after the last log of a transaction. A taker accumulator still open is `DanglingTakerFill`.
    pub fn end_tx(&mut self) -> Result<(), ReduceError>;
}
```

Behaviour in this task (R§2.1 to R§2.4, R§4):

- `OnTakeLevel` (perps variant, from `perps_manager`): owner and side from the wide id; `price = tick_price`;
  `Q = fill_quote(side.opposite(), matchedSize, price)`. Run the flip test of R§2.1 on the stored size plus the
  accumulator. Not a flip: add `(S, Q, takerFee + liquidationFee)` to the placement's accumulator, remembering the
  event's funding value. A flip: record `Inexact::TakerFlip` for that position and drop its accumulator; later
  levels of the same placement are ignored.
  - Using the event's `liquidationFee` in place of the contract's raw surcharge minus excess is the identity of
    R§2.1 ("derived shortcut"). It is unproven; Task 8 is what tests it.
- `PlaceOrder` (from `orders_manager`, `protocol == perps_manager`): if an accumulator is open for the same market,
  owner and side, apply it with one `apply_fill`, add `pnl` to the owner's balance of the market's quote token,
  update open interest, close the accumulator. Otherwise `Ignored`.
- `OnSettleMakerChunk` (perps variant, from `perps_manager`): owner and side from the resting id;
  `Q = fill_quote(maker side, claimSize, price)`; one `apply_fill` with `fees = makerFee` and the event's funding;
  credit `pnl`. If the position is Isolated and not flat afterwards, record `Inexact::IsolatedMakerCredit`.
- `MatchOtcOrder` (from `perps_manager`): `Q = mul_wad(size, price)`; maker first with `makerSide`, then taker with
  the opposite side, both with zero fees and the event's funding; credit each `pnl` (R§2.3). Parties are
  addresses: `UnknownAccount` if unregistered.
- `Liquidate`, `Takeover`, `ADL`, `RiskResolution`, `CollectedFees`, `DeductedFees`, `CollectedBuilderFees`,
  `CollateralTransferred`: `Ignored` (R§2.4, §2.5, §2.6, §2.10).
- A position marked inexact stays marked, and later fills still apply to it, so the verification can report how
  far it drifted.

- [ ] **Step 1: Write the failing tests.** Build events with the generated types; a helper makes a `State` with
  one market (`step_size = 1e15`, `step_price = 1e13`, `max_leverage = 20`, quote token `USDC`) and users 7 and 9.

```rust
#[test] fn two_levels_are_applied_once_at_place_order() {
    // Buy taker user 7: level A tick 100_000 size 1W fee 3, level B tick 100_100 size 2W fee 5, funding 11.
    // After the two OnTakeLevel logs the position is still flat; after PlaceOrder:
    // S = 3W, Q = 1W*1e18/1e18*... = fill_quote(Sell, 1W, 1e18) + fill_quote(Sell, 2W, 1.001e18), fees 8.
    // size 3W, quote = -(Q) - 8, last_funding 11, balance unchanged, open interest 3W.
}
#[test] fn place_order_without_fills_is_ignored() { /* Applied::Ignored, state equal to before */ }
#[test] fn maker_chunk_applies_immediately_and_credits_pnl_on_close() { /* long 1W closed by a Sell chunk */ }
#[test] fn otc_applies_maker_then_taker_with_floor_quote() { /* size 3 wei, price 0.5W: Q = 1 for both */ }
#[test] fn short_bought_exactly_to_zero_is_a_flip() {
    // stored -1W, Buy level of 1W: E = -1W, E' = 0. Inexact::TakerFlip recorded; no fill applied at PlaceOrder.
}
#[test] fn long_sold_exactly_to_zero_is_not_a_flip() {
    // stored 1W, Sell level of 1W: applied at PlaceOrder as a close; pnl credited.
}
#[test] fn level_after_the_position_is_pending_flat_flips() {
    // stored 1W, Sell level 1W: E = 1W, E' = 0, not a flip, accumulates. Second Sell level 1W: now
    // E = 1W - 1W = 0 with acc.size > 0, which R§2.1 defines as a flip. Inexact::TakerFlip recorded.
}
#[test] fn opening_from_flat_over_two_levels_does_not_flip() {
    // stored 0, Buy 1W then Buy 1W: E = 0 with acc.size == 0 (no flip), then E = 1W (no flip). Applied once: size 2W.
}
#[test] fn isolated_maker_chunk_is_marked_inexact() { /* Isolated, not flat after the chunk */ }
#[test] fn dangling_accumulator_fails_end_tx() { /* OnTakeLevel then end_tx -> DanglingTakerFill */ }
#[test] fn event_from_another_contract_is_ignored() { /* same OnTakeLevel, emitter = random address -> Ignored, no accumulator */ }
#[test] fn place_order_for_another_protocol_is_ignored() { /* protocol != perps_manager */ }
#[test] fn unknown_market_is_an_error() { /* OnTakeLevel for market 99 -> UnknownMarket(99) */ }
#[test] fn liquidation_levels_use_the_event_liquidation_fee() { /* fees = takerFee + liquidationFee, negative allowed */ }
```

The two pending-flat cases exist because the rule is easy to misread. If R§2.1 as written contradicts a test's
comment, R wins: fix the test, and ledger a ruling.

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): reduce fill, settlement and OTC events`

---

### Task 5: The remaining settled events

**Files:** Modify `crates/risex-state/src/reduce.rs`, `state.rs`. Test: `crates/risex-state/tests/reduce_other.rs`.

Each bullet is one behaviour with one test (`<event>_<what>`), per the R section named. Events come from the
contract shown; any other emitter is `Ignored`.

- `DepositedCollateral` (collateral manager): `balance[token][userId(receiver)] += to_wad(amount, decimals)`.
  `UnknownAccount` / `UnknownTokenDecimals` when missing (R§2.8).
- `WithdrawnCollateral` (collateral manager): debits `sender`, not `to` (R§2.9). Test with `sender != to`.
- `CollectedLiquidationFees` (fee manager): credits `userId(receiver)` by `amount` (already WAD) when
  `receiver != 0`; no state change when it is zero (R§2.7).
- `UpdateLeverage` (perps manager): `position.leverage = newLeverage / 1e18`; an amount that is not a whole
  multiple of 1e18 or above 255 is `MathError::Overflow` (R§2.11).
- `UpdateMarginMode` (perps manager): sets the mode; does not touch `isolated_balance` (R§2.11).
- `UpdateIsolatedPositionMarginBalance` (perps manager): `isolated_balance = newBalance`; collateral unchanged
  (R§2.12).
- `SettleFundingRate` (funding): `accumulated = newAccumulated`, `current_rate = fundingRate`,
  `last_updated_at = endTimestamp`, per R§2.13. If R§2.13 gives a different mapping of arguments, R wins.
- `SetDividendYield` (funding): `accumulated -= dividendYield`, checked `int128` (R§2.13).
- `AccountRegistered` (account registry): `register(account, userId)`; registering a second address for an
  existing id or a second id for an address is `ReduceError` (add a variant) (R§2.15).
- `UpdateFeeTier`, `UpdateMarketFeeTier`, `UpdateRelayerFeeTier`, `UpdateDefaultMakerFee`,
  `UpdateDefaultTakerFee` (fee manager): stored as given, per R§2.14, behind
  `State::fee_tier(account) / market_fee_tier(id) / default_fees()`. No fill formula reads them (the fees charged
  are in the fill events), so storing the event's new value is the whole behaviour.
- `OpenMarket`, `UpdateMarketConfig` (perps manager): `max_leverage` and the quote token from the event.
  `step_size` and `step_price` are **not** taken from `OpenMarket` (R§5: the stored values come from the book
  config, which emits nothing): they stay as seeded. Test that an `UpdateMarketConfig` leaves the steps alone.
- `SnapshotPremiumIndex`, `SetMarketLock`, `SetInterestRate`, `SetFundingDampener`, `SetFundingClamp`: `Ignored`
  in this plan; list them in the module doc as not yet reduced.

- [ ] **Step 1: Write the failing tests** (one per bullet, plus `wrong_emitter_is_ignored` for one event of each
  contract). **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): reduce collateral, margin, funding, fee-tier and registry events`

---

### Task 6: Locating a field in storage

**Files:** Create `bin/risex-audit/src/locate.rs`. Test: `bin/risex-audit/tests/locate.rs`.

**Interfaces:**

```rust
pub enum Step<'a> { Member(&'a str), Key(B256), Scope(Address) }   // Scope: the per-protocol selector at the root

/// Where a value member lives.
pub struct Location { pub slot: U256, pub byte_offset: u8, pub bytes: u8 }

/// Forward walk of the layout: namespace root, then members and mapping keys, to one value member.
pub fn locate(roots: &Roots, layout: &Layout, namespace: &str, path: &[Step<'_>]) -> Option<Location>;
/// The member's bytes cut out of a storage word, right-aligned.
pub fn extract(word: U256, at: &Location) -> U256;
```

`Roots` and `Layout` need read accessors for this (`Roots::root(namespace)`, and a way to get a namespace's struct
type and walk members); add the smallest ones that serve `locate`.

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn locates_the_fixture_order_risk_slot() {
    // namespace risex.storage.perps.market.TradingAccount,
    // [Member("tradingAccountByMarketId"), Key(2), Key(0x883), Member("orderRisk"), Member("notional")]
    // must give the slot that plan 2 resolved to "…TradingAccount+0[0x2][0x883]+2" in the place_order fixture:
    // find that slot through `resolve` over the fixture diff and compare.
}
#[test] fn position_members_have_the_packed_offsets() {
    // …[Key(2), Key(0x883), Member("position"), Member(x)]: size (offset 0, 16 bytes) and quoteAmount (16, 16) share
    // a slot; lastFundingPayment, leverage, marginMode, isolatedUsdcBalance share the next one.
}
#[test] fn scoped_namespace_starts_at_the_protocol_hash() {
    // risex.storage.shared.fee.Fee with [Scope(perps_manager), Member("feeTiers"), Key(user), Member("maker"), Member("feeBps")]
    // round-trips: `resolve` + `name` on the located slot gives a label starting "risex.storage.shared.fee.Fee{·}.feeTiers[·]".
}
#[test] fn extract_cuts_a_packed_member() { /* word with b at bytes 16..32: extract gives b */ }
#[test] fn unknown_member_is_none() { /* Member("nope") */ }
#[test] fn key_on_a_non_mapping_is_none() {}
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(audit): locate a named field's storage slot`

---

### Task 7: `risex-audit verify`

**Files:** Create `bin/risex-audit/src/verify.rs`; modify `main.rs`, `lib.rs`, `Cargo.toml` (depend on
`risex-state`). Test: `bin/risex-audit/tests/verify.rs`. Add `[tokens]` (address = decimals) to
`config/mainnet.toml` and a reader beside `Emitters`.

**Interfaces:**

```rust
/// Storage as one transaction saw it before running: every slot it read or wrote, by contract.
pub struct PreState { /* address -> slot -> word; a slot absent here was not touched */ }
impl PreState { pub fn word(&self, contract: &Address, slot: U256) -> Option<U256>; }

/// One in-scope value that the reducer and the chain disagree on.
#[derive(Debug, Serialize)]
pub struct Mismatch { pub tx: B256, pub field: String, pub key: String, pub expected: String, pub got: String }

#[derive(Debug, Default, Serialize)]
pub struct TxVerdict {
    pub tx: B256, pub class: String,
    pub compared: u32,                 // in-scope values compared
    pub mismatches: Vec<Mismatch>,
    pub inexact: Vec<String>,          // "TakerFlip market 2 user 0x883", from State::inexact()
    pub error: Option<String>,         // a ReduceError, or a slot the reducer needed that the transaction never touched
}

/// Seeds a `State` from `pre` with exactly the entities `logs` name, applies the logs, and compares with `post`.
pub fn verify_tx(tx: B256, class: &str, logs: &[Log], pre: &PreState, post: &PrestateDiff, ctx: &VerifyCtx<'_>) -> TxVerdict;
```

How it works:

1. **Entities.** One pass over the decoded logs collects the (market, user) pairs, users, tokens and markets the
   events name (order-id owners, and addresses mapped through the registry slots in `pre`).
2. **Seed.** For each, read its fields from `pre` with `locate` + `extract`: the position's six members, the
   balance, the market's `stepSize`, `stepPrice`, `maxLeverage`, quote token and `openInterest`, the funding
   state. A needed slot that `pre` lacks is recorded as the verdict's `error` ("needed X, not in the pre-state"):
   the contract computed its result without it, so the reducer should not need it either.
3. **Apply** each log with `State::apply`, then `end_tx`.
4. **Compare.** For every seeded field: the reducer's value against `post` when the diff has the slot, else
   against the pre-state value (an in-scope field the reducer changed but the chain did not is a mismatch too).
   Positions listed in `State::inexact()` are reported under `inexact` and not counted as mismatches.

`pre` comes from `debug_traceTransaction` with `prestateTracer` and no `diffMode`; `post` from the same call with
`diffMode: true` (as in plan 2).

CLI: `risex-audit verify --config … --roots … --layout … --rpc <url> (--tx <hash>)… [--from-rows <attribution.jsonl>]
--out <verdicts.jsonl>`. `--from-rows` takes the distinct transactions of a plan 2 rows file. It prints:
transactions, values compared, mismatching transactions, inexact transactions by reason, errors.

- [ ] **Step 1: Record two fixtures** under `fixtures/verify/`: for a taker fill
  (`0x82aa97054265a03a31b068b6b02fd5d23db40666628c7d8ce95e90a2f87518d9`) and a maker settlement
  (`0x3177ca13860ddfcf44bab146930268f3eed4b196549bcbd90795a56a32221c15`), save the receipt's logs, the pre-state
  and the diff as JSON (three `curl` calls each, as in plan 2 Task 1).

- [ ] **Step 2: Write the failing tests.**

```rust
#[test] fn taker_fill_fixture_verifies() {
    let v = verify_fixture("taker_fill");
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.compared > 0);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
}
#[test] fn maker_settlement_fixture_verifies_or_is_marked_inexact() {
    // The fixture's maker is Isolated (it is plan 2's example of the settlement credit), so the expected verdict
    // is: no error, and the position either matches or is listed as IsolatedMakerCredit with size and quote
    // still compared and equal.
}
#[test] fn a_wrong_reducer_result_is_reported() {
    // Corrupt one pre-state word of the taker's position (flip a low bit of quoteAmount): the verdict must list
    // a mismatch on position.quoteAmount for that user, with both values.
}
#[test] fn a_slot_missing_from_the_pre_state_is_an_error_not_a_zero() { /* remove the market's stepPrice slot */ }
```

If `maker_settlement_fixture…` shows size or quote differing, that is a reducer finding: stop, debug with
superpowers:systematic-debugging against R§2.2, and fix `risex-state` test-first.

- [ ] **Step 3: Run, fail. Step 4: Implement. Step 5: Run, pass, clippy, `cargo test --workspace`.**
- [ ] **Step 6: Commit.** `feat(audit): verify the reducer against one transaction's storage`

---

### Task 8: Run it against mainnet

- [ ] **Step 1: Run** over every transaction of plan 2's sample:

`cargo run --release -p risex-audit -- verify --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --from-rows recordings/attribution.jsonl --out recordings/verdicts.jsonl`

- [ ] **Step 2: Triage every mismatch and error.** For each distinct (field, event class): find the cause in R and
  the contract source, write a failing unit test in `risex-state` that reproduces it with the transaction's
  numbers, fix, re-run. A mismatch that cannot be fixed inside this plan's scope becomes a new `Inexact` reason
  with its detection test. Nothing is left as an unexplained mismatch.

- [ ] **Step 3: Write `docs/audit/2026-11-reducer-verification.md`:** transactions run, values compared, exact
  matches, inexact by reason with counts, every bug found and fixed (one line each with its test name), and the
  verdict on R's three untested identities (the liquidation fee shortcut, the exactly-flat equivalence, the
  funding-state rule): confirmed by how many transactions, or contradicted.

- [ ] **Step 4: Update the spec's section 15** with what remains inexact and which plan owns it.

- [ ] **Step 5: Commit.** `docs(audit): reducer verification against mainnet`

---

## Out of this plan

The order-book queue, projected state, flip slices, the Isolated maker credit, order risk, resting gaps, the mark
price, snapshots, bootstrap, and the live pipeline.
