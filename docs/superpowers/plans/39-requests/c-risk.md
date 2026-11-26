# Requests from c-risk (`risex-views`, `risex-risk`, `rise-feed`, `risex-watch`), round 1

1. **`crates/risex/risex-state` (c-reducer): an index of each user's markets with a position or an order, kept by
   the setters** (`set_position`, the book's order add and remove, `drop_book`, restore). Why: `risex_risk::record_with`
   asks every market for the user's position and its book for `has_orders`, about 160 lookups a record on the pending
   thread, in a map of all positions that is megabytes, and `docs/audit/2026-11-monitor-loop-cost.md` (the table at
   line 68) puts "finding the active markets" at 3.0 us a transaction, four times the reducer. The spec's rule says a
   fact the plugin needs goes into the reducer, not into a cache in the publisher. With the index, `record_with` walks
   it. The group side was tried (the position found by the probe is kept for the leg, one lookup fewer a leg) and did
   not show on the `risk/record` bench (+3.9 %, p = 0.07 against the base), so it was not committed. Finding I3.
2. **`crates/risex/risex-state` (c-reducer), then `risex-abi`: one public hasher alias.** `Seed`, `HashMap` and
   `HashSet` under `cfg(gate_fixed_hash)` exist in `risex-abi/src/lib.rs`, `risex-state/src/lib.rs` and
   `risex-views/src/lib.rs`; the gate's instruction counts depend on all three switching together, and the random seed
   is a defence against keys users choose, so a copy that drifts is a quiet regression. Make `risex-state`'s alias
   `pub` (it is `pub(crate)`), let `risex-abi` share or own it, and the group then drops the views' copy and its
   `foldhash` dependency (`risex-views/Cargo.toml`), and `risex-risk` takes `risex_state::HashMap`. Finding I8.
3. **`risex_views::At` -> `rise_plugin::At`, in the callers outside the group:** `crates/dev/risex-gate/src/lib.rs`
   (line 44) and `delist.rs` (11); `bin/risex-indexer/tests/` (`feed_join.rs`, `monitor_shards.rs`, `monitor_log.rs`,
   `feed_join_log.rs`, `feed_full.rs`, `trust_model.rs`, `feed_two_process.rs`, `monitor_batch.rs`, `feed_log.rs`,
   `feed_index.rs`, `feed_monitor.rs`, `common/mod.rs:475`) and `bin/risex-indexer/benches/width.rs`;
   `benches/state-update/src/ours.rs`. Then the views drop `pub use rise_plugin::At` and their `rise-plugin`
   dependency (its only use). The group's own users already import from `rise-plugin`. Finding M10.
4. **`benches/state-update/src/ours.rs` (outside the workspace, own lockfile): port to the publisher's new interface.**
   `Publisher::new()` takes no shard count; `Publisher::{start, after_tx, note_tx}` and `Update` are gone. A start is
   `publisher.prime(&state); publisher.republish(&state, |_| true, &mut items)`, then `Frame::Reset`, each item as
   `Frame::Record`, and a `Frame::Commit(at)` applied to the `Shard`; a transaction is
   `publisher.note_touched(&state.take_touched(), block)`, `publisher.flush(&state, &mut items)`, the items as
   `Frame::Record` and a `Frame::Commit(at)` (and `publisher.time_moved(&state, &mut items)` in `reset`). `Frame` is
   `rise_plugin::Frame<RiskItem>`, so the bench needs `rise-plugin` as a path dependency. Also the single-item braces
   in `use risex_views::{At};`. It is not built here (no `external/risex-liquidator`), so it is not ported. Finding I5;
   the ledger's line on the braces.
5. **`crates/risex/risex-index/src/history.rs` (c-read): use `risex_views::{MarketShape, market_shape, active_users}`**
   in place of the recorder's `Shape` (line 228), `shape_of` (233) and `active_users` (243). Both copies must track what
   `gather` reads market-wide; the views now hold the one pure copy (`active_users` is ascending and without repeats,
   which the recorder's callers may rely on or sort again). The fixtures' third copy is c-verify's. Ledger line on
   `Shape`.
6. **`crates/rise/rise-engine/src/latency.rs` (c-engine): move `Histogram` where `feed-watch` can depend on it
   without linking the engine** (`rise-plugin`, or a crate of its own), then `risex_watch::watch::Lag` (a copy with the
   same bucket layout and its own `percentile`) is deleted and `summary` is `Histogram::summary`'s figures. Adopting it
   in place would give a reader of a ring tokio, the history and the engine. Request from c-engine's review.
7. **`crates/rise/rise-engine/src/outbox.rs` `consume` (c-engine): the consumer's doubt line follows arrival order
   across workers.** With `--shards > 1` a lagging shard's pre-doubt commit writes `{"suspect":null}` between two doubt
   lines in `--monitor-out`. Track each worker's doubt in `consume`, and write the line when the doubt of the newest
   `at` changes. The group has no code in it (the worker only reports `Frame::Suspect`/`Settled` through the host).
   Final review M5 (ledger line 174).
8. **Tests outside the group, parked for it (c-engine, c-verify):** `bin/risex-indexer/tests/monitor_log.rs:141` times
   `direct_rechecks` inside the detect region (take the count before `Instant::now()`); `monitor_shards.rs:493` does
   not prove a shard was rebuilt inside `rolled_back`'s recover (read `shard_resets` before `rolled_back`, or hold
   shard 0 through it); `monitor.rs a_full_queue_does_not_stop_the_loop_and_the_consumer_is_owed_the_full_set` and
   `monitor_shards.rs a_rollback_after_the_rebuild_ends_the_doubt_for_both_shards` are load-flaky (the two that the
   fixer did not touch; the three in the group's crates are fixed); `rise-engine/tests/host.rs:1234`
   `the_workers_of_a_partition_see_only_its_keys` checks the union and not the per-worker split its doc names.
9. **`bin/risex-indexer/src/monitor.rs:76` (c-engine): say once when the feed ring was not prefaulted.** `Writer::create`
   now keeps whether the kernel took `MADV_POPULATE_WRITE` (`Writer::prefaulted()`; `rise-feed` has no logger). After
   the call, log one warning when it is `false` ("the ring's pages are not prefaulted: the pending thread takes a page
   fault at each first store of a lap; Linux 5.14 and later, on memory storage, avoids it"). Round-2 review N2.

# c-engine round 1b: what was done with the entries addressed to c-engine, `rise-engine` and `bin/risex-indexer`

3. **Done for `bin/risex-indexer`** (f2332fe): the tests and the width bench take `At` from `rise-plugin`. Not done, not c-engine's:
   `crates/dev/risex-gate` (c-verify) and `benches/state-update` (outside the workspace); `risex-views` keeps its `pub use` until they move.
6. **Not done**: moving `Histogram` needs a crate for it (`rise-plugin` is the traits, and `Histogram` is not one) and the deletion
   of `Lag` in `risex-watch`, which is c-risk's; a new crate for 230 lines was not made in a fix round. Kept for the phase-3 list.
7. **Done** (e12a70f): the consumer keeps the last message of each worker and writes the doubt line when the doubt of the newest
   message changes. Test: `a_worker_behind_does_not_flip_the_doubt_line`.
8. **Done**: `monitor_log.rs` times the detection without the count (094ddea); `monitor_shards.rs` condemned-rollback test reads the
   reset count before `rolled_back` (094ddea); `host.rs the_workers_of_a_partition_see_only_its_keys` checks each worker's records
   (094ddea); `monitor.rs a_full_queue...` is released by the stop, not by a clock (1a23826). **Not done**: `monitor_shards.rs
   a_rollback_after_the_rebuild_ends_the_doubt_for_both_shards`: its two waits are a 2 ms drain after each transaction and the 450 ms
   backoff of `Health`; a `Host::probe` cannot wait for the held shard, and the backoff has no clock to inject.
9. **Done** (f59378d): one `warn!` when `Writer::prefaulted()` is false.
A. **Done** (e12a70f): a full set with no row is the line `{"block","full":true,"shard","tx"}`, in the keys of a full set's first row;
   documented in `docs/operations.md`. B. **Done** (e12a70f): `monitor.rs` counts the trailing full lines that carry a verdict.

# c-verify round 1: what was done with the entries addressed to `risex-gate`, the testkit and the audit

3. **Done for `crates/dev/risex-gate`** (e1fb640): `lib.rs` and `extract.rs` take `At` from `rise-plugin`. The indexer's tests
   and benches are c-engine's (done); `benches/state-update` is outside the workspace (not done).
5. **Nothing to do in the group**: no copy of `Shape`, `shape_of` or `active_users` is left in `risex-testkit` or `risex-gate` (searched).

# c-reducer round 1: what was done with the entries addressed to `risex-state` and `risex-abi`

1. **Done** (`State::user_markets`): each user's candidate markets, ascending, built on the first question and kept by the writes of a
   position (`write_position`, `position_mut`), by a resting order (`PlaceOrder`) and by `set_book`; derived, so not in the encoding and a
   clone starts without it. It is a superset: a market is not removed when the position closes, the order is gone or the book is dropped,
   so `record_with` keeps its own check over the few markets the list names (filed as request 1 of `c-reducer.md`). Measured with the gate
   (a throwaway commit in which `record_with` walks the list): `monitor_replay` 1,512,285,722 to 1,490,243,510 instructions (-1.46 %),
   `host_shred` 422,329,881 to 417,258,948 (-1.20 %); on the state alone (the list unbuilt) `reduce_all` does not rise (-0.84 % with the
   round's other changes). The plugin's side is the group's.
2. **Done**: `risex_abi::{HashMap, HashSet}` own the hasher and the `gate_fixed_hash` switch; `risex_state::{HashMap, HashSet}` re-export
   them (`risex-state` drops its `foldhash` dependency). The views' copy and `foldhash` dependency, and `risex-risk`'s use, are the group's
   (request 2 of `c-reducer.md`).

## c-read round 1

- Request 5 is **done** (`a6e4f3c`): the recorder takes `MarketShape`, `market_shape` and `active_users` from `risex-views`; the copies in
  `risex-index/src/history.rs` are deleted.
