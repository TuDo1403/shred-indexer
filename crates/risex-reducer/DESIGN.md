# risex-reducer: design

`risex-reducer` is the step both binaries run over a transaction: `Reducer` puts a `State` behind
`risex_order::Apply`, applies each transaction's logs and keeps capped rows of what went wrong; `Exact` settles
the marks the reducer raised from the storage words a shred lists. `write_jsonl` writes those rows. It was part
of `bin/risex-indexer`; it is a library so that `bin/risex-audit` can run the same reducer over recorded data
without linking the service (`cargo tree -p risex-audit -e normal` lists no `risex-indexer`). The code moved
unchanged (`docs/audit/2026-11-structure.md`).

## Boundaries

- **Depends on** `alloy` primitives, `eyre`, `serde`, `serde_json`, `tracing`, `risex-layout`, `risex-order`,
  `risex-source` (types only, its features off), `risex-state` (`Cargo.toml`).
- **Must not depend on** a binary, on `risex-audit`, on `risex-monitor`, or on anything that starts a thread,
  reads a clock or opens a socket. The files it touches are the one `write_jsonl` is given and, in `Exact::load`, the roots and the layout it is handed.
- **Used by** `bin/risex-indexer`, which re-exports `reducer`, `exact` and `write_jsonl` under their old
  paths (`src/lib.rs`), and `bin/risex-audit` (`replay`, `shadow`, `statediff`, `views`, `shreds/checking`).

## Modules

| File | Responsibility |
|---|---|
| `src/reducer.rs` | `Reducer`: a `State` behind `risex_order::Apply`, with capped rows of errors, undecodable logs and inexact reports, and the list of opened markets. |
| `src/exact.rs` | `Exact`: sets the marks the reducer raised from storage words (`patch`, `at_shred_end`, `wanted`), `shred_words`, the `Words` map. |
| `src/jsonl.rs` | `write_jsonl`: rows to a JSON-lines file, replacing it. |

## Invariants (carried over from `bin/risex-indexer/DESIGN.md`)

- Error, undecodable and inexact rows are capped at `ROWS_KEPT` while the counts go on
  (`tests/run.rs::error_rows_are_capped` in `bin/risex-indexer`).
- A rollback's copy of a reducer keeps the old state's reporting setting.
- The exact settling only sets marks the reducer raised; it never invents one.

## Failure modes and limits

The failure modes are those of the reducer and the exact settling in `bin/risex-indexer/DESIGN.md`; none is new.
The tests that prove the reducer are in `bin/risex-indexer/tests`, `bin/risex-audit` and `risex-state`: the
inline tests of `exact.rs` are the only ones that moved with the code.
