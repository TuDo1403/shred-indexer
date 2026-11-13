# The contract mirror and its drift check

Plan 14. Pin: `risex-contracts` tag `v0.1.30`, commit `17b73018dba1847c4c5b1399d4d12fbe06ca15dc`. Contracts checked against: the same tag, and `63c114efe`
(five commits later, not deployed). Nothing in the contracts repository was changed; Solidity was read with `git show <rev>:<file>`, and Solady from disk.

## 1. The convention

A Rust item that reproduces a Solidity item carries one doc-comment line per Solidity item:

```
/// @sol src/libraries/exchanges/perps/engine/LibPerpsMarginMath.sol:173 skewSize
```

- `<file>` is relative to the contracts root; a module whose `//!` header says `@sol-file <file>` may write `@sol :173 skewSize`.
- `<line>` is the line of the declaration at the pin (`a-b` for a struct). `<name>` is the Solidity identifier; backticks around it are allowed (`` `_stage` ``), which
  `clippy::doc_markdown` wants for names with a leading underscore or in capitals.
- A deliberate difference is a line starting `Diverges:`.
- Inside a function body (a match arm, which cannot take a doc comment) a plain `// @sol` comment is attributed to the item around it.

Pure formulas live in `risex_state::sol`: one module per Solidity library, one function per Solidity function, with its name and argument order. Functions that mutate
state or that reproduce several Solidity functions as one algorithm stay where they are and cite every Solidity function they cover.

`risex-audit mirror --contracts <checkout> [--rev <rev>] [--write]` (`bin/risex-audit/src/mirror.rs`) reads every `@sol` line under `crates/risex-state/src` and
`crates/risex-views/src`, extracts the cited Solidity item at the revision, fingerprints it (first 16 hex digits of the Keccak-256 of the text without comments and
with whitespace collapsed) and compares it with `audit/mirror.lock`.

- At the pin it exits 0 only if every citation extracts and equals the lock and the lock holds nothing without a citation. `--write` rewrites the lock and refuses
  when a citation does not extract.
- At another revision it prints one row per entry that is not unchanged and exits 1 if any is `changed` or `missing`. `moved` (the same text at another line) is not a failure.
- The item at the cited line is taken, not the first of that name: `leverageWad` has two overloads in `LibPerpsPosition.sol`.

**When to run it:** by hand, before and after every contract upgrade (`--rev <the new tag>`), and after any change to a `@sol` line. There is no CI.

## 2. Inventory

- **93 citations**, naming **92 distinct Solidity items** in **29 Solidity files**, on **58 Rust items**.
- **31 mirror items** in 11 modules of `risex_state::sol`: `FixedPointMathLib` (`mulWad` 64, `sMulWad` 79, `mulWadUp` 109, `divWad` 133, `fullMulDivUp` 548, `zeroFloorSub` 657,
  `avg` 1073), `LibConstant` (`BPS_DENOMINATOR` 49, `CLOSEOUT_MARGIN_FACTOR` 58), `LibPerpsFee` (`tradingFee` 21), `LibOrderBookQuote` (`quoteMakerFill` 24),
  `LibPerpsMarginMath` (`adverseGap` 47, `executionLossReserve` 59, `isolatedFillCredit` 73, `unsettledUsdc` 114, `calculateFundingPayment` 130, `initialMargin` 145,
  `maintenanceMargin` 162, `skewSize` 173, `isolatedMarginBalance` 202), `LibMarginTotals` (`collateral` 29, `crossBalance` 40, `freeBalance` 63, `add` 74),
  `LibPerpsRiskResolution` (`isUnhealthy` 62, `isInCloseout` 72), `LibMarkPrice` (`median3` 119), `LibTick` (`toPriceUnchecked` 38), `LibMathHelper` (`toWad` 20),
  `LibStepMath` (`intervalOverlap` 17, `saturatingSub` 27). Every line of the plan's table was right at the pin.
- Not mirrored: `liquidationFee` and `LIQUIDATION_FEE_BPS`. `math::raw_liquidation_fee` had no caller outside its own test (the reducer takes the surcharge from the
  event), so it was deleted with its test. If a feature needs the raw surcharge, add it with its citation (`LibPerpsFee.sol:34`, `LibConstant.sol:52`).
- Cited where they stay: `Position::apply_fill`, `taker.rs` (six items), `projection::project`, `margin::market_facts`, `Feed::price`, `Oracle::prices`, `staged_gaps`,
  `credit_maker_chunk`, `whole_steps`, the OTC quote and `UpdateLeverage` (as `State::apply`), `Book::{rest, cancel, finalize_or_retain}`, `advance_segment`,
  `fill_boundary`, `account::stored`, `market::size_until_price`, `margin::leverage_wad`.
- Three entries of the plan's table were lines inside a function (`LibMatchingEngine.sol:339`, `LibPerpsOtc.sol:122`, `LibPerpsPosition.sol:220`). The tool extracts declared
  items, so they are cited at the enclosing function (`_settleTakeLevel` 332, `place` 94, `setLeverage` 212): a change anywhere in those functions reports.

### Stated differences (`Diverges:`)

| Item | Difference |
|---|---|
| `toWad` | takes the decimals where Solidity takes the token and reads them |
| `tradingFee` | the rate is `i32` where Solidity's is `int16`; a quote above `int256` max is an error where the cast wraps |
| `intervalOverlap` | `width` and the result are `u32` where Solidity's are `uint64` |
| `toPriceUnchecked` | `stepPrice` is `u64` where Solidity's is `uint256` |
| `skewSize` | adds and subtracts signed where Solidity branches on the sign and uses `dist` (equal for every input, `tests/sol.rs`); a size above `int256` max is an error |
| `flip_state` | a size above `int256` max is an error where the cast wraps |
| `trigger_step` | a step above `uint32` max saturates where Solidity reverts (such a step is outside every segment) |
| `slices` | recomputes each run's quote where Solidity takes the three quotes of the fill boundary; puts a liquidation's surcharge on the last slice (the sliced liquidation is reported inexact) |
| `UpdateLeverage` | rejects a fraction where Solidity truncates (no event carries one) |
| `Feed::price` | does not model the per-transaction pin |
| `account::stored` | sums the tokens that hold a balance where Solidity walks the supported tokens |

The plan listed the `toWad`, `tradingFee` rate, `intervalOverlap`, `skewSize`, surcharge, `trigger_step`, `UpdateLeverage`, `stored`, quote and `Feed::price` differences. Found
reading the pin and added: `tradingFee`'s quote bound, `skewSize`'s size bound, `flip_state`'s cast, and `toPriceUnchecked`'s `stepPrice` type. `isInCloseout` is `sMulWad(toInt256(mm), CLOSEOUT_MARGIN_FACTOR)` as in Solidity where the old `margin::health` computed
`toInt256(mulWad(mm, factor))`: equal for every margin that can exist, an error above 8.6e58 where the old code returned a value.

## 3. Task 4: arithmetic that wraps where Solidity reverts

`U256` and `I256` operators wrap. Each site was either proven unable to wrap or made checked. Result: **one behaviour change, eight proofs.**

| Site | Result |
|---|---|
| `account.rs` `order_notional +=` | cannot wrap: each notional is below 2^133 and an account has at most 128 orders a side; comment keeps the bound |
| `margin.rs`, `position.rs` leverage times `WAD` | cannot wrap: `u8` times 1e18 is below 2^68 |
| `projection.rs`, `reduce.rs` steps times step size | cannot wrap: `u32` times `u64` is below 2^96 |
| `ids.rs` (now `LibTick.rs`) tick times step price | the same bound |
| `taker.rs` `trigger_step` | `close` is at most 2^255 and `step` below 2^64: `close + step - 1` cannot wrap |
| `taker.rs` cumulative-fee subtraction | a trading fee is below 2^236 in magnitude: the difference cannot wrap |
| **taker rate, `reduce.rs`** | **changed.** The contract forms the rate in `FeeManager._addBuilderFeeBps` (`FeeManager.sol:847`) and reverts above `int16`; the reducer summed the two in `i32` with no bound when the market had no book. It now takes `composite_rate`, and an overflow is `MathError::Overflow`. Test `a_taker_rate_that_exceeds_int16_with_its_builder_rate_is_an_error` failed first (the sum was accepted). Cost if wrong: an `int16` overflow in a book-less market is an error where it was applied; the contract reverts there, so no such transaction exists on chain. |

## 4. Proof

- **The check at the pin:** exit 0, "93 citations … 0 do not hold".
- **Control:** a scratch copy of the Rust tree (outside the contracts checkout and outside the repository) with `skewSize` cited at `:174` instead of `:173`: exit 1, `line 174 does not
  declare skewSize in crates/risex-state/src/sol/LibPerpsMarginMath.rs::skewSize`. The same two rows would be reported for any off-by-one.
  The fifteen tests of `bin/risex-audit/tests/mirror.rs` (twelve for the plan, three added after the review: a range must end where the item ends, a misplaced or malformed `@sol` line is an error, a dependency whose directory `remappings.txt` no longer names is `missing` at another revision, so a Solady bump cannot read the old copy from disk) cover Review Focus 1 to 4 (overloads, comment-only changes, moved functions, a wrong line); the argument-order tests in
  `crates/risex-state/tests/sol.rs` cover Review Focus 5 (each asymmetric function has a value that differs if two arguments are swapped).
- **Results unchanged:** the 1,000-block replay (`recordings/replay-26946853`, blocks 26946853 to 26947852) ends in the same state as `main`'s binary at `f5fa11f`:
  `diff-snapshots` reports `"different": {}` after Task 2, after Task 4 and with the final binary (93,441 positions, 13,860 balances, 25,100 registry entries compared).
- **Tests:** 622 pass (586 before; 619 before the review's fixes), clippy with `-D warnings` is clean. The review's fixes changed the checking tool and doc comments only, no reducer code: the end state of the replay was compared again (`"different": {}`), the speed was not measured again.

### Speed

`apply_micros_total` of `risex-audit shadow`, µs, 15 interleaved runs of `main`'s binary and the branch's:

| After | `main` min / median / max | branch min / median / max |
|---|---|---|
| Task 2 (the mirror modules) | 111,397 / 116,957 / 128,766 | 110,558 / 116,081 / 123,589 |
| Task 4 | 111,551 / 118,065 / 303,501 | 112,500 / 117,184 / 195,700 |
| Final, set 1 | 96,990 / 108,626 / 126,065 | 99,587 / 109,130 / 118,622 |
| Final, set 2 (order swapped) | 105,084 / 114,759 / 127,206 | 107,772 / 113,318 / 119,809 |

The first final set had the branch's median 0.46% above `main`'s, inside the run-to-run spread (about 7%, and the machine's load average was above 5 from other sessions).
The plan's rule is a second set of 15: the second set had the branch 1.26% **below**, and the 30 pooled runs give 111,342 (branch) against 113,760 (`main`). So the
difference did not repeat, no `sample` profile was needed, and **no slowdown was found, so there is none to record with a fix.** `risex-audit`, like `main`'s, was a
release build (thin LTO, one codegen unit, mimalloc). The reducer calls the mirror inside `risex-state`; `risex-views` and `risex-audit` call it across the crate boundary. No
function needed `#[inline]`, because no slowdown showed in the replay or in the views bench; I did not inspect the generated code.

Parse bench (`risex-source`, `shred_parse`) and views bench (`risex-views`, `views`, over `start.snap`), two rounds each, `main` built from `f5fa11f` in a scratch target:

| Bench | `main` round 1 / 2 | branch round 1 / 2 |
|---|---|---|
| `one_pass` | 1.4978 / 1.4770 ms | 1.4505 / 1.4398 ms |
| `one_pass_no_state` | 670.9 / 676.3 µs | 663.8 / 666.1 µs |
| `two_pass` | 2.5608 / 2.5279 ms | 2.4938 / 2.4828 ms |
| `sweep` | 14.65 / 17.50 ms | 14.58 / 14.61 ms |
| `sweep_unhealthy` | 14.88 / 17.07 ms | 15.44 / 14.46 ms |
| `account_view_widest` | 198.5 / 195.7 µs | 195.8 / 191.9 µs |
| `market_view_all` | 76.4 / 79.4 µs | 76.2 / 76.6 µs |
| `state_clone` | 346.0 / 316.1 µs | 328.3 / 325.6 µs |

The parse bench does not run the reducer; the views are within noise (the `main` round-2 `sweep` outliers are the machine, not the code).

## 5. The drift report against the contracts' HEAD (`63c114efe`)

`risex-audit mirror --contracts … --rev 63c114efe`: **1 changed, 8 moved**, exit 1.

```
moved    LibPerpsMarket.sol:170 shiftOpenInterest -> :182   read position.rs::Position::apply_fill
moved    LibPerpsOtc.sol:94 place -> :97                    read reduce.rs::State::apply
moved    LibMarkPrice.sol:82 impactPrices -> :84            read oracle.rs::Oracle::prices
moved    LibMarkPrice.sol:119 median3 -> :121               read sol/LibMarkPrice.rs::median3
changed  OraclePerps.sol:80 getPerpsPrices                  read oracle.rs::Oracle::prices
moved    OraclePerps.sol:160 _viewFeeds -> :170              read oracle.rs::Oracle::prices
moved    OraclePerps.sol:171 _prices -> :217                read oracle.rs::Oracle::prices
moved    OraclePerps.sol:184 _mark -> :230                  read oracle.rs::Oracle::prices
moved    OraclePerps.sol:196 _median -> :242                read oracle.rs::Oracle::prices
```

The five commits are the market delist feature (#858 to #860) and two skills commits. The `changed` row, read in `git diff v0.1.30 63c114efe -- src/protocols/oracles/extensions/OraclePerps.sol`:

- **`getPerpsPrices` (and the other price getters): changes what the Rust must compute, for a delisted market only.** `if (m_price.delisted) return _frozenPrices(m_price)` returns the
  stored impact bid as index, mark, bid and ask; the feeds are not read. `Oracle::prices` would still compute a mark from feeds. The delist flag is set by `setPerpsDelisted`, which
  also stores the index price as both impact prices; the reducer would need that flag. `LibMarkPrice.sol` (`+ if (m_price.delisted) return;` in the impact update) is the same feature.
  The moved rows (`impactPrices`, `_prices`, `_mark`, `_median`, `median3`) have the same text.
- Not cited, so not in the report, and relevant to the same upgrade: `LibPerpsMarket.setLock` is renamed `setUnlocked` and refuses to unlock after a delist settlement has started;
  `LibPerpsOtc` gains `closeAtPrice`, an `applyFill` with fees 0 at a settlement price. I did not read which events these emit.
- `shiftOpenInterest` and `place` moved with the same text.

No Rust was changed for it: HEAD is not deployed.

## 6. What is not covered

- Event decoding is checked by the ABI tests and the event-completeness audit; the storage layout by `audit/layout`. Neither goes through `mirror`.
- Formulas that have no single Solidity function: the views' order notional (`account.rs`, the sum over the open orders of `mulWad(open, price)`: a loop the contract does
  elsewhere), the `Health` enum (the indexer's three-way split of `isUnhealthy` and `isInCloseout`), the `Balances` struct, and the shape of `MarketInput`.
- A citation checks that the Solidity item exists and says what it said. It does not check that the Rust still computes it: that is the replay and the verifiers' job.
- A citation covers the cited function's own text, not its callees: a thin wrapper cited alone would hide a change in the body it calls. The review of this branch found eight such
  wrappers (the fill-boundary, `getTotalSizeUntilPrice`, Stork `_offPrimary` and `_ageNs`, `_viewFeeds`, `_replayFlip`, `_applyProjectedTransition`, `_isolatedGaps`, `_emitPlaceOrder`) and their
  bodies are now cited too; a function the Rust reproduces through a callee not listed in section 2 can still be missed.
- A run at another revision trusts the lock for what is cited: a citation added after the last `--write` is not in its report. Run the pin check first.
- The mirror's tests check the arithmetic against worked values and long-hand formulas, not against the compiled bytecode (not in this plan).

## 7. What the contract could take from the Rust

A list for the contracts team. Nothing in the contracts repository was changed. **Proven** means the equality holds for every input in the stated range and I checked it from
the code (the exact argument is in the row). **Suspected** means I believe it but did not prove it or did not measure what it saves. Gas figures are my estimate from the opcode costs, not a
measurement: none of this was run on the EVM.

| Solidity (at `v0.1.30`) | What it does today | What the Rust does | Equal? | What the contract would gain | Label |
|---|---|---|---|---|---|
| `LibDeferredPortfolioProjection.addMarket` `:142`, lines 187 and 195 | reads `marketById[marketId].config.maintenanceMarginFactor` from storage twice in one call (once for `mm`, once for `positionMm`) | reads the field once into the input | yes: `addMarket` is `view`, nothing writes between the two reads | one warm `SLOAD` (100 gas) and one mapping-slot hash per market in the fold, when both `MM` and `POSITION_MM` are needed | **proven**, small |
| `LibPerpsMarginMath.skewSize` `:173` | branches on the sign of `pos`, then `posSize + buy` and `dist(posSize, sell)` (or the mirror) | `max(abs(pos + buy), abs(pos - sell))` with signed arithmetic | yes for every input (`pos >= 0`: `\|pos+buy\| = pos+buy`, `\|pos-sell\| = dist`; `pos < 0` symmetric): property test over `i128` and `u128` | none: the signed form needs `toInt256` on `buy` and `sell` (two checks) and two `abs`, about what the branch costs | **not an improvement after all** |
| `LibPerpsTradeSettlement._settleNextSlice` `:555` (liquidation surcharge) | charges `liquidationFee(quoteAfter) - liquidationFee(quoteBefore)` per slice, so the slices sum to `liquidationFee(level quote)`, which `_settleSlices` `:546` requires | puts the event's allocation of the surcharge, which is capped, on the last slice | no: the Solidity's slices sum to the raw surcharge and the Rust's to the capped one, equal only when the cap does not bind; and the per-slice split also moves the flip slice's realized `pnl` and the quote carried. The Rust differs here and the level is reported inexact | none: a single charge on the total would change the allocation | **not an improvement after all** |
| `LibMathHelper.toWad` `:20` | calls `ERC20(token).decimals()` on every conversion: deposit, withdraw, fee and payout transfers and the collateral-limit TVL (7 call sites; not the margin fold) | the decimals are a seeded map | yes while a token's decimals never change | one external call per conversion (the token is already warm from the transfer, so about 1k to 2k gas through a proxy). Caching in storage would cost a cold `SLOAD` of about the same; only an `immutable` or a decimals field set when the token is added would save it | **suspected**, saving unmeasured |
| `LibPerpsMarginMath.isolatedMarginBalance` `:202` | `position.isolatedUsdcBalance.toInt256()` | `I256::unchecked_from(u128)` | yes: the balance is a `uint112`, below 2^255, so the `SafeCast` range check can never revert | one comparison and a revert branch per call (tens of gas) | **proven**, trivial |
| `LibMarginTotals.freeBalance` `:63` | `max(balance - im.toInt256(), 0).toUint256()` | `if free < 0 { 0 } else { free }` | yes: after `max(.., 0)` the value is non-negative, so `toUint256` cannot revert | one dead range check (tens of gas) | **proven**, trivial |
| `LibPerpsRiskResolution.isInCloseout` `:72` | `maintenanceMargin.toInt256().sMulWad(CLOSEOUT_MARGIN_FACTOR)` | the old Rust used unsigned `mulWad(mm, factor)` (now the same as Solidity) | equal for every `mm` below 2^255 / 0.67e18 (about 8.6e58): there both are the same floor; above it `sMulWad` reverts, unsigned would not | the unsigned form skips the `sdiv` and the sign checks, tens of gas per check; and `mm` cannot approach 8.6e58 | **suspected**, trivial |
| `OrdersManager` fill boundary (`OrderBookViews._computeCurrentFillBoundary`, `LibOrderBookQuote.quoteMakerRange`) and `_settleSlices` `:529` | the order book computes the three run quotes and returns them in the boundary; `_settleSlices` requires their sum to equal the level's quote | recomputes each run's quote from the run's size and the price | yes: `quoteMakerRange(from, to, …)` is `quoteMakerFill((to - from) * stepSize, price)` | returning three `uint128` fewer words, if the hook computed them itself. The `require` exists because the rounded parts need not sum to the rounded whole, so it is a real constraint, not waste | **not an improvement after all** |
| `LibPerpsFee.tradingFee` `:21` | `int256(quote)` with the lint disabled | `signed(quote)` returns an error above `int256` max | yes for every quote that fits `uint128`, which is all that `quoteMakerFill` and the book produce (`liquidationFee` `:34` has no such risk: its cast is on `mulDiv(quote, 1e4, 1e6)`, below 2^255 for any `uint256`) | a revert that cannot be reached today but would wrap silently if a caller ever passed a quote above `int256` max | **proven** (unreachable now), fragility only |

Nothing here is a bug in the contracts. The two I would raise first are the double `maintenanceMarginFactor` read (it is on the hot margin-fold path of every account check) and the
`toWad` decimals call, which needs a decision about whether a token's decimals may change.
