# risex-indexer: design

The package builds the service binary, `shred-indexer`, with the commands and RISEx's side of the engine (`src/glue.rs`); the loop
that runs a dapp (both sides, the start, the status, the service loop, the plugin host) is `crates/rise/rise-engine`. No contract
logic: formulas, ordering rules, views and file formats live in the library crates; this crate decides what runs, what may wait for
what, and when a run must end. It does not repair or re-seed a state it stopped trusting. Logs go to stderr, reports to stdout.

## Commands

| Command | What it does | Exit |
|---|---|---|
| `run` | Catch up, follow shreds, check, log, snapshot; plugins and the feed on request | 0 when `RunReport::ok` (never after a cause gone past, `--on-error continue`: `report.condemned`); 2 stopped on a cause, no state written; 3 the drain left blocks unsealed; 1 otherwise |
| `serve` | `run` as a service, configured by environment variables (`docs/operations.md`) | 0 on SIGTERM; a stop on a cause parks the process |
| `follow` | A digest as the state, every seal checked against the shreds | 1 if pending ever differed, or the stream failed `run`'s rule (none sealed from shreds, lost, under half): `FollowReport::ok` |
| `replay` | Plugins over a past range of the log from the state history holds before `--from`; writes only under `--out` | 1 if an output did not reach its consumer |
| `backfill` | Fills the log from an archive node, newest gap first, as whole sealed segments; `--replay` rebuilds history snapshots | 1 if a segment could not be fetched or a range stopped |
| `index`, `api`, `scan` | The index builder; the account history over HTTP; decode coverage of a block range | `index --once`: 1 when the inexact pass failed, the newest anchor was damaged or the anchors cannot be listed (a range set aside is no failure), or the log or the store could not be read; a standing `index` counts a failed pass and tries again; `scan`: 1 on an undecodable log of a contract of ours (a token is not one), or a source out before `--to` |

## Files

| File | Responsibility |
|---|---|
| `src/main.rs`, `run_cmd.rs` | The clap surface, signals, the shred stream and `follow`; `run`'s flags, its start state and context, and the live run `serve` calls too, which reads the sealed queue's figure (`rise-engine`'s `DEFAULT_SEALED_QUEUE`, 1,024); `on_error.rs` (`--on-error`'s argument); `backfill.rs` (and `backfill_cmd.rs`), `scan.rs`, `api.rs`, `replay_cmd.rs`, `index_cmd.rs` are one command each; `lib.rs` is the modules the tests and the benches use |
| `src/serve_cmd.rs`, `builder.rs`, `history.rs` | `serve`'s settings and its refusal of an unknown variable; the index builder (`builder.rs`) and the history task beside the run, which cannot end the process: a pass that fails, or a part of one that does (the inexact pass, the newest anchor's registry or its listing), counts in `shred_indexer_index_failures_total` and is tried again at the next (`passes`, the one loop of the builder thread and of the `index` process, which serves its figures at `--metrics`; a standing builder makes no pass until the writer has opened the log; a process with no builder publishes no `shred_indexer_index_*`). The task looks every 500 ms, by a few stats that list nothing, for an index that is a store and a log the writer has opened (`rise_log::is_log`; a directory that cannot be looked at is let through to the open), then opens the log: `503 starting` ends when the open does (0.9 s for a log of 19,000 one-block segments beside a small index; the index's open adds its own cost: what a builder's pass adds is measured, and its log is capped (`docs/audit/2026-11-index-store.md`, section 10), what grows with the index is not measured). A failed open reads the heads up to the damaged one (at most 406 to 429 ms on that log) and waits 0.5 s, doubling to 60 s: on those figures about 0.7 % of a core while the damage stands. `shred_indexer_history_serving` is 0 until the open succeeds, `shred_indexer_history_refresh_failures_total` counts the refresher's failed reopens, and `shred_indexer_history_internal_errors_total` is the read layer's count of reads that failed internally (`/v1/status`'s `errors.internal`, read at each scrape) |
| `src/glue.rs`, `start.rs`, `block_causes.rs` | `RisexGlue`, the engine's `Glue` for RISEx: `causes`, `drift` and `audit` (the rule table), the settling of marks from the node, `RisexReport`; the start functions bound to RISEx's reducer, log labels and config; the two causes a block shows alone, which `backfill --replay` shares (`block_causes.rs`) |
| `src/plugins.rs`, `monitor.rs` | The table `--plugin` takes, one row each (its options and build; `airdrop` is `replay_only`); the monitor's settings (`MONITOR_QUEUE` 1,024, `SHARD_QUEUE` 65,536) |
| `src/import.rs`, `storage.rs`, `node.rs`, `reads.rs`, `grid.rs` | `run --import`; the words a mark needs, read at a block's hash; the node over RPC; the bounded retry of those reads; `confirm_grid` |

## Start, import and stop

- **The start state** (`locate`): the own snapshot (unreadable: set aside, named first if nothing else gives a state) or the log's
  history; the snapshot wins a tie. Another reducer's state is set aside when read (an older snapshot that fits is then taken); one not
  imported under this config (`Emitters::fits`), when the snapshot is read and when the log's is chosen (no older snapshot takes its
  place); inside a log range an own snapshot needs the range's anchor to fit. With none left `run` fails or, with `--import`, imports.
- **An import is off unless asked**: it is minutes of reads, and a mistyped `--log` must not become one. It happens only when no
  state was left, never over a log that cannot be read; it needs `--layout` and `--roots`. It takes the file locks first, refuses a
  market imported without its book, an unlisted proxy implementation of ours (a token is not one) and a log whose last state is
  past its block (the node is behind it), then writes `--out-snapshot`, registers it as an anchor and starts from it (no second import).
- **A state of another reducer or config counts as nothing on disk** (another `SCHEMA_VERSION` parks): with none left to start from,
  `serve` keeps it aside and imports again, so a deployment starts itself across upgrades and config releases (a changed tracked
  list: after `log/open.rxl` is sealed or removed), at the price of a re-import; beside a log whose state fits, a config snapshot is
  replaced by the run's next, not kept.
- **Five causes make the sealed state untrustworthy**: a reducer error, a log of one of ours (no token) that does not decode, an
  upgrade of a proxy of ours to an implementation the versions file does not list, a market opened on a grid the order book does
  not store (`confirm_grid`: up to 5 `getBookConfig` calls at the sealing block's hash, 10 s), all `RisexGlue::causes`, and a
  broken mirror rule at a periodic snapshot (`drift`; a protocol rule stops nothing: `audit`). With `stop` the first ends the run,
  no snapshot written; with `continue`, for a verification run, the run is condemned from it (nothing after is checked or saved).
  The stop is recorded in the log directory either way. `backfill --replay` checks the first four, for blocks no live run applied.

## Decisions and limits

- **The grid is read by block hash** (the grid of the block applied) and bounded, as an unanswered call hung a run;
  `OpenMarket` does not carry the stored grid (`docs/audit/2026-11-hardening.md`).
- **`RunReport::ok` needs at least half of the blocks after catch-up sealed from shreds**: a run whose stream was starved for
  half an hour had reported ok. `follow` checks at every seal: a rollback copies sealed over pending and hides a difference.
- **The backfill writes whole segments from receipts, newest gap first, and relists after every segment** (a logs-based fetch moves
  more data for the same node time; a new gap waited behind the old range: `2026-11-backfill.md`, sections 7 and 9). It never writes
  `open.rxl` (it walks its frames, so one that does not read ends the run) and takes `backfill.lock`, so it runs beside a live run.
- Not recorded: the reasons for the sizes of the queues named above, and the values and reasons of `DRAIN_TIMEOUT` and
  `STREAM_LOST_AFTER`. Restarts, metrics, alerts and failure modes are in `docs/operations.md`.
