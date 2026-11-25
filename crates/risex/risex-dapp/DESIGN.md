# risex-dapp: design

`risex-dapp` is the step both binaries run over a transaction: `Risex` puts a `State` behind
`rise_order::Apply`, applies each transaction's logs and keeps capped rows of what went wrong; `Exact` settles
the marks `Risex` raised from the storage words a shred lists. `Risex` is also the RISEx `rise_plugin::Dapp`: the
engine's reducer. `write_jsonl` writes those rows. It was part
of `bin/risex-indexer`; it is a library so that `bin/risex-audit` can run the same reducer over recorded data
without linking the service (`cargo tree -p risex-audit -e normal` lists no `risex-indexer`). It was called
`risex-reducer`, and `Risex` was `Reducer`.

## Boundaries

- **Depends on** `alloy` primitives, `eyre`, `serde`, `serde_json`, `tracing`, `risex-layout`, `rise-order`,
  `rise-plugin`, `rise-history`, `rise-source` (types only, its features off), `risex-state` (`Cargo.toml`).
- **Must not depend on** a binary, on `risex-audit`, on `risex-monitor`, or on anything that starts a thread,
  reads a clock or opens a socket. The files it touches are the one `write_jsonl` is given and, in `Exact::load`, the roots and the layout it is handed.
- **Used by** `bin/risex-indexer` and `bin/risex-audit` (`replay`, `shadow`, `statediff`, `views`,
  `shreds/checking`).

## Modules

| File | Responsibility |
|---|---|
| `src/risex.rs` | `Risex`: a `State` behind `rise_order::Apply` and `Dapp`, with capped rows of errors, undecodable logs and inexact reports, and the list of opened markets. |
| `src/exact.rs` | `Exact`: sets the marks `Risex` raised from storage words (`patch`, `at_shred_end`, `wanted`), `shred_words`, the `Words` map. |
| `src/history.rs` | The event-log history for RISEx: the `History` alias, `open` (pairs the reducer with `REDUCED_TAGS`), `apply_block_reporting` and `apply_block_observed` (a hook on the state between transactions) with `BlockReport`, `InexactAt`. The history tests are `tests/history_*.rs`. |
| `src/jsonl.rs` | `write_jsonl`: rows to a JSON-lines file, replacing it. |

## Invariants (carried over from `bin/risex-indexer/DESIGN.md`)

- Error, undecodable and inexact rows are capped at `ROWS_KEPT` while the counts go on
  (`tests/run.rs::error_rows_are_capped` in `bin/risex-indexer`).
- A rollback's copy of a reducer (`Dapp::copy_for`) keeps the old copy's reporting settings and its `Exact`; a
  plain clone starts with the state's reporting off, shares the `Exact`'s layout files and copies its
  counts, so a rollback never copies the files. `stand_in` keeps the `Exact` too: what it counted is the run's.
- `Dapp::apply` with a shred's words is `Apply::apply` and then `Exact::at_shred_end` (the words are only
  decoded when a mark is open and an `Exact` is held); `Applied` counts what that one call added
  (`tests/dapp.rs`).
- The exact settling only sets marks `Risex` raised; it never invents one.

## Failure modes and limits

The failure modes are those of the reducer and the exact settling in `bin/risex-indexer/DESIGN.md`; none is new.
The tests that prove `Risex` are in `bin/risex-indexer/tests`, `bin/risex-audit` and `risex-state`: the
inline tests of `exact.rs` are the only ones that moved with the code.
