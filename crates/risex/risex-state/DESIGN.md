# risex-state: design

`risex-state` is the reducer of the indexer: it takes the decoded events of the RISEx perps contracts
v0.1.30 and changes a `State` the way the contracts' storage changed, including a mirror of each market's
order book with its settlement queue, the oracle inputs of the mark price, and the resting gaps
(`src/lib.rs`). It also holds the contracts' pure formulas (`src/sol/`) and the margin arithmetic built on
them. It deliberately does not read the chain, a file or a clock, does not order shreds and blocks, does
not fold an account out of the state (that is the caller's job, `src/margin.rs`), and does not guess a
value it cannot derive: such a value is reported as inexact or unknown (`src/reduce.rs`, module header).
The system around it is described in [`docs/architecture.md`](../../../docs/architecture.md).

## Boundaries

- **Depends on** (`Cargo.toml`): `risex-abi` (event decoding and the `Event` type), `alloy` primitives,
  `foldhash` (the hasher of the state's maps), `serde`, `thiserror`. The dev-dependencies `rise-source`,
  `rise-store` (the moved snapshot tests), `risex-testkit`, `proptest` and `criterion` are for tests and the benchmark only; the
  comment in `Cargo.toml` says the library stays free of I/O crates.
- **Used by** (the `Cargo.toml` files that name it): `risex-views`, `risex-dapp`,
  `risex-index`, `risex-config`, and the binaries `risex-indexer` and `risex-audit`.
- **Pure**: no I/O, no clocks, no floats (`src/lib.rs`). The one input no event carries is the block
  timestamp, which the caller passes with `State::begin_block` (`src/state.rs`, `src/oracle.rs`).
- **Not state**: the touched lists, the book's noted owners and its two derived values are skipped by
  serde, ignored by equality and empty in a clone (`src/touched.rs`, `src/book/derived.rs`). The derived
  values sit in a `OnceLock`, so they can be built through a shared reference.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | Module list, the `HashMap`/`HashSet` aliases on `foldhash`, `VERSION`, `STATE_REVISION`, `CONTRACTS_TAG`, `REDUCED_TAGS` and `reducer_version()` (the string a snapshot records: `"<VERSION>+contracts-<tag>+state-<revision>"`, passed to `rise-store`) |
| `src/state.rs` | `State`, `Contracts`, `Market`, `Funding`, `FeeTier`; getters, seeding setters, the reporting setters every write goes through |
| `src/reduce.rs` | `State::apply`, `apply_tx`, `end_tx`; the taker accumulator; `ReduceError`, `TxReport`, `TxError`, `Inexact`, `Applied` |
| `src/position.rs` | `Position` and `Position::apply_fill`, the single transition that writes a position (R§2.0) |
| `src/taker.rs` | One taker placement replayed level by level; the flip test, the trigger step, the slices of a flipping level (R§2.1) |
| `src/book.rs` | `Book`, `Level`, `Order`, `Segment`, `BookError`; rest, take, cancel, reduce-only adjustment, finalization, level reset (Q§1, Q§2) |
| `src/book/settle.rs` | The settlement walk: `next_chunk`, `settle_chunk`, `settlement_progressed` (Q§2.6, Q§2.7) |
| `src/book/query.rs` | Read-only questions: resting size, the fill boundary (Q§3), projected chunks (Q§4.1) |
| `src/book/totals.rs` | Each user's running totals of resting steps and order notional |
| `src/book/derived.rs` | `Derived<T>`: a lazily built value that is not state |
| `src/book/orders.rs` | The orders by id with an index of each owner's ids; the index is not encoded |
| `src/projection.rs` | `project`: the stored position after its pending maker chunks (Q§4.2) |
| `src/gaps.rs` | `Gaps`, `GapBook`, `staged_gaps` (M§4.3), the Isolated maker credit (M§4.8) |
| `src/oracle.rs` | `Feed`, `MarketOracle`, `Oracle`, `Prices`: one feed read (M§2.2) and the mark (M§2.3) |
| `src/margin.rs` | `MarketInput`, `Facts`, `market_facts`, `balances`, `isolated`, `health` (M§5) |
| `src/touched.rs` | `Touched` and `Report<T>` |
| `src/ids.rs` | `Side`, `WideOrderId`, `RestingOrderId` bit layouts (R§1.2, R§1.4) |
| `src/limits.rs` | `Policy`, `Bucket`, `Token`: the collateral limit keeper's policy, the manager's global bucket and its balance of each token; the `Transfer`, `ConfigUpdated` and `LimitsSynced` rules |
| `src/math.rs` | `WAD`, `MathError` |
| `src/fixture.rs` | A state for pinning the snapshot encoding in `tests/snapshot.rs`; compiled only with the feature `fixture` |
| `src/sol.rs`, `src/sol/*.rs` | One module per Solidity library, one function per Solidity function: `FixedPointMathLib` (Solady 0.1.26), `LibConstant`, `LibMarginTotals`, `LibMarkPrice`, `LibMathHelper`, `LibOrderBookQuote`, `LibPerpsFee`, `LibPerpsMarginMath`, `LibPerpsRiskResolution`, `LibStepMath`, `LibTick` |

R§, Q§ and M§ cite [`settled-state-transitions`](../../../docs/research/2026-11-settled-state-transitions.md),
[`order-book-queue`](../../../docs/research/2026-11-order-book-queue.md) and
[`mark-price-margin`](../../../docs/research/2026-11-mark-price-margin.md).

## Key types and functions

- **`State`** (`src/state.rs`). Markets, positions by `(market, user)`, collateral balances by
  `(token, user)`, the registry in both directions, fee tiers, token decimals, books, the oracle, the
  gap book, the block time, and four transaction-scoped lists. It is changed only through `apply` and
  the seeding setters.
- **`State::apply_tx(&[Log]) -> TxReport`** (`src/reduce.rs`). Decodes and applies every log in order,
  then calls `end_tx`. A log that does not decode is skipped and its position reported; an error does
  not stop the remaining logs. `State::apply(emitter, event)` applies one decoded log, and only when
  its emitter is the contract that owns the event. `end_tx` clears the transaction-scoped lists.
- **`Position::apply_fill`** (`src/position.rs`). `LibPerpsPosition.applyFill` in the contract's order of
  operations. On error the position is unchanged: everything is computed before the one assignment.
- **`Book`** (`src/book.rs`). One market's queue in size steps. `rest`, `take`, `cancel_open`,
  `reduce_only_adjust`, `settle_chunk` and `settlement_progressed` follow events; `open_steps`,
  `claimable_steps`, `pending_steps`, `open_depth`, `fill_boundary`, `projected_chunks` and
  `resting_totals` are reads. After any `BookError` the book is unusable (`BookError` doc).
- **`Oracle::prices(market, now)`** and **`Feed::price(now)`** (`src/oracle.rs`). `None` wherever the
  contract's view reverts, and for a market that is not seeded.
- **`margin::market_facts`, `balances`, `isolated`, `health`** (`src/margin.rs`). Pure functions of a
  `MarketInput`; the facts of an account's markets add up with `LibMarginTotals::add`.
- **`projection::project`** (`src/projection.rs`). The position `PerpsManager.getPosition` returns: the
  stored one after each pending chunk; `credit_unknown` says when an Isolated credit could not be added.
- **`Touched`** (`src/touched.rs`), with `State::report_touched`, `take_touched`, `take_touched_into`.
  Users, markets and an oracle flag whose inputs to the margin fold a transaction may have changed.
  Lists may repeat, and may report more than changed, never less.
- **`Inexact`** with `State::take_inexact`, `isolated_unknown`, `gaps` (`None` = unknown): what the
  reducer did not compute, and why. **`STATE_REVISION`** (`src/lib.rs`) is 6; a snapshot records it.

## How it works

### An event to a state change

`apply_tx` calls `risex_abi::decode` on each log and passes the event and the log's address to `apply`,
one `match` over the event kinds (`src/reduce.rs`). Each arm is guarded by the emitter, and the arms of
the orders manager and the fee manager also by `protocol == perps_manager`. `Takeover`, `ADL`,
`RiskResolution` and the fee-collection events touch nothing held here (comment at the end of `apply`).

Fills go through `State::fill`: `Position::apply_fill`, then the market's open interest and the
realized-profit credit to the owner's balance in the market's quote token. The new values are all
computed before the first write. An OTC match is two such fills with a floored quote and no fee; a maker
chunk is one fill, after the book confirmed it, followed by the Isolated credit from the stored gap.

A taker placement spans several logs. Each `OnTakeLevel` is summed into a `TakerFill`; the placement's
`PlaceOrder` closes it:

```mermaid
flowchart TD
  L[OnTakeLevel] --> A[TakerFill accumulator]
  L -->|market has a book| T[Book::take, and fill_boundary if the level flips]
  T --> A
  P[PlaceOrder] --> G[rest_gap, if the order rests]
  G --> B[set_taker_fee on the placement's segments, Book::rest if it rests]
  B --> F{book?}
  A --> F
  F -->|yes| S[settle_sliced: taker::settle_placement, slice fees checked against the events]
  F -->|no, ends across zero| X[Inexact::TakerFlip, not applied]
  F -->|no, otherwise| O[one aggregate fill]
```

With a book, `taker::trigger_step` finds the step at which a level takes the position through zero, the
book gives the three runs around the maker holding that step, and `taker::settle_placement` settles the
level in the contract's slices. Without a book the split is in no event (`flush_taker` doc).

### The order book mirror and the lazy settlement walk

A `Level` is a FIFO of raw order ids with tombstones, two counters (`claimable`, steps ever taken;
`settled`, steps retired) and the pending `Segment`s. A take writes no order: it raises `claimable` and
appends one segment with a book-wide match sequence. Which order was filled is derived: the live
frontier is `L = sat(claimable - settled)`, an order's consumed steps are `overlap(L, P, queued)` with
`P` the queued steps in front of it, and its open steps are `queued - claimable` (`src/book.rs`, Q§1.9).
A cancel adds the open steps to `filled_steps`, then the order is retained for its unclaimed matched
steps or removed, and up to 16 fully claimed heads behind it are finalized (`finalize_or_retain`). A
rest trims trailing tombstones and compacts a level whose array reached `MAX_SEQ_ID` (32,768).

A cleaner call's budgets and target are in no event, but every call runs a prefix of one deterministic
sequence (`src/book/settle.rs`, header). `next_operation` looks at the level whose head segment has the
lowest match sequence and returns `Idle` (no pending segment), `Chunk` (the head order's unclaimed
matched steps inside the head segment), `Finalize` (the head order is fully claimed), `Advance` (the
head segment is fully dispatched, or no order is left to receive it) or `FinalizeAndAdvance` (both at
once, one step in the contract). Only chunks are events. At `OnSettleMakerChunk`, `settle_chunk`
applies the silent operations that must precede the next chunk and requires the event to equal the
prediction (maker, tick, steps, funding, fully-claimed flag); the reducer then checks the event's fee
against the mirrored order's rate. At `SettlementProgressed`, the silent operations after the last
chunk are applied until the call's counters equal the event's.

### Derived values

`Book::projected_chunks(user)` reads a per-maker view of the pending fills. It is built on first use by
running the walk on a copy of only the levels that have a pending segment, and dropped by every change
of such a level or of one of its orders (`src/book/query.rs`, comment in `src/book.rs`).
`Book::resting_totals(user)` reads running totals built in one pass over the levels and then kept right
by `rest`, `take`, `cancel_open`, `reduce_only_adjust` and `finalize_head` (`src/book/totals.rs`). A
subtraction below zero marks the user's entry drifted and `resting_totals` returns `None`. Both have a
reference that recomputes every time: `projected_chunks_from_scratch`, `resting_totals_from_scratch`.

### The mark price

Events set the fields they carry on `Feed` (Stork value, fallback price, policy) and `MarketOracle`
(impact prices, premium EMA, the two feed bindings). `Feed::price(now)` serves the Stork value when the
feed is not fallback-only and the value is positive, at most `uint88` max and not older than the age
limit (150 s when `maxAgeSeconds` is 0), otherwise the fallback under the same test; a halted feed
serves nothing. The mark is `median3(max(index + premiumEma, 0), avg(bid, ask), external mark)`, with
the index standing in for an empty impact side. A market has a mark only once it and both bound feeds
are seeded (`Oracle::is_seeded`). `OracleData` writes nothing: it must equal the mirror.

### Resting gaps and the margin arithmetic

At a resting `PlaceOrder`, before the order enters the book, `rest_gap` computes `staged_gaps` from the
mark at that log and whether the account had resting size on each side: a side without any restarts
from zero, the order's side is raised to its adverse gap. `margin::market_facts` turns one
`MarketInput` into `Facts`: an Isolated market gives usage (isolated balance, order notional over
leverage, reserve); a Cross market gives funding, unsettled profit, initial margin on the skew plus the
reserve, and maintenance margin on the skew and on the position alone. `balances` gives collateral
(`stored + pnl - funding`), the Cross balance (`collateral + unsettled - usage`) and the free balance;
`health` gives `Healthy`, `Liquidatable` or `Closeout`.

### The touched report

While `report_touched(true)`, every setter of a position, balance, gap, isolated-unknown mark, market,
book or oracle field pushes the user or market it wrote (`src/state.rs`). The book notes the owners of
the orders a mutation changed, and for a take the owners of exactly the orders whose queued steps lie
in the steps taken; `book_op` moves them into the users list (`src/reduce.rs`). `begin_block` sets the
oracle flag when the time moves. Off, it costs a branch per write (`report_touched` doc).

## Invariants

| Invariant | Enforced in | Tested or proven in |
|---|---|---|
| An event is acted on only from the contract that owns it | guards in `src/reduce.rs` | `tests/reduce_oracle.rs` (`value_update_from_another_contract_is_ignored`) |
| A failed `apply_fill` leaves the position unchanged; `State::fill` writes nothing before all is computed | `src/position.rs`, `src/reduce.rs` | `tests/apply_fill.rs` (`overflow_leaves_the_position_unchanged`) |
| The transaction-scoped lists are empty after `end_tx`; an open accumulator is an error | `src/reduce.rs` | `tests/apply_tx.rs`, `tests/reduce_fills.rs` (`dangling_accumulator_fails_end_tx`) |
| One address per user id and one id per address | `AccountRegistered` arm, `src/reduce.rs` | `tests/reduce_other.rs` |
| A seeded level's live entries are exactly its orders, each with its tick, `seq_id`, queued steps and `claimed <= queued` | `Book::seed_level`, `src/book.rs` | `tests/book_model.rs` (the `seed_rejects_*` tests) |
| The owner index equals a scan of the orders | `src/book/orders.rs` | `tests/book_orders.rs` |
| A take never exceeds the level's open depth; each take gets the next match sequence | `Book::take` | `tests/book_events.rs` (`take_beyond_open_depth_is_an_error`), `tests/book_settle.rs` (`chunks_follow_match_seq_across_ticks`) |
| Every maker chunk event is the chunk the walk predicts, at the order's fee rate | `settle_chunk`, `settle_maker_chunk` | `tests/book_settle.rs`, `tests/reduce_book.rs`, [`queue-verification`](../../../docs/audit/2026-11-queue-verification.md) |
| A `SettlementProgressed` is reached exactly by silent operations | `settlement_progressed` | `tests/book_settle.rs` |
| A level with no weight and no live entry is not held | `reset_if_empty` | `tests/book_settle.rs` (`fully_drained_level_is_reset`) |
| `projected_chunks` equals `projected_chunks_from_scratch` | drop rule in `src/book.rs`, `src/book/settle.rs` | `tests/pending_view.rs` |
| `resting_totals` is `None` or equals `resting_totals_from_scratch` | `src/book/totals.rs` | `tests/order_totals.rs` |
| Derived values and reports are not encoded, not compared, not cloned | `src/book/derived.rs`, `src/touched.rs` | `tests/pending_view.rs`, `tests/order_totals.rs` |
| No mark for a market that is not seeded; `OracleData` of a seeded market equals the mirror | `src/oracle.rs`, `src/reduce.rs` | `tests/reduce_oracle.rs` |
| Every write of a field the margin fold reads is reported while reporting is on | setters in `src/state.rs` | `tests/touched.rs`, [`liquidatable-monitor`](../../../docs/audit/2026-11-liquidatable-monitor.md) §1 |
| The encoding of `State` changes only with `STATE_REVISION` | `src/lib.rs` | `tests/snapshot.rs` |
| Every `@sol` citation names a Solidity item unchanged at the pin | `audit/mirror.lock` | `risex-audit mirror`, [`contract-mirror`](../../../docs/audit/2026-11-contract-mirror.md) §4 |

## Decisions

- **Report, never guess.** What the state held cannot determine is marked `Inexact` or left `None`: a
  crossing placement without a book, a gap write with a missing input, an Isolated credit with unknown
  gaps (`src/reduce.rs` header). Not done: applying an approximation.
- **An error does not stop the transaction, and a book error drops the book.** `apply_tx` returns every
  error with its log index and event; `book_op` removes the failing book "so one error is reported once
  instead of compounding", and later events of that market are reduced without a book.
- **The settlement walk is applied lazily** from the chunk events and the two counters, because a
  cleaner call's budgets and target user are in no event (`src/book/settle.rs`).
- **The pending view is lazy with an exact drop rule**, not maintained where fills are created and
  settled: the walk's output depends on the order of segments across levels, and a rebuild equals the
  walk by construction ([`monitor-loop-cost`](../../../docs/audit/2026-11-monitor-loop-cost.md) §2, which
  names the file `book/view.rs`; the code is now in `book/query.rs` and `book/derived.rs`).
- **The resting totals are maintained**, because the fold of one account would otherwise visit each of
  its orders and a market maker has hundreds (`src/book/totals.rs`). The loop is kept as the reference
  and the fallback for a drifted user. Both derived values sit in a `OnceLock` so that the first of
  several threads reading the state builds them from a shared reference (`src/book/derived.rs`).
- **No mark from defaults.** An event does not say what the other fields held, so a feed or market
  counts only once seeded or announced by `FeedRegistered` (`src/oracle.rs`); found in review
  ([`mark-margin-verification`](../../../docs/audit/2026-11-mark-margin-verification.md) §3).
- **A held market keeps its grid at `OpenMarket`**: the stored step size and step price come from the
  book config, which emits nothing. A market opened later takes the event's grid and is listed in
  `State::opened_markets` for the caller to confirm (`src/reduce.rs`,
  [`hardening`](../../../docs/audit/2026-11-hardening.md) §4).
- **Formulas are named and ordered as in Solidity, each with an `@sol` line**, so that a tool can check
  them against a contracts checkout (`src/sol.rs`, `contract-mirror` §1).
- **Checked arithmetic at the sites that can overflow, not `overflow-checks = true`**: the global
  setting measured +3.1 %, above the plan's 3 % ([`refactor`](../../../docs/audit/2026-11-refactor.md) §5).
  Sites that cannot wrap carry the bound as a comment (`contract-mirror` §3).
- **The liquidation surcharge is taken from the event**, not recomputed; `raw_liquidation_fee` was
  deleted for having no caller (`contract-mirror` §2). A short bought exactly to zero is applied as one
  fill in a market without a book, confirmed on mainnet
  ([`reducer-verification`](../../../docs/audit/2026-11-reducer-verification.md) §4).
- **`foldhash` for the state's maps**: three to four times faster than `SipHash` on these keys and still
  randomly seeded (`src/lib.rs`). Sets whose order reaches the encoding are `BTreeSet` (`src/state.rs`).
- **The manager's limits are held for the keeper plugin** (`src/limits.rs`). `ConfigUpdated` does not name its bucket:
  the first of a transaction is the global one, `LimitsSynced` says so, and a transaction without one leaves the
  global bucket unknown (`None`). The per-token buckets are not held: their event names no token and nothing reads them.
  A token's `Transfer` to or from the manager moves its balance, and `LimitsSynced` is checked against the sum over the
  tokens the manager still lists (`SupportedCollateralToken`; the keeper sums `getSupportedCollateralTokens()`): a token it
  drops keeps its decimals and its transfers, and leaves the sum.
- **`STATE_REVISION` is bumped by hand**, because `VERSION` alone would not change between two commits
  (`src/lib.rs`).
- **`State::apply` is one long match**, longer than the lint's limit; four large arms became methods and
  splitting the rest "is left for a later change" (`refactor` §3, §5.7; the `#[expect]` on `apply`).
- **Fee tiers are held although no fill formula reads them** (`src/state.rs`). Why is not recorded.

## Failure modes

- **`ReduceError`** (`src/reduce.rs`): `Math` (arithmetic the contract would have reverted on),
  `LeverageNotAByte`, `UnknownMarginMode`, `UnknownMarket`, `UnknownAccount`, `UnknownTokenDecimals`,
  `RegistryConflict`, `DanglingTakerFill` (from `end_tx`), `Book`, `SliceFee`, `ChunkFee`,
  `MarkCheckpoint`. An error means the reducer's model does not hold for that transaction. The state may
  hold part of the failed event (an OTC match whose second party failed) and of the transaction: it is
  to be discarded. `Book`, `SliceFee` and `ChunkFee` drop the market's book; `MarkCheckpoint` leaves the
  oracle as it is; `end_tx` drops an open accumulator so one bad transaction does not poison the next.
- **`BookError`** (`src/book.rs`): `Inconsistent`, `TakeExceedsDepth`, `OpenStepsMismatch`,
  `ChunkMismatch`, `ProgressMismatch`, `UnknownCancel`, `LegacyEntry`. Reaches the caller wrapped in
  `ReduceError::Book`, or directly from `seed_level` and `projected_chunks`.
- **`MathError::Overflow`** (`src/math.rs`): where the contract's checked arithmetic reverts, or a
  division by zero. Never a wrapped or saturated value (`src/sol.rs`).
- **Not errors**: `TxReport::undecodable` (logs `risex_abi::decode` rejected; the caller, which knows
  the tracked emitters, decides), `Inexact` marks, `gaps() == None`, `prices() == None`, and
  `resting_totals() == None` (ask `resting_totals_from_scratch`).
- **Expected reaction** (`docs/architecture.md` §3.4, §5): by default the sealed side ends the run on
  the first reducer error and on an undecodable log of a tracked contract, and such a state is not
  saved; `--on-error continue` goes on. On the pending state an error is told to the monitor's consumer
  as suspect. `taker::settle_placement` may leave its position partly applied: callers pass a copy.

## Tests and proofs

Tests (`tests/`): `snapshot.rs` and `damaged.rs` (the snapshot file of `rise-store` read and written with this crate's reducer string: the pin of the encoding, each refusal, damaged bytes); `apply_fill.rs` (each branch and rounding rule of R§2.0); `apply_tx.rs` and the five
`reduce_*.rs` (events through the reducer); `flip_slices.rs` (a level settled in slices);
`book_model.rs`, `book_events.rs`, `book_settle.rs`, `book_orders.rs` (the queue, the walk, the owner
index); `projection.rs`, `gaps.rs`, `oracle.rs`, `margin.rs`, `ids.rs`; `touched.rs` (one test per way
a fold input can change); `sol.rs` (worked values, long-hand formulas, and a value that differs when
two arguments of an asymmetric function are swapped). `pending_view.rs` and `order_totals.rs` hold the
derived values to their references after every transaction of the replay fixture; `order_totals.rs`
adds a property test over random operation sequences. `tests/common/mod.rs` is shared test setup.

Benchmark (`benches/reduce.rs`): `replay/all` over `fixtures/replay` (100 recorded mainnet blocks and
the state before them), and one `kind/<event>` group per event that occurs at least 100 times.

- [`reducer-verification`](../../../docs/audit/2026-11-reducer-verification.md): 238 sampled transactions
  against the storage each left; 1,373 values compared, 0 mismatches.
- [`queue-verification`](../../../docs/audit/2026-11-queue-verification.md): six books through 240 blocks;
  243 chunk checkpoints, 121 settlement calls, 0 fields differing from a second import.
- [`mark-margin-verification`](../../../docs/audit/2026-11-mark-margin-verification.md): 25,920 `OracleData`
  checkpoints, 5,519 gap writes and 882 margin numbers, 0 differing.
- [`contract-mirror`](../../../docs/audit/2026-11-contract-mirror.md): the `@sol` convention, 93 citations,
  the `Diverges:` table and the drift report against the contracts' HEAD.
- Linked above: `monitor-loop-cost` §2, §3 (the derived values), `liquidatable-monitor` §1 (the touched
  lists), `refactor` §5 (hot-path changes), `hardening` §3, §4 (fee tiers, a market opened later).
- `tests/sol.rs`, module `full_range`: every ported function (29) against a 512-bit reference written from the Solidity at the pin, over the full input width, a value where the contract returns one and an error exactly where it reverts. `tests/book_reference.rs`: the lazy book against an eager queue after every operation of random sequences. `tests/wrap_bounds.rs`: the bounds that keep the five unchecked `U256` and `I256` sums from wrapping. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

- **A market without a book** is reduced from the fill events alone: a placement that ends across zero
  is not applied (`TakerFlip`), every resting gap write is `RestingGap`, and an Isolated maker there is
  `IsolatedMakerCredit` (`src/reduce.rs`; `mark-margin-verification` §6). The state only marks: a run with
  `--layout` and `--roots` sets what is marked from storage (`crates/risex/risex-dapp/src/exact.rs`), and the state
  keeps, while asked (`report_forgotten`), the gaps a mark made it forget so that a shred that does not list
  the gaps word leaves them as they were. What the state does not hold is a lost book itself: positions,
  balances and gaps come back from storage, the queue of the book does not.
- **A liquidation settled in slices is applied and still reported `TakerFlip`**: the surcharge goes on
  the last slice where the contract charges each slice and refunds at the flush (`src/taker.rs`).
  **A gap is left unknown** when the account's own order was cancelled earlier in the transaction and
  emptied a side that has a gap: the order of admission and removal is in no log (`rest_gap`); a run with the
  layout files reads the stored gaps instead (met once on mainnet with the book mirrored, and 1,430 times
  in 900 recorded blocks: `docs/audit/2026-11-exact-from-storage.md`).
- **`shortcut:`** `next_operation` scans every level for the earliest head segment; index the dirty
  levels by match sequence if a profile ever shows it (`src/book/settle.rs`).
- **`Diverges:`** notes: the per-transaction oracle pin is not modelled (`Feed::price`; 0 such
  transactions in `mark-margin-verification`); a fractional leverage is an error where the contract
  truncates; `trigger_step` saturates where Solidity reverts; `slices` recomputes each run's quote; type
  and cast differences in `toWad`, `tradingFee`, `toPriceUnchecked`, `intervalOverlap`, `skewSize`,
  `flip_state`. The full table is `contract-mirror` §2.
- **Not reduced**: `SetMarketLock`, `SetInterestRate`, `SetFundingDampener`, `SetFundingClamp` (comment
  in `apply`), and the premium sum of `SnapshotPremiumIndex` (`reducer-verification` §4).
- **Legacy entries** (`sizeSteps == 0`, from code older than v0.1.30) are `BookError::LegacyEntry`; the
  orphan finalization path is not ported (`queue-verification` §5).
- **A market opened after the seed** holds `last_updated_at = 0` until its first `SnapshotPremiumIndex`
  and has no mark until a `PerpsFeedsConfigured` is seen; no `OpenMarket` has been seen on mainnet since
  v0.1.30 (`hardening` §4).
- **Paths that rest on unit tests only**: reduce-only adjustment, a settlement call stopped by its
  budget, compaction at 32,768 entries, a liquidation in a mirrored market (`queue-verification` §2);
  fallback, halted and stale feeds, `RestingGapsBackfilled`, an unhealthy account
  (`mark-margin-verification` §2); four of the five fee-tier events (`hardening` §3).
- **`seed_level` accepts a segment offset equal to the head segment's size** (`hardening` §7, deferred).
- **One contracts version.** The delist feature at the contracts' undeployed HEAD changes
  `getPerpsPrices` for a delisted market and is not handled (`contract-mirror` §5). The mirror check is
  run by hand and does not check that the Rust still computes the Solidity (`contract-mirror` §1, §6).
