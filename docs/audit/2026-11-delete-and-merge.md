# Delete and merge (convergence phase 3)

Plan: `docs/superpowers/plans/2026-11-18-risex-indexer-31-delete-and-merge.md`. Base: `origin/main` at `2e79f2e`. No behaviour change was
intended and none was measured; this document says what was removed, what was merged and what was not checked.

## 1. Line totals

| Count | Before (`origin/main`) | After | Change |
|---|---|---|---|
| Counted source (`crates/*/src`, `bin/*/src`; `scripts/check-loc.sh`) | 30,882 | 30,934 | +52 |
| All `*.rs` in the workspace plus `benches/state-update` (`git ls-files '*.rs' \| xargs wc -l`) | 61,619 | 61,124 | -495 |

The counted total rose because of the test kit (`crates/risex-testkit/src`, +172 lines, with `Lines-Added: 172 ...` in its commit) and
because Task 5 added constants (below). Without the kit the counted total fell by 120. The lines the kit replaced are in `tests/` and
`benches/`, which the script does not count (412 removed in that commit, 362 net of what the tests gained).

Counted-source change per commit:

| Commit | Task | Counted | All `*.rs` |
|---|---|---|---|
| `802722b` | 1 gate allowance | 0 | +1 |
| `de363a1` | 2 dead code | -5 | -5 |
| `dc219b8` | 3 one frame parser | -58 | -114 |
| `d99c898` | 4 chain files loaded once | -12 | -12 |
| `a96787f` | 5 name constants | +10 | +21 |
| `63aa91d` | 6 indexer test helpers | 0 | -137 |
| `ca96874` | 6 state test helpers | 0 | -8 |
| `17447bc` | 7 test kit | +117 (the gate lost 61 of its own) | -245 |
| `90c2a81` | 8 old names | 0 | +4 |

**Deviation.** The plan says every commit but the kit's lowers or keeps the counted total. `a96787f` (Task 5) raised it by 10: three
documented constants cost more lines than the literals they replaced (the code is one `const` each, plus a doc line, plus the `crate::`
paths that rustfmt wrapped). It carries no `Lines-Added` trailer; the range as a whole is covered by the kit's trailer, so
`scripts/check-loc.sh origin/main` passes. History is not rewritten, so the commit stays as it is.

## 2. What each task removed

1. **Gate tolerances.** Ten runs of `alloc-count` on `origin/main`: `sweep` spread 0.92 %, `reduce_all` 0.029 %, `monitor_replay` 0.0049 %, the
   others 0. Four times the `monitor_replay` spread rounds up to 0.02, the value already in `scripts/gate-thresholds.json`, and no other slack was
   too small, so the file is unchanged (ruling). The flat 1 % allowance in `crates/risex-gate/tests/cases.rs` became 6 %, the widest slack in the
   file (`sweep`). The test passed 40 stress runs; `scripts/check-gate.sh --self-test` passes.
2. **Dead code.** `Follower::pending_mut` (no reference by Serena or `rg`); the `fixture` feature on `risex-history`'s dev-dependency, which was
   then an exact repeat of its normal dependency and was removed whole; `sync_dir` in `risex-store` lost `pub`. The `fixture` feature itself stays
   (`risex-store` uses it).
3. **One frame parser.** `Frame`, `Params`, `ShredNoState`, `ShredRaw` and `present` moved from `shred/stream.rs` to the end of `shred/wire.rs`
   (add-only there), exported `#[doc(hidden)]` as `risex_source::shred::wire`; the gate and the `shred_parse` bench lost their copies and the gate
   lost its `serde` dependency. The old copies differed (`error` and `params` were `Option`, so a frame without `params` parsed as `None`; a shorter
   quantity error). Every recorded frame has `params`, and `alloc-count` is identical for `parse_frames` (2,177 allocations, 510,261 bytes) and
   `orderer` (13,755; 1,708,760).
4. **Chain files loaded once.** `replay` and `bootstrap` used what `ChainArgs::load` returned instead of loading the roots and the layout again.
   `shreds check` loads them once; its second load is `Exact::load`, which owns its copies. A `from_parts` constructor would not be shorter than that
   one line, so it was left (ruling).
5. **Names in one place.** `risex_log::SEGMENTS_DIR`, `risex_log::OPEN_FILE`, `risex_index::INDEX_DIR`; two tests pin the values
   (`the_names_on_disk_are_fixed`, `the_index_directory_name_is_fixed`). The plan asked for them; they are the only added test names besides the
   renames.
6. **Test helpers inside one crate** (section 3).
7. **Test kit** (section 3). The dev-dependency cycle was proven first: one function, `replay_fixture`, used by `risex-views`'s and
   `risex-state`'s tests, compiled and ran with no type mismatch (395 tests of those two crates passed). It also removed the dev-dependencies that
   nothing used any more (`risex-log` in `risex-state`, `risex-views`, `risex-order` and the gate).
8. **Old names.** "step B" and "step C" are "the exact recheck" and "the wake filter" in the code, bench ids (`total/wake`, `ticks/recheck`,
   `ticks/wake`) and the `state-update` labels (`this-indexer-recheck`, `this-indexer-wake`). No chart script and no committed result read the old
   ids. The executable is `shred-indexer` through `[[bin]]`; the package, the library and `-p risex-indexer` keep their names. Test renames:

   | Old | New |
   |---|---|
   | `a_small_move_wakes_fewer_accounts_than_step_b_rechecks` | `a_small_move_wakes_fewer_accounts_than_are_rechecked` |
   | `step_c_equals_step_b_and_the_verdicts_on_random_populations` | `the_wake_filter_equals_the_recheck_and_the_verdicts_on_random_populations` |
   | `step_c_equals_step_b_and_the_verdicts_on_20000_random_populations` | `the_wake_filter_equals_the_recheck_and_the_verdicts_on_20000_random_populations` |

## 3. Merged helpers and the differences kept

Test names: 1,022 on `origin/main`, 1,024 on head (a static comparison of the `#[test]` and `#[tokio::test]` functions at both commits): the three
renames above and the two pinning tests of Task 5.

**Indexer tests** (`bin/risex-indexer/tests/common/mod.rs`): `lines`, `written`, `env`, `SlowBook`, `monitor_options`.

- `SlowBook`: `monitor_split`'s copy waited a fixed 3 s; the shared one holds the delay, so `monitor_split` passes `Duration::from_secs(3)`.
- `monitor_options()` is one shard, wake on, batch 1, queues 1,024 and 65,536, no output. `monitor.rs` and `monitor_split.rs` override
  `queue: 64`, `shard_queue: 1_024` and `out`; `monitor_shards.rs` overrides `shard_queue: 4_096` and `shards`; `monitor_batch.rs` the batch;
  `monitor_log.rs` shards, wake and batch.
- `monitor.rs`: `state()` is common's plus `register(BOB, 10)`; `options` is common's with `on_error: Continue` and its monitor argument;
  `run_over` writes its own snapshot (it has BOB) and serves the blocks through `with_snapshot_block`, which adds the snapshot's block only when
  absent, where the old code pushed it always. Its blocks start at 100, so the result is the same.
- `start.rs` and `replay.rs` use common's `state()` and constants (their copies were identical, `perps_manager: PM` being `repeat_byte(1)`).
- Left alone: `start.rs::block` (amount depends on the number, the sender is set), `replay.rs::tx`.

**State tests** (`crates/risex-state/tests/common/mod.rs`): `encoded`, `tenths`, `resting_chunk`.

- `resting_chunk` is the settled-chunk builder of `book_settle` and `pending_view` (the same four parameters); it is not called `chunk` because
  common already has a `chunk` that builds an event. `order_totals`'s `chunk` (three arguments, no funding) stays.
- Left alone: the three `booked()` builders (a filled book, an empty book on `STEP`, an empty book on another grid), the `deposit` and `withdraw`
  copies (a token or a recipient argument that other files fix), the `e18` copies (`u64` against `u128`).

**Test kit** (`crates/risex-testkit`, 172 counted lines): `replay_state`, `replay_blocks(n)`, `replay_fixture(n)`, `multiplied`, `scale_mark`,
`renumbered`, `shreds_of(block, with_sender)`, `sealed_shreds`, `reference_units(state, bookless)`.

- `shreds_of`: the gate and the orderer bench set each transaction's `from`; the indexer tests leave it `None` and do not renumber. They are two
  parameters, not two helpers.
- `reference_units`: `monitor_batch` and `monitor_log` drop the account-wide units while a market has no book; `monitor_shards` does not.
- The loaders: the copies that read blocks to `26_946_852 + n` and the one that took `n` of 100 return the same blocks.
- Not merged, and why: G7 (`monitor_start`; the gate and the views bench share three lines), G10 to G14 (`meta()` builders differ in the contracts
  string and the tracked list, `snapshot` calls a per-file `block()`, the two `rewritten_by` copies differ in implementation, `place` is two
  copies with different surrounding constants). Each would take more parameters than the code it replaces. The plan's groups came from a survey I
  did not have, so these were judged by reading the copies (ruling).

## 4. Task 9, report only: nothing was deleted

| Candidate | Size |
|---|---|
| `follow` command | `src/follow.rs` 136 lines; `main.rs` holds the `Follow(FollowArgs)` variant, the struct and the handler; `tests/follow.rs` 1,012 lines and 29 tests, some of which test `drive()` and `Follower` directly. `follow.rs` is the only non-test user of `risex_order::Follower` (`drive.rs` mentions it in a comment). |
| `tests/seal_cost.rs` | 221 lines, one test; prints timings, asserts nothing without `RISEX_LOG_DIR` |
| `tests/monitor_log.rs` | 284 lines, two ignored tests (these were the sizes at `origin/main`; the plan's 219 did not match) |
| `tests/monitor_touched.rs` | 202 lines, one ignored test (the plan said 127) |
| Six legacy ABI events | `EmergencyCleared`, `EmergencyTriggered`, `SetMaxPriceAge`, `SetOracle`, `SetStork`, `SetTokenOracle`: matched only in `crates/risex-index/src/names.rs` (lines 198 to 251) and declared in `crates/risex-abi/abi/risex_events.json` |

**Subgraph check** (`https://subgraph.risechain.com/graphql`, `indexedEvents(where: {eventName: ...})`, `totalCount`): all six events have count
0. The subgraph holds 950,126 indexed events and 56,831 `DepositedCollateral`, so it is populated. **The zero is not proof**: three oracle events
that the ABI still declares today (`SetMarkOracleConfig`, `OracleData`, `MigrateStorkFeeds`) also count 0, so the subgraph probably does not index
the oracle and Stork emitters at all. The SQL endpoint returned a Cloudflare block page, and the archive RPC caps `eth_getLogs` at 5,000 blocks
(chain head `0x1a251e9`, about 27.6 million blocks), so a topic scan would take about 5,500 calls; I did not run it. The count of these events on
mainnet is therefore unknown. The topics, for whoever runs that scan: `EmergencyCleared(address,uint256)` `0x0c77eb8d...120f`,
`EmergencyTriggered(address,address,uint256,bytes32,uint256)` `0x1bd928ad...e37d`, `SetMaxPriceAge(uint64)` `0xeb941243...4f73`,
`SetOracle(uint16,bytes32,bytes32)` `0xbfef2502...2f07`, `SetStork(address)` `0x41db1587...a0a7`, `SetTokenOracle(address,bytes32)`
`0x99233e6e...d3ef`.

## 5. Proof

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace` (1,008 passed, 16 skipped),
  `cargo test --workspace --doc` (0 doc tests), `cargo bench --workspace --no-run`: clean.
- `scripts/check-loc.sh origin/main`: ok, +52 against the 172 stated. `scripts/check-file-length.sh`: warnings only, for files already over 500
  lines (`stream.rs` fell from 770 to 699).
- `alloc-count` against `origin/main` through `scripts/check-gate.sh` (allocations and bytes; instructions are n/a on this machine): all ten cases
  `ok`; `sweep` -0.43 % and `reduce_reporting` -0.01 %, inside their slacks, the other eight 0 %. The base counts are the first of the ten runs of
  Task 1, taken before any change.
- `risex-audit shadow`: see section 6.
- `target/release/shred-indexer --help` prints `Usage: shred-indexer <COMMAND>`.

## 6. Shadow

`risex-audit shadow` of `origin/main` and of head (release builds, each in its own target directory) over `fixtures/replay` (anchor
26,946,852, blocks 26,946,853 to 26,946,952): both applied 100 blocks and 13,023 transactions with 0 errors and no inexact marks, and
`diff-snapshots` of the two end states compared 13,860 balances, 54 books, 405 fees, 2,154 gap entries, 54 markets, 54 oracles, 93,434 positions
and 25,100 registry entries with **0 different fields**. The two snapshot files are not byte-identical, and neither are two runs of head: the
state's maps are seeded at random, so the encoding order moves (the gate's `DESIGN.md` says the same of the allocation counts). Only the
shipped-code commits (3, 4, 5) could change what the audit binary computes; the recorded blocks are the ones the plan names.

## 7. Not verified

- `typos`, `cargo machete` and `cargo deny` are not installed; they run in CI. I removed every dev-dependency I found unused by searching for its
  crate name in the crate's `src`, `tests` and `benches`, which is not what `cargo machete` does.
- Instruction counts: this machine has no Valgrind, so the gate compared allocations and bytes only.
- `benches/state-update` was edited (labels and comments) but not compiled: it is its own workspace and its `Cargo.toml` points at
  `external/risex-liquidator`, which is not in this checkout.
- The renamed bench ids were compiled (`cargo bench --no-run`) but not run.
- `Cargo.lock` changed by one line (the gate no longer depends on `serde`) and by the new crate; it was updated with `--offline`.
- The archive scan for the six legacy events (section 4).
- The `a96787f` per-commit count rule (section 1).
