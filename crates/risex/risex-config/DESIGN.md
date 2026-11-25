# risex-config: design

`risex-config` reads the indexer's two configuration files into checked values: the tracked contracts and
the collateral tokens' decimals from `config/mainnet.toml`, and which contracts version applies from which
block from `config/versions.toml` (`src/lib.rs`, module header). It deliberately does not read the chain,
does not parse command-line arguments, does not decide what a caller does with a block that no version
covers, and keeps nothing between calls: each loader returns a value or a `ConfigError`.

## Boundaries

- **Depends on** `alloy` (addresses, with `serde`), `serde`, `toml`, `thiserror`, and two workspace crates
  for one type each: `risex-state` for `state::Contracts` and `rise-log` for `Meta` (`Cargo.toml`).
- **Used by** the two binaries, `risex-indexer` and `risex-audit` (their `Cargo.toml` files). No library
  crate depends on it.
- **Features:** none.
- **I/O:** `Emitters::load`, `Versions::load` and `load_tokens` read one file each with
  `std::fs::read_to_string`. `Emitters::parse` and `Versions::parse` take the text and are pure; every other
  method is a pure read of the parsed value.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | `ConfigError`, and the re-exports |
| `src/emitters.rs` | `Emitters` (chain id and tracked contracts by address), `load_tokens`, the shared `read` and `in_file` helpers |
| `src/versions.rs` | `Version`, `Versions`: the entries of a versions file, lookup by block, the cut of a range at the boundaries, a segment's `Meta` |
| `tests/versions.rs` | Both files' rules, against inline text and against the shipped `config/` files |

## Key types and functions

- `Emitters`: the `chain_id` and the `[emitters]` table (`name = "0x…"`), held as `address -> name`.
  - `name(&Address) -> Option<&str>`: the per-log lookup; the map is keyed for it.
  - `address(name) -> Option<Address>`: a scan over the map.
  - `token_balance_slot(&Address) -> Option<u64>`: the slot of a token's balance mapping, from `[token_balances]`.
  - `is_token(&Address) -> bool`: whether the address is in `[tokens]`: a collateral token is tracked for its
    transfers, and a log of it that does not decode is not a cause to stop.
  - `addresses() -> Vec<Address>`: every tracked address, ascending, so the list is the same on every start.
  - `contracts() -> Result<Contracts, ConfigError>`: the eight contracts the reducer listens to, by their
    config names (`perps_manager`, `orders_manager`, `collateral_manager`, `fee_manager`, `funding`,
    `account_registry`, `oracle`, `stork`); a missing one is `MissingEmitter` naming it.
  - `empty()`: a set with no contracts, used by tests in `bin/risex-indexer/tests`.
- `load_tokens(path) -> HashMap<Address, u8>`: the `[tokens]` table, each collateral token's ERC-20
  decimals; empty when the file has no such table.
- `Version { from, contracts, reducer, tracked }`: one entry. It holds from `from` to the block before the
  next entry's `from`. `tracked` is ascending and without duplicates.
- `Versions`: the entries, oldest first.
  - `at(block) -> Option<&Version>`: the entry a block belongs to; `None` before the first entry.
  - `newest() -> &Version`: the last entry. It cannot fail, because `parse` refuses a file with no entry.
  - `split(from, to) -> Vec<(u64, u64, &Version)>`: the inclusive range cut at the boundaries; a part
    before the first entry is left out.
  - `meta(version, chain_id) -> rise_log::Meta`: the header of a log segment written for that version.
- `ConfigError`: `Read`, `File` (wraps another variant with the path), `Toml`, `DuplicateAddress`,
  `MissingEmitter`, `NoVersion`, `VersionOrder`.

## How it works

1. `Emitters::load` reads the file and calls `parse`. `parse` deserializes `chain_id`, `emitters`, the
   addresses of `[tokens]` and `[token_balances]`, then inserts each `(address, name)`; an address seen
   twice is `DuplicateAddress`.
2. `load_tokens` reads the same file again and deserializes only `[tokens]`.
3. `Versions::load` reads the versions file and calls `parse` with the `Emitters`. Each `[[version]]`
   entry must have `from`, `contracts` and `reducer`; unknown keys are refused (`deny_unknown_fields`).
   Entries must ascend strictly by `from`. An omitted `tracked` becomes `emitters.addresses()`; the list is
   then sorted and de-duplicated.
4. Callers ask `at`, `newest` or `split`. `bin/risex-indexer/src/backfill.rs` walks `split(from, to)` so
   that no segment crosses a boundary and no block outside every entry is fetched (`src/versions.rs`,
   module header).
5. Any error found in a file's text is wrapped by `in_file`, so the message begins `parsing <path>:`.

## Invariants

- **One address has one name.** `Emitters::parse` returns `DuplicateAddress` otherwise (`src/emitters.rs`).
- **A `Versions` value has at least one entry, strictly ascending by `from`.** `Versions::parse`
  (`src/versions.rs`); tests `load_refuses_an_empty_file`, `load_refuses_unsorted_entries` (which also
  covers two entries with the same `from`).
- **`tracked` has one order.** Sorted and de-duplicated in `parse`; `Emitters::addresses` sorts too. Test
  `an_omitted_tracked_list_is_the_emitters`.
- **`split` parts do not overlap, do not cross a boundary, and cover only blocks some entry covers.** Test
  `split_cuts_at_a_boundary`.
- **`newest()` equals `at(u64::MAX)`.** Test `newest_is_the_last_entry`.
- **The shipped versions file's `reducer = true` entries are labelled `risex_state::REDUCED_TAGS`, the first
  from block 26,616,862, and the newest entry is `risex_state::CONTRACTS_TAG`.** Test
  `the_reducer_entry_labels_are_the_store_tags`.
- **The live writer's `Meta` is the chain id, the store tag and the emitters' addresses.** Test
  `the_live_meta_is_unchanged`.
- **The shipped `config/mainnet.toml` names all eight reducer contracts.** Test
  `the_mainnet_config_names_all_eight_contracts`.

## Decisions

- **Two names for one address are rejected,** because a log could then be attributed to either
  (`src/emitters.rs`, doc of `parse`; `ConfigError::DuplicateAddress`).
- **The map is keyed by address, and lookup by name is a scan.** The per-log lookup is by address
  (`src/emitters.rs`, doc of `address`). Not done: a second map by name.
- **`contracts()` is the one lookup by name the callers share,** and a config that lacks a contract is an
  error naming it (`src/emitters.rs`). [`2026-11-refactor.md`](../../../docs/audit/2026-11-refactor.md),
  section 4, records that it replaced six lookups by string and that `newest()` replaced two
  `at(u64::MAX).expect` calls. The same section records the creation of this crate; why these types became
  a crate of their own rather than staying in the binary is not recorded.
- **Entries must ascend strictly,** because an overlap would make the version of a block depend on the
  order of the entries (`src/versions.rs`, doc of `parse`).
- **`tracked` is sorted,** because the list is part of a segment's identity (`src/versions.rs`, comment in
  `parse`; `src/emitters.rs`, doc of `addresses`).
- **A boundary exists only where the tracked list changes or a reducer could exist,** because the event
  log stores raw logs (`src/versions.rs`, module header). The shipped file therefore has two entries, not
  one per implementation upgrade; the research is
  [`2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md), section 2.
- **`Version.reducer` is kept** although only a test reads it: it ties the entry to the store tag and is
  documented in `config/versions.toml` (`2026-11-refactor.md`, section 7).
- **Token decimals are configuration,** because no event carries them (`config/mainnet.toml`, comment on
  `[tokens]`).

## Failure modes

The crate returns errors; it does not log and does not exit. Every loader is called at start-up by a
binary, which decides what to do with the error.

| What | Error (`Display`) |
|---|---|
| The file cannot be read | `Read`: `reading <path>: <io error>` |
| Not TOML, a missing key (`chain_id`, `emitters`, `from`, `contracts`, `reducer`), a bad address, an unknown key in a `[[version]]` entry | `File` wrapping `Toml`: `parsing <path>: <toml error>` |
| One address under two names | `File` wrapping `DuplicateAddress`: `<address> is listed twice, as …` |
| A versions file with no `[[version]]` | `File` wrapping `NoVersion`: `no [[version]] entry` |
| Entries not strictly ascending | `File` wrapping `VersionOrder`: `entry from <a> does not follow the one from <b>` |
| A reducer contract not named in `[emitters]` | `MissingEmitter`: ``the config names no `<name>` `` (test `a_config_without_a_contract_names_it`) |

`Emitters::parse` and `Versions::parse` return the inner variant without the path.

## Tests and proofs

- `tests/versions.rs` is the only test file. It proves the invariants listed above, three of them against
  the shipped `config/mainnet.toml` and `config/versions.toml`, so a change to either file that breaks the
  store tag, the upgrade block or the eight contract names fails the test.
- There are no benchmarks: nothing here is on a hot path except `Emitters::name`, a hash-map lookup.
- [`2026-11-backfill.md`](../../../docs/audit/2026-11-backfill.md): section 2 is the research behind the two
  entries (first deployment at block 7,345,352, the v0.1.30 upgrade at 26,616,862, and that no upgrade
  changed which address emits).

## Known limits

There is no `shortcut:` or `Diverges:` comment in this crate.

- **Only eight of the configured names are checked.** `contracts()` requires the eight reducer contracts;
  the other three names in the shipped file (`authorization`, `router`, `fallback_oracle`) are tracked by
  address only, so a misspelt name among them is not an error here.
- **The emitters file is not strict about unknown keys;** only a `[[version]]` entry is
  (`deny_unknown_fields` is on `Entry` in `src/versions.rs` and on nothing in `src/emitters.rs`).
- **The addresses are not checked against the chain.** `config/mainnet.toml` records how each was read, and
  marks `fallback_oracle` as inferred, not confirmed by a getter.
- **One reducer version.** The shipped file has one entry with `reducer = true`; the earlier range is
  labelled `pre-v0.1.30` because no deployment record names its implementations (`config/versions.toml`).
- **`load_tokens` reads the config file a second time** instead of sharing the parse with `Emitters::load`.
