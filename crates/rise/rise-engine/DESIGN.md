# rise-engine: design

`rise-engine` runs any `rise_plugin::Dapp` over the chain: it follows the shred stream and the sealed blocks, keeps a
pending and a sealed copy of the dapp's state, checks every seal, logs blocks, writes snapshots and reports. The
binary holds the commands and RISEx's side (`src/glue.rs`); see `docs/architecture.md` §3-7, `bin/risex-indexer/DESIGN.md`.

## Boundaries

- **Depends on** `rise-plugin`, `rise-source` (feature `shred`), `rise-order`, `rise-log`, `rise-store`,
  `rise-history`, `alloy` primitives, `tokio`, `futures-util`, `serde`, `serde_json`, `eyre`, `tracing` (`Cargo.toml`). It knows no dapp and no
  plugin; `scripts/check-layers.sh` enforces it.
- **The dapp's side** is `Glue<D>` (`src/glue.rs`): the sealed side's checks and reads, which may do I/O, the
  status `figures` and `begin`, which says which plugins the host runs on the pending state.
- **Opens** the files and threads of a run: the log, the snapshots, the pending thread, the metrics listener.

## Modules

| File | Responsibility |
|---|---|
| `src/run.rs` | `run`: checks the start, makes both sides and the channel, joins them, finishes the log, writes outputs. |
| `src/pending.rs` | `PendingSide`: applies shreds to the pending state, the rollback's `restore`, the thread, signal forwarding. |
| `src/sealed.rs`, `sealed/snapshots.rs` | `SealedSide`: applies sealed blocks, logs them, finds causes, records the stop; the snapshot writers. |
| `src/phase.rs` | `Phase` and `Event` (one transition function), `PhaseCell` (the shared value), `Exit` (the 0/1/2/3 table). |
| `src/options.rs` | `RunPaths`, `OnError`, `RunOptions`, `RunReport<R>`: the dapp's report `R` is flattened beside the engine's fields (one JSON object) and read through `Deref`. |
| `src/progress.rs`, `stopped.rs`, `live.rs`, `trust.rs`, `latency.rs` | What the sealed side tells the pending side; the stop; the host's counters; `Trust`; `Histogram`. |
| `src/host/` | `Host`, `Hosted`, `Slot`: the plugins on the pending state, their workers and consumers; `effects.rs`, `executor.rs`, `alerts.rs`: the dry-run executor and the alert sink the consumers share; `report.rs`: `HostReport`, `Totals`. |
| `src/drive.rs`, `drive/`, `ahead.rs`, `follow.rs` | The loop shared by `run` and `follow`: shreds and sealed blocks into the orderer; read-ahead; the digest follower. |
| `src/start.rs`, `recovery.rs`, `service.rs`, `replay.rs` | The start state (own snapshot or the log's; `locate` takes the app's check of a state against the config, and sets aside where it reads or chooses a state of another reducer's or one the check refuses, `Unusable`: `serve` imports again on either, `run` refuses naming which state and why; an own snapshot inside a state range is offered to history only if that range's anchor fits, else it is refused too; `reach`: the last block the log gives a state at); the budget of re-imports; the service loop (an error of a run that could not begin, `CannotBegin`, parks it as a start it cannot decide does); `replay`: the plugins over a range of the log, which it only reads. |
| `src/status.rs`, `metrics.rs`, `serve.rs` | The run's figures, their Prometheus text, the listener. |

## Invariants

- The pending side waits for the sealed side only through a full channel and for a rollback's copy (behind the blocks sent before it,
  at most `options.sealed_queue` blocks, 1,024 by `DEFAULT_SEALED_QUEUE`, each of which may read the node), and the sealed side never runs on the pending thread (`bin/risex-indexer/tests/split.rs`, `split_thread.rs`, `sides.rs`).
- A rollback's copy is the sealed state after exactly the blocks sent before the request (`split.rs`).
- After a cause the run stops and writes no state; with `--on-error continue` it goes on, condemned: never settled, never
  proved (`RunReport::condemned`); `OnError::stops` is the one place the flag is read (`bin/risex-indexer/tests/run.rs`).
- `Glue::drift` passes the sealed state itself before each periodic copy: `snapshot_due` answers once for both (`tests/status.rs`).
- The run's state is one `Phase` in one `PhaseCell` (in `Progress`), moved only by `Phase::on`: the run starts it, the
  pending side makes it live at the first seal from shreds and the loop makes it draining at the stop, the sealed
  side ends it on a cause, the run finishes it. The loop's drain and the health verdict read it; nothing per shred
  or per transaction touches it (`src/phase.rs` tests: every transition as a literal row, the cell against the
  fold; `bin/risex-indexer/tests/status.rs`, `serve.rs`).
- The host extracts once per batch, never across a block, and before a seal and a time move; a rollback drops its notes;
  `Health::on` rebuilds a worker that fell behind, a rollback those of a plugin with the default `rolled_back`
  (`RESETS_ON_ROLLBACK`); a condemned run's doubt lasts through rollbacks; only a critical plugin's dead worker ends the
  run; an in-flight intent waits for its deadline; an alert is a line on a transition only (`tests/host.rs`, `monitor_*.rs`).
- The exit code is `Exit::code` of how the run ended, 0, 1, 2 or 3 (`phase.rs`, `bin/risex-indexer/tests/run.rs`).
- `Trust` is one pure value (`tests/trust.rs`, `bin/risex-indexer/tests/trust_model.rs`).
- The shred path calls `Glue::figures` at its status tick only; every other `Glue` call is on the sealed side or at
  the end of a run.

## Decisions

- `Glue` is a trait with a RISEx implementation in the binary, not a toy dapp here: the engine's
  tests are the binary's, over RISEx, so no test stands in for the real reducer.
- `Service` counts the index builder's passes and the history service's figures and `/metrics` exports them: a log with
  an index beside it is an engine concept (any dapp's events can be indexed); moving them into the glue buys nothing.
- A reducer error on the pending side is logged from `Dapp::first_error`: `warn` for a block's first, `debug` after. `Glue::causes`
  takes what `apply` reported before the block (`Since`), counted by the sealed side from `Applied`.
