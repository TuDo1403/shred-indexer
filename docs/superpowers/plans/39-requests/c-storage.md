# Requests from c-storage (`rise-log`, `rise-store`, `rise-history`), round 1

1. **`bin/risex-indexer` (`main.rs:627`, `backfill.rs:357`) and `bin/risex-audit` (`history.rs:75`, `history fill`)**: a
   process that writes history files (`--replay`, `history fill`, `add_anchor`) also takes the live run's lock on the
   log directory (`LOG/LOCK`), or fails with a clear message when it is held. Why: the group now serialises the load
   and rewrite of `coverage.json` and `checked.json` under `history.lock`, and every write has its own temporary
   name, so no stop is lost and no file is torn; but a backfill replaying while the live run writes snapshots and
   stops is still two writers of one directory, and the audit fill takes no lock at all. Finding I3, and M14: a stale
   `*.tmp` can only be removed safely when one process owns the directory.
2. **`crates/risex/risex-api/src/source.rs:89-90` and `crates/risex/risex-dapp/src/history.rs:19`**: build the
   `History` with `History::with_reader(dir, reader, labels)` from the `Reader` the set already opened (one listing of
   the log per refresh, not two). Finding I8.
3. **`bin/risex-indexer/src/grid.rs` and `backfill.rs:335-353`, with `rise_history::Check`**: report "the node could not
   be asked" apart from "the grid differs". The group's `Check` is `Result<(), String>`: every `Err` becomes a
   permanent stop, so an RPC outage ends the history at that block until someone removes the stop. Proposed:
   `Ok`, `Stop(cause)`, `Abort(error)`; the group changes `Check` and `fill` (an abort ends the fill and records
   nothing) in the same round as the binaries change `grid.rs`. Finding M13.
   **Done** (817eda5a): `rise_history::Verdict` (`Ok`, `Stop`, `Abort`) is the check's answer; `confirm_grid` aborts when the
   order book cannot be read, and `backfill --replay` then ends with `HistoryError::Aborted` and records no stop. The live run
   keeps both as a cause.
4. **`crates/risex/risex-dapp/src/history.rs` and its `labels` (`History::open(dir, &[&str])`)**: pass
   `&'static [&'static str]` once the group stores it that way (deferred item: `History::open` keeps a `Vec<String>`
   and `state_ranges` allocates a `Vec<&str>` per call). Not done: it changes the signature the dapp calls.
   **Done** (b773195d): `History` keeps the `&'static [&'static str]` it is opened with, and `state_ranges` builds no `Vec`; the
   six `rise-engine` signatures that forward the labels (`replay`, `run_range`, `open_history`, `find_start`, `locate`,
   `choose_start`) take the same type.
5. **`rise-engine/src/replay.rs:66`, `rise-history/src/engine.rs` (three sites) and any other replay of a
   `LoggedBlock`**: if `to_block` takes `self` (`into_block`), each site drops the `LoggedBlock` right after the call and
   saves one `Vec` per log. Finding M9; measured first with the `codec` bench plus the conversion, not done here
   because the callers are in c-engine's crate.
   **Done** (d714bf82): `LoggedBlock::into_block` at `rise-engine/src/replay.rs` and the two replay loops of `rise-history`;
   the codec bench's 100 blocks, decode then convert, 5.12 ms with `to_block` and 3.98 ms with `into_block`. `to_block`
   stays for the callers that keep the record.
6. **`crates/risex/risex-state/DESIGN.md`**: say that the encoding of `risex_state::fixture::sample()` is pinned to
   `STATE_REVISION` by the keccak of its body, and that bincode is not self-describing so a changed field order
   would still decode. `rise-store`'s design no longer carries the pin (finding M11); the line "STATE_REVISION
   (`tests/snapshot.rs`)" already there may be enough.
7. **Snapshots keyed on the exact reducer string (finding I6), a ruling**: the group made the cost small (a stale
   snapshot is rejected from its header, with one warning per query) but left the policy: after a release, every
   query below the end of a long range replays from the anchor until a fill rewrites the snapshots. To read across
   versions as anchors are (`rise_store::read_compatible`, equal after the first `+`), snapshots would serve old state
   after a release that changes what the reducer computes without bumping `STATE_REVISION`; that holds only if every
   such release bumps it. Decision wanted: keep the exact key (slower after a release, always exact) or add
   `decode_compatible` to `rise-store` and use it in `rise-history`'s `read_snapshot` (the `block` check stays).
8. **`crates/risex/risex-dapp/tests/history_*`**: the group's own toy-reducer tests (`rise-history/tests/engine.rs`)
   cover findings I4, M6 and a query after a release; add I7's "one segment load per transaction query" (count the
   reader's file reads) there if wanted. One assertion was changed in `history_checked.rs`
   (`an_unchecked_snapshot_does_not_shorten_a_checked_fill`: `written` is 6 and not 0, since a checked fill now
   writes its own snapshot at each multiple it passes).

# Round 2

9. **`bin/risex-indexer/src/backfill.rs:188`** (`Reader::open(&config.log)?.coverage()`): call
   `Reader::open_lenient(&config.log)?` instead, take the listing's `coverage()` as now, and `warn!` each returned path
   (a sealed segment with a damaged head or the wrong name). The listing leaves that segment out, so the backfill sees
   its range as a gap. It overwrites the damaged file only when the gap matches the file's range exactly; if another
   segment overlaps part of it, or a version boundary splits it, the backfill writes other names and the damaged file
   stays, so every strict reader still fails. The `warn!` therefore says: if a pass leaves this file listed, remove
   it by hand and run the backfill again. Why: one rotted old head stops every backfill with
   an error today (`Reader::open` is strict), and the gap is exactly what the backfill is for. Every other reader keeps
   `open`, an error naming the file. Finding M4 (ruling).
10. **`crates/risex/risex-api/src/source.rs:72,89`** (the refresh, on top of request 2): keep the `Reader` the
    shared state holds and replace `Reader::open(&shared.dir)` with `reader.refresh()`. Sealed segments never change, so
    a refresh reads the directory names and the open file and opens none of the sealed files: 19,000 segments take
    9 ms warm, against 280 to 390 ms for `open` (measured on a synthetic log). Finding N1.

# c-engine round 1b: what was done with the entries addressed to `bin/risex-indexer` and `rise-engine`

1. **Done for `bin/risex-indexer`** (9cd9e70): `backfill --replay` takes `LOG/LOCK` and is refused, before the node is asked, while a run
   holds it; a fetch (`backfill` without `--replay`) writes segments only and runs beside the live writer as before. **Not done**:
   `bin/risex-audit` (`history fill`) is another group's.
3. **Done** (817eda5a): `rise_history::Verdict` is `Ok`, `Stop` or `Abort`, and `grid.rs` gives `Abort` for a node that does not answer.
5. **Done** (d714bf82): `LoggedBlock::into_block`, used at `replay.rs:66` and in the two replay loops of `rise-history`.
9. **Done** (86a8aa8): the backfill lists with `Reader::open_lenient`, warns each damaged path and what to do if a pass leaves it listed.
   Test: `a_segment_with_a_ruined_head_is_a_gap_and_is_filled_again` (it failed before).

# c-verify round 1: what was done with the entries addressed to `risex-audit`

1. **Done for `history anchor` and `history snapshots`** (the audit's writers of history files; the command is `snapshots`, not
   `fill`): both take `LOG/LOCK` and are refused with a message while it is held (0201144). Test: `history_writers_are_refused_while_the_live_run_holds_the_directory`.
- **Reproducible samples (from c-storage's review 2): done** (b0c45d8): `users()` sorts `all`
  as it sorts `held`, so `--seed` gives the same samples.

# c-reducer round 1: what was done with the entries addressed to `risex-dapp` and `risex-state`

2. **Done in `risex-dapp`**: `history::open_with(dir, reader)` builds the `History` from a `Reader` already listed. **Not done** in
   `risex-api` (`source.rs:89-90`): filed as request 3 of `c-reducer.md`.
4. **Done** (b773195d): `History::open` and `with_reader` take `&'static [&'static str]` and keep it; `risex_dapp::history::LABELS` is
   already that type.
6. **Done** (`risex-state/DESIGN.md`): the keccak of `fixture::sample()`'s bytes is pinned to `STATE_REVISION`, and bincode is not
   self-describing.

## c-read round 1

- Request 2 is **done** (`01ddbca`): `Set::load` builds the `History` from a listing it made with `Reader::refresh`, as the round-1 text of
  c-reducer request 3 says. It closes finding I8 of c-storage's review for the API (the log opened twice a refresh).
- Filed by c-read: `rise-log`'s `Blocks` decodes every record before the first block asked for (`c-read.md`, request 4): **Done** (`a9ec1759`): they are
  walked, not decoded.
