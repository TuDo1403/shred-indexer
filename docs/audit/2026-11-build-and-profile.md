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
