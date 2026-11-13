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
Thin LTO comes closest on M1 (−17.7 %, a median 3.0 points short of the bar) and also gains 12 % to 13 % on
the view sweep and the widest account view; one codegen unit gains 14 % on M1 and 18.5 % on the sweep.
Both are consistent across runs (the slowest thin-LTO run, 175,723 µs, and the slowest one-codegen-unit run,
172,412 µs, are faster than the fastest baseline run, 187,786 µs), but the plan's rule is the plan's rule and neither crosses it. They are
the first two candidates if a later plan sets a lower bar. Fat LTO is worse than thin on every figure and
costs 13 s more to build than the baseline and 22 s more than thin LTO. P5 should change no generated code (not checked), and its M1 (+3.4 %) is inside the noise, so it is
kept as the plan says. Its M3 figures look worse (sweep +14.4 %), but M3 moves by that much without any
change of code: the same two configurations measured alternately, twice, give sweep 17.63 and 16.17 ms
without line tables and 15.42 and 16.22 ms with them, widest view 235.9 and 213.3 against 212.1 and
221.1 µs, clone 358.3 and 370.5 against 341.7 and 364.5 µs. M3 differs run to run by up to 15 %; the M3 columns are shown, but
no keep or revert call rests on them. Percentages are computed from the unrounded figures, so a last digit can differ from the rounded cells.
Median wall time of the replay and highest peak memory over ten runs, in s and MB: baseline 1.51 and 55, thin LTO 1.31 and 54, one codegen unit 1.35 and 53,
fat LTO 1.29 and 54, P5 1.52 and 56, native 1.43 and 55; no setting changes peak memory by more than the 3 MB the baseline itself spans (52 to 55).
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
reverted, nothing about it is in the code. Its largest effect is not one the rule judges: the replay's wall time fell from 1.51 s to 1.18 s (−21 %),
because reading the recorded blocks is 84 % of it and allocates heavily; the plan asks for wall time as a figure, not as the gain. Memory does not rise.
The direction is the same as thin LTO's and the two probably add up; a later plan that lowers the bar has a ready candidate in a three-line change.

**One reading the results turn on.** The plan defines one noise, M1's 10.4 %, and one gain rule; it is applied as written to the parse bench as well.
Judged against the parse bench's own interval (0.6 %), thin LTO (−3.1 %), one codegen unit (−3.8 %) and `mimalloc` (−4.3 %) each gain 3 % or more, and
thin LTO and one codegen unit show no loss beyond the noise elsewhere, so under that reading they would be kept. That reading was not taken (ledger: Ruling);
the three were measured together never, and the owner of the plan may want to decide it.

## 3. Where the CPU goes

**Tool:** macOS `/usr/bin/sample` (the plan's preferred `samply` was not installed and installing was not allowed). It samples every thread of a
process at a fixed interval and writes a call graph with symbol and, where the compiler kept it, line. Shares
below are of the *non-idle* samples (a thread parked in `__psynch_cvwait`, `kevent`, `mach_msg` and the like is not
counted). The binaries are the committed profile (P5, line tables). Names that `sample` leaves mangled are read
by hand: `core::str::converts::from_utf8` is the one that matters. Calls that were inlined cannot be told apart
from their caller, which limits what can be separated below.

### 3.1 The reducer: the replay

36 runs of the 1,000-block replay in a shell loop, each sampled for 1 s starting 0.15 s after launch (1 ms interval, so the
process start and the snapshot write at the end are outside the window): 26,239 non-idle samples (36 s sampled, 26 s of them non-idle; the plan asked for at least 30 s of samples). The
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

## 4. The result

Branch head (release profile with line tables, `has_resting`), against section 1. Clean build: a fresh target directory, both
binaries.

| | Baseline | Head | Change |
|---|---|---|---|
| M1 replay, median `apply_micros_total` (ten runs, spread) | 195,144 µs (20,201) | **131,742 µs (14,451)** | **−32.5 %** |
| M1 per transaction | 0.82 µs | 0.55 µs | |
| M1 wall time, median of ten; peak memory | 1.50 s; 54 MB | 1.41 s; 54 MB | −6 %; none |
| M2 `one_pass_no_state` per 200 frames (per frame) | 683.4 µs (3.42 µs) | 660.1 µs (3.30 µs) | −3.4 %, not a target |
| M3 `sweep` | 17.40 ms | 13.85 ms | −20.4 %, see below |
| M3 `account_view_widest` | 218.6 µs | 205.3 µs | −6.1 % |
| M3 `state_clone` | 323.0 µs | 367.1 µs | +13.6 %, see below |
| Clean release build | 54 s | 47 s | |

The end state of the replay equals `baseline.snap` (`diff-snapshots`: `"different": {}`). M1's ten runs at the head:
126,997 127,081 128,513 130,837 131,029 132,455 133,543 133,932 139,544 141,448 µs. The whole gain is `has_resting`, as
section 5 shows: M2 and M3 run code the change does not touch, and their differences from the baseline are the
run-to-run variation of section 2 (the same code measured as 323 to 371 µs for `state_clone` and 15.4 to 19.9 ms for `sweep`). The head's `sweep` of 13.85 ms is below every figure of that range: the
−20.4 % is not shown to be variation and is not explained here; `state_clone` at 367 µs is inside the range.

**Mainnet, 20 minutes after `caught up`** on the head's binary, from the snapshot of 3.3 (block 26,967,997, so
a longer catch-up than that run's): started 20:20:30, caught up 20:21:22 (2,325 blocks in 49 s), stopped with SIGTERM at 20:41:23.
**Exit 0. 0 reducer errors, 0 pending errors, pending equal to sealed, 0 rollbacks, 0 undecodable logs, 0 unconfirmed grids,
0 broken blocks, 0 timestamp mismatches, 0 copies of a first shred differing, 5 snapshots written, 0 failed.**
3,528 blocks (26,967,998 to 26,971,525), 976 sealed from shreds and 2,552 from receipts (2,325 of them catch-up), 19 completed blocks,
373,871 transactions from shreds (about 311 per second over the 1,201 s after catch-up, 1.85 times run C's 168). The process used 38.7 s of CPU in the last
1,196 s, **3.2 % of one core**. Two things that were not about the build: the public RPC gave no answer
within 10 s once (one fetch timeout, retried after 200 ms) and the shred stream disconnected once, after 1,156 s and 2.29 GB, and
reconnected with a gap (26,971,283 to 26,971,432; `stream_gaps` 1). Before the disconnect pending was not ahead for 60 blocks (they all came from
receipts), so 227 of the 1,203 blocks after catch-up were sealed from receipts (19 %, run C 3.3 %). The cause is not established;
the link was not measured during this run.

Microseconds, p50 / p90 / p99 / p99.9 / max, as in `2026-11-tail.md` (histogram upper bounds, shreds after catch-up):

| Stage | Run C (plan 12) | This run |
|---|---|---|
| `shred_queue` | 39 / 87 / 319 / 1,407 / 67,065 | 17 / 51 / 175 / 767 / 6,904 |
| `shred_queue_first` | 51 / 87 / 239 / 959 / 1,124 | 27 / 59 / 175 / 652 / 652 |
| `shred_parse` | 13 / 35 / 175 / 383 / 16,563 | 5 / 19 / 71 / 239 / 2,452 |
| `shred_handover` | 21 / 51 / 207 / 1,279 / 67,062 | 9 / 29 / 119 / 703 / 6,890 |
| `shred_to_applied` | 51 / 127 / 415 / 1,535 / 67,102 | 21 / 71 / 239 / 831 / 12,634 |
| `on_tx` | 3 / 23 / 79 / 223 / 15,846 | 0 / 6 / 25 / 87 / 1,894 |
| `on_seal` | 511 / 1,151 / 1,791 / 6,143 / 8,965 | 207 / 639 / 1,535 / 2,559 / 4,380 |
| `snapshot_copy` | 4,607 / 8,497 / 8,497 / 8,497 / 8,497 | 2,303 / 3,413 / 3,413 / 3,413 / 3,413 |
| `tail_shred_late` | 262,143 / 786,431 / 983,039 / 1,179,647 / 1,183,288 | 589,823 / 917,503 / 1,235,276 / 1,235,276 / 1,235,276 |

Counts here: 373,374 shreds timed, 881,927 pending transactions, 3,528 seals, 255,577 fetch polls summing to 107,103 µs.

**What one run can show.** Every stage but `tail_shred_late` is lower (that one, how late a shred is against its block's seal, rose at the median from 262,143 to 589,823 µs and at p99 from 983,039 to 1,235,276 µs, with 7,173 shreds against 4,074; it is not a stage the indexer's CPU acts on and this document does not explain it), the median of `shred_to_applied` by 30 µs and its p99 by 176 µs. That is
more than plan 11's run-to-run difference at the median (47 and 35 µs), but this run cannot say why. Run C was taken with the
laptop at a load average of 7.8 from a browser, a container runtime and other applications; nothing is recorded of the load of this one
except that nothing was built or tested during it. The code in between is the line tables (no effect on speed was measured) and `has_resting`,
which runs inside `on_tx` and `on_seal` and which the replay says is 30 % of the reducer's apply time; the reducer is 7 % of the live process.
So a part of the lower `on_tx` and `on_seal` may be the change, and the stream stages (`shred_queue`, `shred_parse`), which it does not touch, are
lower too, by the same order. One run cannot separate the two, and it cannot show a few microseconds.

## 5. What was kept, what was not, and what is next

| Change | Number | Rule | Outcome |
|---|---|---|---|
| P5 `debug = "line-tables-only"` | replay +3.4 % (noise 10.4 %) | always | **kept** |
| P1 `lto = "thin"` | replay −17.7 %, parse −3.1 %, sweep −12.5 % | gain over 20.7 % | reverted |
| P3 `codegen-units = 1` | replay −14.2 %, parse −3.8 %, sweep −18.5 % | gain over 20.7 % | reverted |
| P2 `lto = "fat"` | replay −7.8 %, build +22 s over the baseline | 3 % over P1 | reverted |
| P4 `target-cpu=native` | replay −8.7 %, parse −2.3 % (on P5, before the fix below) | never committed | not committed |
| `mimalloc` in the two binaries | replay −9.3 %, parse −4.3 %, peak memory 54 → 47 MB | gain over 20.7 % | reverted |
| F1 orderer shares a transaction | clone 0.6 % of the live process (3 % needed) | 3 % | not made |
| F2 a sealed log is decoded once | the decode at a seal 0.1 % (3 % needed) | 3 % | not made |
| F3 `Book::has_resting` for `rest_gap` | replay **−30.5 %** alone (195,144 → 135,633 µs), reducer share of the path 48.8 % | 10 % of the reducer, under 30 lines | **kept** |

`target-cpu=native` would add about 9 % to the replay (inside its noise) and 2 % to the parse. It was measured on P5 alone; no
setting was measured on top of `has_resting`. It is a build for one CPU family and is not committed, as the plan says.

**What the profile shows that was not changed, ranked** (a share of what it names; the live process uses 3 % of a core, so
none of these is a CPU problem today):

1. **Three settings just under the bar, probably additive:** thin LTO, one codegen unit and `mimalloc` each gain 9 % to 18 % on the replay (every run of thin LTO and of one codegen unit is faster than the baseline's fastest;
   the two slowest `mimalloc` runs, 200,908 and 205,060 µs, are inside the baseline's range), with no memory increase (`mimalloc` lowers it), and together they were never measured. The 20.7 % bar comes from a noise of 10.4 % that
   the baseline's slowest and fastest run set; with the head's 14,451 µs spread (11 % of its median) the bar would be about the same. A later plan can measure the three
   together against the head, ten runs each, and decide with its own bar.
2. **The sealed fetch is 25.3 % of the live process:** HTTP, TLS decryption (3.8 %), gzip inflation (6 %) and parsing the JSON-RPC answer into a
   `serde_json::Value` first (`try_deserialize_ok`, 9 %). It runs once per block, off the shred path.
3. **The stream task is 27.7 % (socket, TLS, WebSocket frames) plus 12.9 % (parse):** in the parse bench 55 % of the time is skipping fields the
   parser does not use (`ignore_str` 26.7 %, string scanning 35.3 %). A parser that does not scan the text it skips (a SIMD JSON parser,
   which the plan puts out of scope) is the only large gain left in the parse; no change under 30 lines exists without a new dependency.
4. **Allocation and freeing are 13.2 % of the live process and 23.4 % of the replay**, almost all in `serde_json::Value` trees. The replay's reader
   (`parse_envelope`) parses every recorded block into a `Value` and reads it out again: 77 % of the sampled CPU time of the replay, and only `risex-audit`
   uses it. Reading the recorded block straight into its type would shrink the largest part of the offline tools' time and does not touch the live path.
5. **The rest of the reducer:** event decoding about 12 % of it (the generated `RisexEventsEvents::decode_raw_log`, and the `alloy_sol_types::Error` dropped
   after a failed decode, 3.6 %), `Oracle::prices` 7.1 %, `Book::finalize_or_retain` 6.2 %, `Oracle::is_seeded` 5.7 % (shares before the change; the reducer was not
   re-profiled after it).
6. **`state_clone` and the snapshot copy:** 0.32 to 0.37 ms for the clone in the bench; the copy while running was 2.3 ms at the median (run C 4.6 ms), taken
   five times in the run. Nothing to do at this size.
7. **The orderer's clone (0.6 %) and the second decode at a seal (0.1 %):** not worth their diff at the live load; they stay unless the load grows by an
   order of magnitude.

**Not verified:** the split of the reducer's live time into pending and sealed (inlined; both apply the same transactions); the live shares rest on 862
samples, good to about one point at 10 %; no setting was measured on top of `has_resting`; the cause of the stream disconnect and the 10 s fetch timeout of
the 20-minute run; whether the lower latency in 4 comes from the change or from a quieter machine.

## 6. The three settings together, measured again and kept

Section 2 reverted thin LTO, one codegen unit and `mimalloc` because none cleared a bar of twice the replay's
noise (20.7 %). That bar was too strict for settings whose every run beat the baseline's best, and the three
had never been measured together. They were measured again against the head of section 4, with the runs
interleaved so that a drift of the machine falls on all three alike: 15 replays each of the head, the head
with `lto = "thin"` and `codegen-units = 1`, and that with `mimalloc` in the two binaries.

| Binary | Apply, median µs (min to max) | Wall, median s | Peak memory, MB |
|---|---|---|---|
| head (section 4) | 142,646 (136,421 to 158,412) | 1.47 | 46 to 50 |
| thin LTO, one codegen unit | 122,130 (117,573 to 127,475), **−14.4 %** | 1.34, −9 % | 46 to 50 |
| the same with `mimalloc` | 117,937 (113,713 to 122,006), **−17.3 %** | 1.09, **−26 %** | 40 to 41 |

The slowest run with the two build settings (127,475 µs) is faster than the head's fastest (136,421 µs), and
the slowest with all three (122,006 µs) is faster still. The end state of the replay equals the head's for
both (`diff-snapshots`: `"different": {}`). The suite (586) and clippy pass. The parse bench, which links the
system allocator, gives `one_pass_no_state` 670.6 µs per 200 frames against 660.1 µs at the head: no change.

**Kept, all three.** The rule used here, set before measuring: the build settings stay if the median apply
time improves by 5 % or more and wall time is not worse; `mimalloc` stays on top if it improves apply or wall
time by 3 % or more and peak memory does not rise by more than 25 %. `mimalloc` adds 3.4 % on the reducer and
19 % on wall time, where reading the recorded blocks allocates, and lowers peak memory by about 8 MB.

Against section 1's baseline the replay's apply time is now 117,937 µs against 195,144 µs, **−40 %**
(0.49 µs per transaction against 0.82). The two figures are from different sittings, and the head's own
median moved from 131,742 µs in section 4 to 142,646 µs here, so the −40 % is good to a few points.

Not measured: the live process with these settings (no mainnet run was made after this change), and the
clean build time with thin LTO and one codegen unit together (section 2 has 45 s and 57 s for each alone).
