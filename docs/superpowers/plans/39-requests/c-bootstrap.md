# Requests from c-bootstrap (`risex-import`, `risex-layout`, `risex-config`), round 1

1. **`bin/risex-audit/src/verify/limits.rs:223` (c-verify): list the token set with `risex_layout::locate::address_set_values`**
   and ask whether the token is in it, then delete `address_set_contains` (about 35 lines in `locate.rs`) and its tests
   in `risex-layout/tests/limits.rs`. The import enumerates the set (`address_set_values`: the root word and the two after
   it in one call, the rest of a large set in a second) and refuses a listed token the config lacks; the verifier's
   `contains` is the one remaining user. The same function at `:181` ignores the `bool` of `set_manager_balance` (the
   import now fails on it): `ensure!` it. Findings I4, M5; the phase-1 ledger's L389.
2. **`bin/risex-audit/src/verify/seed.rs` (c-verify): read positions, gaps and balances through
   `risex_layout::fields::Slots`** (`position`, `position_funding`, `gaps`, `balance`, `market`), which the import
   and `risex-dapp` read by. The seeder builds its own paths for most fields. Finding I10 (b); c-verify request 6.
3. **`bin/risex-audit` (c-verify): take the backward naming of a slot out of `risex-layout`**: `layout::{name, walk,
   land, changed_members, Named, Member}`, `roots::{Path, Hop, HopKind, PLAIN, MAX_OFFSET, Roots::containing}` and the
   `Display for Path` are used by `resolve.rs`, `collect.rs` and the audit's tests only, about 300 of the crate's
   source lines. Move them to `resolve.rs` with `bin/risex-audit/tests/layout.rs` (the toy layout tests of `name`), so
   that `cargo nextest -p risex-layout` runs them no more and no less than the audit does. `risex-layout` keeps the
   forward walk, the decoders, `Slots` and the namespaces. Not done here: the destination is the audit's. Finding M9, M12.
4. **`bin/risex-indexer/src/backfill.rs:259`, `main.rs:436`, `bin/risex-audit/src/log.rs:74` and their tests
   (c-engine, c-verify): call `Version::meta` and not `Versions::meta`.** `Versions::meta(&self, version, chain_id)` does
   not use `self`; it belongs on `Version` (`risex-config/src/versions.rs`), which then takes `chain_id`. Nit of the review.
5. **`Cargo.toml` (the workspace root): version `eyre`, `toml`, `tracing`, `url` and `futures-util` once, in
   `[workspace.dependencies]`.** `risex-import`, `risex-layout` and `risex-config` carry their own. Nit of the review.
6. **`scripts/sync-layout.sh`: write the release tag as the first word of `audit/layout/SOURCE`.** `Layout::source()` is that
   word and `config/versions.toml`'s `layout` names it; the script writes `git rev-parse HEAD` unless it is given a label
   (`v0.1.31 (2b7ec7d84)` today), and a hash would not match any entry. Say so in its usage text. Finding I2.
7. **`docs/operations.md` (the contract-release section): at a release, regenerate the layout and name its tag.** An
   import (`run --import` and `risex-audit bootstrap`) is refused unless the block's `[[version]]` entry has `reducer = true`
   and a `layout` that is the tag in `audit/layout/SOURCE`, and every tracked proxy runs an implementation the entry lists.
   So a release is a new `[[version]]` with its implementations and `layout = "<the new SOURCE tag>"`, written with the
   regenerated `layout.json`; a release the layout does not read (a storage change) must not name the old tag. Also:
   `risex-audit bootstrap` takes `--versions` (default `config/versions.toml`). Finding I2.

## Done in this round, in files outside the group, because the group's change needs them

These are call-site changes that the new signatures need; the owners should read them.

- **`bin/risex-audit/src/bootstrap.rs`**: `Patient::new` takes `BlockId::hash_canonical(header.hash)` (I1); the new
  `--versions` argument and the call to `risex_import::guard::check_import_block` before `import_state` (I2).
- **`bin/risex-indexer/src/import.rs`**: the same hash and the same guard; `check_implementations` and
  `IMPLEMENTATION_SLOT` moved into `risex-import/src/guard.rs` (the test in `bin/risex-indexer/tests/import.rs` imports
  it from there); `import_at_tip` lost its unused `config` parameter (its two callers in `main.rs` and `serve_cmd.rs`
  follow), as the token decimals come from `Emitters`.
- **`bin/risex-audit/src/replay.rs`, `replay/margin.rs`, `replay/projection.rs`**: `RpcStorage::new` takes a `BlockId`
  (`BlockId::number(block)`: a replay reads finalized archive blocks, which a reorg does not move); `import_book`,
  `import_gaps` and `import_addresses` became `book_headers` + `import_books`, `import_gaps(.., &Slots, market,
  users)` and `emitters.contracts()`.
- **`bin/risex-audit/src/ctx.rs`, the audit's `use` lines and tests**: `risex_layout::ns` and `decode::signed` in place of
  `risex_import::ns`; the layout, locate, decode and import re-exports of `lib.rs` and `resolve.rs` are gone and each user
  names `risex_layout` or `risex_import` (c-verify request 6).
- **`load_tokens` is gone** (`Emitters::token_decimals()`, `Emitters::token_balance_slots()`): its callers in
  `bin/risex-audit/src/{replay,verify}.rs` and the tests of both binaries.
