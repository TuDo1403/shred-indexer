# rise-history: design

`rise-history` gives the state of the contracts at the end of any sealed block, or after any transaction
inside one, by loading a state that is certain and replaying the event log from it. It is generic over a
dapp's reducer (`D: Dapp`, from `rise-plugin`) and over the labels of the log segments that reducer reads
(`History::open(dir, labels)`); it names no contract. It keeps three things beside the log: anchors,
derived snapshots and the list of stops. It also owns the one routine by which a block is applied to a
reducer. It deliberately does not import state from the chain (an anchor is handed to
it), does not return a partial or approximate state (a state is exact or an error naming the block,
`src/lib.rs` header), does not delete or rewrite an anchor, and does not change the reducer. The system
around it is described in [`docs/architecture.md`](../../../docs/architecture.md), section 6.

## Boundaries

- **Depends on** (`Cargo.toml`): `rise-log` (`Reader`, `LogError`), `rise-plugin` (`Dapp`), `rise-store`
  (snapshot encoding, `read_compatible`), `rise-source` (`Block`, `TxLogs`), `zstd`, `serde` /
  `serde_json`, `alloy` primitives, `thiserror`, `tracing`. No `crates/risex/` package.
- **Used by**: `risex-dapp` (`history.rs`: `History<Risex>` opened with `REDUCED_TAGS`, and the report
  `apply_block_reporting`); through it `bin/risex-indexer` (`start.rs`: `offer`, `add_anchor`; `sealed.rs`:
  `record_stop`, `write_snapshot`; `backfill.rs`: `fill_snapshots_with`), `bin/risex-audit` (`history.rs`,
  `shadow.rs` through `apply_block_with`), `risex-index`, `risex-api`.
- **I/O and threads**: the crate starts no thread. Every read and write is synchronous on the caller's
  thread. `History` holds its cache behind a `Mutex`, so `&History` can be shared. `apply_block*` do no
  I/O.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | The layout beside the log (module header), the exports, `HistoryError`. |
| `src/apply.rs` | `apply_block_with`, `apply_block`: the order a block is applied in. |
| `src/coverage.rs` | `Coverage` (anchors read from `anchors/`, stops from `coverage.json`), `Stop`, `StateRange`, `state_ranges`. |
| `src/files.rs` | `add_anchor`, `write_snapshot`, `record_stop`, the `checked.json` marker, `write_whole`. |
| `src/engine.rs` | `History`: `open`, `offer`, `state_ranges`, `state_at`, `latest`, `fill_snapshots`, `fill_snapshots_with`. |

## Key types and functions

- `apply_block_with(d, block, upto, step)` calls `D::begin_block`, then `step` for each transaction with
  index at most `upto`, in order. An empty block still moves the time.
- `apply_block(d, block, upto)` applies through `D::apply` with no shred words, as the live reducer does,
  and returns the first transaction that reported errors with `Dapp::first_error`'s text (a count when the
  dapp keeps none): that text is what `HistoryError::Reducer` and a stop's cause say. The report that names
  each error and each inexact position is RISEx's (`risex_dapp::history::apply_block_reporting`).
- `add_anchor::<D>(dir, snapshot)` copies a snapshot to `anchors/<block>.snap`, decoding the whole
  `D::State` to read its header. Another state revision is refused; a second anchor at the same block is
  refused unless it is the same bytes.
- `write_snapshot(dir, reducer, chain_id, (block, hash, timestamp), state)` writes
  `snapshots/<block>.snap.zst` whole or not at all, for any serializable state.
- `record_stop(dir, block, cause)` records that state ends at `block - 1`; the first cause for a block
  stays.
- `Coverage::load` and `Coverage::state_ranges(log)` compute where state exists.
- `History::state_at(block, tx_index)` returns `StateAt`: the state, the block's hash and timestamp, the
  block the replay started `from`, and how many blocks were `replayed`.
- `History::latest()` is `state_at` of the end of the last state range.
- `History::offer(header, state)` puts a state the caller vouches for into the cache.
- `History::fill_snapshots(every)` writes the snapshots each range lacks.
  `fill_snapshots_with(every, check)` also calls `check` after every block and returns a `FillReport`.

## How it works

### On-disk layout (inside the log directory)

```
<dir>/anchors/<block>.snap          a rise-store snapshot imported from the chain, end of <block>
<dir>/snapshots/<block>.snap.zst    a rise-store snapshot derived by replay, zstd level 3
<dir>/snapshots/checked.json        JSON map: anchor block -> block of the last snapshot a checked fill wrote
<dir>/coverage.json                 {"stops": [{"block": n, "cause": "..."}]}, ascending, one per block
<path>.tmp                          the temporary name of any file above while it is written
```

The anchors are not listed in `coverage.json`: `Coverage::load` reads them from the file names in
`anchors/`, so the file cannot disagree with the directory (`src/coverage.rs`).

### State ranges

`Coverage::state_ranges(log)` gives one range per anchor: it starts at the anchor and runs to the end of the
log's run of consecutive blocks that contains `anchor + 1`. It is cut at the block before the first stop
after the anchor and at the block before the next anchor. An anchor the log does not follow is a range of
one block. `History::state_ranges` passes only the coverage of segments whose contracts label is one
`History::open` was given, and drops an anchor that lies under another label unless the next block is the
reducer's.

### `state_at`

```mermaid
flowchart TD
  Q[state_at block, tx] --> R{range_of: a range holds the block?}
  R -->|no| E1[NoState or Log Gap]
  R -->|yes| S[start_for: newest of cached state, readable snapshot, anchor]
  S --> P[replay reader.blocks from + 1 ..= target through apply_block]
  P -->|reducer error| E2[HistoryError::Reducer]
  P --> C[push the end-of-block state into the cache]
  C -->|tx given| T[apply the block itself with upto = tx]
  C -->|whole block| O[StateAt]
  T --> O
```

1. `range_of` picks the last range whose anchor is at or before the block. If the range ended earlier, the
   error says why: another contracts label, a stop, or the first block the log lacks.
2. `start_for` takes the newest cached state inside `[anchor, target]`, then looks for a snapshot file newer
   than that and not past the target, newest first. `read_snapshot` skips, with a warning, a file that is
   missing, does not decompress, does not decode for this build, or whose header names another block.
   Otherwise the anchor is read with `rise_store::read_compatible`.
3. `reach` replays to the end of the target block and caches the result (8 states, `CACHE`).
4. With a transaction index, the target of step 3 is `block - 1`, and the block itself is applied with
   `upto`. An index past the last transaction is the whole block; an index the log does not store gives the
   state after the last stored transaction before it.

### Filling snapshots

For each range, `fill` lists the multiples of `every` past the anchor that have no readable snapshot. The
plain fill starts from `start_for` before the first missing one and replays to the last missing one. The
checked fill starts from the snapshot named in `checked.json` (or the anchor) and replays to the range's
end. A reducer error, or `Err` from the check, records a stop at that block, writes nothing at or past it in
that range, and the fill goes on to the next range.

## Invariants

- A block is applied in one order everywhere: time, then transactions by index (`src/apply.rs`;
  `risex-dapp` `tests/history_apply.rs`).
- `apply_block` leaves the state the live reducer leaves, because it goes through `Dapp::apply`, which
  drains the opened markets and the inexact reports (`risex-dapp` `tests/history_inexact.rs`
  `apply_block_is_unchanged`).
- An anchor is never rewritten (`add_anchor`; `risex-dapp` `tests/history_files.rs`
  `a_second_anchor_at_the_same_block_with_other_content_is_refused`).
- A state is returned only from inside a state range; a gap, a stop or a reducer error is an error
  (`risex-dapp` `tests/history_engine.rs` `a_gap_before_the_block_is_an_error_naming_the_first_missing_block`,
  `a_block_past_a_stop_has_no_state`, `a_reducer_error_inside_a_range_is_an_error_not_a_state`).
- No part of an anchor block can be asked for (`risex-dapp` `tests/history_engine.rs`
  `a_transaction_of_the_anchor_block_has_no_state`).
- A snapshot is used only if this build decodes it and its header names the block in its file name
  (`read_snapshot`; `risex-dapp` `tests/history_engine.rs` `a_snapshot_of_another_build_is_skipped`,
  `a_damaged_snapshot_is_skipped`, `a_snapshot_under_another_blocks_name_is_not_trusted`).
- A snapshot changes how long a replay is and not its result (`risex-dapp` `tests/history_engine.rs`
  `a_snapshot_shortens_the_replay_and_changes_nothing`).
- State exists only under a contracts label the reducer reduces (`risex-dapp` `tests/history_labels.rs`).
- Stops are kept in order, one per block, the first cause standing (`tests/coverage.rs`
  `stops_are_kept_across_loads_in_order_and_once_per_block`).
- A `coverage.json` that does not parse is an error and is left alone (`tests/coverage.rs`
  `a_damaged_coverage_file_is_an_error_and_is_left_alone`).
- A checked fill never starts from a snapshot it did not write (`risex-dapp` `tests/history_checked.rs`
  `an_unchecked_snapshot_does_not_shorten_a_checked_fill`).
- An offered state outside every range is never a start (`risex-dapp` `tests/history_engine.rs`
  `an_offered_state_outside_every_range_is_never_a_start`).
- Files are written to a temporary name, synced and renamed (`write_whole` in `src/files.rs`).

## Decisions

- **Anchors exist because events are changes and need a starting value**; they are kept for good
  (`src/lib.rs`). Derived snapshots are valid for the reducer build that wrote them and rebuilt when it
  changes. Not done: migrating a snapshot of another build.
- **One apply routine for `shadow`, the engine and start-up**, so the order cannot drift between them
  (`src/apply.rs` header). The closure form exists so a caller can time or record each transaction.
- **A damaged `coverage.json` is not replaced silently**: a stop it held cannot be guessed, and a state
  replayed through one is not exact (`Coverage::load` doc). A missing file is no stops.
- **An unreadable snapshot is skipped with a warning, not fatal** (plan 16, Task 2 rules).
- **Anchors are read by `read_compatible`** (any build of the same contracts tag and state revision);
  another revision is refused, naming both (`add_anchor` doc).
- **Snapshot compression is zstd level 3**: written once an hour off the live loop and read by replays, a
  middle level keeps both short (`SNAPSHOT_LEVEL` comment).
- **A reducer error in a fill records a stop**, since the range claimed state it does not have, and the fill
  goes on to the other ranges and returns the first error
  ([`2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md) section 11, rulings). Not done: ending the
  whole fill at the first error, as plan 16 first had it.
- **A checked fill resumes only from its own marker**: a snapshot written by anything else says nothing
  about the blocks before it having been checked. A marker that does not parse means "start from the
  anchor", which is slower and never skips an unchecked block (`src/files.rs`, `checked_start`).
- **`offer` checks nothing**: the caller vouches, and a state outside every range is never used
  (`History::offer` doc).
- The cache holds 8 states of about 34 MB each (`CACHE` comment); why 8 is not recorded.

## Failure modes

| What happens | How it shows | What the caller does |
|---|---|---|
| No anchor at or before the block | `HistoryError::NoState { block, why }` | Import an anchor (`risex-audit bootstrap`, `history anchor`). |
| A stop ended the range before the block | `NoState`, `why` names the stop and its cause | No state past the stop until a later anchor. |
| The block is held under another contracts label | `NoState`, `why` names both labels | No reducer for that range. |
| The log lacks a block between start and target | `HistoryError::Log(LogError::Gap { block })` | Backfill the gap. |
| A damaged segment on the way | `HistoryError::Log(LogError::Damaged { .. })` | Replace the segment. |
| The reducer fails inside a range | `HistoryError::Reducer { block, tx_index, error }` | `state_at` returns the error; a fill also records a stop there. |
| An anchor unreadable or of another revision, or a conflicting second anchor | `HistoryError::Anchor { path, why }` | Supply a usable anchor. |
| `coverage.json` does not parse, or holds two stops for one block | `HistoryError::Coverage { path, why }` (stops out of order are read sorted) | Repair or remove it by hand. |
| A snapshot is damaged or of another build | A `warn!`; an older start is used | Nothing; `fill_snapshots` writes it again. |
| A snapshot cannot be encoded or written | `HistoryError::Store` or `Io` | Retry; the old file, if any, is intact. |

## Tests and proofs

- `risex-dapp` `tests/history_apply.rs`: order, `upto` in every position, the empty block, the error's transaction, the step
  form.
- `risex-dapp` `tests/history_inexact.rs`: inexact positions reported with their transaction; `apply_block` unchanged.
- `tests/coverage.rs`: ranges against anchors, gaps and stops; missing and damaged `coverage.json`.
- `risex-dapp` `tests/history_labels.rs`: ranges end at a segment of another label.
- `risex-dapp` `tests/history_files.rs`: anchors kept, refused, compatible; a snapshot written whole.
- `risex-dapp` `tests/history_engine.rs`: `state_at` against a replay, mid-block states, snapshots skipped, errors, fills,
  `latest`, the cache, `offer`.
- `risex-dapp` `tests/history_checked.rs`: the check sees every block, a failed check or reducer error records a stop, resume.
- `risex-dapp` `tests/history_fixture.rs`: `fixtures/replay` (100 mainnet blocks) replays to its recorded end state.
- `risex-dapp` `tests/history_mainnet_log.rs` (ignored; needs `RISEX_HISTORY_DIR`, `RISEX_HISTORY_BLOCKS`): a mid-block state
  plus the rest of the block equals the block, on a real log.
- No benchmarks in this crate.
- [`docs/audit/2026-11-state-engine.md`](../../../docs/audit/2026-11-state-engine.md): `state_at` equal to a
  fresh chain import (section 5, 0 different), replay cost from disk (section 2), start-up from the log
  (section 6).
- [`docs/audit/2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md) section 6: a replay of backfilled
  blocks from an anchor equals a fresh import.
- Design: [plan 16](../../../docs/superpowers/plans/2026-11-13-risex-indexer-16-state-engine.md),
  [plan 17](../../../docs/superpowers/plans/2026-11-14-risex-indexer-17-backfill.md) (checked fill),
  [plan 18](../../../docs/superpowers/plans/2026-11-14-risex-indexer-18-index-store.md) (Task 4,
  `apply_block_reporting`).

## Known limits

The crate has no `shortcut:` comment. From the audit documents and the code:

- A short replay still costs one segment's decompression, about 75 to 80 ms (`2026-11-state-engine.md`
  section 2).
- `History` sees the log, anchors and stops as they were at `open`; a grown log needs a new `open`.
- A stop and a rewritten snapshot of another build are proven by tests only; no mainnet run met them
  (`2026-11-state-engine.md` section 8).
- A process killed between a block's push to the log and the end of its grid check leaves the block in the
  log with no stop (same section).
- The replay does not stop on a tracked log that does not decode; a stopped checked fill is not retried
  until the stop is removed from `coverage.json` by hand; `FillReport.blocks_replayed` counts the block
  that stopped a range (`2026-11-backfill.md` section 11, deferred minors).
- Old snapshots are not deleted or thinned, and anchors are not converted across a change of the state
  encoding (plan 16, "Not in this plan").
