# rise-history: design

The state of the contracts at the end of any sealed block, or after any transaction inside one, by loading a
state that is certain and replaying the event log from it. Generic over a dapp's reducer (`D: Dapp`) and over
the labels of the log segments that reducer reads (`History::open(dir, labels)`). It does not import state (an
anchor is handed to it), return an approximate state, delete an anchor, or start a thread (the cache is behind a
`Mutex`, so `&History` can be shared). `risex-dapp` opens it as `History<Risex>` and holds its tests.

## Files

| File | Responsibility |
|---|---|
| `src/apply.rs` | `apply_block_with`, `apply_block`: the one order a block is applied in, shared by `shadow`, the engine and start-up |
| `src/coverage.rs` | `Coverage` (anchors read from `anchors/`, stops from `coverage.json`), `Stop`, `StateRange`, `state_ranges` |
| `src/files.rs` | `add_anchor`, `write_snapshot`, `record_stop`, the `checked.json` marker, `write_whole` |
| `src/engine.rs` | `History`: `open`, `offer`, `state_ranges`, `state_at`, `latest`, `fill_snapshots`, `fill_snapshots_with` |

Beside the log: `anchors/<block>.snap` (a `rise-store` snapshot imported from the chain), `snapshots/<block>.snap.zst`
(derived by replay, zstd level 3), `snapshots/checked.json` (anchor block to the last snapshot a checked fill
wrote), `coverage.json` (the stops, ascending, one per block). Files are written to `.tmp`, synced and renamed.
Anchors are read from the file names, not listed in `coverage.json`, so it cannot disagree with the directory.

## How it works

- **State ranges**: one per anchor, from the anchor to the end of the log's consecutive run containing `anchor + 1`,
  cut at the block before the first stop after it and before the next anchor. `History::state_ranges` passes only
  segments whose label `open` was given, and drops an anchor under another label unless the next block is the reducer's.
- **`state_at(block, tx)`**: `range_of` picks the last range with an anchor at or before the block (else `NoState`
  saying why). `start_for` takes the newest cached state in `[anchor, target]`, then a newer readable snapshot
  (a file that is missing, does not decode for this build or names another block is skipped with a warning), else the
  anchor (`read_compatible`). `reach` replays to the end of the target block and caches it (8 states of about 34 MB;
  why 8 is not recorded). With a transaction index the block is applied through `upto` on the state of `block - 1`.
- **Filling snapshots**: for each range, the multiples of `every` past the anchor with no readable snapshot. The plain
  fill replays from `start_for` to the last missing one; the checked fill from the snapshot `checked.json` names (or
  the anchor) to the range's end, calling `check` after every block. A reducer error or a failed check records a stop,
  writes nothing at or past it, and the fill goes on to the next range and returns the first error.

## Invariants

- **A block is applied in one order everywhere**, and `apply_block` leaves the state the live reducer leaves, since it
  goes through `Dapp::apply` (`tests/history_apply.rs`, `history_inexact.rs`).
- **An anchor is never rewritten**: a second at the same block is refused unless the same bytes; another state
  revision is refused. No part of an anchor block can be asked for.
- **A state comes only from inside a range**; a gap, a stop, a reducer error or another label is an error.
- **A snapshot changes how long a replay is, never its result**, and is used only if this build decodes it and its
  header names the block in its file name. An offered state outside every range is never a start.
- **Stops are in order, one per block, the first cause standing**; a `coverage.json` that does not parse is an error
  and is left alone (a stop it held cannot be guessed). A checked fill resumes only from its own marker, since a
  snapshot written by anything else says nothing about the blocks before it; a bad marker means "from the anchor".

## Decisions and limits

- **Anchors exist because events are changes and need a starting value**, and are kept for good; derived snapshots
  are valid for the build that wrote them and rebuilt when it changes (no migration).
- **A reducer error in a fill records a stop** (the range claimed state it does not have) instead of ending the whole
  fill (`docs/audit/2026-11-backfill.md`, section 11). A short replay still costs one segment's decompression, 75 to
  80 ms; `state_at` equals a fresh chain import (`docs/audit/2026-11-state-engine.md`, sections 2 and 5).
- `History` sees the log, anchors and stops as they were at `open`. A stop and a snapshot of another build are proven by
  tests only. A process killed between a block's push and its grid check leaves the block with no stop. The replay
  does not stop on a tracked log that does not decode; a stopped checked fill is not retried until the stop is removed.
