# risex-order: design

`risex-order` merges two inputs that describe the same chain, live shreds (early, not the truth) and sealed
blocks (the truth, late), into one ordered stream of steps: apply this transaction to pending, roll pending
back, apply this block to sealed (`src/lib.rs`, module header). `Orderer` produces the stream and
`Follower` is the simplest correct consumer of it. The crate deliberately does no I/O, has no async and
reads no clock; it does not fetch a missed shred, does not decode a log, does not know what a state is
beyond the `Apply` trait, and does not handle a reorganisation of a sealed block.

## Boundaries

- **Depends on** `risex-source` for the data types only (`Block`, `TxLogs`, `shred::Shred`, `shred::ShredTx`;
  the workspace dependency has that crate's features off), `alloy` primitives, `serde` (to serialize
  `Stats`) and `thiserror` (`Cargo.toml`). Dev-dependencies: `proptest`, `criterion`, and `risex-testkit` to
  read the benchmark's fixture.
- **Used by** `bin/risex-indexer` only. `drive.rs` owns the `Orderer` and feeds it. The `follow` command
  uses `Follower` (`follow.rs`). The `run` command does not: its pending and sealed sides are separate
  (`pending.rs`, `sealed.rs`, described in `docs/architecture.md`, section 3.3) and use only `Ordered` and
  `Apply`; `Follower` is the reference they are tested against (`bin/risex-indexer/tests/split.rs`).
- **Features:** none.
- **Pure.** The same sequence of `on_shred`, `on_gap` and `on_sealed` calls always gives the same output.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | Module header and re-exports |
| `src/orderer.rs` | `Orderer`, its per-block buffer `Buf`, the seal check, `Ordered`, `Cause`, `OrderError`, `Stats`, `MAX_AHEAD`, `tx_logs` |
| `src/follower.rs` | The `Apply` trait and `Follower<S>`: a sealed and a pending copy of one state |
| `tests/common/mod.rs` | Shreds and sealed blocks built from one-byte seeds |
| `benches/orderer.rs` | `orderer/shreds_then_seal` over the replay fixture |

## Key types and functions

- `Orderer::new(start)`: `start` is the first block not yet in the state.
- `Orderer::on_shred(shred, storage, &mut out)`: takes the next shred of the stream by value and appends to
  `out` every transaction pending can now apply. `storage` is the text of the shred's `stateChanges` when the
  stream kept it, held opaquely as an `Arc<str>`: it comes back on `Ordered::Tx::storage` of the shred's last
  transaction and on no other, again when a rollback has the block's shreds emitted anew, and never on a
  transaction applied from receipts.
- `Orderer::on_gap()`: the stream reported a discontinuity before its next shred; the newest buffer is no
  longer trusted.
- `Orderer::on_sealed(block, &mut out) -> Result<(), OrderError>`: takes the next sealed block, which must
  be `next_sealed()`, and appends its seal and whatever pending needs to agree with it. On `OutOfOrder`
  nothing is appended and nothing changes.
- `Ordered`, in the order the consumer must apply it:
  - `Tx { block, timestamp, tx: Arc<TxLogs> }`: apply to pending.
  - `Rollback { block, cause }`: pending no longer matches the chain from `block` on; reset it to sealed,
    which is at `block - 1`.
  - `Seal { block: Arc<Block>, from_shreds }`: apply to sealed. `from_shreds` is true when pending already
    held exactly this block.
- `Cause`: `Broken` (a shred missed or out of order), `Timestamp` (logs match, block time does not),
  `Incomplete` (the shreds seen are a strict prefix of the block), `Logs` (a transaction or log differs).
- `Stats`: counters since the start (`shred_txs`, `seals_from_shreds`, `seals_from_receipts`, `rollbacks`,
  `completed_blocks`, `broken_blocks`, `timestamp_mismatches`, `logless_differences`).
- `next_sealed()`, `pending_tip()`, `pending_ahead()` (whether pending holds a transaction of a block that
  has not sealed).
- `MAX_AHEAD = 64`: how many blocks past the sealed tip shreds are buffered for.
- `tx_logs(&ShredTx, tx_index) -> TxLogs`: a shred transaction as a source transaction; a failed
  transaction has no logs.
- `Apply`: `apply(block, timestamp, tx)` and `begin_block(block, timestamp)` (nothing by default). Errors
  are the implementor's to record.
- `Follower<S: Apply + Clone>`: `new(state)`, `on(&Ordered)`, `pending()`, `sealed()`.

## How it works

Two cursors move over the chain (`src/orderer.rs`, module header). `next_sealed` is the first block whose
receipts have not arrived. `pending_tip` is the block pending is in. Shreds are buffered per block from
`next_sealed` on, and a buffer lives until its block seals, because the seal check compares it with the
receipts.

**A shred arrives (`on_shred`).**

1. A shred of a block below `next_sealed` is dropped.
2. A block gets a buffer only from its shred 0, and only if it is less than `MAX_AHEAD` blocks past
   `next_sealed`. Transaction indexes are counted from the block's first shred, so a block joined part-way
   cannot be emitted.
3. A shred whose index is not the buffer's next marks the buffer broken; a broken buffer takes nothing more.
4. The shred's transactions are appended with consecutive indexes. The buffer's timestamp is the one its
   first shred gave.
5. `drain` emits every buffered transaction that directly continues pending. It moves `pending_tip` to the
   next block only once that block has a buffer, and stops at a broken buffer.

**A sealed block arrives (`on_sealed`).** The buffer is removed and compared (`Buf::mismatch`). Only
transactions that emitted logs are compared, as `(hash, logs)` in order; the timestamp is compared last.

```mermaid
flowchart TD
  S[sealed block n] --> M{buffer equals block?}
  M -->|yes| A[Seal from_shreds = true]
  M -->|no| C{Incomplete, pending in n,<br/>something emitted, same timestamp?}
  C -->|yes| D[Tx: the rest of the block<br/>completed_blocks + 1]
  C -->|no| R{pending past n,<br/>or something of n emitted?}
  R -->|yes| RB[Rollback, then Tx: the whole block]
  R -->|no| W[Tx: the whole block]
  D --> B[Seal from_shreds = false]
  RB --> B
  W --> B
```

A block with no buffer counts as `Broken`. After a rollback every later buffer's `emitted` is reset, so
the `drain` at the end of `on_sealed` gives pending those blocks again. A completion starts after the last
log-bearing transaction pending holds. In every case `next_sealed` becomes `n + 1`.

**`Follower::on`** applies `Tx` to pending; on `Seal` it calls `begin_block` on sealed, applies every
transaction of the block to sealed, then calls `begin_block` on pending (a block without transactions gave
pending nothing to apply); on `Rollback` it copies sealed over pending with `clone_from`.

## Invariants

- **`pending_tip >= next_sealed`.** Stated in `src/orderer.rs`; both branches of `on_sealed` keep it.
- **Sealed blocks are taken one by one in chain order.** `OrderError::OutOfOrder`; test
  `sealed_out_of_order_is_an_error` (`tests/seals.rs`).
- **Pending always begins with what sealed holds, and equals sealed whenever `pending_ahead()` is false.**
  Asserted after every event, under dropped, duplicated, altered and swapped shreds, gaps and a late start
  (`tests/follower.rs`, `run` and `pending_equals_sealed_once_everything_is_sealed`).
- **Once every block has sealed, both copies equal the chain's log-bearing transactions in order.** The
  same property test.
- **A faultless stream that stays ahead of its seals never rolls back, and every block seals from shreds.**
  `faultless_stream_ahead_of_its_seals_never_rolls_back` (`tests/follower.rs`).
- **Catching up from receipts alone never rolls back.** `catch_up_without_shreds_does_not_roll_back`
  (`tests/seals.rs`).
- **A transaction without logs never causes a mismatch.**
  `logless_transaction_missing_from_shreds_still_matches`,
  `a_block_missing_only_logless_transactions_still_seals_from_shreds`.
- **`from` and `first_log_index` are not compared.**
  `a_block_seals_from_shreds_though_shreds_carry_no_log_index`.
- **Buffers are bounded by `MAX_AHEAD` blocks.** `block_too_far_ahead_of_the_sealed_tip_is_not_buffered`
  (`tests/shreds.rs`).
- **Shreds of a block that has sealed change nothing.** `shreds_of_a_sealed_block_are_ignored_afterwards`,
  `late_shreds_of_a_completed_block_are_dropped`.

## Decisions

- **Pure, no clock.** The same recorded shreds and receipts always give the same stream, which is what
  lets the proofs replay recorded data (`src/lib.rs`; `docs/architecture.md`, sections 2 and 3.2).
- **Only log-bearing transactions are compared.** Transactions without logs change no reducer state, and
  shreds are not required to carry them (`src/orderer.rs`, `log_bearing`). On mainnet the hash a shred gives
  the system deposit transaction usually differs from the sealed one: 547 of 597 blocks in
  [`2026-11-live-ordering.md`](../../../docs/audit/2026-11-live-ordering.md), section 2. They are counted in
  `logless_differences`, not rejected.
- **An incomplete block is completed, not rolled back, and receipts are never held back to wait for the
  block's last shreds.** [`2026-11-tail.md`](../../../docs/audit/2026-11-tail.md), sections 2 and 3: 42
  `Incomplete` rollbacks in the run before, none and 55 completions in the run after; waiting would have
  delayed those transactions by 262 ms at the median. Two cases still roll back: pending already in a later
  block, and a first shred's timestamp that is not the block's.
- **A rollback is emitted only when pending holds something to undo** (`src/orderer.rs`, comment in
  `on_sealed`).
- **A gap breaks the newest buffer.** The shreds lost may be the last ones of the newest block, which
  nothing else would reveal: its buffer looks complete and the next block starts at index 0 (doc of
  `on_gap`).
- **A block is over only once the next one has started** (`drain`), since no shred marks a block's end.
- **`MAX_AHEAD` bounds the buffers,** which would otherwise grow without limit while the sealed side is
  stalled; a block further ahead is applied from its receipts (doc of `MAX_AHEAD`). Why the value is 64 is
  not recorded.
- **`on_shred` takes the shred by value, and `Ordered::Tx` shares an `Arc<TxLogs>` with the buffer.**
  Fix 5.2 of [`2026-11-refactor.md`](../../../docs/audit/2026-11-refactor.md): `orderer/shreds_then_seal`
  5,703.7 to 3,064.6 µs. Not done before that: the profile of
  [`2026-11-build-and-profile.md`](../../../docs/audit/2026-11-build-and-profile.md) had the clone at 0.6 % of
  the live process, under its threshold.
- **`Follower` has no undo journal.** A rollback copies the sealed state over the pending one; that doubles
  the state's memory and applies every transaction twice, and in exchange no mutation needs an inverse
  (`src/follower.rs`). The design spec had planned a journal
  (`docs/superpowers/specs/2026-11-10-risex-indexer-design.md`, build step 5).

## Failure modes

| What | How it shows | What the caller does |
|---|---|---|
| A sealed block that is not the next one | `OrderError::OutOfOrder { expected, got }`; state unchanged | A defect in the caller's fetch order; it must give `expected` |
| A shred skipped, repeated or out of order inside a block | The buffer is broken; `Stats::broken_blocks`; at the seal, `Rollback { cause: Broken }` if pending held any of it | Applies the rollback and the transactions that follow |
| The stream reports a gap | The caller calls `on_gap`; as above for the newest block | The same |
| Shreds that differ from the receipts | `Rollback { cause: Logs }` | The same |
| Receipts before the block's last shreds | Completion (`Stats::completed_blocks`), or `Rollback { cause: Incomplete }` | The same |
| Shred timestamp differs from the block's | `Rollback { cause: Timestamp }`; `Stats::timestamp_mismatches` | The same |
| The sealed side falls `MAX_AHEAD` blocks behind | Later blocks get no buffer and seal from receipts (`Stats::seals_from_receipts`) | Nothing; pending loses its lead for those blocks |
| A state fails to apply a transaction | Not seen here: `Apply::apply` returns nothing | The implementor records it |

The crate logs nothing. `Stats` is the only signal besides the output.

## Tests and proofs

- `tests/shreds.rs`: buffering and emission in chain order, a block joined part-way, a skipped index, a gap,
  a shred below the sealed tip, a failed transaction, the `MAX_AHEAD` bound.
- `tests/seals.rs`: every outcome of the seal check, including the completion cases and the two incomplete
  cases that still roll back, re-emission of later blocks after a rollback, and `OutOfOrder`.
- `tests/follower.rs`: `Follower` on each item, and two property tests (256 cases each) over random block
  sizes, seal positions and faults.
- `benches/orderer.rs`: the 100 blocks of `fixtures/replay`, one shred per stored transaction, then the seal.
- [`2026-11-live-ordering.md`](../../../docs/audit/2026-11-live-ordering.md): two mainnet runs of 601 blocks;
  597 sealed from shreds and one rollback in each; the pending digest equalled the sealed one at the end of
  both, and at every seal in run 2.
- [`2026-11-tail.md`](../../../docs/audit/2026-11-tail.md): completion on mainnet, and the state compared with
  a fresh import.
- [`2026-11-hot-loop-split.md`](../../../docs/audit/2026-11-hot-loop-split.md), section 5: 12,368 blocks with
  injected rollbacks, and the one harness run in which the gap passed `MAX_AHEAD`.
- [`2026-11-first-shred-and-queue.md`](../../../docs/audit/2026-11-first-shred-and-queue.md): rollback counts
  before completion existed.
- `tests/model.rs`: the real `Orderer` and `Follower` through every interleaving of shreds (delivered, dropped, twice, with a changed log or time), gaps and seals: 2 blocks of 2 shreds in the suite (2,265 states), 3 of 2 behind `#[ignore]` (84,497 states); the properties are those of the Invariants above, and each cause of a rollback and a completion without one are asserted reachable. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

There is no `shortcut:` or `Diverges:` comment in this crate.

- **A reorganisation of a sealed block is not handled, by design,** and none is detectable: `Block` carries
  no parent hash (`2026-11-live-ordering.md`, section 5).
- **The gap path was not exercised on mainnet;** it rests on the unit tests and the property test (the same
  section).
- **The two incomplete cases that still roll back did not occur on mainnet** and are proven by their tests
  only (`2026-11-tail.md`, section 2).
- **A sealed-side stall past 64 blocks was not reached live;** it was reached once in the test harness
  (`2026-11-hot-loop-split.md`, section 5).
- **The hash of a log-less shred transaction is not reliable,** so a consumer must not key anything on it
  (`2026-11-live-ordering.md`, section 2).
- **After a completion a log-less transaction can be given to pending twice.** It changes no state
  (`src/orderer.rs`, comment in `on_sealed`).
- **`TxLogs` built from shreds has `first_log_index` 0, and a zero `from` when the stream gave none**
  (`owned_tx_logs`).
- **`Follower` keeps two full states and applies every transaction twice** (`src/follower.rs`).
- **A missed shred is not fetched again;** the block waits for its receipts.
