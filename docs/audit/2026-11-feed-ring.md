# The consumer feed, first slice: a shared-memory ring of the monitor's updates

Plan 35 (`docs/superpowers/plans/2026-11-20-risex-indexer-35-feed-ring.md`), the first slice of
[`2026-11-18-consumer-feed-design.md`](../superpowers/specs/2026-11-18-consumer-feed-design.md) (section 11 is what the
owner chose). RISE mainnet, chain id 4153. Run on 2026-11-20 on a development machine (Apple M4 Max, 14 cores,
macOS, Docker 29.8) that was not quiet: other sessions were running (load average 2 to 7). The design of the crate is
`crates/risex-feed/DESIGN.md`; the run book is `docs/operations.md` section 15.

## 1. What a consumer can now do

A process on the same host as the indexer can follow every update the liquidatable monitor publishes, hold every
account's risk record and every market row in its own memory, and compute the same verdicts the monitor does,
without the indexer knowing it exists and without the indexer ever waiting for it:

- `shred-indexer run --monitor --feed <path> [--feed-size <bytes>]` writes the ring.
- `risex_feed::Mirror::open(path)` and `step()` (a Rust consumer links the crate) applies the frames to a
  `risex_views::Shard`, the code the monitor runs, and reports each commit with the units that changed.
- `feed-watch --feed <path>` is the first consumer: one JSON line per unit whose verdict changed and per account
  whose Cross balance, or an Isolated position's balance, crosses zero, with the lag from the writer's commit. In the
  compose file it is the `watch` service, on a tmpfs volume shared with the indexer.

## 2. What is published, and what is not

Published: the monitor's publisher's emission stream, each update once, in order, before routing: the start's
stream (a `Reset`, every market's row, every account's record, a `Commit`), then every record, market row,
`Suspect`, `Settled`, `Reset` and `Commit` that passes `Fanout::send`. A commit is a frame with the transaction's
position and the writer's wall clock.

Not published: a shard's own recovery (the `Reset` and `republish` for one shard that fell behind); the `Event`,
`Level` and `Seal` message classes; anything for a reader that starts late (it stops with `TooLate`). The in-process
shards, the JSON-lines consumer and the metrics are as they were.

## 3. The rule, its tests and its model

One writer stores a frame's words and then the published counter; a reader copies a frame, then loads the counter
again, and if the writer may have reached what it copied, it is lapped and says so. The distance is
`capacity - 2 * MAX_FRAME/8` words (one push writes a filler header and then a frame, so it reaches up to twice the
largest frame past the counter). Every access to the mapped file is through `AtomicU64`; the only `unsafe` is one
cast in `crates/risex-feed/src/map.rs`, with a `// SAFETY:` comment that says what must stay true and what an
operator must not do.

| Proof | What it shows |
|---|---|
| `tests/frame.rs` | a round trip over generated frames (0 to 256 legs, every `Unknown`, both margin modes, every kind; coverage asserted), the committed bytes of one frame of each kind (written from the layout by an independent script, not from the code), 257 legs refused, a flipped bit is refused or another whole frame, arbitrary bytes never panic; `encode` allocates nothing (counting allocator, own process) |
| `tests/ring.rs` | write then read back; a wrap with every frame of 1, 3, 4, 9, 12 and 38 words at every place from 1 to 80 words before the end (padded, exact and with room: every pair); an opened-before-write reader gets `None`; `TooLate` at the exact boundary; lapped at one word beyond the guard and stays lapped; a new run in the same file changes the run id and an old reader gets `OtherRun`; another size is replaced, not resized under its readers; wrong magic, version, capacity, truncated, missing; `TooLarge` leaves `Lost` that every reader stops at |
| `tests/ring.rs`, threads | a writer at full speed for 2 s against readers that spin, that sleep 1 ms a frame and that sleep 50 ms a thousand frames: every frame any reader returned was whole and in order (checked against a function of its number); a paced writer (100,000 frames a second) and a spinning reader lose nothing (100,100 of 100,100) |
| `tests/ring_model.rs` | `stateright`, every interleaving of word stores and loads: the rule holds on rings of 8 words (14,152 states, frames of any 1 to 3 words) and 16 words (four length patterns, a filler crossed by the reader); **without the second check a torn frame is returned (found in 36 steps)**; with a guard of one largest frame a push that pads reaches the reader's words (found) |

What happened in the thread test (release, Apple silicon, weak memory): the writer pushed about 410 million small
frames in 2 s, 2.5 billion words, far faster than any decoding reader; the two spinning readers were lapped after
60,000 to 100,000 frames, the 1 ms reader after 2 to 20, the 50 ms reader after 1,000 (each exactly where the
rule says). No torn frame was returned in any run (three release runs, and the debug runs). The model is
sequentially consistent: it does not check the fences, which rest on the argument in `DESIGN.md` and the threads.

## 4. Without `--feed` nothing changes; with it, the writer's cost

- `MonitorOptions` gains one field. The report's three feed fields are skipped when zero and the status line's
  feed counts appear only with a feed (a test compares both with and without). `alloc-count` on the ten old cases
  through `scripts/check-gate.sh`: all `ok`, allocations equal (`sweep`, which iterates a randomly seeded map, moved
  by -0.14 %, inside its 6 % slack and the same size as run-to-run noise on the same code).
- The writer allocates nothing: `feed_write` (the monitor replay with every emission also written to a ring)
  makes 20,322 allocations against `monitor_replay`'s 20,323. Two new gate cases, `feed_write` and `feed_read`, are
  reported as `new`; their thresholds entries are `monitor_replay`'s, marked provisional.
- **Instruction counts were not measured**: Valgrind runs on Linux only. CI will count them; the difference
  between `feed_write` and `monitor_replay` there is the writer's cost per pass.
- A first wall-clock figure on this machine (release, 15 passes each, interleaved): `monitor_replay` 121.0 ms,
  `feed_write` 141.5 ms: **+20.5 ms a pass** of 13,023 transactions and about 30,900 frames, 0.66 µs a frame and
  1.6 µs a transaction, at a flush after every transaction. The ring file is new for every pass, so every page is
  first touched in the pass: an upper bound for a ring that has been round once. This is the gate's replay, not the
  pending thread and not live.
- The pending thread pays, for each emission: a branch, one encode into a 59 KB scratch array held by the writer, a
  copy of the frame's words into the mapped file with relaxed stores, one release store, and, for a commit, one
  `SystemTime::now`. It reads nothing a reader wrote. The three counters are copied to the status line's atomics
  once at the end of a publish.

## 5. The mainnet proof

The range of earlier phases, 27,052,810 to 27,065,178 (12,368 blocks, 2,673,107 transactions, one block a second),
through the monitor with a feed (`bin/risex-indexer/tests/feed_log.rs`, ignored, on a copy of `data/mainnet`; the
original was not written). A mirror was stepped to idle after every block and compared with `Monitor::units()`:

| Shards | Rollbacks injected | Mark pushes | Blocks compared | Differences | Frames | Bytes |
|---|---|---|---|---|---|---|
| 1 | 334 | 5 | 12,368 | **0** | 6,287,592 | 21.39 GB |
| 2 | 334 | 5 | 12,368 | **0** | 6,287,592 | 21.39 GB |
| 4 | 334 | 5 | 12,368 | **0** | 6,287,592 | 21.39 GB |

The ring is the same at every shard count, to the frame: each emission once, whatever the shards do. The
forced shard reset at four shards (a shard held while its queue of 8 overflows, then rebuilt) is
`crates/risex-monitor/tests/feed.rs`: the ring holds one `Reset` (the start's) and the publisher's records and rows
once each, the mirror equals the full pass after every block (Review Focus 5).

What the ring carries (one shard, no injected rollbacks or pushes, the same range):

| Flush | Frames a second | Bytes a second | 64 MiB holds |
|---|---|---|---|
| after every transaction | 499 | 1.71 MB | 39 s |
| every 32 transactions (the service's default) | 107 | 194 KB | 346 s |
| once a block | 50 | 46 KB | 1,444 s |

The opening set is 13,948 frames, 2.48 MB. The largest frame was 12,264 bytes (an account in 53 markets; the format
takes 256); the largest block, 12.9 MB at one flush per transaction and 1.5 MB at the default.

## 6. Two processes, for real, and the reader's lag as first seen

`bin/risex-indexer/tests/feed_two_process.rs` is the writer's process: the monitor over the same recorded log (a
copy), each block's transactions spread over the block's own second, a feed on, a flush after every transaction (at
the chain's spacing the loop finds nothing more ready). Beside it, two real `feed-watch` processes read the ring, one
with `--spin` and one with `--poll-us 200`. **This is not `shred-indexer run`**: the binary has no recorded-source
mode, and the snapshots on this machine are at block 27,065,179 while the chain was at 27,534,520, 469,000 blocks
(five days) behind, which the public endpoint would take hours to catch up. The monitor and the ring are the
service's; the shred stream, the orderer and the sealed side are not in this run.

Their verdict lines were compared with the monitor's own output file (the lines `--monitor-out` writes).

| Run | Commits read each | Verdict lines | Equal to the monitor's | Spinning lag p50 / p99 / p99.9 / max | Polling (200 µs) lag p50 / p99 / p99.9 / max |
|---|---|---|---|---|---|
| 300 blocks at the chain's pace (301 s, 29,328 transactions) | 29,628 | 0 | yes (both empty) | 6 / 21 / 35 / 59 µs | 207 / 319 / 351 / 534 µs |
| 130 blocks at ten times the pace, marks of every market moved to 90, 70, 50, 100 % every 30 blocks | 13,472 | 10,822 | **yes, both** | 6 / 25 / 9,215 / 11,817 µs | 175 / 319 / 9,215 / 11,780 µs |

The machine's load average was 5.4 falling to 2.1 in the first run and 3.1 rising to 6.8 in the second; both
runs shared the 14 cores with other work. Lag is the reader's wall clock when it read the commit, minus the writer's
when it wrote it, over every commit but the opening set's. The 9 to 12 ms at the top of the second run are the
commits that follow a mark push, which republish thousands of records in one flush; the chain's own pace has no such
commits in this range. **This is a first look at the reader's lag, not the latency acceptance.** The writer here is
the monitor alone, the machine was not quiet, and the figures were taken once.

## 7. Every limit of this slice

- A reader must start with the indexer: it attaches at the first frame and gets `TooLate` if those are overwritten.
  Late join and resync are the next slice (the snapshot service).
- A lapped reader, a reader on another run, a `Lost` marker and a malformed frame are errors that stop it: nothing
  resynchronises, by design. A reader that restarts after a new run of the indexer gets its first frames (the compose service restarts on
  failure); one that was lapped, or is late, fails again until the indexer is restarted with it, and catch-up
  after a restart can lap the default ring in seconds.
- The ring does not say that the writer ended. `feed-watch` ends clean only with `--until-idle-ms`.
- The default ring (64 MiB) holds about six minutes at the default flush; a reader that falls behind further is lapped.
- An account in more than 256 markets (none on mainnet: the most seen was 53) is not published: a `Lost` frame
  replaces it, every reader stops, the run goes on and the loss is counted and logged once.
- The same host only: the file must be on a file system both sides map and share (tmpfs in the compose file); not a
  network file system; one writer per path; nobody may truncate or shrink the file under a running process (a bus
  error in that process). The writer retires a ring of another size (its readers get `OtherRun`) and replaces it,
  reuses one of the same size in place (the old readers then see another run), and refuses a file that is not a
  ring. A new file is written whole at create.
- No wake-up across processes: a reader spins or polls. The two figures in section 6 are the two ways.
- Only the monitor's update stream: no `Event`, `Level` or `Seal` messages, no relay, no Windows.
- `unsafe` exists in one module (`map.rs`); the model checks the rule under sequential consistency, not the fences.
- `feed-watch`'s below-zero check looks at the accounts whose record came with a commit, those the shard lists as not
  healthy, and those last seen below zero: an account that is healthy and negative cannot exist (`balance >= margin
  >= 0`), so it sees every crossing, but it recomputes the units of every unhealthy account at every commit.
- Dependency: `memmap2` 0.9.12 (MIT OR Apache-2.0; its one dependency, `libc`, was already locked) is the only new
  package in `Cargo.lock`.

## 8. What is not shown

**The live cost of the writer on the pending thread.** The pending thread's budget is about 30 µs from a shred's
arrival to applied and about 55 µs to a verdict. The figures above are the gate's replay (allocations, and a
wall-clock difference on a busy laptop) and the writer's cost in a process of its own; whether the copy is lost in the
noise or visible in the live loop is for `scripts/live-compare.sh`, ring on against ring off, on a quiet host. It was
not run here and the two-process lag figures are not that acceptance.

Also not run: the compose stack with the `watch` service up (`docker build` and `docker compose config` were run, the
containers were not started: no snapshot near the tip); `typos`, `cargo machete` and `cargo deny` (not installed
here; `memmap2`'s licence is in `deny.toml`'s list; one dev-dependency the review found unused was removed, so `machete` should pass, which is not shown); instruction counts
(no Valgrind); `shred-indexer run --feed` against the live chain.

## 9. Checks

`cargo fmt --all --check`, clippy `-D warnings` on the workspace with all targets, `cargo nextest run --workspace`
(1,168 passed, 22 skipped; 1,116 before; 96.4 s in the runner, under the 3 minutes), doc tests, doc build with
warnings as errors, `cargo bench --workspace --no-run`, `scripts/check-loc.sh origin/main` (rose 1,890, all stated;
the plan expected about 900: the format and its tests' comments, the ring, the mirror, the monitor's writer, two gate
cases and a new binary), `scripts/check-file-length.sh` (`monitor.rs` is 738 lines, a warning under the 800 limit),
`scripts/check-metrics.sh`, `scripts/check-commits.sh origin/main..HEAD`: clean. `scripts/check-gate.sh`: the ten old
cases `ok`, the two new ones `new`. `risex-audit shadow` of `origin/main` (built from a `git archive` in a scratch
directory) and of the head over `fixtures/replay` (100 blocks, 13,023 transactions): 0 errors both, `diff-snapshots`:
**0 different fields** (13,860 balances, 54 books, 405 fees, 2,154 gap entries, 54 markets, 54 oracles, 93,434
positions, 25,100 registry entries).

## 10. The whole-branch review

A fresh-context reviewer (Opus, not Fable: the owner's usage rule) read the branch against the plan's Review Focus. It
derived the lapping bound independently and found the rule, the fences, the emission wiring and the format correct.
No Critical finding. What it found and what was done:

| | Finding | Done |
|---|---|---|
| Important 1 | acquire loads on a read-only mapping are not defined by the language (only relaxed ones are): the `SAFETY` comment was true but not the condition | fixed: the reader's mapping is a type (`ReadOnly`) that can only do a relaxed load of one word; the acquire is a relaxed load and a fence. No test could fail first (not observable on aarch64 or x86); the type enforces it |
| Important 2 | a ring replaced for another size left attached readers idle for ever (no error, no restart) | fixed: the old ring is retired first (new run id, a counter no position equals), readers get `OtherRun`; test failed first |
| Important 3 | pages not reserved: on tmpfs a ring above the volume dies with a bus error mid-run, and the first lap takes first-touch faults on the pending thread | fixed: a new file is written whole with zeros at create (an error at start). The test (`blocks() * 512 >= len`) did **not** fail first on macOS, where `set_len` already reports blocks; the tmpfs behaviour is from the reviewer's reading of the kernel, not run here |
| Important 4 | the compose file and docs said a restart re-attaches; after a lap or a late start it cannot | fixed in the docs and the compose comment: a restart cures `OtherRun` only; catch-up can lap the default ring in seconds |
| Important 5 | an unused dev-dependency (`risex-source` in `risex-feed`) would fail `cargo machete` | removed (machete not run) |
| Minor, graded up | `--feed` aimed at a file that is not a ring deleted or overwrote it | fixed: refused, nothing touched; test failed first |
| Minor, graded up | `feed-watch` printed `below_zero:false` then `true` when a mark vanished and returned | fixed: an unknown balance keeps the unit in the set; test failed first |
| Minor (deferred) | the header and counter are loaded without a fence pair in `open`, so a reader opening during an in-place new run can pair the new run id with the old counter (a nanosecond window); the full-speed thread test returns at the first lapped reader and would probably not catch a missing reader `fence(Acquire)` (the model does not check fences); some tests assume timing (a paced reader not descheduled for 30 to 45 ms, a child process opening the ring within 700 ms, a shard rebuild landing in blocks 16 to 19); the mirror test compares records for users 0 to 1,999 only and never rows (the mainnet proof compares units); small claims (spec §11 says the counter is in bytes, the code counts words; "exactly where the rule says" is not asserted; `next` returns `None` before it looks at the run id; the per-push fence and the first-touch faults are not in the cost list) | listed, not fixed |

The reviewer also advised that the live ring-on against ring-off comparison include one and several spinning
readers: on ARM the writer's per-push fence can wait on cross-core invalidations of lines the readers hold, so
"a tenth consumer costs the indexer nothing" is not shown by a run without readers.
