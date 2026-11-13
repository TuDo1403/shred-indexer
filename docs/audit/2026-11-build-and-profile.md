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

## 3. Where the CPU goes

**Tool:** macOS `/usr/bin/sample` (the plan's preferred `samply` was not installed and installing was not allowed). It samples every thread of a
process at a fixed interval and writes a call graph with symbol and, where the compiler kept it, line. Shares
below are of the *non-idle* samples (a thread parked in `__psynch_cvwait`, `kevent`, `mach_msg` and the like is not
counted). The binaries are the committed profile (P5, line tables). Names that `sample` leaves mangled are read
by hand: `core::str::converts::from_utf8` is the one that matters. Calls that were inlined cannot be told apart
from their caller, which limits what can be separated below.

### 3.1 The reducer: the replay

36 runs of the 1,000-block replay in a shell loop, each sampled for 1 s starting 0.15 s after launch (1 ms interval, so the
process start and the snapshot write at the end are outside the window): 26,239 non-idle samples, 26 s. The
replay is one thread. Reading and decoding the recorded files is reported apart from the reducer.

| | share |
|---|---|
| reading and decoding the recorded blocks (`FileSource::block`, `parse_envelope`) | 84.1 % |
| the reducer (`State::apply_tx`) | 13.5 % |
| everything else | 2.4 % |

Top 20 functions by self time, of the whole process (reader included):
`core::str::from_utf8` 9.7 %, `_xzm_free_main` 9.2 %, `_xzm_xzone_malloc_tiny` 7.8 %, `serde_json SliceRead::skip_to_escape`
6.5 %, `BTreeMap::insert` 4.4 %, `_platform_memcmp` 4.2 %, `<deduplicated_symbol>` 4.2 %, `_platform_memmove` 4.2 %, `read`
4.1 %, `serde_json` struct `deserialize` 3.4 %, **`Book::resting_steps` 3.3 %**, **`Book::claimable_of` 3.0 %**,
`SliceRead::parse_str` 2.5 %, `__open` 2.4 %, `_malloc_zone_malloc` 2.1 %, `_free` 2.0 %, `MapAccess::next_key_seed` 1.5 % and
1.4 %, `BTreeMap IntoIter::dying_next` 1.4 %, `DYLD-STUB$$free` 1.4 %.

Top call paths by total time: `FileSource::block` 84.0 %; `parse_envelope` 77.0 %; `drop_in_place<serde_json::Value>`
under it 52.6 % (the recorded block is parsed into a `serde_json::Value` tree and then read out of it:
`Deserializer for &Value::deserialize_seq` 10.6 %, `BTreeMap::insert` 11.7 %); `SliceRead::parse_str` 18.7 %;
**`State::apply_tx` 13.3 %**, `State::apply` 10.3 %, `State::rest_gap` 6.6 %, **`Book::resting_steps` 5.6 %**, `State::book_op` 2.3 %.

The reducer alone (3,550 samples): `rest_gap` is 48.8 % of it, `resting_steps` 41.5 %, `claimable_of` 22.0 %
(self), `resting_steps` alone 24.1 % (self); event decoding (`decode_raw_log_with_config`, `risex_abi::decode_raw`,
dropping the `alloy_sol_types::Error` of a failed decode) about 12 %; `Oracle::prices` 7.1 %, `Book::finalize_or_retain` 6.2 %,
`Oracle::is_seeded` 5.7 %. Allocation and freeing are 0.65 % of the reducer, and 23.4 % of the whole process, almost all in the reader's
`serde_json::Value`.

### 3.2 The parse: `shred_parse`

The bench binary (`one_pass_no_state`) with `--profile-time 32`, sampled for 28 s: 22,652 non-idle samples, one thread.

Top self time: `serde_json SliceRead::skip_to_escape` 35.3 %, `deserialize_ignored_any` 18.6 %, `ignore_str` 5.8 %,
`ignore_integer` 5.5 %, struct `deserialize` 4.9 %, `mach_absolute_time` 3.9 % (the bench's clock), `StrRead::parse_str` 3.5 %, `has_next_key` 3.3 %,
`FixedBytes::deserialize` 2.8 %, `const_hex::decode_to_slice_inner` 2.4 % and `decode_inner` 2.1 %, `_xzm_xzone_malloc_tiny` 1.6 %, `has_next_element` 1.5 %,
`_xzm_free_main` 1.5 %, `VecVisitor` 1.2 %.

Top call paths: skipping fields the parser does not read (`ignore_str` 26.7 %, scanning the string for its end
35.3 %); decoding strings that it does read (`parse_str` 17.5 %, hex decoding of hashes and data about 5.5 %); `ignore_integer` 5.5 %;
freeing the parsed frames, 5.5 %. A frame is about 55 % skipped text.

### 3.3 The live process

`risex-indexer run` on mainnet from a snapshot of block 26,967,997 (`bootstrap`: 1,032 s, 30,826 requests, 25,106 users,
54 books, none failed), release build with line tables. Caught up at 20:05:44 UTC+7 (1,388 blocks in 25 s). Sampled for 301 s
starting 5 s later, every 5 ms (the sampler achieved about one sample per 6.7 ms): **862 non-idle samples**, so a share is good to about
±1 point at 10 %. The run was stopped with SIGTERM after 330 s: exit 0, 0 reducer errors, 0 pending errors, pending equal to
sealed, 1,720 blocks, 0 stream gaps, 0 fetch errors. Another process on the machine, the reducer profile of 3.1, ran during the
first minutes of the bootstrap, not during this run.

**CPU use:** `ps` read 6.24 s of CPU at the start of the window and 14.68 s at its end: **8.44 s in 301 s, 2.8 % of one core**
(sampling itself is included). The sampled non-idle time is about 5.8 s of it; the rest is time in threads the filter calls idle and the
sampler's own cost, so the shares are of the sampled time.

| Part of the live process | share |
|---|---|
| stream task: socket, TLS, WebSocket frames, send to the loop | 27.7 % |
| sealed fetch: HTTP request, TLS, gzip, JSON (`block_in_time`, `Ahead::block`) | 25.3 % |
| other: tokio runtime and driver, the snapshot writer, timers, kernel | 19.8 % |
| stream task: JSON parse of a shred (`one_pass`) | 12.9 % |
| the reducer, pending and sealed together (`Reducer::apply`, inlined into the loop, not separable; the two apply the same transactions) | 7.2 % |
| follow loop, the rest | 4.3 % |
| orderer, buffering and ordering | 2.1 % |
| orderer, the clone of each transaction into `Ordered::Tx` (`Vec::clone` in `Orderer::drain`, `shallow_clone_vec`) | 0.6 % |
| decode of every tracked log at a seal, in `run` | 0.1 % |

Allocation and freeing, wherever they occur (the sample's top frame is in the allocator, `__bzero` included): 13.2 %, 9.4 % without
`__bzero`. The frees of the clone's allocations are in the loop and are not separable; allocation of the clone is inside its 0.6 %.
Even doubled, the clone and its frees stay under 3 %. The reducer's own part of the live process, 7.2 %, is 0.2 % of one core.
Of it `risex_abi::decode` is 2.3 % of the process (1.7 % of it under the reducer's apply), `rest_gap` 2.8 %, `resting_steps` 1.6 %.
