# rise-engine: design

`rise-engine` runs any `rise_plugin::Dapp` over the chain: it follows the shred stream and the sealed blocks, keeps a
pending and a sealed copy of the dapp's state, checks every seal, logs blocks, writes snapshots and reports. It was
part of `bin/risex-indexer`; the binary now holds the commands and RISEx's side of it (`src/glue.rs` there).
`docs/architecture.md` §3 to §7 describe the mechanism, `bin/risex-indexer/DESIGN.md` the commands.

## Boundaries

- **Depends on** `rise-plugin`, `rise-source` (feature `shred`), `rise-order`, `rise-log`, `rise-store`,
  `rise-history`, `alloy` primitives, `tokio`, `serde`, `eyre`, `tracing` (`Cargo.toml`). It knows no dapp and no
  plugin; `scripts/check-layers.sh` enforces it.
- **The dapp's side** is two traits in `src/glue.rs`: `Glue<D>` (the sealed side's checks and reads, which may do
  I/O: `begin`, `causes`, `settle`, `rows`, `report`, the status `figures` and `audit`, `write_full`) and
  `Observer<D>` (what watches the pending state; none of its calls may wait). `Observer` is the liquidatable
  monitor's call surface until the host replaces it.
- **Opens** the files and threads of a run: the log, the snapshots, the pending thread, the metrics listener.

## Modules

| File | Responsibility |
|---|---|
| `src/run.rs` | `run`: checks the start, makes both sides and the channel, joins them, finishes the log, writes outputs. |
| `src/pending.rs` | `PendingSide`: applies shreds to the pending state, the rollback's `restore`, the thread, signal forwarding. |
| `src/sealed.rs`, `sealed/snapshots.rs` | `SealedSide`: applies sealed blocks, logs them, finds causes, records the stop; the snapshot writers. |
| `src/phase.rs` | `Phase` and `Event` (one transition function), `PhaseCell` (the shared value), `Exit` (the 0/1/2/3 table). |
| `src/options.rs` | `RunPaths`, `OnError`, `RunOptions`, `RunReport<R, M>`: the dapp's report `R` is flattened and read through `Deref`. |
| `src/progress.rs`, `stopped.rs`, `live.rs`, `trust.rs`, `latency.rs` | What the sealed side tells the pending side; the stop; the observer's counters; `Trust`; `Histogram`. |
| `src/drive.rs`, `drive/`, `ahead.rs`, `follow.rs` | The loop shared by `run` and `follow`: shreds and sealed blocks into the orderer; read-ahead; the digest follower. |
| `src/start.rs`, `recovery.rs`, `service.rs` | The start state (own snapshot or the log's); the budget of re-imports; the service loop. |
| `src/status.rs`, `metrics.rs`, `serve.rs` | The run's figures, their Prometheus text, the listener. |

## Invariants

- The pending side never waits for the sealed side but through a full channel, and the sealed side never runs on
  the pending thread (`bin/risex-indexer/tests/split.rs`, `split_thread.rs`, `sides.rs`).
- A rollback's copy is the sealed state after exactly the blocks sent before the request (`split.rs`).
- After a cause the run stops and writes no state; with `--on-error continue` it goes on and is condemned, never
  settled (`OnError::stops` is the one place the flag is read; `bin/risex-indexer/tests/run.rs`).
- The run's state is one `Phase` in one `PhaseCell` (in `Progress`), moved only by `Phase::on`: the run starts it, the
  pending side makes it live at the first seal from shreds and the loop makes it draining at the stop, the sealed
  side ends it on a cause, the run finishes it. The loop's drain and the health verdict read it; nothing per shred
  or per transaction touches it (`src/phase.rs` tests: every transition as a literal row, the cell against the
  fold; `bin/risex-indexer/tests/status.rs`, `serve.rs`).
- The exit code is `Exit::code` of how the run ended, 0, 1, 2 or 3 (`phase.rs`, `bin/risex-indexer/tests/run.rs`).
- `Trust` is one pure value (`tests/trust.rs`, `bin/risex-indexer/tests/trust_model.rs`).
- The shred path calls `Glue::figures` at its status tick only; every other `Glue` call is on the sealed side or at
  the end of a run.

## Decisions

- `Glue` and `Observer` are traits with a RISEx implementation in the binary, not a toy dapp here: the engine's
  tests are the binary's, over RISEx, so no test stands in for the real reducer.
- `RunReport<R, M>` keeps the report's JSON as it was: the dapp's fields sit beside the engine's. A caller reads
  `report.exact_patched` as before, through `Deref`.
- A reducer error on the pending side is logged from `Dapp::first_error`: the first error of a failing
  transaction, at `warn` for the first of a block and `debug` after.
- `Glue::causes` takes what `apply` reported before the block (`Since`), counted by the sealed side from `Applied`.
