# risex-watch: design

`feed-watch` is the first consumer of the feed: a separate process that follows the ring
`shred-indexer run --monitor --feed <path>` writes, keeps its own risk `Shard` (a `RiskWorker`) through `rise_feed::Mirror`,
and prints one JSON line per change. It is the fast signal the slower gauge `accounts_negative_equity` backs up.

| File | Responsibility |
|---|---|
| `src/main.rs` | The program: arguments, the `Mirror` loop, the joins and rejoins, the output, the exit codes |
| `src/watch.rs` | `Watcher`: what is reported at each commit (pure, no I/O); the lag histogram |

## What it prints

One line per unit that changed at a commit, in commit order:

- **A verdict change**, from the shard's `Change`s: `{"at":{"block","tx"},"user","address","market","verdict",
  "balance","margin","lag_us"}`; `market` is `null` for the Cross unit; `balance` and `margin` are WAD decimal
  strings, `null` when unknown.
- **A balance crossing zero**: `{"at",...,"below_zero":true|false,"balance","lag_us"}`, for the Cross balance or an
  Isolated position's own; `false` when it returns to zero or above or the account is gone.

`lag_us` is the reader's wall clock minus the writer's at the commit (`Frame::Commit::wall_ns`): both are
`CLOCK_REALTIME` of one host, so it is a lag, not a skew (a clock stepped between the two shows as a wrong figure
for a moment). A clean end writes one JSON line on stderr with the lag of every commit read (count, median, 99th,
99.9th percentile, maximum; the top of a bucket of an eighth of a power of two), taken when the commit is read. The
opening set's commit is not counted, and a reader that attached late carries the backlog's lag in its first commits.

## Why a balance below zero is computed here

A shard reports a verdict only when it changes, and "liquidatable" or "closeout" does not say the balance is
negative. `Watcher` reads each unit's balance in the verdicts the shard just found (`Shard::rechecked`: the monitor's
own arithmetic, no second fold) for the accounts the commit rechecked: those whose records came, those in a market
whose row changed, and every account with a unit that is not healthy at a move of its market (a healthy unit has
`balance >= margin >= 0`, so a mark move that takes an account below zero makes it unhealthy first or at once), which
includes those last seen below zero. It keeps the set of units below zero and reports the transitions. A commit costs
what the shard rechecked, not what is unhealthy: 20 ns beside 0.4 ms at 1,000 accounts below zero, `benches/watch.rs`.

## The program

`feed-watch --feed <path> [--spin | --poll-us <n>, default 200] [--out <file>] [--until-idle-ms <n>] [--no-rejoin]
[--join-wait-ms <n>, default 60,000]`. Each loop is `Mirror::step`; at idle it spins or sleeps; lines are flushed at
the commit that made them.

| Exit | When |
|---|---|
| 0 | `--until-idle-ms`: nothing new for that long after at least one frame. A ring has no end marker, so this is how a test or a recorded run ends; a service runs until stopped |
| 1 | the ring says the reader cannot go on: lapped with `--no-rejoin`, nothing to join from, another run's, a lost frame, malformed, not a ring of this version, unreadable; one stderr line says which |
| 2 | a usage error |

- **Joining.** `Mirror::open_within` starts from the ring's first frame when it is still there, else joins from the
  full set the sealed side writes beside the ring (`crates/rise/rise-feed/DESIGN.md`), waiting up to
  `--join-wait-ms` for a full set and a block entry. After a join the below-zero set starts from the joined state
  without lines (`Watcher::seed`), so an account already below zero is not reported as crossing when next
  touched, and the commits read before the first idle are not lag samples.
- **A lap rejoins** and writes `{"rejoined":{"block","missed_blocks"}}`, then one below-zero line for each unit whose
  state differs between the set it believed and the joined state (`Watcher::reseed`); verdict changes in the gap
  are not reported, the mirror was not there. Other errors are final: another run (the supervisor attaches
  again), a lost frame, nothing to join from.
- Not done: a wake-up across processes (the reader polls or spins), output other than JSON lines, more than one ring.
