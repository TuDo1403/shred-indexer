# Requests from c-verify (`bin/risex-audit`, `risex-gate`, `risex-testkit`, `scripts/`), round 1

1. **`crates/rise/rise-source` (c-ingest): delete `Shred::state_changes`, `AccountChange` (make it private) and
   `ShredNoState`.** `risex-audit shreds check` no longer reads either: it reads the frame as `Frame<ShredRaw>` and the
   words through `RawStorage::words` and `risex_dapp::shred_words` (f463cd4). The remaining users are in the crate
   itself and in literals: `rise-source/tests/damaged.rs` and `tests/shred_wire.rs` (they compare the two decoders),
   `benches/shred_parse.rs`, `rise-order/tests/common/mod.rs`, `bin/risex-indexer/tests/trust_model.rs` and
   `risex-testkit/src/lib.rs:144` (`state_changes: Default::default()`, which the testkit's owner then drops). When
   `ShredNoState` goes the stream's Skip path reads `ShredRaw` and drops the slice, which changes
   `parse_frames`' counts: `crates/dev/risex-gate/src/lib.rs` (`Frame<ShredNoState>`, one line) follows in the same
   change, and the gate's table shows the move. Not done here: it changes the live stream's parse and the equivalence
   tests of the group that owns them. Finding I4 of c-verify, c-ingest's request 1.
   **Done in round 2** (30a0ae0), by ruling; `parse_frames` reads `Frame<ShredRaw>`.
2. **`crates/rise/rise-engine` (c-engine): name `BATCH = 32` and `one_worker()` once.** `bin/risex-indexer/src/plugins.rs:27,67` and
   `crates/dev/risex-gate/src/host.rs:17-30` each have them; the gate cannot depend on the binary. Put them in
   `rise_engine::host` (the default batch and the one-worker `SlotOptions`) and both use them. From c-engine's request 3.
   **Done** (3cb61a4e): `rise_engine::host::BATCH` and `one_worker()`; `plugins.rs` and the gate's `host.rs` take them.
3. **`crates/rise/rise-engine/src/replay.rs:110-148` (c-engine): a function for one block of the replay loop that the gate's
   `host_shred` can call.** `crates/dev/risex-gate/src/host.rs:110-136` copies the loop, so the case can drift from what it
   claims to measure. Finding M10.
   **Done** (9aec6a48): `rise_engine::replay::replay_block` is the replay's step, which `run_from` and `host_shred` call (+0.04 % instructions).
4. **`crates/risex/risex-state` (c-reducer): `State::isolated_unknown()` (a public read of the set) and a listing of the
   oracle's market ids.** `diff-snapshots` (`bin/risex-audit/src/statediff.rs:441-451`) compares the oracle only up to the highest
   perps market id and does not compare `isolated_unknown`; both need to be read from outside the crate. Finding M6.
   **Done** (2314126b): `diff_states` compares the oracle up to the largest market either side holds and the unknown Isolated pairs of both sides (`isolatedUnknown`, area `position`).
5. **`scripts/check-file-length.sh` (c-verify, after c-reducer's split): drop `reduce.rs` from `ALLOW`.** The ledger's
   request from c-reducer's review. **Done** by c-reducer's split (`b48881f8`): `reduce.rs` is 423 lines, `ALLOW` is empty and the self-test
   lists a throwaway file in a copy of the script.
6. **`crates/risex/risex-import` and `crates/risex/risex-layout` (c-bootstrap): take the tests that `bin/risex-audit/tests`
   holds for them** (`import.rs`, `bootstrap.rs`'s `import_state`, most of `layout.rs` and `locate.rs`), and the namespace
   constants of `risex-layout::fields` (`:13-15`) and `risex-import::ns` become one. Then the audit's re-exports
   (`lib.rs:6,13`, `resolve.rs:4-7`) become private `use` items. `risex-layout/src/fields.rs:4` says the paths are those
   `verify` reads; `verify/seed.rs` still builds its own for most fields (position: `Slots::position` is used by `replay`
   now). Findings I8, R2, R3.
7. **`.github/workflows` (CI):** `ci.yml:95` says the gate has "ten cases" and it has 18; `gungraun-runner 0.20.0` is
   hard-coded in `ci.yml:113` and `gate-calibrate.yml:22` and `gate-local.sh` reads it from `Cargo.lock` (do the same);
   `scripts/check-metrics.sh` and `scripts/check-file-length.sh --self-test` (both have self-tests since this round) are
   run nowhere. Finding R1.
   **Done** (`4a8e589c`): the comment says eighteen (`risex_gate::CASES`, `tests/cases.rs:16`); the gate and `gate-calibrate` install the runner at the version `Cargo.lock` holds; `ci.yml` runs `check-file-length.sh --self-test` and `check-metrics.sh` with its self-test. Proven only by a CI run after a push.
8. **`host_shred`'s thresholds (`gate-thresholds.json`) need one `gate-calibrate` run on the CI runner.** The local gate runs
   arm64 under Valgrind 3.24 and its counts are not comparable with CI's x86_64 (`gate-local.sh`), so the provisional entries
   (`feed_write`, `feed_read`, `host_shred`, the five extract cases) stay as they are. Findings M1 and the ledger's carried item.

# c-reducer round 1: what was done with the entry addressed to `risex-state`

4. **Done**: `State::isolated_unknowns()` lists the set (ascending) and `Oracle::market_ids()` lists the oracle's markets (any order).
   `statediff.rs` uses them: request 4 of `c-reducer.md`.
5. **Not done**: `reduce.rs` is 1,391 lines; the split is a later round. **Done** in that round (see request 5 above).

# c-bootstrap round 1: what was done with the entry addressed to `risex-import` and `risex-layout`

6. **Done** (ab27b06, e68f229): `import.rs` and `bootstrap.rs` (1,419 lines) moved to `risex-import/tests` and `locate.rs` (nine
   tests) to `risex-layout/tests`, each as a `Move: yes` commit that `scripts/check-move.sh` passes; the two tests of `locate.rs`
   that resolve a slot from a trace stay in `bin/risex-audit/tests/locate_resolve.rs`. The namespace constants are one set,
   `risex_layout::ns` (826d3ee). The audit's re-exports are gone (d43f1b6). **Not done**: `tests/layout.rs` stays with the audit:
   its toy tests are of `name`, the backward naming that request 3 of `c-bootstrap.md` moves to the audit. `verify/seed.rs` still
   builds its own paths: request 2 of `c-bootstrap.md`.
