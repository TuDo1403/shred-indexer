# risex-layout: design

`risex-layout` says where the contracts keep each field in storage. It was the storage-layout half of
`risex-audit` and moved here so the indexer can place a field's slot too (the exact-from-storage plan), with
no network and no I/O beyond reading the two files.

## Boundaries

- **Depends on** `alloy` primitives, `eyre`, `serde`, `serde_json`, `toml` and `risex-state` (the decoders
  build `Position`, `Gaps`, `Market` and the other stored structs). Dev-dependency: `risex-config`, for the
  token list a test reads.
- **Used by** `bin/risex-audit`, which re-exports `layout`, `locate` and `decode` under their old paths and
  keeps the trace-driven unwinding of a slot (`resolve`).
- **Features:** none.

## Modules

| File | Responsibility |
|---|---|
| `src/roots.rs` | `Roots` (namespace root slots from `audit/roots.toml`), `Path` and `Hop`, `MAX_OFFSET` |
| `src/layout.rs` | `Layout` (forge's storage layout), `name` (a resolved `Path` to the members in its slot) |
| `src/locate.rs` | `locate`: the forward walk from a field's path to its slot, byte offset and width; `extract`; `token_balance_slot` |
| `src/decode.rs` | The stored structs from their words (position, gaps, market, fee tier, funding, balance, a token's balance) |
| `src/fields.rs` | `Slots`: the slots of a position, an account's gaps, a collateral balance and a market's open interest |

## Limits

A field the layout files do not reach is `None`, never a guess. The paths in `fields.rs` are copies of the ones
`verify/seed.rs` and `import_gaps` use; `tests/fields.rs` holds them to the slots the recorded `verify`
fixtures read.
