# rise-order: design

Merges two inputs that describe one chain, live shreds (early, not the truth) and sealed blocks (the truth,
late), into one ordered stream: apply this transaction to pending, roll pending back, apply this block to
sealed. `Orderer` produces it; `Follower` is the simplest correct consumer. Pure: no I/O, no async, no clock, so
the same calls always give the same output and every proof can replay recorded shreds and receipts. It does not
fetch a missed shred or decode a log, and knows a state only as the `Apply` trait (every `rise-plugin::Dapp` is one).
Depends on `rise-source` for the data types and on `rise-plugin` for `Dapp`, which `impl<D: Dapp> Apply for D` (`src/follower.rs`) is written over. The engine drives `Orderer` and uses `Ordered` and `Apply` for its pending
and sealed sides; `Follower` (the `follow` command) is the reference they are tested against (`bin/risex-indexer/tests/split.rs`).

| File | Responsibility |
|---|---|
| `src/orderer.rs` | `Orderer`, its per-block buffer, the seal check, `Ordered`, `Cause`, `OrderError`, `Stats`, `MAX_AHEAD`, `tx_logs` |
| `src/follower.rs` | The `Apply` trait and `Follower<S>`: a sealed and a pending copy of one state |

## How it works

Two cursors move over the chain: `next_sealed`, the first block whose receipts have not arrived, and
`pending_tip`, the block pending is in. Shreds are buffered per block from `next_sealed` on, until it seals.
`Ordered` is `Tx` (apply to pending), `Rollback { cause }` (reset pending to sealed) and `Seal { block, from_shreds }`.

- **A shred** below `next_sealed` is dropped. A block gets a buffer only from its shred 0 and less than `MAX_AHEAD`
  (64) blocks past `next_sealed`, so a block joined part-way is never emitted. A shred whose index is not the
  buffer's next, or whose `startingTransactionIndex` is not the count held, breaks it. `drain` emits every buffered transaction that directly continues pending, and moves on
  only once the next block has a buffer (no shred marks a block's end).
- **A sealed block** removes its buffer and compares only the log-bearing transactions, `(hash, logs)` in order, then
  the timestamp. Equal: `Seal { from_shreds: true }`. The shreds a strict prefix, same block and timestamp: the rest
  is emitted (a completion). Otherwise, if pending is past the block or holds some of it: `Rollback`, then the whole
  block, and every later buffer is re-emitted. No buffer counts as `Broken`; `next_sealed` always becomes `n + 1`.
  `Cause` is `Broken`, `Timestamp`, `Incomplete` or `Logs`; `on_sealed`'s comments give each condition.
- **`on_gap`** distrusts the newest buffer; `on_sealed` out of order is `OutOfOrder`, nothing changed. A shred's
  `stateChanges` text comes back on its last transaction, again on a re-emission, never on one from receipts.
- **`Follower::on`**: `Tx` to pending; `Seal` to sealed; `Rollback` copies sealed over pending.

## Invariants

- `pending_tip >= next_sealed`; sealed blocks are taken in chain order, one by one.
- **Pending begins with what sealed holds and equals sealed when `pending_ahead()` is false; once every block has
  sealed, both equal the chain's log-bearing transactions in order** (`tests/follower.rs` under dropped, duplicated,
  altered and swapped shreds, gaps and a late start; `tests/model.rs` over every interleaving: 2 blocks of 2 shreds,
  2,265 states, in the suite; 3 of 2, 84,497, `#[ignore]`d).
- **A faultless stream that stays ahead of its seals, or catching up from receipts alone, never rolls back.** A
  transaction without logs never causes a mismatch; `from` and `first_log_index` are not compared (a shred's is the frame's `startingLogIndex` plus the logs before it).

## Decisions and limits

- **Only log-bearing transactions are compared**: the others change no state, and shreds carry them (`2026-11-live-ordering.md`, section 2), so the comparison ignores them. The hash
  a shred gives the system deposit transaction usually differs from the sealed one (547 of 597 blocks,
  `docs/audit/2026-11-live-ordering.md`, section 2): counted in `logless_differences`, never keyed on.
- **An incomplete block is completed, not rolled back, and receipts are never held back**: 42 `Incomplete` rollbacks
  before, none and 55 completions after, where waiting would have delayed those transactions by 262 ms at the median
  (`docs/audit/2026-11-tail.md`, sections 2 and 3). The two cases that still roll back did not occur on mainnet.
- **A gap breaks the newest buffer** because the shreds lost may be its last, which nothing else would reveal; the gap
  path was not exercised on mainnet (`2026-11-live-ordering.md`, section 5).
- **`MAX_AHEAD` bounds the buffers** while the sealed side is stalled (a block further ahead is applied from its
  receipts); why 64 is not recorded, and a stall past it was never reached live.
- **`on_shred` takes the shred by value and `Ordered::Tx` shares an `Arc<TxLogs>` with the buffer**:
  `orderer/shreds_then_seal` 5,703.7 to 3,064.6 µs (`docs/audit/2026-11-refactor.md`, fix 5.2); the gate case `orderer` (`risex-gate`) runs the same loop over the same fixture.
- **`Follower` has no undo journal**: a rollback copies the sealed state over the pending one, which doubles the
  state's memory and applies every transaction twice, and in exchange no mutation needs an inverse.
