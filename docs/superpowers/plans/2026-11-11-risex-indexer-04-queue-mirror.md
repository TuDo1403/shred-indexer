# RISEx Indexer, Plan 4: Order-Book Queue Mirror and Projection

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The reducer mirrors each market's order-book queue, so that it predicts every maker settlement before
the event arrives, settles a taker level that flips a position exactly, and computes the contract's projected
position. A replay over 240 recorded mainnet blocks proves it against chain storage.

**Architecture:** `risex-state` gains a pure `book` module: per market, the levels' FIFO queues, fill segments and
order metadata, with one method per event. `State::apply` drives it from the events it already receives and treats
every `OnSettleMakerChunk` as a checkpoint against its own prediction. `risex-audit` gains a book importer (raw
storage reads at one block) and a `replay` command: import the books at the block before the recorded window,
apply every recorded transaction, verify settled state per transaction as in plan 3, and at the end compare the
mirrored books with a second import and the projection with the contract's views.

**Tech Stack:** Rust 2024, alloy 2, the workspace from plans 1 to 3.

**Spec:** `docs/superpowers/specs/2026-11-10-risex-indexer-design.md` (sections 7, 12, 13 step 4). The queue rules
come from `docs/research/2026-11-order-book-queue.md` (called **Q** below, cited Q§2.3) and the settled-state rules
from `docs/research/2026-11-settled-state-transitions.md` (**R**). Both travel with this plan: where a step says
"per Q§x", that section is the specification, with its `file:line` anchors into contracts v0.1.30. To open a cited
file: `git -C /Users/tudo/repo/rise/risex-contracts show v0.1.30:src/<path>` (never the checkout's working tree,
which is ahead of the tag).

## Global Constraints

- Contracts version v0.1.30 only (mainnet from block 26,616,862).
- `risex-state` stays pure: no I/O, async, clocks, floats or `unsafe`, and no dependency on `risex-audit` or
  `risex-source` outside dev-dependencies. Queue arithmetic is in steps (`u32` per order and segment, `u64` per
  level), with the saturations of Q§1.9 and nowhere else.
- Never apply a guess. A prediction that differs from an event, a state the model does not cover, or a legacy
  storage entry is a `BookError`, reported with the values on both sides. After a `BookError` the book of that
  market is unusable and says so.
- Not handled, by design, and reported instead: legacy entries (an array entry whose metadata has
  `sizeSteps == 0`, a raw `claimedStepsPlusOne` of `u32::MAX`; Q§2.8, Q§1.5), a liquidation whose taker level
  flips (the raw-surcharge refund is still unconfirmed, plan 3), and the Isolated maker credit in settlement and
  in projection (resting gaps, R§5.2).
- A market with no book loaded behaves exactly as after plan 3: its book events are ignored and every plan 3 test
  and the plan 3 `verify` command keep passing unchanged.
- Expiry buckets, the sum tree, the side bitmaps, the liquidity aggregate and the settlement heap are not mirrored
  (Q§1.8, Q§2.5). Tombstones and `seqId` are mirrored, because trimming and compaction decide `seqId` and the
  design asks for them (spec section 7).
- `risex-audit` may call `eth_getStorageAt`, `debug_traceTransaction` and, for the two projection views only,
  `eth_call`. Every read of one import is pinned to one block number.
- Workspace lints, toolchain and alloy version as before. Commits: Conventional Commits, unsigned
  (`git commit --no-gpg-sign`), no AI attribution. Branch `feat/queue-mirror` from `feat/settled-reducer`.

## Review Focus

1. A `CancelOrder` for a resting id the book does not hold, or a second one for a retained order: no change and
   no error (Q§2.3). Test in Task 2.
2. A slot reused after its order was finalized: the same `RestingOrderId` names a new order and nothing of the old
   one remains (Q§1.6). Test in Task 3.
3. One take that starts inside a partly consumed order and ends inside another, then a second take on the same
   level before any settlement: a maker spanning both segments gets one chunk per segment (Q§2.2, Q§2.6). Test in
   Task 3.
4. A settlement call that stops with a fully claimed head not finalized and its segment fully dispatched: the next
   call finalizes, then advances, and the counters of both `SettlementProgressed` events reconcile (Q§2.6 case 2,
   Q§2.7). Test in Task 3.
5. A level holding both sides at once, matched sells in front and open buys behind: the chunk and the flip
   boundary take the side from the maker id (Q§1.9). Test in Task 5.

---

## File structure

```
crates/risex-state/src/book.rs           Order, Segment, Level, Book; rest, take, cancel, reduce-only
crates/risex-state/src/book/settle.rs    the settlement walk: next operation, chunk checkpoint, counters
crates/risex-state/src/book/query.rs     flip boundary, projected chunks of a user
crates/risex-state/src/taker.rs          replay of one taker placement, level by level, with flip slices
crates/risex-state/src/projection.rs     projected position from a stored position and its chunks
crates/risex-state/src/reduce.rs         (modify) drive the book from events; BookError; slices at PlaceOrder
crates/risex-state/src/state.rs          (modify) books by market
bin/risex-audit/src/locate.rs            (modify) Step::Element for packed dynamic arrays
bin/risex-audit/src/import.rs            Book from raw storage at one block
bin/risex-audit/src/replay.rs            the `replay` command
docs/audit/2026-11-queue-verification.md results (Task 8)
```

---

### Task 1: Book model and derived quantities

**Files:** Create `crates/risex-state/src/book.rs`. Test: `crates/risex-state/tests/book_model.rs`.

**Interfaces** (Q§1.2 to Q§1.9):

```rust
pub const MAX_SEQ_ID: usize = 32_768;

/// One resting order's metadata (Q§1.5). `claimed` is the decoded value, not the stored plus-one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Order { pub size_steps: u32, pub filled_steps: u32, pub claimed: u32, pub fee_ppm: i16,
                   pub tick: u32, pub seq_id: u16, pub reduce_only: bool }
impl Order { pub const fn queued(&self) -> u32; }                 // size_steps - filled_steps

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Segment { pub size_steps: u32, pub match_seq: u32, pub funding: i128,
                     pub taker_fee_ppm: Option<i16> }             // None until the placement's PlaceOrder

/// One tick (Q§1.3). `entries[i]` is the raw RestingOrderId with seqId i + 1; 0 is a tombstone.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Level { pub entries: Vec<u64>, pub claimable: u64 /* C */, pub settled: u64 /* S */,
                   pub segment_head: u32, pub segment_offset: u32,
                   pub segments: VecDeque<Segment> /* indices [head, head + len) */ }

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Book { /* step_size, step_price, next_match_seq, levels by tick, orders by raw id */ }
impl Book {
    pub fn new(step_size: u64, step_price: u64, next_match_seq: u32) -> Self;
    pub fn level(&self, tick: u32) -> Option<&Level>;
    pub fn order(&self, id: RestingOrderId) -> Option<&Order>;
    /// Seeding, for the importer and tests: places the level and its orders as given, checks that every
    /// non-zero entry has an order with that tick and seq_id and `queued() > 0`.
    pub fn seed_level(&mut self, tick: u32, level: Level, orders: &[(RestingOrderId, Order)]) -> Result<(), BookError>;
    pub fn live_frontier(&self, tick: u32) -> u64;                // L = sat(C - S)
    pub fn claimable_steps(&self, id: RestingOrderId) -> Option<u32>;   // overlap(L, P, queued)
    pub fn open_steps(&self, id: RestingOrderId) -> Option<u32>;        // queued - claimable
    pub fn pending_steps(&self, id: RestingOrderId) -> Option<u32>;     // sat(claimable - claimed)
    pub fn open_depth(&self, tick: u32) -> u64;                   // sat(sum(queued) - L)
}
```

`BookError` (thiserror, `PartialEq`): `Inconsistent(&'static str)` for a broken seed or invariant; later tasks add
variants. Prefix sums are computed by scanning live entries from the first one; a level keeps private caches (the
sum of `queued`, the index of the first live entry) that `PartialEq` must not see: implement `PartialEq` by hand
over the public fields, or keep the caches out of `Level`.

- [ ] **Step 1: Branch, then write the failing tests.** A helper builds a book (`step_size = 1e15`,
  `step_price = 1e13`) with one level at tick 100 holding orders A, B, C of users 1, 2, 3 (Sell, slot 0) with
  `queued` 5, 3, 4 and a tombstone between A and B.

```rust
#[test] fn untouched_level_has_everything_open() {
    // C = S = 0: claimable 0, open == queued, pending 0 for A, B, C; open_depth 12.
}
#[test] fn frontier_splits_the_fifo() {
    // C = 6: A claimable 5 open 0; B claimable 1 open 2; C claimable 0 open 4; open_depth 6.
}
#[test] fn settled_steps_move_the_frontier_back() {
    // C = 9, S = 5 with A removed (tombstone at its entry): L = 4; B claimable 3; C claimable 1.
}
#[test] fn pending_subtracts_claimed() { /* C = 6, A.claimed = 2: pending 3; B.claimed = 1: pending 0 */ }
#[test] fn frontier_saturates() { /* S > C: L = 0, nothing claimable */ }
#[test] fn unknown_order_is_none() {}
#[test] fn seed_rejects_an_entry_without_its_order() { /* Err(BookError::Inconsistent(_)) */ }
#[test] fn seed_rejects_a_wrong_seq_id() {}
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): order-book level model and derived quantities`

---

### Task 2: Rest, take, cancel, reduce-only

**Files:** Modify `book.rs`. Test: `crates/risex-state/tests/book_events.rs`.

**Interfaces:**

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cancelled { Unknown, Retained, Removed }

impl Book {
    /// A new resting order, appended to its level (Q§2.1 "Writes of a rest", step 4, with the trailing-tombstone
    /// trim and the compaction at MAX_SEQ_ID). `filled_steps < size_steps`, and the id must be free.
    pub fn rest(&mut self, id: RestingOrderId, size_steps: u32, filled_steps: u32, tick: u32, fee_ppm: i16,
                reduce_only: bool) -> Result<(), BookError>;
    /// One level visit of a taker (Q§2.2): C += steps, one segment appended. Returns its matchSeq.
    /// `steps` above the level's open depth is BookError::TakeExceedsDepth.
    pub fn take(&mut self, tick: u32, steps: u32, funding: i128) -> Result<u32, BookError>;
    /// The taker's composite fee rate, known only at its PlaceOrder. Unknown (tick, match_seq) is an error.
    pub fn set_taker_fee(&mut self, tick: u32, match_seq: u32, fee_ppm: i16) -> Result<(), BookError>;
    /// `LibOrderRemoval.remove` (Q§2.3): drop the open part, then retain or remove, then peel up to 16
    /// finalizable heads. An id the book does not hold is `Cancelled::Unknown`.
    pub fn cancel(&mut self, id: RestingOrderId) -> Result<Cancelled, BookError>;
    /// `ReduceOnlyOrderAdjusted` (Q§2.4): size_steps -= old_open - new_open, then retain or remove.
    /// `old_open` must equal `open_steps(id)`: BookError::OpenStepsMismatch { id, mirrored, event } otherwise.
    pub fn reduce_only_adjust(&mut self, id: RestingOrderId, old_open: u32, new_open: u32) -> Result<Cancelled, BookError>;
}
```

A level is dropped from the book when the reset condition of Q§2.8 holds (no open depth, weight sum 0, no live
entry); the reset also discards its segment cursors. Finalizing a head (used by the peel here and by Task 3) is
one private function, per Q§2.6 "Finalization of a head": `S += queued`, the entry becomes a tombstone, the order
is deleted, then the reset check.

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn rest_appends_with_the_next_seq_id() { /* two rests at one tick: seq_id 1 and 2, entries in order */ }
#[test] fn rest_trims_trailing_tombstones_first() {
    // entries [A, B, C]; cancel C (removed, array trimmed to 2) -> rest D gets seq_id 3.
    // entries [A, B, C]; cancel B then C: trimmed to 1 -> rest D gets seq_id 2.
}
#[test] fn rest_rejects_a_held_id_and_a_filled_order() {}
#[test] fn take_moves_the_frontier_and_appends_one_segment() {
    // A5 B3 C4; take(100, 6, funding 7) -> matchSeq 1, C = 6, segments [{6, 1, 7, None}], no order touched.
    // take(100, 2, 9) -> matchSeq 2 (book-wide counter), segments len 2.
}
#[test] fn take_beyond_open_depth_is_an_error() {}
#[test] fn cancel_of_an_untouched_order_removes_it() {
    // cancel B: Removed; entry tombstoned; B gone; slot free (rest with the same id succeeds).
}
#[test] fn cancel_of_a_partly_matched_order_retains_the_matched_part() {
    // take 6, cancel B (1 matched, 2 open): Retained; B.filled_steps += 2, queued 1, open 0, pending 1; entry stays.
}
#[test] fn second_cancel_of_a_retained_order_changes_nothing() { /* Retained again, book equal to before */ }
#[test] fn cancel_of_an_unknown_id_is_unknown() { /* Cancelled::Unknown, book equal to before */ }
#[test] fn cancel_of_the_last_open_order_resets_an_idle_level() { /* level(tick) is None afterwards */ }
#[test] fn cancel_does_not_reset_a_level_with_matched_orders() {}
#[test] fn cancel_peels_fully_claimed_heads() {
    // A fully matched and fully claimed (claimed == queued) at the head, B open behind; cancel B:
    // B removed and A finalized by the peel: S += 5, level reset if nothing else is left.
}
#[test] fn reduce_only_adjust_shrinks_size_not_filled() {
    // C open 4 -> adjust(C, 4, 1): size_steps -= 3, filled unchanged, Retained.
    // adjust(C, 1, 0) on an unmatched order: Removed.
}
#[test] fn reduce_only_adjust_checks_the_open_steps() { /* adjust(C, 3, 1) with open 4 -> OpenStepsMismatch */ }
#[test] fn compaction_at_max_seq_id_preserves_fifo_order() {
    // 32,768 entries of which the first 100 are tombstones: the next rest compacts; live order kept,
    // seq_ids renumbered from 1 (Q§2.1, LibPriceLevelCompaction.sol:37-49, :88-124).
}
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): order-book rest, take, cancel and reduce-only transitions`

---

### Task 3: The settlement walk

**Files:** Create `crates/risex-state/src/book/settle.rs`. Test: `crates/risex-state/tests/book_settle.rs`.

The cleaner's budgets and target user are in no event. Every call runs a prefix of one deterministic sequence of
operations on the book: finalize a head, dispatch a chunk, advance a segment (Q§2.6, Q§2.7). The mirror therefore
applies the silent operations lazily: before a chunk, every operation that must precede it; at
`SettlementProgressed`, the operations after the last chunk, as many as the event's counters say. This rule is
Q's open question 1 and Task 8 is what tests it.

**Interfaces:**

```rust
/// One `OnSettleMakerChunk`, in steps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chunk { pub maker: RestingOrderId, pub tick: u32, pub steps: u32, pub funding: i128,
                   pub fee_ppm: i16, pub fully_claimed: bool }

impl Book {
    /// The chunk the contract dispatches next. Applies the silent operations that precede it (and counts them
    /// for the current call), not the chunk itself. `None` when no level has a pending segment.
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, BookError>;
    /// Checks `event` against `next_chunk()` and applies it: claimed += steps, segment_offset += steps.
    /// BookError::ChunkMismatch { predicted: Option<Chunk>, event: Chunk } on any difference (`fee_ppm` is
    /// filled from the mirror, so the caller compares the fee amount itself).
    pub fn settle_chunk(&mut self, event: Chunk) -> Result<Chunk, BookError>;
    /// End of one cleaner call: applies the remaining silent operations until the call's totals equal the
    /// event's, then resets the counters. BookError::ProgressMismatch when they cannot be reached exactly.
    pub fn settlement_progressed(&mut self, finalized_orders: u32, completed_segments: u32) -> Result<(), BookError>;
}
```

The operation order, on the level whose head segment has the smallest `match_seq` (Q§1.7, Q§2.6):

1. Head segment fully dispatched (`segment_offset == size_steps`): finalize the head order if it is finalizable,
   then advance the segment. Both count.
2. No entry with `queued > 0`: advance the segment (counts as completed).
3. Head order finalizable (`queued == claimed`): finalize it (counts).
4. Otherwise the chunk: `pending = sat(min(L, queued) - claimed)`,
   `steps = min(pending, size_steps - segment_offset)`, `fully_claimed = claimed + steps == queued`. A zero
   `pending` or `steps` here is `BookError::Inconsistent`.

A head whose order has `size_steps == 0` is `BookError::LegacyEntry` (Q§2.8).

- [ ] **Step 1: Write the failing tests.** Same three-order level as Task 1.

```rust
#[test] fn one_segment_over_two_makers_gives_two_chunks_in_fifo_order() {
    // take 6: chunks (A, 5, fully) then (B, 1, not fully); settlement_progressed(1, 1) -> A finalized,
    // segment advanced, S = 5, B.claimed = 1, level still present.
}
#[test] fn a_maker_spanning_two_segments_gets_one_chunk_per_segment() {
    // take 6 (seq 1, funding 7), take 4 (seq 2, funding 9), no settlement in between:
    // (A,5,f7,fully) (B,1,f7,no) (B,2,f9,fully) (C,2,f9,no).
}
#[test] fn take_inside_a_partly_consumed_order() {
    // take 2, settle (A,2,no), progressed(0,1); take 4: chunks (A,3,fully) (B,1,no).
}
#[test] fn chunks_follow_match_seq_across_ticks() {
    // tick 100 take (seq 1), tick 101 take (seq 2), tick 100 take (seq 3): chunk ticks 100, 101, 100.
}
#[test] fn a_wrong_chunk_is_a_mismatch_and_changes_nothing() {
    // settle_chunk with steps 4 where 5 is predicted -> ChunkMismatch; book equal to before.
}
#[test] fn a_chunk_with_nothing_pending_is_a_mismatch() { /* predicted: None */ }
#[test] fn budget_stop_leaves_a_claimed_head_and_a_dispatched_segment() {
    // take 5 (exactly A). Call 1: chunk (A,5,fully), settlement_progressed(0, 0): A not finalized, segment
    // kept at offset == size. Call 2: no chunk, settlement_progressed(1, 1): A finalized, segment advanced.
}
#[test] fn progress_that_cannot_be_reached_is_a_mismatch() { /* progressed(2, 0) after one chunk */ }
#[test] fn retained_cancelled_order_still_gets_its_chunk_and_then_frees_its_slot() {
    // take 6, cancel B (retained), chunks (A,5,fully) (B,1,fully), progressed(2,1): B gone;
    // rest with B's id succeeds and is a new order with claimed 0.
}
#[test] fn fully_drained_level_is_reset() { /* take 12, three chunks, progressed(3,1): level(100) is None */ }
#[test] fn legacy_head_is_reported() { /* seed a head order with size_steps 0 -> LegacyEntry */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): settlement walk with chunk checkpoints`

---

### Task 4: Drive the book from events

**Files:** Modify `reduce.rs`, `state.rs`. Test: `crates/risex-state/tests/reduce_book.rs`.

**Interfaces:**

```rust
impl State {
    pub fn set_book(&mut self, market: u16, book: Book);
    pub fn book(&self, market: u16) -> Option<&Book>;
}
// ReduceError gains:  Book { market: u16, source: BookError },  ChunkFee { market, maker, mirrored: I256, event: I256 }
```

Behaviour, only for a market with a book, and only for the emitters and protocol already checked in plan 3
(order-book events come from `orders_manager` with `protocol == perps_manager`):

- `OnTakeLevel`: `book.take(tick, matchedSize / step_size, funding)`; `matchedSize` not a multiple of the step is
  `BookError::Inconsistent`. The placement's accumulator remembers `(tick, match_seq)`.
- `PlaceOrder`: for every remembered segment, `set_taker_fee(fee.takerFeeBps + fee.builderFeeBps)`. If the order
  id has the resting flag: `rest(id, orderParams.sizeSteps, filled, orderParams.priceTicks,
  fee.makerFeeBps + fee.builderFeeBps, orderParams.reduceOnly)` with `filled` = the placement's taken steps
  (0 when it took nothing) (Q§2.1).
- `CancelOrder`: ephemeral id, nothing. Resting id: `book.cancel` (any `Cancelled` value is fine).
- `ReduceOnlyOrderAdjusted`: `book.reduce_only_adjust`.
- `OnSettleMakerChunk`: `book.settle_chunk` first, with `steps = claimSize / step_size`; then check
  `makerFee == trading_fee(Q, chunk.fee_ppm)` (`ChunkFee` otherwise) with the `Q` plan 3 already computes; then
  the plan 3 fill.
- `SettlementProgressed`: `book.settlement_progressed(finalizedOrders, completedSegments)`.
- Any `BookError` is returned as `ReduceError::Book` and the market's book is removed from the state, so later
  events of that market fall back to plan 3 behaviour instead of compounding the error.

- [ ] **Step 1: Write the failing tests** (builders in `tests/common/mod.rs`: `place_resting`, `cancel`,
  `reduce_only`, `progressed`).

```rust
#[test] fn resting_place_order_enters_the_book() { /* order present with size, tick, fee = maker + builder */ }
#[test] fn taker_that_rests_its_remainder_records_filled_steps() {
    // OnTakeLevel 2 steps, then PlaceOrder resting with sizeSteps 5: order filled_steps 2, queued 3;
    // the level's segment has taker_fee_ppm = taker + builder.
}
#[test] fn chunk_event_is_checked_then_applied() { /* matching chunk: position moves as in plan 3 */ }
#[test] fn mismatching_chunk_is_an_error_and_drops_the_book() {
    // Err(ReduceError::Book { market: 1, source: ChunkMismatch { .. } }); state.book(1) is None afterwards.
}
#[test] fn chunk_fee_is_checked_against_the_orders_rate() { /* makerFee off by one -> ChunkFee */ }
#[test] fn market_without_a_book_ignores_book_events() {
    // every event above on a state with no book: results equal to plan 3 (PlaceOrder/CancelOrder Ignored).
}
#[test] fn book_events_of_another_protocol_or_emitter_are_ignored() {}
#[test] fn settlement_progressed_reconciles() { /* take, chunk, progressed: head finalized */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy, `cargo test --workspace`.**
- [ ] **Step 5: Commit.** `feat(state): drive the order-book mirror from events`

---

### Task 5: Flip slices

**Files:** Create `book/query.rs` (boundary), `taker.rs` (replay). Modify `reduce.rs`.
Test: `crates/risex-state/tests/flip_slices.rs`.

**Interfaces:**

```rust
// book/query.rs
/// The three runs of the level's tail segment around the maker that holds `trigger_step` (Q§3). Call after
/// `take`. Returns (before, maker, after) in steps and the boundary maker's side.
impl Book { pub fn fill_boundary(&self, tick: u32, trigger_step: u32) -> Result<(u32, u32, u32, Side), BookError>; }

// taker.rs
/// One level of a taker placement as the events and the book give it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct TakenLevel { pub price: U256, pub size: U256, pub quote: U256, pub fees: I256,
                        pub runs: Option<[U256; 3]> /* slice sizes, set when the level flips */, pub maker_side: Side }

/// The trigger step of a level that flips, or None when it does not (R§2.1 flip test, Q§3):
/// `effective < 0 ? ceil(abs / step_size) : abs / step_size + 1`, and 1 when effective == 0.
pub fn trigger_step(stored_size: i128, pending: U256, level_size: U256, side: Side, step_size: u64) -> Option<u32>;

/// `LibPerpsTradeSettlement` for one placement (R§2.1): accumulate, replay a flipping level as slices, flush.
/// Returns the realized profit to credit. `taker_fee_ppm` prices the slices by cumulative difference.
pub fn settle_placement(position: &mut Position, levels: &[TakenLevel], funding: i128, side: Side,
                        taker_fee_ppm: i32, max_leverage: u8) -> Result<I256, MathError>;
```

In `reduce.rs`, for a market with a book: at each `OnTakeLevel`, run `settle_placement` over the levels so far on
a copy of the position (fee rate 0) to get the stored size and the pending size the contract has at that point,
then `trigger_step`; if it is `Some`, `fill_boundary` and store the runs. At `PlaceOrder`, call
`settle_placement` with the real rate and commit position, balance and open interest. The slice fees of a
flipping level must sum to the level's `takerFee` from the event: `ReduceError::SliceFee` otherwise. A placement
with a flipping level that a later `Liquidate` names is marked `Inexact::TakerFlip` (the existing marker
mechanism). Without a book the plan 3 rules stay as they are.

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn boundary_inside_one_maker() { /* A5 B3 C4, take 12, trigger 7: (5, 3, 4, Sell) */ }
#[test] fn boundary_maker_already_partly_consumed() {
    // take 2 first; then take 6 with trigger 1: before 0, maker 3 (rest of A), after 3.
}
#[test] fn boundary_takes_the_side_from_the_maker_on_a_mixed_level() {
    // matched Sell orders at the front, an open Buy behind them at the same tick; a Sell taker's level is
    // bounded by the Buy maker: side Buy.
}
#[test] fn trigger_step_values() {
    // step_size 1e15. Short of 2.5e15 (not a whole step), Buy level of 5e15: ceil(2.5) = Some(3).
    // Long of 2e15, Sell level of 5e15: 2 + 1 = Some(3).
    // Stored long 1e15 with 1e15 already pending on a Sell (effective 0, pending > 0): Some(1).
    // Long of 5e15, Sell level of 5e15 (ends exactly flat): None. Flat with nothing pending: None.
}
#[test] fn crossing_level_is_settled_in_slices() {
    // Short 2 steps, Buy level of 5 steps at one price over makers A(1) B(3) C(1), trigger 2 -> runs (1, 3, 1):
    // slice 1 reduces (accumulated), slice 2 flips: applyFill(acc) then applyFill(slice), slice 3 increases and
    // is applied at the flush. Assert size +3 steps, quote and balance by hand from R§2.0, and that the slice
    // fees sum to the level fee.
}
#[test] fn crossing_differs_from_the_aggregate_fill() {
    // The same case applied as one fill gives a different quote: the split matters, so this test fails if
    // settle_placement falls back to the aggregate.
}
#[test] fn exactly_flat_placement_equals_the_plan_3_shortcut() { /* same state as plan 3's aggregate close */ }
#[test] fn slice_fees_that_do_not_sum_to_the_event_fee_are_an_error() {}
#[test] fn liquidation_with_a_flipping_level_is_marked() { /* Liquidate marker -> Inexact::TakerFlip */ }
#[test] fn market_without_a_book_keeps_the_plan_3_rule() { /* crossing -> not applied, TakerFlip at PlaceOrder */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy, `cargo test --workspace`.**
- [ ] **Step 5: Commit.** `feat(state): settle a flipping taker level in slices`

---

### Task 6: Projection

**Files:** Modify `book/query.rs`. Create `projection.rs`. Test: `crates/risex-state/tests/projection.rs`.

**Interfaces** (Q§4.1, Q§4.2):

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ProjectedChunk { pub side: Side, pub tick: u32, pub steps: u32, pub funding: i128, pub fee_ppm: i16,
                            pub match_seq: u32 }
impl Book {
    /// The chunks a complete settlement would dispatch for `user`, in dispatch order, without changing the book.
    pub fn projected_chunks(&self, user: u32) -> Vec<ProjectedChunk>;
}

/// The contract's projected position: the stored one with its leverage defaulted, after each chunk in order.
/// `exact` is false for an Isolated position with at least one chunk (the resting-gap credit is not added).
pub struct Projected { pub position: Position, pub pnl: I256, pub exact: bool }
pub fn project(stored: Position, chunks: &[ProjectedChunk], step_size: u64, step_price: u64, max_leverage: u8)
    -> Result<Projected, MathError>;
```

`projected_chunks` is defined as: clone the book, run the settlement walk to the end, keep the chunks whose maker
is owned by `user`. It must equal the contract's per-tick scan (Q§4.1 steps 2 to 4); the clone is the simplest
correct form, and Task 8 compares it with `getProjectedFillChunksV2`.

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn projected_chunks_are_the_users_share_of_the_walk() {
    // A(user 1) 5, B(user 2) 3, C(user 1) 4; take 6 then take 4: user 1 -> (5, seq 1) (2, seq 2); user 2 -> (1, seq 1) (2, seq 2).
}
#[test] fn projection_does_not_change_the_book() {}
#[test] fn fully_claimed_unfinalized_order_projects_nothing() {}
#[test] fn projected_position_applies_each_chunk_as_a_fill() {
    // stored long 2W / -200W, two Sell chunks: equals two apply_fill calls with fees = trading_fee(Q, fee_ppm).
}
#[test] fn projection_defaults_the_leverage() { /* stored leverage 0, max 20 -> projected leverage 20 */ }
#[test] fn isolated_projection_with_chunks_is_not_exact() { /* exact == false */ }
#[test] fn no_chunks_returns_the_stored_position() { /* exact, pnl 0, leverage defaulted */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Commit.** `feat(state): projected chunks and projected position`

---

### Task 7: Import a book from storage

**Files:** Modify `bin/risex-audit/src/locate.rs`. Create `bin/risex-audit/src/import.rs`.
Test: `bin/risex-audit/tests/import.rs`, `tests/locate.rs`.

**Interfaces:**

```rust
// locate.rs: Step gains
//   Element(u64)   an element of a dynamic array: data starts at keccak(slot); elements of at most 16 bytes
//                  are packed 32 / bytes to a slot from the low-order end.
//   Length         the array's own slot (its length).

// import.rs
/// Reads storage words. The importer never sees the network.
pub trait Storage { fn words(&mut self, contract: Address, slots: &[U256]) -> eyre::Result<Vec<U256>>; }
/// `eth_getStorageAt` at one block number, in JSON-RPC batches of 100.
pub struct RpcStorage { /* provider, block */ }
/// A fixed map, for tests and for reading a recorded pre-state.
pub struct MapStorage(pub BTreeMap<(Address, U256), U256>);

pub struct ImportCtx<'a> { pub roots: &'a Roots, pub layout: &'a Layout, pub orders_manager: Address,
                           pub perps_manager: Address, pub account_registry: Address }

/// The book of one market as storage holds it (Q§5.2). Enumeration: every user id up to the registry's
/// `s_currentUserId`, its two slot bitmaps, each order's metadata and tick, then each tick's level.
pub fn import_book(storage: &mut impl Storage, ctx: &ImportCtx<'_>, market: u16) -> eyre::Result<Book>;
```

Rules: the FIFO comes from `orderIds[]`, not from the bitmaps; every non-zero entry must have metadata
(`sizeSteps != 0`), else the import fails with "legacy entry" naming market, tick and index. Raw
`claimedStepsPlusOne` 0 imports as claimed 0; `u32::MAX` fails the import. After reading the levels, the count of
levels with pending segments must equal `BOOK.queue.dirtyLevelCount`; a difference means a level with segments
and no live order exists (Q§5.2 flag 2) and fails the import with both numbers. The grid is read from
`BOOK.queue.config`.

- [ ] **Step 1: Write the failing tests.**

```rust
// locate.rs
#[test] fn packed_array_elements_share_slots() {
    // orderIds is uint40[]: Element(0)..Element(5) in slot keccak(base) at byte offsets 0, 5, .., 25;
    // Element(6) in the next slot at offset 0. Length is the base slot, 32 bytes.
}
// import.rs: a MapStorage built by a helper that writes a Book into slots with `locate` (the inverse of the import).
#[test] fn import_round_trips_a_small_book() {
    // Two users, three orders over two ticks, one tombstone, one pending segment: import == the book written.
}
#[test] fn import_reads_the_grid_and_match_seq() {}
#[test] fn raw_zero_claimed_is_zero() {}
#[test] fn legacy_entry_fails_the_import() { /* error text contains "legacy entry" and the tick */ }
#[test] fn dirty_count_mismatch_fails_the_import() {}
#[test] fn rpc_storage_batches_in_hundreds() { /* opt-in network test, #[ignore]: 250 slots, 3 requests */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy.**
- [ ] **Step 5: Smoke test against mainnet** (not a unit test): import market 1 at block 26,708,333 and print
  levels, orders, pending segments and the time taken. Expected: completes, no legacy entry, dirty count equal.
  If it fails on a legacy entry or the dirty count, stop and record the finding in the ledger: it answers Q's
  open question 2 and changes Task 8's scope.
- [ ] **Step 6: Commit.** `feat(audit): import an order book from storage at one block`

---

### Task 8: `risex-audit replay` and the mainnet run

**Files:** Create `bin/risex-audit/src/replay.rs`; modify `main.rs`, `lib.rs`, `verify.rs` (accept a state that
already holds books). Test: `bin/risex-audit/tests/replay.rs`.

CLI: `risex-audit replay --config … --roots … --layout … --rpc <url> --dir recordings --from 26708334 --to 26708573
--market 1 --market 2 --market 16 --out <dir>`.

What it does:

1. Imports the listed markets' books at block `from - 1`.
2. The books are the only state carried from one transaction to the next. For each recorded transaction in
   order, they are moved into a fresh `State`, its events are applied, and they are moved back out. A transaction
   with no event the settled reducer acts on needs no seeding and no network. One that has such events is
   verified as in plan 3 (`verify_tx`: seed settled entities from its pre-state, apply, compare). Markets outside
   the list have no book and behave as in plan 3.
3. Writes `verdicts.jsonl` (plan 3 format) and `book-errors.jsonl` (transaction, market, the `ReduceError`).
4. At the end imports the same markets at block `to` and writes every difference between the mirrored and the
   imported book to `book-diff.jsonl`: per level and per order, field, mirrored value, storage value.
5. For every user with projected chunks in a listed market at block `to`: calls `getProjectedFillChunksV2` and
   `PerpsManager.getPosition` at that block, reads the stored position at that block, and compares with
   `projected_chunks` and `project`. Isolated positions are counted, not compared on the margin balance.
6. Prints: transactions, chunk checkpoints passed, book errors, differing book fields, projected users compared
   and equal, and the plan 3 summary line.

**Interfaces:**

```rust
// verify.rs: verify_tx gains one parameter, `books: &mut BTreeMap<u16, Book>`. The books are put into the seeded
// state before the events are applied and taken back afterwards, also when the verdict is an error (a book the
// reducer dropped after a BookError is then missing from the map). The plan 3 `verify` command passes an empty map.

/// Field-by-field differences of two books of one market; empty when equal.
pub fn diff_books(market: u16, mirrored: &Book, imported: &Book) -> Vec<BookDiff>;
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct BookDiff { pub market: u16, pub tick: u32, pub order: Option<String>, pub field: &'static str,
                      pub mirrored: String, pub storage: String }
```

- [ ] **Step 1: Write the failing tests.**

```rust
#[test] fn equal_books_have_no_diff() {}
#[test] fn diff_names_the_level_field() { /* claimable differs: one BookDiff { field: "totalClaimableSteps", .. } */ }
#[test] fn diff_names_a_missing_order_and_a_missing_level() {}
#[test] fn diff_ignores_nothing() { /* a differing taker_fee_ppm on a segment is reported */ }
```

- [ ] **Step 2: Run, fail. Step 3: Implement. Step 4: Run, pass, clippy, `cargo test --workspace`.**
- [ ] **Step 5: Run on mainnet** with the command above.
- [ ] **Step 6: Triage.** Every book error, every book difference, every projection difference and every
  settled-state mismatch: find the cause in Q, R and the contract source, write a failing unit test in
  `risex-state` with the transaction's numbers, fix, re-run. Nothing is left unexplained. If no transaction in
  the window crosses a position through zero, say so in the report: the slice path then rests on its unit tests.
- [ ] **Step 7: Write `docs/audit/2026-11-queue-verification.md`:** window and markets, transactions, chunk
  checkpoints passed, book fields equal at the end, projected users equal, defects found (one line each with its
  test name), and a verdict on each of Q's five blocking open questions (section 7): confirmed by how much
  evidence, contradicted, or still open.
- [ ] **Step 8: Update the spec's section 15** (what is closed, what remains and which plan owns it) and correct
  `docs/audit/bootstrap-fields.md` per Q§5.2 (the two missing fields and the three flags).
- [ ] **Step 9: Commit.** `feat(audit): replay recorded blocks against the order-book mirror` and
  `docs(audit): queue mirror verification against mainnet`

---

## Out of this plan

The mark price and oracle port, margin, resting gaps and the Isolated maker credit, order-risk summaries, expiry
buckets, the shred orderer, undo journal and seal check, snapshots and the full bootstrap, views for the risk bot,
and the performance benchmark of the level structure (spec section 14).

Also not here: the differential fuzz against real bytecode on a local EVM (spec section 12). This plan proves the
mirror against mainnet storage over a recorded window instead, which needs no local deployment of the contracts
but only exercises what that window contains. Cases the window lacks (a crossing taker level, a liquidation that
flips, a budget-stopped settlement) rest on unit tests until the fuzz harness exists.
