# risex-risk: design

The liquidatable monitor as a plugin: which accounts are liquidatable, closeable out or unknown, kept current
beside the follow loop. `Risk` runs on the pending thread, `RiskWorker` off it, and the host
(`crates/rise/rise-engine/src/host`) runs both. The pure parts (`Publisher`, `Shard`, the margin arithmetic) are here
too; the older account about them is the monitor's spec and `crates/risex/risex-views/DESIGN.md`, whose sections on them
describe the files below by their old names.

## Boundaries

- **Depends on** `rise-plugin`, `risex-views` (`gather`, `stored`, `LegInput`, the hash maps), `risex-state`, `alloy`,
  `serde`, `serde_json`. Never on `rise-engine` or `rise-feed` (a test dependency only); `scripts/check-layers.sh` enforces it.
- **`Risk: Plugin<D>`** for any `D` whose state is the RISEx `State`; `CRITICAL`, so a dead worker ends the run.
  `note` folds what a transaction touched, `extract` returns the records of the accounts and the rows of the
  markets that changed, `full` is the whole state for the keys a worker owns, `time` makes the next extract look
  at every market.
- **`RiskWorker: Worker`** owns one `Shard`. Its rows are `RiskOut`: a change, or a unit of a full set, each one
  line of `--monitor-out`. The doubt is the host's: it writes a line when the doubt changes, and a condemned run's lasts through rollbacks.
- **`RiskItem: Codec`** is what the ring carries (`src/codec.rs`): a record or a market row, byte for byte as
  `rise-feed`'s frames always carried them, under plugin id `RING_ID` (0). `rise_feed::Writer` is the host's sink for it
  and `rise_feed::Mirror<RiskWorker>` (`mirror_worker`) is a reader in another process (`bin/risex-watch`).
- **Does not open** a thread, a file or a clock; the ring's file and its wall clock are `rise-feed`'s writer, made
  before any thread starts.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Risk`, `RiskItem`, `RiskReport`, `figures`: the pending-thread half |
| `src/consume.rs` | `RiskWorker`, `RiskOut`: the off-thread half |
| `src/plugin.rs` | `Publisher`, `Update`: what the reducer touched, as the updates a shard applies |
| `src/worker.rs` | `Shard`, `Change`: the records, the table, the unhealthy units |
| `src/wake.rs` | The wake filter; `src/risk.rs`: `RiskRecord`, `MarketTable`, `verdicts`; `src/codec.rs`: the ring's bytes |

## Invariants

- The workers' units equal the full pass over the state after every flush, rollback and rebuild
  (`tests/monitor*.rs`, over `tests/common`'s host in miniature, which calls the plugin in the order of
  `Slot::publish` and `Slot::recover` in `rise-engine/src/host/runner.rs`; `bin/risex-indexer/tests/monitor*.rs` through
  the real host at 1, 2, 4 and 16 workers; `monitor_log.rs` over the recorded log).
- A worker that is reset and rebuilt equals a fresh start, and what it finds while rebuilding is not reported
  as changes (`RiskWorker::rebuilding`; `monitor_shards.rs`). A mirror that starts at the ring's first frame is not
  handed its opening `Reset`, so it reports what the opening set finds, as a shard fed the same updates does.
- The ring carries each emission once whatever the number of workers, and not what a rebuild sends one
  (`bin/risex-indexer/tests/feed_monitor.rs`); its bytes are pinned by `tests/frame.rs`.
- A record routes to `Keys::worker_of(user)`: one partition, `user % workers`, the publisher's routing too.
- The lines of the output keep their keys (`consume::tests`).

## Decisions

- `RiskItem` is a record or a row (the publisher's `Update` without its markers), so that the ring writes it without a copy.
- The full set lists the markets by ascending id (`Plugin::full`), where the publisher's start listed them in the
  state's map order; a reader never depended on it.
