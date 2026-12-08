# rise-history: design

The state of the contracts at the end of any sealed block, or after any transaction inside one, by loading a
state that is certain and replaying the event log from it. Generic over a dapp's reducer (`D: Dapp`) and the labels
of the log segments it reads. It does not import state (an anchor is handed to it), return an approximate state,
delete an anchor, or start a thread (the cache is behind a `Mutex`). `risex-dapp` opens it as `History<Risex>`.

## Files

| File | Responsibility |
|---|---|
| `src/apply.rs` | `apply_block_with`, `apply_block`: the one order a block is applied in, shared by `shadow`, the engine and start-up |
| `src/coverage.rs`, `src/files.rs` | `coverage.rs`: `Coverage` (anchors from `anchors/`, stops from `coverage.json`), `Stop`, `StateRange`; `files.rs`: `add_anchor`, `write_snapshot`, `record_stop`, the `checked.json` marker, `history.lock`, the reads of an anchor's or a snapshot's header (`header_of`, `refused_by_header`, `refusal_or_damage`, and `other_reducers_refusal`, the one decision every reader of an anchor shares); `anchor_path`, `anchor_blocks`, `snapshot_path`, `snapshot_blocks` and the parse of an anchor's name: the one place an anchor's or a snapshot's file name is built or read, for this crate and its callers |
| `src/engine.rs`, `src/fill.rs` | `History`: `open`, `with_reader`, `offer`, `state_ranges`, `held_and_set_aside`, `stops`, `range_for`, `state_at`, `state_at_in`, `last_state_block`, `latest`; `fill.rs`: `fill_snapshots`, `fill_snapshots_with`, `CheckVerdict`, `FillReport` |

Beside the log: `anchors/<block>.snap` (imported from the chain, or a run's own start snapshot that no state range held,
read from the file names so `coverage.json` cannot disagree), `snapshots/<block>.snap.zst` (derived by replay, zstd level 3), `snapshots/checked.json` (anchor block to
the last snapshot a checked fill wrote, and the reducer build that did; another build's mark is ignored), `coverage.json` (the stops).

## How it works

- **State ranges**: one per anchor, to the end of the log's consecutive run containing `anchor + 1`, cut before the
  first stop after it and before the next anchor. Only segments with a label `open` was given count; an anchor under
  another label starts no range unless the next block is the reducer's.
- **`state_at(block, tx)`**: `range_of` picks the last range with an anchor at or before the block (else `NoState`
  saying why). `start_for` takes the newest cached state in `[anchor, target]`, then a newer readable snapshot
  (one missing, damaged, of another block or of another build, which its header says, is skipped; the other builds'
  count is one warning), else the anchor (`read_compatible`, its header's block checked first). `replay_to` replays to
  the end of the target block in one pass and caches it (8 states, tens of MB each; why 8 is not recorded). With a
  transaction index it applies the last block up to `upto` in that pass and caches the state of `block - 1`.
- **Filling snapshots**: for each range, the multiples of `every` past the anchor with no snapshot whose header names this build
  and block. The plain fill replays from `start_for` to the last missing one; the checked fill from the snapshot `checked.json`
  names (or the anchor) to the range's end, calling `check` after every block, writing its own snapshot at every multiple it
  passes (over one of unknown origin) and moving the marker. A reducer error or a failed check records a stop and writes nothing
  at or past it; the fill goes on to the next range, and past one whose anchor another reducer wrote (a warning; damage is
  returned after the rest, with the stops in a checked fill's error). `Abort` (a check that could not be made) ends the fill
  with an error carrying the stops so far, and records nothing.

## Invariants

- **A block is applied in one order everywhere**, through `Dapp::apply`, so it leaves the live reducer's state.
- **An anchor is never rewritten**: a second at the same block is refused unless the same bytes; another state
  revision is refused; its header must name the block of its file name. No part of an anchor block can be asked for.
- **A state comes only from inside a range**; a gap, a stop, a reducer error or another label is an error.
- **A snapshot changes how long a replay is, never its result**, and is used only if this build decodes it and its
  header names its block. An offered state outside every range is never a start.
- **Stops are in order, one per block, the first cause standing**; a `coverage.json` that does not parse is an error and is left
  alone. They and `checked.json` load, add and rewrite under `history.lock` (a short wait), so threads of one process calling
  `record_stop` lose none; the live run, a replay and an audit fill never write at once, each holding the log's `LOCK`. A checked fill resumes only from its own marker; a bad one means "from the anchor".

## Decisions and limits

- **Anchors exist because events are changes and need a starting value**, and are kept for good; derived snapshots are valid for
  the build that wrote them and rebuilt when it changes (no migration). A release (the crate version leads the string) makes
  them all stale and queries replay from the anchor until a fill. Anchors are read across crate versions and not revisions (that
  would serve old state after a change of the reducer's meaning): another revision's range has no state (`held_and_set_aside`).
- **A reducer error in a fill records a stop** (the range claimed state it does not have) and does not end the fill
  (`docs/audit/2026-11-backfill.md`, section 11). A short replay costs a segment's decompression, 75 to 80 ms.
- `History` sees the log, anchors and stops as they were at `open`. A kill between a block's push and the caller's
  check leaves it with no stop. The replay does not stop on a log that does not decode; a stop is kept until removed.
