# risex-config: design

Reads the indexer's two configuration files into checked values: the tracked contracts, the collateral
tokens' decimals and balance slots, the spot tokens' decimals (`config/mainnet.toml`), and which contracts version applies from which
block (`config/versions.toml`). It does not read the chain, parse arguments, or decide what a caller does with
a block no version covers. Each loader returns a value or a `ConfigError`; the crate logs nothing and keeps
nothing. `Emitters::load` and `Versions::load` each read one file; every other method is pure.

## Files

| File | Responsibility |
|---|---|
| `src/lib.rs` | `ConfigError` and the re-exports |
| `src/emitters.rs` | `Emitters` (chain id, tracked contracts by address, tokens with their decimals, balance slots; `fits`: whether a state was imported under it), the `read` and `in_file` helpers |
| `src/versions.rs` | `DEFAULT_VERSIONS`, `Version`, `Versions`: lookup by block, `split` of a range at the boundaries, a segment's `Meta`, the expected proxy implementations |
| `tests/versions.rs`, `fits.rs` | Both rules, over inline text and over the shipped `config/` files; what `fits` names |

Uses `risex-state` for `Contracts` and `State` (for `fits`) and `rise-log` for `Meta`; the layout and import crates and both binaries use it.

## Invariants

- **One address has one name** (`DuplicateAddress`): a log could otherwise be attributed to either.
- **A `Versions` value has at least one entry, strictly ascending by `from`**: an overlap would make a block's
  version depend on the order of the entries, and `newest()` could fail. `newest()` equals `at(u64::MAX)`.
- **`tracked` has one order** (sorted, de-duplicated; `Emitters::addresses` sorts too): the list is part of a
  segment's identity, so a log written for it is recognised as the same on every start.
- **`split` parts do not overlap, do not cross a boundary and cover only blocks some entry covers.**
- **The shipped files agree with the reducer**: the `reducer = true` entries are labelled
  `risex_state::REDUCED_TAGS`, the first from block 26,616,862, and the newest is `CONTRACTS_TAG`; the live
  writer's `Meta` is the chain id, the newest tag and the emitters' addresses; `config/mainnet.toml` names all
  eleven contracts `contracts()` asks for, tracks the limit keeper and USDC.e, and gives every token a balance
  slot (`tests/versions.rs`).

## Decisions and limits

- **`contracts()` is the lookup by name the callers share**, and a config missing one of the eleven (`perps_manager`,
  `orders_manager`, `collateral_manager`, `collateral_limit_keeper`, `fee_manager`, `funding`, `account_registry`,
  `oracle`, `stork`, `spot_manager`, `token_manager`) is `MissingEmitter` naming it. The other names in the file (`authorization`, `router`,
  `fallback_oracle`, `usdc_e`) are tracked by address only, so a misspelt one is not an error here. `fits` keeps its own
  list of the eleven names, for its messages, tied by `a_state_imported_under_a_config_fits_it`.
- **The map is keyed by address; lookup by name is a scan.** The per-log lookup is by address.
- **A boundary exists only where the tracked list changes or a reducer could exist**, because the event log
  stores raw logs. The shipped file has five entries (`pre-v0.1.30`, `v0.1.30`, `v0.1.31`, `v0.1.32`, `v0.1.33`), not one per
  implementation upgrade: no upgrade before v0.1.30 changed which address emits
  (`docs/audit/2026-11-backfill.md`, section 2). The backfill walks `split` so no segment crosses a boundary and
  no block outside every entry is fetched.
- **`implementations` lists, per proxy, what it runs in each range**, and at an entry's first block
  `known_implementation` also accepts the entry before: that block holds the `Upgraded` logs that open the
  release. Later in the range a proxy back on the old release is not expected. An upgrade to an unlisted
  implementation stops a live run (`docs/audit/2026-11-release-v0.1.31.md`, section 1).
- **`Version.reducer` and `Version.layout` say where an import is supported**: a reducer entry names the layout
  (`audit/layout/SOURCE`) that reads its storage, and `risex-import` refuses a block of any other entry or one
  whose layout is not the loaded one. The v0.1.33 layout reads the releases before it: every addition was unused storage.
- **Token decimals and balance slots are configuration**, because no event carries the decimals and no layout
  file holds a token's storage. A token listed on chain and not in `[tokens]` needs a config release and a state
  imported under it, and one the spot ledger lists needs `[spot_tokens]` the same way (`Emitters::fits`; a start refuses another; `log/open.rxl` is sealed first), or the run stops with `UnknownTokenDecimals`.
- **A `[[version]]` entry refuses unknown keys; the emitters file does not.**
- **The addresses are not checked against the chain.** `config/mainnet.toml` records how each was read, and marks
  `fallback_oracle` as inferred, not confirmed by a getter. The range before v0.1.30 is labelled `pre-v0.1.30`
  because no deployment record names its implementations.
