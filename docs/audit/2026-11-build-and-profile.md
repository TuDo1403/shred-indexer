# Build settings and CPU profile

Plan 13. Everything here is measured on one host: Apple M4 Max, 14 cores, 36 GB, macOS 27.2, rustc 1.96.1.
Nothing else ran on it during a measurement, and nothing was built or tested during one.

## 1. Baseline

Commit `e22383a`, no `[profile.release]`, system allocator, default target CPU. Clean release build of
`risex-indexer` and `risex-audit`: 54 s (user 300 s).

**M1, the replay** of 1,000 blocks (26,946,853 to 26,947,852, 238,778 transactions, 0 errors), ten runs of
`risex-audit shadow`; `apply_micros_total` in µs, wall time in s, peak memory in MB:

| Run | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 |
|---|---|---|---|---|---|---|---|---|---|---|
| apply | 206,697 | 191,934 | 195,067 | 207,987 | 198,757 | 195,221 | 199,858 | 187,786 | 191,526 | 194,014 |
| wall | 1.62 | 1.47 | 1.49 | 1.52 | 1.50 | 1.51 | 1.51 | 1.47 | 1.49 | 1.52 |
| peak | 55 | 54 | 54 | 54 | 52 | 55 | 54 | 54 | 54 | 54 |

Median 195,144 µs (0.82 µs per transaction), spread 20,201 µs. **Noise is 10.4 %**, so a gain needs a median
more than 20.7 % better (and at least 3 %). Median wall time 1.50 s, peak memory 54 MB.

**M2, parse** (`shred_parse`, 200 frames per iteration): `one_pass_no_state` 683.4 µs, 3.42 µs per frame
(`one_pass` 1.541 ms, `two_pass` 2.773 ms). Criterion's confidence interval is 0.6 % wide.

**M3, views** (`RISEX_SNAPSHOT=start.snap`): `sweep` 17.40 ms, `sweep_unhealthy` 16.51 ms,
`account_view_widest` 218.6 µs, `market_view_all` 87.6 µs, `state_clone` 323.0 µs. Intervals about 1.4 % wide.

The end state of the first baseline run is kept as `baseline.snap` and every later replay is compared with
`risex-audit diff-snapshots` against it.

## 2. Release profile

Each setting alone against the baseline, a fresh target directory each, so the build time is a clean one
(`risex-indexer` and `risex-audit`). The end state of every replay equals `baseline.snap` (`diff-snapshots`:
`"different": {}` for all five). Percentages are against section 1's medians. The rule: a gain is better than
twice the baseline's noise, 20.7 %, and at least 3 %; a loss is worse than the noise, 10.4 %.

| Setting | M1 median µs (spread) | M2 µs / 200 frames | M3 sweep ms | M3 widest view µs | M3 clone µs | Build s | Kept |
|---|---|---|---|---|---|---|---|
| baseline | 195,144 (20,201) | 683.4 | 17.40 | 218.6 | 323.0 | 54 | |
| P1 `lto = "thin"` | 160,623 (23,330), −17.7 % | 662.3, −3.1 % | 15.22, −12.5 % | 189.8, −13.2 % | 313.3, −3.0 % | 45 | no |
| P3 `codegen-units = 1` | 167,360 (13,191), −14.2 % | 657.4, −3.8 % | 14.19, −18.5 % | 201.7, −7.8 % | 318.7, −1.3 % | 57 | no |
| P2 `lto = "fat"` | 179,989 (19,962), −7.8 % | 675.8, −1.1 % | 19.02, +9.3 % | 199.5, −8.8 % | 334.3, +3.5 % | 67 | no |
| P5 `debug = "line-tables-only"` | 201,691 (36,977), +3.4 % | 700.7, +2.5 % | 19.91, +14.4 % | 219.0, +0.1 % | 350.0, +8.4 % | 50 | yes |
| P4 native, on P5 | 178,071 (46,972), −8.7 % | 667.9, −2.3 % | 15.81, −9.2 % | 217.2, −0.6 % | 333.3, +3.2 % | 46 | never committed |

**Result.** No setting clears the threshold, so P1, P2 and P3 are reverted and there is nothing to combine.
Thin LTO comes closest on M1 (−17.7 %, a median 2.9 points short of the bar) and also gains 12 % to 13 % on
the view sweep and the widest account view; one codegen unit gains 14 % on M1 and 18.5 % on the sweep.
Both are consistent across runs (the slowest thin-LTO run, 175,723 µs, and the slowest one-codegen-unit run,
172,412 µs, are faster than the fastest baseline run, 187,786 µs), but the plan's rule is the plan's rule and neither crosses it. They are
the first two candidates if a later plan sets a lower bar. Fat LTO is worse than thin on every figure and
costs 22 s more to build. P5 changes no generated code, and its M1 (+3.4 %) is inside the noise, so it is
kept as the plan says. Its M3 figures look worse (sweep +14.4 %), but M3 moves by that much without any
change of code: the same two configurations measured alternately, twice, give sweep 17.63 and 16.17 ms
without line tables and 15.42 and 16.22 ms with them, widest view 235.9 and 213.3 against 212.1 and
221.1 µs, clone 358.3 and 370.5 against 341.7 and 364.5 µs. M3 differs run to run by up to 15 %; its figures
here are indications, and the M3 figure of a setting is not read as a loss or a gain.
`target-cpu=native` on top of P5 gains 8.7 % on M1 (inside the noise), 2.3 % on M2: it would add little,
and it is not committed.

### Allocator

`mimalloc` 0.1 as the global allocator of the two binaries, on top of P5. M1 on `risex-audit`, ten runs
(µs): 172,801 173,698 174,942 175,591 175,640 178,532 191,392 192,853 200,908 205,060; median 177,086
(spread 32,259), **−9.3 %** against the baseline's 195,144 (−12.2 % against P5's 201,691). Median wall time
1.18 s against 1.50 s. **Peak memory 47 MB against 54 MB** (−13 %; the 25 % limit is on an increase). M2 in a
bench binary linked with it (a temporary edit, not committed): `one_pass_no_state` 654.1 µs against 683.4 µs,
**−4.3 %**. The replay's end state equals `baseline.snap`. Clean build 54 s, as the baseline.

Neither M1 (−9.3 %) nor M2 (−4.3 %) reaches the 20.7 % bar, so the allocator is **not kept**: the diff is
reverted, nothing about it is in the code. The direction is the same as thin LTO's and the two probably add up,
and memory does not rise; a later plan that lowers the bar has a ready candidate in a three-line change.
