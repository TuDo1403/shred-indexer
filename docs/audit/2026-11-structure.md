# Structure: where the code sits (convergence phase 4)

Plan: `docs/superpowers/plans/2026-11-19-risex-indexer-32-structure.md`. Everything here is a move. Each code commit that is a move
carries `Move: yes` and `scripts/check-move.sh --declared origin/main HEAD` passes. The lines a move could not do without
(a visibility word, an `impl` header, a path in a statement that is not a `use`) are in the commits before or after it that have no trailer, named below.

## 1. Result

| Check | Result |
|---|---|
| `cargo tree -p risex-audit -e normal`, packages named `risex-indexer` | 1 on `origin/main`, **0** now |
| `cargo nextest run --workspace` | 1,008 passed, 16 skipped |
| Test names against `origin/main` (1,008 each) | equal; 17 tests changed only their binary id, because they moved with their file |
| `cargo test --workspace --doc`, `cargo bench --workspace --no-run`, `cargo fmt --check`, clippy `-D warnings` | clean |
| `RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps` | clean (after fixing one intra-doc link, section 5) |
| `scripts/check-move.sh --declared origin/main HEAD` | passes |
| `scripts/check-loc.sh origin/main` | total 30,934 to 31,124 (+190), all stated in `Lines-Added` trailers |
| `scripts/check-file-length.sh` | nothing over 800; the `replay.rs` allow-list entry is gone |
| `scripts/check-gate.sh` (allocations and bytes, 10 cases) | all `ok`; largest change `sweep` allocations -0.17 %, `reduce_reporting` bytes +0.57 % |
| `risex-audit shadow` of `origin/main` and head over `fixtures/replay` (100 blocks, 13,023 transactions) | 0 errors both; `diff-snapshots` of the end states: **0 different fields** (13,860 balances, 54 books, 405 fees, 2,154 gap entries, 54 markets, 54 oracles, 93,434 positions, 25,100 registry entries) |
| `cargo bench -p risex-indexer --bench width`, 16 cases, medians base to head | no case slower beyond its spread; most 5 to 50 % faster (noise on a busy laptop: read it as "no loss") |

`width` medians (ms unless µs), base to head: 16x/1 shard mark_largest until_done 6.76 to 6.10, loop 6.72 to 6.90; mark_all 28.6 to 26.3 and 29.7 to 25.7;
2 shards mark_largest 3.69 to 2.90 and 16.7 µs to 8.1 µs; mark_all 14.7 to 13.1 and 21.7 to 16.3 µs; 4 shards mark_largest 1.68 to 1.54 and 13.1 to 11.3 µs;
mark_all 6.87 to 6.82 and 49.3 to 44.1 µs; 8 shards mark_largest 1.06 to 0.87 and 29.2 to 25.2 µs; mark_all 4.44 to 4.06 and 509 to 507 µs.
Both sides were built and run one after the other on an idle machine.

## 2. Crate graph

Before (`risex-audit` linked the service, and with it the monitor and the reducer):

```
risex-audit   -> abi config history index layout log order source state store views  risex-indexer
risex-indexer -> abi config history index layout log order source state store views
```

After:

```
risex-audit   -> abi config history index layout log order source state store views  risex-reducer
risex-indexer -> abi config history index layout log order source state store views  risex-reducer risex-monitor
risex-reducer -> layout order source state
risex-monitor -> state views
```

`risex-reducer` and `risex-monitor` have no dependency outside the workspace that the workspace did not already have, and neither depends on a binary.
Nothing moved into `risex-abi`, `risex-order`, `risex-state` or `risex-views`.

## 3. The service's import graph

Edges from `use crate::...` in non-test code of `bin/risex-indexer/src`, computed by a script over the files (not by the compiler).

| Module | Before | After |
|---|---|---|
| `run` | drive, exact, latency, monitor, pending, reducer, sealed, start, write_jsonl | drive, exact, monitor, options, pending, reducer, sealed, start, write_jsonl |
| `sealed` | exact, latency, reducer, **run**, storage | exact, grid, latency, options, reducer, storage |
| `storage` | drive, **run** | drive, grid, options |
| `books` | **run** | options |
| `backfill` | **run** | grid, options |
| `options` (new) | | drive, latency, monitor |
| `grid` (new) | | drive, options |

Cycles: `run - sealed` (and the longer `run - sealed - storage - run`) before; none after. `pending` and `drive` never imported `run`.

## 4. Files over 500 and 800 lines

| | Before | After |
|---|---|---|
| over 800 | `risex-state/src/reduce.rs` 1,234 (allow list), `risex-audit/src/replay.rs` 1,120 (allow list) | `reduce.rs` 1,234 (allow list) |
| 500 to 800 | `index.rs` 789, `verify.rs` 776, `shreds/checking.rs` 763, `verify/seed.rs` 761, `views.rs` 723, `state/book.rs` 712, `drive.rs` 708, `shred/stream.rs` 699, `mirror.rs` 683, `index/store.rs` 675, `import.rs` 663, `sealed.rs` 646, `monitor.rs` 621, `main.rs` 618, `run.rs` 614, `pending.rs` 580, `state.rs` 565, `bootstrap.rs` 549, `exact.rs` 520, `index/build.rs` 503 | `verify.rs` 776, `checking.rs` 763, `seed.rs` 761, `book.rs` 712, `stream.rs` 699, `mirror.rs` 683, `store.rs` 675, `import.rs` 663, `monitor.rs` 621, `main.rs` 618, `pending.rs` 580, `state.rs` 565, `bootstrap.rs` 549, `exact.rs` 520, `replay.rs` 515, `build.rs` 503 |

New sizes: `drive.rs` 313 with `drive/report.rs` 266 and `drive/fetch.rs` 151; `sealed.rs` 451 with `sealed/causes.rs` 101 and `sealed/snapshots.rs` 119;
`run.rs` 271 with `options.rs` 281 and `grid.rs` 78; `index.rs` 99 with four children (largest `check.rs` 475); `views.rs` 491 with `views/compare.rs` 243;
`replay.rs` 515 with `rows.rs` 102, `projection.rs` 215 and `margin.rs` 345.

## 5. Every non-move line and every visibility change

Commits without `Move: yes` (all of them are ahead of the move they serve or follow it):

| Commit | What it changes | Visibility |
|---|---|---|
| `refactor(audit): the audit tool links the reducer library...` | five `use` paths and, in `shreds/checking.rs`, the call `risex_reducer::write_jsonl(..)` and one doc comment naming `risex_reducer::exact`; the crate doc of `risex-reducer`'s `lib.rs`; manifests and docs | none: every moved item was already `pub` |
| `docs: the monitor library's crate doc, DESIGN.md and rows` | the crate doc of `risex-monitor`, docs | none |
| a method of the run's report ... crate-visible | `RunReport::take_followed` | `fn` to `pub(crate)` (called from `run.rs` after the move; reaches only the crate) |
| the drive loop's report and fetch items are visible to their future siblings | `keep_slowest`, `Stages` and 12 of its fields, `SLOWEST`, `SLOWEST_SEALS`, `applied`, `report`, `Timed` and 3 fields, `Task` and its field, `LeadTimes`, `record`, `percentile` | `pub(super)` (crate root in `drive.rs`, the `drive` module after the move) |
| the sealed side's cause and snapshot methods are impl blocks of their own | `SealedSide`'s one `impl` becomes three (two headers and two closing braces added); `causes`, `snapshots`, `reap` | `pub(super)` |
| the replay command's rows and comparisons are visible to their future modules | `MarkRow`, `MarginRow`, `BookFailure`, `ProjectionRow` and their fields, `book_events`, `reads_oracle_after_stork`, `compare_projection`, `stored_position`, `compare_margin`; `book_events`' signature wraps to four lines (rustfmt) | `pub(super)` |
| two helpers of the views comparison are visible ... | `unhealthy_on_chain`, `unknown_reason` | `pub(super)` |
| the subscribe request is the stream's own | `SUBSCRIBE` in `risex-source` and its re-export; one definition and one `use` in `recording.rs` | `const` to `pub const` (re-exported from `risex_source::shred`, now API of `risex-source`'s `shred` feature) |
| docs: the module tables ... | documents only | none |
| a doc link in `drive/report.rs` ... | one doc-comment line: ``[`FETCH_TIMEOUT`]`` to ``[`FETCH_TIMEOUT`](super::FETCH_TIMEOUT)``, found by the doc build | none |

No item became `pub` that the binary or the audit tool uses from outside its crate except `SUBSCRIBE`. Moved files kept their `pub` items as they were. No `#[doc(hidden)]` was needed.

Pure-move commits also add `use`, `mod` and `pub use` lines (not compared by the move check): they are the reason the counted lines rise (+190, each stated in a `Lines-Added` trailer).
Three trailers were under-stated at first (options split 20, drive split 14, replay pre-commit 4); later commits state the difference. The trailers sum to 192 for a rise of 190: `26cb4d9` states 0 and its net change is -2.

## 5b. A change that is not a move: log targets

`tracing` uses the module path as the event target. The events of `exact.rs` now log as `risex_reducer::exact` and the consumer's "verdict lines are lost" error as
`risex_monitor::monitor::consumer`; before, both were under `risex_indexer::...`. The default `info` filter shows them as before, but a `RUST_LOG=risex_indexer=debug`
directive, or an alert keyed on the target, no longer matches them. Nothing in the repository sets `RUST_LOG`.

## 6. Left as it is

- `pending.rs` (580) and `monitor.rs` (621): under the limit and their halves share state closely.
- `verify.rs`, `shreds/checking.rs`, `verify/seed.rs`, `mirror.rs`, `import.rs`: between 660 and 780 lines. The survey names a seam only in `views.rs`, which was taken. Not looked at beyond that; no split was forced.
- The plan's "out of scope" list is untouched (borrowed `Shred<'a>`, the `input` hex decode, the gate's own monitor drivers, the chain-id check, `follow` and the timing harnesses, one apply-and-report step).
- `docs/architecture.md` §2 lists the two new crates; the same for `crates/risex-views/DESIGN.md` and both binaries' `DESIGN.md`.

## 7. Not verified

- `typos`, `cargo machete` and `cargo deny` are not installed; they run in CI. I checked by hand that every dependency of the two new manifests is used in the crate. `risex-layout` lost its last use in `bin/risex-indexer/src` and is now a dev-dependency there (the review found it).
- Instruction counts: no Valgrind here, so the gate compared allocations and bytes only. The per-transaction calls `Reducer::apply` and `Monitor::note_tx` now cross a crate; thin LTO and the `width` bench show no loss, the instruction gate in CI is the check.
- `cargo doc --document-private-items` fails on two links in `risex-state` and `risex-views` that this change did not touch; CI builds without it.
- The commit subject of `refactor(indexer): a method of the run's report that the next move's module will call is crate-visible` is 102 characters, over the 100 limit that `scripts/check-commits.sh` enforces. Fixing it needs a reword of that commit, which the instructions did not allow; it will fail the commit check in CI until it is reworded.
- Mainnet data (`data/mainnet`) was not used; the shadow run is over the 100-block fixture.
