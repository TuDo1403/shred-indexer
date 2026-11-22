# risex-import: design

`risex-import` reads the reducer's whole state out of the contracts' raw storage at one block. It was
`bin/risex-audit`'s `import.rs` and the import half of `bootstrap.rs`, and moved here so the indexer can
import a state itself (`risex-audit` already depends on `risex-indexer`, so the indexer could not link it
there). The `bootstrap` command stays in `risex-audit` and is now a thin caller.

## Boundaries

- **Depends on** `alloy` (providers, HTTP, JSON-RPC batches), `eyre`, `futures-util`, `tokio`, `tracing`,
  `url`, `serde` (the report), `risex-config` (`Emitters`), `risex-layout` (where each field lives and how a
  stored struct decodes) and `risex-state` (the state it builds).
- **Used by** `bin/risex-audit` (the `bootstrap`, `replay` and `verify` commands, which re-export
  `import`, `bootstrap::{BootstrapCtx, ImportReport, import_state}` and the namespace constants under their old
  paths) and `bin/risex-indexer` (`run --import`, `import.rs`), which also reads the relayers file through
  `state::read_relayers`.
- **Never traces.** It calls `eth_getStorageAt` only; `debug_traceTransaction` stays in `risex-audit`.
- **Threads.** `RpcStorage::words` is a synchronous trait method that blocks its thread with
  `block_in_place`, so it needs a multi-thread tokio runtime.
- **Features:** none.

## Modules

| File | Responsibility |
|---|---|
| `src/import.rs` | `Storage` (the one trait the importer reads through), `RpcStorage` (batches of 100, 32 in flight), `MapStorage`, `retry`; `import_book`, `import_oracle`, `import_gaps`. |
| `src/state.rs` | `import_state`: every field of `State` at the storage's block; `ImportReport`; `Patient`, which retries a failed read for up to an hour. |
| `src/ns.rs` | The ten storage namespace names, `key` and `signed`. |

## Limits

- Relayer fee tiers are keyed by address and storage cannot list them: only the addresses given in
  `BootstrapCtx::relayers` are read.
- Positions are found by the second position word of every (market, user): 54 markets by about 25,000 users
  is about 1.35 million reads, and about 13,500 of the import's 30,400 requests (docs/audit/2026-11-bootstrap-shadow.md).
- The import takes 259 to 1,308 s measured, set by how fast the archive node answers a batch.
