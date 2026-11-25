# risex-layout: design

Says where the contracts keep each field in storage, so the indexer, the importer and the audit tool can place a
field's slot with no network and no I/O beyond reading the two files (`audit/roots.toml`, forge's layout JSON).
Depends on `alloy` primitives, `serde_json`, `toml` and `risex-state` (the decoders build `Position`, `Gaps`,
`Market` and the other stored structs); `risex-config` is a dev-dependency, for the token list a test reads. Used by
`risex-import`, `risex-dapp` (the exact settling) and `bin/risex-audit`, which re-exports `layout`, `locate` and
`decode` and keeps the trace-driven unwinding of a slot (`resolve`).

| File | Responsibility |
|---|---|
| `src/roots.rs` | `Roots` (namespace root slots from `audit/roots.toml`), `Path` and `Hop`, `MAX_OFFSET` |
| `src/layout.rs` | `Layout` (forge's storage layout), `name` (a resolved `Path` to the members in its slot) |
| `src/locate.rs` | `locate`: the forward walk from a field's path to its slot, byte offset and width; `extract`; `token_balance_slot` |
| `src/decode.rs` | The stored structs from their words (position, gaps, market, fee tier, funding, balance, a token's balance) |
| `src/fields.rs` | `Slots`: the slots of a position, an account's gaps, a collateral balance and a market's open interest |

A field the layout files do not reach is `None`, never a guess. The paths in `fields.rs` are copies of the ones
`verify/seed.rs` and `import_gaps` use; `tests/fields.rs` holds them to the slots the recorded `verify` fixtures read.
