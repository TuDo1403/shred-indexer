# Requests from c-bootstrap (`risex-import`, `risex-layout`, `risex-config`), round 1

1. **`bin/risex-audit/src/verify/limits.rs:223` (c-verify): list the token set with `risex_layout::locate::address_set_values`**
   and ask whether the token is in it, then delete `address_set_contains` (about 35 lines in `locate.rs`) and its tests
   in `risex-layout/tests/limits.rs`. The import enumerates the set (`address_set_values`: the root word and the two after
   it in one call, the rest of a large set in a second) and refuses a listed token the config lacks; the verifier's
   `contains` is the one remaining user. The same function at `:181` ignores the `bool` of `set_manager_balance` (the
   import now fails on it): `ensure!` it. Findings I4, M5; the phase-1 ledger's L389.
   **Done** (993164e3, 5eb4b962): the seeder records a refused manager balance as the transaction's error; the set is listed with
   `address_set_values`, `address_set_contains` and its tests are gone.
2. **`bin/risex-audit/src/verify/seed.rs` (c-verify): read positions, gaps and balances through
   `risex_layout::fields::Slots`** (`position`, `position_funding`, `gaps`, `balance`, `market`), which the import
   and `risex-dapp` read by. The seeder builds its own paths for most fields. Finding I10 (b); c-verify request 6.
   **Done** (f5fcc324, 6c282878): `Slots::account` is public and `Slots::market_member` added; the seeder takes its position, gap, balance, market config and open interest locations from `Slots`.
3. **`bin/risex-audit` (c-verify): take the backward naming of a slot out of `risex-layout`**: `layout::{name, walk,
   land, changed_members, Named, Member}`, `roots::{Path, Hop, HopKind, PLAIN, MAX_OFFSET, Roots::containing}` and the
   `Display for Path` are used by `resolve.rs`, `collect.rs` and the audit's tests only, about 300 of the crate's
   source lines. Move them to `resolve.rs` with `bin/risex-audit/tests/layout.rs` (the toy layout tests of `name`), so
   that `cargo nextest -p risex-layout` runs them no more and no less than the audit does. `risex-layout` keeps the
   forward walk, the decoders, `Slots` and the namespaces. Not done here: the destination is the audit's. Finding M9, M12.
   **Done** (d35fd2ce): moved with `Move: yes`, after d2de1b7d made the records and lookups it reads public and `containing` a
   free function; `123cb92b` and `1d5c9f5e` tidy the `use` and the doc. `trace.rs` takes `MAX_OFFSET` from `resolve.rs`.
4. **`bin/risex-indexer/src/backfill.rs:259`, `main.rs:436`, `bin/risex-audit/src/log.rs:74` and their tests
   (c-engine, c-verify): call `Version::meta` and not `Versions::meta`.** `Versions::meta(&self, version, chain_id)` does
   not use `self`; it belongs on `Version` (`risex-config/src/versions.rs`), which then takes `chain_id`. Nit of the review.
   **Done** (6000293d): `Version::meta(&self, chain_id)`; the backfill, the indexer's run, `log pack` and their tests call it.
5. **`Cargo.toml` (the workspace root): version `eyre`, `toml`, `tracing`, `url` and `futures-util` once, in
   `[workspace.dependencies]`.** `risex-import`, `risex-layout` and `risex-config` carry their own. Nit of the review.
   **Done** (`d1ee3cb0`): the five are in `[workspace.dependencies]` and the eleven crates that named one take it with `workspace = true`;
   `Cargo.lock` does not change.
6. **`scripts/sync-layout.sh`: write the release tag as the first word of `audit/layout/SOURCE`.** `Layout::source()` is that
   word and `config/versions.toml`'s `layout` names it; the script writes `git rev-parse HEAD` unless it is given a label
   (`v0.1.31 (2b7ec7d84)` today), and a hash would not match any entry. Say so in its usage text. Finding I2.
   **Done** (`ab7ff1d1`): without a label the script writes `<tag> (<short hash>)` of the tag at the contracts' HEAD and fails before writing when none points there; the usage says SOURCE's first word is the tag.
7. **`docs/operations.md` (the contract-release section): at a release, regenerate the layout and name its tag.** An
   import (`run --import` and `risex-audit bootstrap`) is refused unless the block's `[[version]]` entry has `reducer = true`
   and a `layout` that is the tag in `audit/layout/SOURCE`, and every tracked proxy runs an implementation the entry lists.
   So a release is a new `[[version]]` with its implementations and `layout = "<the new SOURCE tag>"`, written with the
   regenerated `layout.json`; a release the layout does not read (a storage change) must not name the old tag. Also:
   `risex-audit bootstrap` takes `--versions` (default `config/versions.toml`). Finding I2.
   **Done** (`ffa25c43`): section 14 names the tag, the entry's fields, `--versions` and the re-label check below.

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

## Round 2

From the second review of the group (R2-M5, concerns 3 and 4, the gaps of request 7).

R1. **`bin/risex-indexer/tests/import.rs:170-220`: delete
    `an_import_refuses_an_implementation_the_versions_file_does_not_list`, `at_v0_1_31` and `IMPLEMENTATION_SLOT`.**
    `risex-import/tests/guard.rs` (`a_proxy_that_runs_an_unlisted_implementation_is_refused`) tests the same with the
    same fixture. Then `risex_import::guard::check_implementations` can be `pub(crate)`: that test is its only outside
    user, and `check_import_block` runs it. Finding R2-M5.
    **Done** (`b1d9f8de`, `06c60430`): the indexer's copy, `at_v0_1_31` and its slot constant are gone; `check_implementations` is `pub(crate)`.
R2. **`bin/risex-audit/src/bootstrap.rs:31-34` and `bin/risex-indexer/src/import.rs:128-129`: make
    `--versions` required like `--config`, or default it beside `--config`** (`config.with_file_name("versions.toml")`).
    It defaults to a path relative to the working directory while every other file argument is required, and
    `scripts/live-compare.sh:270,276` passes the others and relies on the directory. Say in the argument's doc, and in
    `ImportFiles.versions`, that the import is refused unless the block's entry names the layout. Concern 3 of the review.
R3. **`crates/risex/risex-dapp/src/exact.rs:86-97` and the run that loads it (the dapp's owner): tie the exact settling's
    layout to the block's version.** The live run places slots by the same layout files, and nothing compares that layout
    with the block's version. After a release that moves storage the import refuses (the guard) while the run sets fields
    from the wrong words. Compare `layout.source()` with `versions.at(block).layout` where the run starts and where it
    crosses a version boundary, and refuse exact settling (or stop) when they differ. Concern 4 of the review.
R4. **`docs/audit/bootstrap-fields.md:30,33` (docs): market ids are `PerpsMarket.marketCount`, and the levels with pending
    segments come from `dirtyHeadHeap.keys`.** The file says the ids are counted from events or probed, and that a level
    with pending segments and no order is only checked by count; `risex-import/src/state.rs:1` points readers at it, and
    the import now reads the count and the heap's keys (rounds 1 and 2 of the books). Finding R2-M6 (c).
   **Done** (`9722c121`): the two rows of "Enumeration sources" say `PerpsMarket.marketCount` and `dirtyHeadHeap.keys`.

**Addition to request 7** (`docs/operations.md`): after a layout regeneration every `[[version]]` entry whose `layout` still
names the old tag refuses imports at its blocks (the stored proofs at 26,946,952 and 27,065,178 included) until someone
confirms that the new layout reads that range and re-labels the entry, as was done for v0.1.30. Say so, with the check to
make (a fresh import at a block of the range against the stored one: `different {}`). Concern 4 of the review.
   **Done** (`ffa25c43`): section 14, "Re-label the older entries".
