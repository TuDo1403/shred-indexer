# risex-watch: design

`feed-watch` is the first consumer of the feed (`docs/superpowers/specs/2026-11-18-consumer-feed-design.md` §11):
a separate process that follows the ring `shred-indexer run --monitor --feed <path>` writes, keeps its own
`Shard` (a `RiskWorker`) through `rise_feed::Mirror`, and prints one JSON line per change. It is the fast signal the slow gauge
`accounts_negative_equity` is the backstop of.

## What it prints

One line per unit that changed at a commit, in the order of the commits:

- **A verdict change**, from the shard's own `Change`s: `{"at":{"block","tx"},"user","address","market","verdict",
  "balance","margin","lag_us"}`. `market` is `null` for the Cross unit. `balance` and `margin` are decimal strings
  (WAD), `null` when unknown.
- **A balance crossing zero**: `{"at",...,"user","address","market","below_zero":true|false,"balance","lag_us"}`,
  for the Cross balance or an Isolated position's own balance. `true` when it goes below zero, `false` when it
  comes back to zero or above or the account is gone.

`lag_us` is the reader's wall clock minus the writer's at the commit (`Frame::Commit::wall_ns`), in microseconds.
Both are `CLOCK_REALTIME` of one host, so the figure is a lag and not a skew; a clock stepped between the two shows
as a wrong figure for a moment.

## Why a balance below zero is computed here

A shard reports a verdict only when it changes, and "liquidatable" or "closeout" does not say the balance is
negative. `src/watch.rs` computes the balance of each unit of an account from the shard's record and rows with
`risex_views::verdicts` (the arithmetic the monitor uses) for the accounts that can have changed: those whose
records came with the commit (`Mirror::records`), those the shard lists as not healthy (a healthy unit has
`balance >= margin >= 0`, so an account a mark move takes below zero is unhealthy first or at once), and those
last seen below zero (so that a return is seen without a record). It keeps the set of units below zero and
reports the transitions. The module is pure, and `tests/watch.rs` runs it on records and rows built by hand.

## The program

`feed-watch --feed <path> [--spin | --poll-us <n>, default 200] [--out <file>] [--until-idle-ms <n>] [--no-rejoin]
[--join-wait-ms <n>, default 60,000]`.
Each loop is `Mirror::step`; at idle it spins or sleeps. Lines are flushed at the commit that made them. At a clean
end one JSON line on stderr gives the lag of every commit read (how many, median, 99th, 99.9th percentile and
maximum, in microseconds, the top of a bucket of an eighth of a power of two), `lag_us` taken when the commit is
read, before anything is computed from it. The opening set's commit is not counted (it is read as the reader
catches up), and a reader that attached late carries the backlog's lag in its first commits: the figure means
something only for a reader that is caught up.

| Exit | When |
|---|---|
| 0 | `--until-idle-ms`: the ring has had nothing new for that long after at least one frame. A ring has no end marker in this slice, so this is how a test or a recorded run ends; a service runs until it is stopped, and a signal ends it as it would any process |
| 1 | the ring says the reader cannot go on: lapped with `--no-rejoin`, nothing to join from, another run's, a lost frame, malformed, not a ring of this version, unreadable. One line on stderr says which |
| 2 | a usage error |

**Joining.** `Mirror::open` starts from the ring's first frame when it is still there and otherwise joins from the
full set the sealed side writes beside the ring (`crates/rise/rise-feed/DESIGN.md`, "Joining late"), waiting up to
`--join-wait-ms` (60,000) for a full set and a block entry it can join from. After a join the watcher's below-zero
set starts from the joined state without lines (`Watcher::seed`), so an account already below zero is not reported
as crossing when it is next touched, and the commits read before the first idle (the catch-up to the head, up to a
full-set interval old) are not lag samples. When the writer laps the reader the program rejoins, writes
`{"rejoined":{"block","missed_blocks"}}`, then one below-zero line for each unit whose state differs between the set
it believed and the joined state (`Watcher::reseed`); verdict changes in the gap are not reported, the mirror was
not there. `--no-rejoin` exits 1 on a lap, as the first slice did. Other errors are final: another run (the
indexer restarted; the supervisor attaches again), a lost frame, nothing to join from.

## Not done

A wake-up across processes (the reader polls or spins); output other than JSON lines; reading more than one ring.
