# risex-layout: design

Says where the contracts keep each field in storage, so the indexer, the importer and the audit tool can place a
field's slot with no network and no I/O beyond reading the two files (`audit/roots.toml`, forge's layout JSON).
Depends on `alloy` primitives, `serde_json`, `toml` and `risex-state` (the decoders build `Position`, `Gaps`,
`Market` and the other stored structs); `risex-config` is a dev-dependency, for the token list a test reads. Used by
`risex-import`, `risex-dapp` (the exact settling), `bin/risex-indexer` (the import's files) and `bin/risex-audit`,
which also keeps the backward naming of a slot: the trace-driven unwinding (`resolve`), its path types and `name`, built on
the public records of `layout.rs` and `Roots::root_at_or_below`.

| File | Responsibility |
|---|---|
| `src/roots.rs` | `Roots` (namespace root slots from `audit/roots.toml`: `root`, and `root_at_or_below` for the audit's unwinding) |
| `src/layout.rs` | `Layout` (forge's storage layout) and the records and lookups the forward walk reads (`RawType`, `RawMember`, `ty`, `bytes`, `slots`, `key_fits`), public so that the audit's `name` can read them |
| `src/locate.rs` | `locate`: the forward walk from a field's path to its slot, byte offset and width; `extract`; `token_balance_slot`; the address sets (`address_set_values`: the values and whether the set is in large mode) |
| `src/ns.rs` | The namespaces of the contracts' structs, and `key`, a mapping key as a step |
| `src/decode.rs` | The stored structs from their words (position, gaps, market, fee tier, funding, balance, a token's balance) |
| `src/fields.rs` | `Slots`: the slots of a position, an account's gaps, a collateral balance and a market's config and open interest; `account` and `market_member` give one member's `Location` below an account or a market |

A field the layout files do not reach is `None`, never a guess. The importer, `risex-dapp` and the audit's seeder read these
fields by `fields.rs`; `tests/fields.rs` holds the paths to the slots the recorded `verify` fixtures read. `Layout::source` is the
first word of the `SOURCE` file beside the JSON, the release the layout was generated from: `versions.toml` names it.
