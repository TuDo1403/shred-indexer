# risex-dapp: design

The step the service, the audit tool, the gate and `risex-index`'s inexact pass run over a transaction (`risex-index`
and `risex-api` open its `history`). `Risex` puts a `State` behind `rise_plugin::Dapp`, the engine's reducer (and so
behind `rise_order::Apply`, which every `Dapp` has), applies each transaction's logs and keeps capped rows of what
went wrong. `Exact` settles the marks `Risex` raised from the storage words a shred lists (or the node returns at a
block). `write_jsonl` writes the rows. It is a library so that `bin/risex-audit` can run the same reducer over
recorded data without linking the service. It starts no thread, reads no clock and opens no socket; the only files it
touches are the one `write_jsonl` is given, the event-log directory `history::open` reads (through
`rise_history::History`) and, in `Exact::load`, the roots and layout it is handed.

| File | Responsibility |
|---|---|
| `src/risex.rs` | `Risex`: a `State` behind `Dapp`, with capped rows of errors, undecodable logs and inexact reports, and the list of opened markets |
| `src/exact.rs` | `Exact`: sets the marks `Risex` raised from storage words (`patch`, `at_shred_end`, `wanted`), `shred_words`, the `Words` map; its rules are in the module header |
| `src/history.rs` | The event-log history for RISEx: the `History` alias, `open` and `open_with` (a `Reader` already listed) pair the reducer with `REDUCED_TAGS`, `apply_block_observed` (a hook on the state between transactions), `BlockReport`, `InexactAt` |
| `src/jsonl.rs` | `write_jsonl`: rows to a JSON-lines file, replacing it |

## Invariants

- Error, undecodable and inexact rows are capped at `ROWS_KEPT` (1,000) while the counts go on
  (`bin/risex-indexer/tests/run.rs`, `error_rows_are_capped`).
- A rollback's copy (`Dapp::copy_for`) keeps the old copy's reporting settings and its `Exact`; a plain clone starts with
  the state's reporting off, shares the `Exact`'s layout files and copies its counts, so a rollback never copies the files.
  `stand_in` keeps the `Exact` too: what it counted is the run's.
- `Dapp::apply` with a shred's words applies the transaction and then runs `Exact::at_shred_end` (the words are decoded only when a
  mark is open and an `Exact` is held); `Applied` counts what that one call added (`tests/dapp.rs`).
- The exact settling only sets marks `Risex` raised; it never invents one, and sets state through the state's own setters,
  so what was touched is reported.

## Limits

- **The pending side settles a mark only from the words of the shred that raised it.** A mark raised while a block is
  applied from receipts (a catch-up, or the block after a rollback) stays marked in the pending state, and the sealed
  side, which reads the node at every block, settles it: a start with books missing leaves the pending state unknown for
  every account touched before the run follows shreds. A sealed read that fails after its retries leaves the marks and
  counts them. A lost book itself, and history replays (the log holds no storage), are not covered
  (`docs/audit/2026-11-exact-from-storage.md`).
- The reducer and the exact settling are proven in `bin/risex-indexer/tests`, `bin/risex-audit` and `risex-state`; the
  inline tests of `exact.rs`, `tests/dapp.rs` (`Risex` as a `Dapp`) and `tests/history_*.rs` live here.
