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
