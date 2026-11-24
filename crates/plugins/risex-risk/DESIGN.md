# risex-risk: design

The liquidatable monitor as a plugin: which accounts are liquidatable, closeable out or unknown, kept current
beside the follow loop. `Risk` runs on the pending thread, `RiskWorker` off it, and the host
(`crates/rise/rise-engine/src/host`) runs both. The pure parts (`Publisher`, `Shard`, the margin arithmetic) are
still in `risex-views`: `risex-feed` names their types until the generic feed moves them here.

## Boundaries

- **Depends on** `rise-plugin`, `risex-views`, `risex-state`, `risex-feed` (the ring's writer), `serde`,
  `serde_json`, `eyre`. Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Risk: Plugin<D>`** for any `D` whose state is the RISEx `State`; `CRITICAL`, so a dead worker ends the run.
  `note` folds what a transaction touched, `extract` returns the records of the accounts and the rows of the
  markets that changed, `full` is the whole state for the keys a worker owns, `time` makes the next extract look
  at every market.
- **`RiskWorker: Worker`** owns one `Shard`. Its rows are `RiskOut`: a change, or a unit of a full set, each one
  line of `--monitor-out`. The doubt is the host's: it writes a line when the doubt changes, and a condemned run's lasts through rollbacks.
- **`Feed: Tap`** writes every frame the workers are handed to the ring once, before it is routed.
- **Does not open** a thread or a clock; the ring file and its wall clock are `Feed`'s, which is made before any
  thread starts.

## Invariants

- The workers' units equal the full pass over the state after every flush, rollback and rebuild
  (`tests/monitor*.rs`, over `tests/common`'s host in miniature; `bin/risex-indexer/tests/monitor*.rs` through
  the real host at 1, 2, 4 and 16 workers; `monitor_log.rs` over the recorded log).
- A worker that is reset and rebuilt equals a fresh start, and what it finds while rebuilding is not reported
  as changes (`RiskWorker::rebuilding`; `monitor_shards.rs`).
- The ring carries each emission once whatever the number of workers, and not what a rebuild sends one
  (`bin/risex-indexer/tests/feed_monitor.rs`).
- A record routes to `Keys::worker_of(user)`: one partition, `user % workers`, the same as the publisher's own
  `shard_of`.
- The lines of the output keep their keys (`worker::tests`).

## Decisions

- `Risk` wraps `Publisher` and `RiskWorker` wraps `Shard` rather than copying them: `risex-feed`, `risex-watch`
  and the gate still use both, and moving their files is a pure move for when those are generic.
- `RiskItem` is the publisher's `Update`, a record or a row, so that the ring writes it without a copy.
