# Stored state changes: an account's state at a point is read, not replayed

Date: 2026-11-25. Plan 40 (`docs/superpowers/plans/2026-11-24-risex-indexer-40-state-changes.md` at `81f3780c`).
Release build, Apple silicon. Measured on a copy of the mainnet log of 2026-11-14 (`data/state-work`): blocks 26,996,811 to
27,065,797 (68,987 blocks; 69 sealed segments to 27,065,179, 920.6 MB, 13.3 MB per 1,000 blocks; an open segment of 618 blocks). The
segments are hard links, the open segment is a copy; `data/mainnet` was never written. Three anchors (27,032,810, 27,052,810,
27,065,179) and the history snapshots are new (section 1).

## 0. What is stored, and why

The index builder already replays the log from the anchors, transaction by transaction, for `inex`. In the same replay the monitor's
`Publisher` names, after each transaction, the accounts and markets whose margin inputs may have changed, and a `Recorder` writes
their new values where they differ from the last it wrote. Four tables, keys big-endian with the position last, so that the value at
a point is the newest entry at or before it: one reverse seek per entity.

| Table | Key | Value |
|---|---|---|
| `hacc` | user, block, tx | `AccountHead`: address, collateral, the markets it has a leg in |
| `hleg` | user, market, block, tx | `LegRecord`: the leg's inputs when all are known; otherwise the position, sizes and notional `gather` left, and why |
| `hmkt` | market, block, tx | `MarketRow`: mark, funding, maintenance factor, whether it has a book |
| `hblk` | block | hash and timestamp |

New values, not reth's old values: the value after the position is what a point asks for, so a point is one seek per entity, not two.
An account's view is `view_of(record, rows)`, and `account_view` itself is now that join, so the two cannot disagree. The time move of
a block is written at `(block, 0)` before its first transaction (a transaction at index 0 overwrites it, which is right); a range's first
values are written at `(anchor, tx = u16::MAX)`; a value older than the range's anchor is never used (`since`). A block's writes reach
the batch only when it applied without a reducer error, so nothing is stored past `inex`'s coverage, whose coverage the tables share.
`BUILDER_VERSION` is 3: the replay tables of an older index are dropped and built once.

The API (`crates/risex-api/src/stored.rs`) reads the tables before it takes a heavy permit and replays wherever they cannot answer
exactly: a block outside `inex`'s coverage (the open segment, a gap, a stop), the anchor block, a market without a book, an account
with no record at the point and an address that is not registered there. `replay` in the answer is `{from: block, blocks: 0}` for a
read one.

## 1. Baseline (`da2d3e0`, which is `origin/main` plus the plan)

| | |
|---|---|
| `cargo nextest run --workspace` | 1,362 passed |
| fmt, clippy `-D warnings`, doc build `-D warnings`, doc tests, `check-loc`, file length, `check-metrics` | clean |
| `alloc-count` (`scripts/gate-run.sh`) | kept; the head equals it within the gate's slack (section 5) |
| builder (`shred-indexer index --once`) on the copy | 42.9 s, 1.04 GB resident |
| replay pass (`indexed inexact positions`) | 19,999 blocks in 2.54 s (7,900 a second), 12,368 blocks in 2.95 s (4,200 a second) |
| state queries, 1 client, warm | p50 257 ms, p90 488 ms, p99 828 ms |
| state queries, 16 clients | 994 of 1,000 refused with `503` (warm; cold 996) |
| state queries, 64 clients | 995 of 1,000 refused with `503` (warm; cold 996) |

**The copy needed new anchors.** The anchors in `data/mainnet` are revision-4 snapshots (contracts v0.1.30) and the reducer is at
revision 5 (v0.1.31, plan 39), which refuses them: the baseline builder logged `the inexact pass failed` and built nothing for `inex`.
The three anchors were imported again, at the same blocks, from the archive RPC with `risex-audit bootstrap` (82 to 87 seconds each,
about 1,410 requests each through `eth_call` overrides), kept with `risex-audit history anchor`, and the history snapshots were
written again by `risex-audit history snapshots` (9 files, 4.9 s). The baseline above and every number below are on that copy.

## 2. The builder: size and speed (Task 3's stop rules)

| | before | after |
|---|---|---|
| replay pass, blocks 27,032,811 to 27,052,809 | 2.54 s (7,900 a second) | 36.7 s (545 a second) |
| replay pass, blocks 27,052,811 to 27,065,178 | 2.95 s (4,200 a second) | 52.8 s (234 a second) |
| whole build, 68,369 blocks | 42.9 s, 1.04 GB resident | 119 s, about 1.5 GB resident |

The replay pass is 16 to 20 times slower, and 212 to 500 times faster than the chain (one block a second): the stop rule was 20 times
real time. Where the time goes: for each touched account the pass gathers `account_record` (the reference loop over the markets) and
the publisher gathers a `RiskRecord` it does not need; reusing the publisher's list of users is what the plan asked, and it was not
made faster. Mainnet makes about 86,400 blocks a day, so a replay pass of a day takes 3 to 7 minutes, and the one-time rebuild that
`BUILDER_VERSION` 3 costs is about 1 hour per 1,000,000 blocks of sealed log.

| Table | entries | bytes on disk |
|---|---|---|
| `hacc` | 81,231 | 1,418,515 |
| `hleg` | 4,288,349 | 120,691,030 |
| `hmkt` | 1,868,693 | 31,234,253 |
| `hblk` | 32,367 | 1,367,797 |
| the four | 6,238,273 values (0.99 GB encoded, 159 bytes a value) | **154,711,595** for 32,367 replayed blocks |

4.78 MB per 1,000 blocks on disk against the log's 13.3 MB (0.36 times; the stop rule was 2 times): about 410 MB a day at one block a
second. A known leg stores its `LegInput` only (an earlier shape stored the position and sizes twice: 1.62 GB encoded, 198 MB on
disk, 0.46 times; requested by the plan's owner). The values compress by 6 times because a leg repeats its neighbours; `U256` and
`I256` go through serde as 32-byte-wide values, which a compact encoding could shrink, not done here. `hmkt` holds a row of every market about every block,
because the marks move with the oracle. The stop rules did not trigger.

## 3. Equal to the replay

`risex-audit index history --log <dir> [--samples n] [--seed n] [--users-per-point 25]`: at points drawn across what `inex` covers (a
block, and a transaction half of the time), for sampled accounts (two thirds that hold something), `view_of` the stored record and
rows against `account_view` of the state the engine replays, the address against the state's, the market rows against `market_row`
of every market, and the block's hash and time against the engine's. One JSON line per difference and a summary; exit 1 on any.

| | points | samples | compared | fell back | different |
|---|---|---|---|---|---|
| `fixtures/replay` (100 blocks, 13,023 transactions) | 200 | 5,000 | 4,264 | 736 | **0** |
| mainnet copy (32,367 blocks, 3 state ranges), seed 1, after the leg change | 400 | 10,000 | 8,597 | 1,403 | **0** |
| the same before it, seed 1 | 400 | 10,000 | 8,578 | 1,422 | **0** |
| the same, seeds 2 and 3 | 400 each | 10,000 each | 8,572 and 8,538 | 1,428 and 1,462 | **0** and **0** |
| `fixtures/replay`, seed 2 | 200 | 5,000 | 4,322 | 678 | **0** |

A sample falls back when the account has no record at the point. The audit checks that this is right: such an account holds nothing in
the replay's state (`missing_record` is a difference otherwise). No point had a market without a book: the anchors hold 54 books for 54 markets. A second test
changes the stored values of the fixture's index and the audit finds it.

Tests (the plan's names where it gave one): `stored_view_equals_replayed_view` (500 points of the fixture, each against 20 accounts and
every market row), `a_point_before_the_first_tx_sees_the_time_move` (a small log whose oracle goes stale between two blocks; without the
time move the test fails), `a_build_in_two_parts_stores_the_same_changes`, `a_reducer_error_leaves_no_changes_past_coverage`,
`a_value_from_an_older_range_is_not_used`, `a_stored_answer_equals_the_replayed_answer` (100 points through the service),
`a_stored_answer_takes_no_heavy_permit`, `a_bookless_market_falls_back_to_replay`,
`an_account_without_a_stored_record_falls_back_to_replay`.

## 4. The state query under load

`KINDS=state CONCS="1 16 64" scripts/api-latency.sh`, the service's defaults (4 heavy permits), the points of the load generator: a
random account, a random block between 27,032,810 and 27,065,797, a third of them after a transaction.

| clients | | before p50 / p99 | before refused | after p50 / p99 | after refused |
|---|---|---|---|---|---|
| 1 | cold | 258 / 833 ms | 0 | 1.8 / 604 ms | 0 |
| 1 | warm | **257** / 828 ms | 0 | **0.48** / 585 ms | 0 |
| 16 | cold | 0.45 / 1.7 ms | 996 of 1,000 | 1.6 / 3.3 ms | 28 |
| 16 | warm | 0.46 / 0.97 ms | 994 | 1.4 / 2.7 ms | **26** |
| 64 | cold | 2.2 / 5.2 ms | 996 | 6.8 / 13 ms | 28 |
| 64 | warm | 4.0 / 7.9 ms | 995 | 6.1 / 12 ms | 26 |

(The refused requests' own latency is the small p50 of the old rows; the answered ones are the maximum.) The target was a warm p50
under 10 ms at one client, met by 20 times, and no `503` at 16 clients, **not met**: 26 to 28 of 1,000 requests are still refused. Every
one of them is a replay. Of 1,500 requests with the same draw, 33 (2.2 %) were replayed: 29 in the open segment (blocks after
27,065,179, 1.9 % of the range, which the index does not cover and this plan leaves alone) and 4 for an account with no record or not
registered. A replay takes 270 ms, so 2.2 % of the requests are 80 % of the time, and with 16 clients nearly every one finds the
permits taken.

With the draw confined to the indexed blocks (27,032,811 to 27,065,178; the same service, `HEAD` and `STATE_FIRST` of the generator
changed for the run only):

| clients | | p50 / p99 | statuses |
|---|---|---|---|
| 1 | cold / warm | 1.8 / 532 ms, 0.41 / 1.3 ms | 100 of 100 `200` |
| 16 | cold / warm | 1.6 / 5.8 ms, 1.9 / 4.1 ms | cold 997 `200`, 2 `404`, 1 `503`; warm 998 `200`, 2 `404`, **no `503`** |
| 64 | cold / warm | 5.0 / 13 ms, 6.2 / 15 ms | cold as 16; warm 998 `200`, 2 `404`, no `503` |

The `404`s are the replay's answer for an account not registered at its block (the draw picks users by id); the one cold `503` is a
replay of an account that had no record. So on points the index covers, the target holds; for the rest of a service that is followed
live, the open segment (up to 1,000 blocks behind the head) still replays, and a burst of requests there is still refused.

## 5. Gates

All run on the head; `typos`, `cargo machete` and `cargo deny` are CI-only and were not run.

| | |
|---|---|
| fmt, clippy `--all-targets -D warnings`, doc build `-D warnings`, doc tests | clean |
| `cargo nextest run --workspace` | 1,385 passed (1,362 at the base); the two timing tests of `risex-feed` and `risex-watch` that fail now and then under load pass alone |
| `risex-audit shadow` over `fixtures/replay` (head and base), `diff-snapshots` | 0 errors both, 0 different fields |
| `alloc-count` against the baseline | every case 0 %, except `sweep` +0.33 % allocations and `reduce_reporting` -0.01 %, inside the gate |
| `check-loc` | +1,138 lines (128 views, 272 tables, 241 recorder, 129 API, 368 audit), each stated by a `Lines-Added` trailer |
| file length | `store.rs` 798 of 800 |
| `check-metrics`, `scripts/check-commits.sh`, `cargo bench --no-run` | pass |
| the live (shred/pending) path | not touched: the recorder runs only in the builder's replay pass |

## 6. What still replays, and what is not claimed

- The open segment (the index trails the head by up to one segment); a block in a gap or at a stop; the anchor block itself.
- A point where a market has no book, an account with no record there, an address not yet registered.
- Not done, as the plan says: pruning (every change is kept), state in the open segment, S3.
- A new anchor inside blocks `inex` covers: the stored read refuses a coverage piece that starts at or before the range's anchor, so
  those blocks replay until the next build has dropped and rebuilt the replay tables.
- The replay pass of a range cannot be interrupted before it ends (`stop` is checked between pieces), and it is now 16 to 20 times
  slower: a rebuild of a long log holds the other tables back for its length. Left as is (review finding, ruled in the final report).
- Not measured: the live service with the ring on, the cost of the first full rebuild on a production-sized log, and the memory of
  the builder past 1.5 GB for a range longer than 33,000 blocks.

## 7. Reproduce

```
cargo build --release --bins -p risex-indexer -p risex-audit
cargo build --release -p risex-indexer --example api_load && cargo build --release -p risex-api --example proof
# a copy of the log: segments as links, the open segment copied; anchors imported again at the same blocks
for b in 27032810 27052810 27065179; do
  target/release/risex-audit bootstrap --config config/mainnet.toml --roots audit/roots.toml \
    --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block $b --out boot/$b.snap
  target/release/risex-audit history anchor --log data/state-work --snapshot boot/$b.snap
done
target/release/risex-audit history snapshots --log data/state-work
target/release/shred-indexer index --log data/state-work --once
target/release/risex-audit index stat --log data/state-work
target/release/risex-audit index history --log data/state-work --samples 10000
target/release/examples/proof users data/state-work 7 > out/users.json
target/release/examples/proof hashes data/state-work 11 > out/hashes.json
KINDS=state CONCS="1 16 64" scripts/api-latency.sh data/state-work out
```
