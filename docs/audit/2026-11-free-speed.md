# Free speed (convergence phase 2), 2026-11-18

Plan: `docs/superpowers/plans/2026-11-18-risex-indexer-30-free-speed.md` at `81f3780c`. Branch cut from `a162eab`. Every change leaves the output as it was; each is shown on the gate's counters. No test was changed, weakened or deleted (the workspace has 1,006 passing, 1,002 before plus four new ones).

## 1. Where `monitor_replay` spent its allocations (Task 0)

One pass, 13,023 transactions, before any change: 199,684 allocations, 331 MB.

| stage | allocations | bytes |
|---|---|---|
| reducer `apply` | 6,894 | 0.75 MB |
| `note_tx` | 8 | 784 B |
| `flush`, the shard's `apply` of `Record` (12,000 updates) | 23,854 | 150.4 MB |
| `flush`, the shard's `apply` of `Market` (5,949) | 3,277 | 0.9 MB |
| `flush`, the shard's `apply` of `Commit` (13,023) | 101,032 | 59.4 MB |
| `flush`, the publisher's own part (records, chunks, holder lists) | about 64,600 | about 119.8 MB |

The pending-view rebuild (`projected_chunks`, `query.rs`) was 179 builds, 1,084 allocations, 266,640 bytes: 0.08 % of the bytes. Task 9 did not run (its bar was 30 %).

## 2. Before and after, the ten gate cases

`alloc-count` (instructions need Valgrind, so they are judged by CI). "Before" is `origin/main`, first of three runs; "after" is the head. Cases marked `~` move by a few allocations between runs of one binary (random hash seed).

| case | allocations before | after | bytes before | after |
|---|---|---|---|---|
| reduce_all ~ | 6,819 | 6,820 | 747,112 | 755,568 |
| reduce_reporting ~ | 6,891 | 6,891 | 749,432 | 749,432 |
| reduce_oracle | 5,770 | 5,770 | 2,706,688 | 2,706,688 |
| parse_frames | 2,377 | 2,177 | 510,861 | 510,261 |
| orderer | 13,755 | 13,755 | 1,708,760 | 1,708,760 |
| decode_block | 0 | 0 | 0 | 0 |
| monitor_replay ~ | 199,684 | 20,322 | 331,351,108 | 127,731,524 |
| flush_widest | 23 | 12 | 44,712 | 38,744 |
| sweep ~ | 11,069 | 11,070 | 9,588,710 | 9,587,758 |
| state_clone | 5,717 | 5,717 | 16,488,296 | 16,488,296 |

`scripts/check-gate.sh` on these two outputs: every case ok.

## 3. What each task gave

| task | commit | result |
|---|---|---|
| 0 | none | the table above |
| 1 shard buffers | `a2c8a91` | `monitor_replay` 199,684 to 172,598 allocations, 331 to 181 MB; the per-record `kept` list was most of the bytes |
| 3 record and chunks | `8b41863` | 172,598 to 121,496 |
| 2 wake scratch | `f69f0a5` | 121,496 to 20,772; `flush_widest` 22 to 12 |
| 4 since-seal lists | `9c889ab`, `e0e969f` (clippy fix) | 20,772 to 20,322: small but above the noise; kept |
| 5 reducer buffers | skipped | see section 4 |
| 6 foldhash | `b16c26f` | allocations unchanged; criterion `monitor` medians, 1x `mark_largest/total/c` 299.5 to 269.7 us, `ticks/b` 405 to 388 us, `one_account` 611 to 520 ns, 4x `mark_largest/total/c` 1.28 to 1.15 ms |
| 7 oracle seed once | `3bdb880` | allocations unchanged; wall clock of the `reduce_oracle` pass, best of 200: 1,592-1,607 to 1,435-1,441 us. Instructions: CI |
| 8 hex quantity | `805c4e7` | `parse_frames` 2,377 to 2,177 (one per frame). `orderer` did not move: that case builds its shreds in memory and never parses JSON |
| 9 pending view | not run | measured 0.08 % |
| 10 overflow checks | `97e0e00` | allocations unchanged; wall clock best of 100 without to with: `reduce_all` 6,035 to 6,080 us, `reduce_oracle` 1,436 to 1,448, `monitor_replay` 110,105 to 110,811 (+0.6 to +0.8 %) |

Source lines: +190 in total, all stated by `Lines-Added` trailers (19, 16, 55, 11, 8, 10, 71).

## 4. Skipped, reverted, rulings

- Task 5 skipped. Across the whole run 324 taker fills are created, about 100 per reducer pass, three `Vec`s each: about 300 of `reduce_all`'s 6,819 allocations (4.7 %), and `take_inexact` and `opened_markets` return empty lists (no allocation) almost always. Pooling needs a new field of `State` outside its encoding, equality and clone. The other 6,400 or so allocations of a reducer pass were not attributed further.
- Nothing was reverted.
- Tests of this plan went in `crates/*/tests` (or an in-file module for the crate-private `Wake`), as the crate does; `shard.rs` has no test module.
- `record` and `projected_chunks` keep their signatures as thin wrappers, because tests call them and no test may change; the new `record_with` (crate-private) and `projected_chunks_in` are what the publisher and the fold use. `fold_with`, `fill` and `gather` got a lifetime so the chunk source can return a slice.
- Task 4's lists grow with touches since the seal rather than with distinct accounts; both are bounded by the same seal. A rollback sorts and removes repeats, so the republish order is as before.
- Task 8's error text keeps its prefix and the offending value as JSON, except that an out-of-range hex string shows its number. `risex-source/benches/shred_parse.rs` has a third copy of the old parser and was left alone.
- Task 4's commit passed its tests but not clippy (`extend` with `drain`); the next commit fixed it.

## 5. Proof

- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace` (1,006 passed), `scripts/check-loc.sh origin/main`, `scripts/check-move.sh --declared origin/main HEAD`, `scripts/check-commits.sh origin/main..HEAD`: clean.
- The monitor against the full pass, mainnet 27,052,810 to 27,065,178 (12,368 blocks, 2,673,107 transactions), `RISEX_MONITOR_ROLLBACKS=50`, batch 32, wake on, release, on a clone-on-write copy of `data/mainnet`: 0 differences with 247 rollbacks at 1, 2 and 4 shards; no shard overflow.
- `risex-audit shadow` over `recordings/replay-26946853` (blocks 26,946,853 to 26,947,852), head against `origin/main` (`a13b928`): `diff-snapshots` shows `"different": {}` (93,441 positions, 13,860 balances, 25,100 registry entries, 2,210 gaps, 54 books compared).

## 6. Found on the way

`crates/risex-gate/tests/cases.rs` `the_allocation_counter_sees_the_clone_and_two_runs_agree` allows `sweep` 1 % between two runs, but the gate's own slack for it is 6 % and its seed spread is wider. Over 200 runs the chance that two runs differ by more than 1 % was 1.3 % on `origin/main`, 2.5 % after Task 1, 6.1 % before Task 6 and 5.8 % at the head (maximum 11,274 against 11,201). So that test now fails about one run in twenty. The widening is not from foldhash and its cause was not found. The test was not changed.

The gate's `monitor_replay` allocation slack (0.02 %) was calibrated at 200,000 allocations; at 20,000 the same absolute noise is about ten times larger relative. It only matters for a future comparison against this head as the base, and should be recalibrated then.

## 7. Not verified

- Instruction counts (Valgrind, Linux): none were taken; Tasks 6, 7, 8 and 10 are judged by CI's gate table.
- Live latency: no live round was run (the machine's load was above 3 throughout).
- The largest capacity each reused buffer reached on the mainnet replay (Review Focus 2) was not measured.
- Reducer allocations other than taker fills were not attributed.
- `origin/main` moved to `a13b928` (the spelling fix) while this ran; the branch is cut from `a162eab` and was not rebased. Allocation baselines were taken at `a162eab`; the shadow comparison used `a13b928`.
- No pull request, push or merge was made.

## 8. Review

A fresh-context review of the whole branch (`a162eab..HEAD`) found no correctness regression. Its one finding, deferred as minor: the since-seal lists drop only adjacent repeats, so a hot account touched in every transaction gets one entry per flush rather than one per block between seals; bounded by the seal, and a rollback sorts and dedups. A guard test for `serde_json`'s `arbitrary_precision` feature (not enabled anywhere in the tree) was also suggested; not added.
