# Convergence baseline (plan 39, phase 0)
Commit measured: `57f13bc` (code identical to `main` `566adc6`; only docs differ). macOS arm64, 14 cores.
Gate: `scripts/gate-local.sh`, Linux arm64 container, Valgrind 3.24.0, ASLR on, `keccak` portable backend (not comparable with CI's x86_64). Run 1 counts; "run to run" is run 2 against run 1, instructions. `check-gate.sh` on the two (`HEAD..HEAD`) passes; `reduce_all` warns (+0.67 %); allocations move in `sweep` (73) and by 1 to 2 in `feed_write`, `feed_read`.
Tests (macOS, `--no-fail-fast`, 142 s): 1,308 run, 1,307 passed, 1 failed, 23 skipped (1,331 in all). Failed: `risex-feed::ring a_paced_writer_and_a_spinning_reader_lose_nothing` in two full runs on a loaded machine; passed alone 3 of 3.
Source lines: `*.rs` under `crates/*/src` and `bin/*/src`, as `scripts/check-loc.sh` counts them (second table).

| case | instructions | allocs | bytes | run to run |
|---|---|---|---|---|
| reduce_all | 85,309,313 | 6,819 | 747,112 | +0.67 % |
| reduce_reporting | 135,686,839 | 6,891 | 749,432 | +0.03 % |
| reduce_oracle | 25,099,858 | 5,770 | 2,706,688 | +0.50 % |
| parse_frames | 10,938,871 | 2,177 | 510,261 | 0 |
| orderer | 88,883,122 | 13,755 | 1,708,760 | 0 |
| decode_block | 944,518 | 0 | 0 | 0 |
| monitor_replay | 1,514,901,130 | 20,323 | 127,733,612 | -0.13 % |
| flush_widest | 149,216 | 12 | 38,744 | -0.09 % |
| sweep | 58,446,631 | 11,139 | 9,610,326 | +0.15 % |
| state_clone | 5,101,691 | 5,717 | 16,488,296 | +0.01 % |
| feed_write | 1,606,406,960 | 20,323 | 127,733,612 | +0.15 % |
| feed_read | 1,341,949,288 | 19,124 | 138,731,168 | +0.32 % |

| package | lines | package | lines |
|---|---|---|---|
| bin/risex-audit | 8,375 | bin/risex-indexer | 6,611 |
| bin/risex-watch | 508 | crates/risex-abi | 146 |
| crates/risex-api | 1,721 | crates/risex-config | 316 |
| crates/risex-feed | 1,600 | crates/risex-gate | 547 |
| crates/risex-history | 943 | crates/risex-import | 1,663 |
| crates/risex-index | 1,826 | crates/risex-layout | 854 |
| crates/risex-log | 1,486 | crates/risex-monitor | 1,822 |
| crates/risex-order | 483 | crates/risex-reducer | 795 |
| crates/risex-source | 1,388 | crates/risex-state | 5,168 |
| crates/risex-store | 328 | crates/risex-testkit | 172 |
| crates/risex-views | 1,868 | **total** | **38,620** |
```
scripts/gate-local.sh <sha> a.json; scripts/gate-local.sh <sha> b.json; scripts/check-gate.sh a.json b.json <sha>..<sha>
cargo nextest run --locked --workspace --no-fail-fast; cargo nextest list --workspace | wc -l; scripts/check-loc.sh HEAD
```

## After merging main (task 0)
Measured: `bef13da` (`main` with the one-command service and contracts v0.1.31) and the merge of it into this branch (`17ff8a1`, tasks 1 to 6 under it). Same machine, same commands, same container.
Tests (macOS, `--no-fail-fast`): `bef13da` 1,362 run, 1,362 passed, 23 skipped (1,385 in all). Merge 1,374 run, 1,374 passed, 23 skipped (1,397 in all): the pre-merge head `14d18eb` has 1,343 in all, and main adds 54 (1,385 less 1,331). The merge's first full run failed `risex-watch::join a_watcher_slowed_until_lapped_rejoins_says_so_and_goes_on`, as a full run of `14d18eb` did; it passed alone and in the merge's second full run.
Gate: `scripts/gate-local.sh` with ASLR off (the first section's was ASLR on, so its run-to-run figures are not this section's noise floor). `check-gate.sh bef13da..HEAD` passes; `reduce_all` (+0.84 %) and `reduce_oracle` (+0.73 %) warn on instructions, allocations and bytes are equal in both, `feed_write` and `feed_read` allocate 1 to 2 more, `sweep` 1 more. Single runs of one commit spread as far as the `reduce_all` warn does, because foldhash seeds its maps at random: `reduce_all` instructions, ASLR off, per run: `566adc6` 85,407,256; `8115375` 85,475,945, 85,775,468, 85,391,375; `14d18eb` 86,164,581, 85,387,165, 85,363,715 (up to 0.94 % on one commit). Tasks 1 to 6 carry no regression, and the merge's `reduce_all` warn lies inside that spread. Only `reduce_all` has repeat runs: the `reduce_oracle` warn (+0.73 %) is not shown to lie inside a spread of its own.

| case | `bef13da` instructions | allocs | bytes | merge instructions | allocs | bytes |
|---|---|---|---|---|---|---|
| reduce_all | 85,256,341 | 6,820 | 778,096 | 85,974,253 | 6,820 | 778,096 |
| reduce_reporting | 135,751,567 | 6,892 | 780,416 | 135,635,375 | 6,892 | 780,416 |
| reduce_oracle | 25,087,512 | 5,771 | 2,737,672 | 25,269,514 | 5,771 | 2,737,672 |
| parse_frames | 10,938,871 | 2,177 | 510,261 | 10,938,871 | 2,177 | 510,261 |
| orderer | 88,937,767 | 13,755 | 1,708,760 | 88,953,824 | 13,755 | 1,708,760 |
| decode_block | 942,967 | 0 | 0 | 942,967 | 0 | 0 |
| monitor_replay | 1,507,095,380 | 20,324 | 127,764,596 | 1,509,807,245 | 20,324 | 127,764,596 |
| flush_widest | 148,246 | 12 | 38,744 | 148,662 | 12 | 38,744 |
| sweep | 58,939,605 | 11,078 | 9,589,862 | 58,676,738 | 11,079 | 9,589,878 |
| state_clone | 5,073,311 | 5,677 | 16,453,672 | 5,073,607 | 5,677 | 16,453,672 |
| feed_write | 1,605,898,468 | 20,324 | 127,764,596 | 1,604,418,197 | 20,325 | 127,773,052 |
| feed_read | 1,354,637,948 | 19,122 | 138,723,056 | 1,343,459,204 | 19,124 | 138,729,712 |

Source lines at `bef13da` (the crates in the layout before the groups):

| package | lines | package | lines |
|---|---|---|---|
| bin/risex-audit | 8,375 | crates/risex-layout | 854 |
| bin/risex-indexer | 8,224 | crates/risex-log | 1,494 |
| bin/risex-watch | 508 | crates/risex-monitor | 1,822 |
| crates/risex-abi | 146 | crates/risex-order | 483 |
| crates/risex-api | 1,721 | crates/risex-reducer | 795 |
| crates/risex-config | 335 | crates/risex-source | 1,388 |
| crates/risex-feed | 1,600 | crates/risex-state | 5,285 |
| crates/risex-gate | 547 | crates/risex-store | 332 |
| crates/risex-history | 948 | crates/risex-testkit | 172 |
| crates/risex-import | 1,666 | crates/risex-views | 1,868 |
| crates/risex-index | 1,831 | **total** | **40,394** |

Source lines at the merge:

| package | lines | package | lines |
|---|---|---|---|
| bin/risex-audit | 8,398 | crates/risex/risex-abi | 146 |
| bin/risex-indexer | 8,218 | crates/risex/risex-api | 1,722 |
| bin/risex-watch | 508 | crates/risex/risex-config | 335 |
| crates/dev/risex-gate | 547 | crates/risex/risex-dapp | 974 |
| crates/dev/risex-testkit | 175 | crates/risex/risex-import | 1,666 |
| crates/rise/rise-history | 919 | crates/risex/risex-index | 1,837 |
| crates/rise/rise-log | 1,494 | crates/risex/risex-layout | 854 |
| crates/rise/rise-order | 483 | crates/risex/risex-monitor | 1,822 |
| crates/rise/rise-plugin | 379 | crates/risex/risex-state | 5,298 |
| crates/rise/rise-source | 1,388 | crates/risex/risex-views | 1,861 |
| crates/rise/rise-store | 346 | **total** | **40,970** |
| crates/rise/risex-feed | 1,600 |  |  |

Later tasks measure source lines against the merge's 40,970.

### Deterministic gate counts (`499b893`)
`scripts/gate-run.sh` now builds with `--cfg gate_fixed_hash` (fixed hash seeds). Three `scripts/gate-local.sh HEAD` runs (ASLR off) gave identical instructions, allocations and bytes in all twelve cases. Later tasks measure the gate against these; a base measured before `499b893` has random seeds and is not comparable to within 1 %.

| case | instructions | allocs | bytes |
|---|---|---|---|
| reduce_all | 85,351,449 | 6,819 | 777,032 |
| reduce_reporting | 135,724,979 | 6,891 | 779,352 |
| reduce_oracle | 25,077,022 | 5,771 | 2,737,672 |
| parse_frames | 10,938,871 | 2,177 | 510,261 |
| orderer | 88,889,056 | 13,755 | 1,708,760 |
| decode_block | 942,967 | 0 | 0 |
| monitor_replay | 1,517,460,248 | 20,322 | 127,761,444 |
| flush_widest | 148,954 | 12 | 38,744 |
| sweep | 58,507,255 | 11,073 | 9,589,286 |
| state_clone | 5,073,194 | 5,677 | 16,453,672 |
| feed_write | 1,613,298,215 | 20,322 | 127,761,444 |
| feed_read | 1,343,447,482 | 19,122 | 138,723,992 |

### Closing gate (`86a69dbd` against task 0's `13ee848`)
`check-gate.sh` refused two cases on allocations alone: `monitor_replay` and `feed_write`, 20,322 to 20,328 per pass (+6, +0.03 % over the 0.02 % bound), while their instructions fell 5.59 % and 5.95 %. The six came in two steps, each within the bound when it landed: +2 before phase 2's baseline `fbeecfa` (its gate run already shows 20,324; the saved runs do not say which commit), and +4 in phase 3's touched-set change (`afe735a4..1de9abb2`), which took `reduce_reporting` 29.97 % and `monitor_replay` 2.93 % lower in instructions for four allocations per pass. `sweep` warns at +1.25 % instructions; every other case is flat or lower.
