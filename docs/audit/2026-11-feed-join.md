# The consumer feed, second slice: joining late

Plan 36 (`docs/superpowers/plans/2026-11-20-risex-indexer-36-feed-join.md` at `81f3780c`, spec section 12). A consumer can start at
any time, and recover after being lapped, without restarting the indexer and without work per transaction or per
commit on the pending thread.

## 1. What was built

- **The block index** (`crates/risex-feed/src/ring.rs`, ring format version 2): 1,024 entries of three words (block,
  position, doubt) in the header, one recorded when the pending thread starts a block above the last it recorded.
  `Writer::block_starts`, `Reader::attach`, `Reader::at`, `Reader::entry_after`. The frame format and its golden
  bytes did not change.
- **The cut** (`Monitor::before_tx`): the entry is stored after the flush of the earlier block and before the new
  block's first frame; `time_moved` makes one too when the seal is of a block above every entry (a block pending saw no
  transaction of, whose time move is newer than the sealed state before it: found by the whole-branch review). Settled
  and rollback frames and a seal behind a newer entry make none.
- **The full set** (`crates/risex-feed/src/full.rs`): every market row and every active account's record, in the
  ring's frame format, with the ring's run id, the block and an FNV-1a checksum, written by the sealed side every
  `--feed-full-every` blocks (default 10) on a blocking thread through a temporary file, sync, rename and directory
  sync; never while condemned; one at a time, a write due while one runs is skipped and counted.
- **The join** (`Mirror::join`, `open`, `rejoin`): full set, doubt, one commit, then the ring from the entry.
- **The watcher** (`feed-watch`): joins when late, rejoins after a lap (`{"rejoined":{...}}`), `--no-rejoin`,
  `--join-wait-ms`; its below-zero set starts from the joined state; catch-up commits are not lag samples.

## 2. What joining guarantees and what it does not

A joined reader holds, for every account the pending side published after the cut, the pending side's last record;
for every other account, the full set's record, which is the sealed side's at block `B`. Every market row, every
unit and the doubt equal those of a reader that followed from the start (tests below, all after every block). It
never applies a partial state: another run, a damaged or absent file, no entry above `B`, an entry already
overwritten, and an index that has wrapped without an entry at or below `B` (it cannot show nothing was lost) all
wait for a newer file or entry and then return `NoJoin`/`OtherRun`/`Malformed`.

It does **not** give: a record for an account that was inactive at `B` and untouched since (the full set carries
active accounts only; the follower holds the inactive record, a reader holds none; no unit differs); the verdict
changes of a gap to a watcher that rejoined (it reports the below-zero changes and the blocks missed); a join when the
sealed side trails the pending one by more than the ring holds (readers wait, then exit 1; `feed_full_block` far
behind the sealed block shows it); a join over the network.

## 3. The differences a joined reader showed

| Run | Joins | Record comparisons | Differences |
|---|---|---|---|
| Replay fixture, lag 3, joins every 5 blocks (`crates/risex-monitor/tests/feed_join.rs`) | 7 | 1.7 M | 0 |
| The same through a rollback at block 20 | 9 | 2.1 M | 0 |
| The same with a failure at block 12 and joins every 2 blocks (2 joins while suspect) | 16 | 3.8 M | 0; each suspect join ended as the follower did |
| Fixture, one sealed position changed by hand per join (to show what is measured) | 9 | 2.1 M | 8 joins differ on exactly that account; 1 was put right by a republish |
| **Mainnet range 27,052,810 to 27,065,178** (12,368 blocks, a copy of `data/mainnet`), sealed side 3 blocks behind, 30 rollbacks injected (pending replaced by sealed, the lag blocks applied again), a join every 300 blocks, each followed 60 blocks | 41 | 61.9 M | 3 accounts, 84 account-joins, one cause |

On the mainnet range every market row, every unit and the doubt equalled the follower's after every block, and every
account equalled either the follower's (when the pending side published it after the cut) or the full set's. The only
differences were **accounts 21126, 25152 and 25156**: inactive at the join's block and not published since, so the full
set (active accounts only) has no record and the follower holds an inactive one. They stayed different for the whole
60 blocks followed, each join (9, 39 and 36 joins), until the account is next touched. None has a unit. **Not shown by
any run:** a difference from an inexact mark the sealed side settled from node storage (catch-up, the block after a
rollback): the log replay applies the same reducer on both sides, so there is none to find. The spec's expected
difference class is therefore tested by construction (the hand-changed position) and not found on chain.

## 4. What it costs

Measured on the mainnet range, release build, an Apple silicon laptop:

| | median | max |
|---|---|---|
| Sealed side: write the full set (compute, encode, write, sync, rename), on a blocking thread, every 10 blocks | 26 ms | 33 ms |
| Reader: read, check and apply the full set, find the entry, attach (`Mirror::join`) | 7.2 ms | 14.5 ms |
| Reader: catch up from the cut to the head (3 blocks) | 4.9 ms | 31 ms |

The state clone on the sealed task: 0.4 to 0.7 ms on the replay fixture (first call 1.9 ms). On that fixture one full
set is 13,916 frames and 2,388,424 bytes; `Publisher::start` plus the encode takes 14.5 to 16.4 ms. A reader that
starts at a random time waits for the next full set (up to ten blocks) and then about 12 ms (median). The first run of
the range, made while two builds ran on the machine, gave 70, 13 and 10 ms medians; the figures above are the rerun after
the review's fix, on a quiet machine (59 s for the whole range).

Pending thread: per block, four word stores (three relaxed, one release) into the mapped header and no allocation;
per transaction, one comparison of the block against the last recorded (`Feed::block_starts`), only with a feed.
`alloc-count` equals `origin/main` on `monitor_replay` and `feed_write` (20,323 both) and `feed_read` (19,122);
`reduce_reporting` (+1 of 6,890, 0.01 %), `sweep` and the bytes of the others move with the hash seed as documented in
`crates/risex-gate/DESIGN.md`; `scripts/check-gate.sh` passes every case (allocations and bytes; instructions are
`n/a` without Valgrind). The feed's tmpfs gains one full set and its temporary file (about 5 MB on the replay fixture).

## 5. Rulings

- An entry is three words, the block word written last (busy first), so no sequence word is needed: three relaxed
  stores and one release per block, as the plan's global constraints say; a model (`tests/index_model.rs`, every
  interleaving) shows the reader never takes a torn entry and that both variants (no second read of the block word;
  no busy-first) do.
- `Entry` carries the run id and `Reader::at` refuses another run's; `Reader::attach` exists (a late reader cannot
  `open`).
- `entry_after` answers `TooLate` when the index is full and holds no entry at or below `B`: stricter than the plan,
  it cannot otherwise rule out a lost block.
- A rejoin reports `missed_blocks`, not `missed_commits`: the ring has no commit counter, and one costs the pending
  thread a store per commit.
- The watcher's `Watcher::reseed` also reports the below-zero changes across a lap; commits read before the first
  idle after a join are not lag samples; two existing tests of `feed-watch` changed because their behaviour did
  (a late reader joins; a lapped one rejoins unless `--no-rejoin`).
- New tests are in new files (`tests/index.rs`, `index_model.rs`, `full.rs`, `join.rs`, `feed_index.rs`,
  `feed_join.rs`, `feed_full.rs`, `bin/risex-watch/tests/join.rs`, and the ignored `feed_join_log.rs` for a log).
  The one existing ring test changed only its version numbers.

## 5a. The whole-branch review

A fresh-context reviewer read the branch against the plan's Review Focus. **Important 1** (fixed, test first):
a block pending saw no transaction of is sealed before a newer block starts, and its seal publishes a time move that is
newer than the sealed state of the block before it, but before any entry: a joiner from that block would keep a stale
mark. `Monitor::time_moved` now records an entry for a seal above every entry (`feed_index.rs`, an empty block in both
orders; failed first). **Test gap closed:** nothing exercised the entry's own doubt (every join was before or after the
failure's settling, so the `Suspect` frame came after the cut or the doubt was over): a run condemned at block 10 gives
joins whose doubt is the entry's alone, and a reader that ignores it fails (checked by mutation). **Docs:** the spec's
cost line, and the condemned case in operations (no new full set is written, so no reader can join once the ring has
gone round). **Minors, not fixed:** `entry_after`'s scan is not a snapshot (a preempted scan across two entries
recorded while it runs could skip a block; the ring position check usually refuses it); a waiting join redoes the read
and apply on every 50 ms poll (about a quarter of a core while it waits); `feed_full_skipped_total` counts deferred
blocks, not skipped writes; the `info!` line for each full set written (8,600 a day); the rollback tests replay the
same blocks so a misplaced cut around a rollback would pass; the log test prints rather than asserts the class of a
record difference. Declined to judge by the reviewer: restart races that return `Malformed`/`Unsupported` once (exit 1,
`on-failure` recovers), `Writer::create` clearing the index without the busy marker (the run id checks contain it).

## 6. Checks

`cargo fmt --check`, clippy `-D warnings` on the workspace with all targets, `cargo nextest run --workspace`
(1,212 tests, 44 more than before; 94 s), doc tests, doc build with warnings as errors, `cargo bench --workspace
--no-run`, `scripts/check-loc.sh origin/main` (rose 810, all stated), `check-file-length.sh`, `check-metrics.sh`,
`check-commits.sh`: clean. **One test failed in two of three whole-workspace runs before the final one:** `risex-feed::ring
a_paced_writer_and_a_spinning_reader_lose_nothing`, a wall-clock test (a spinning reader on a 236 KB ring is lapped if
it is descheduled for a few milliseconds) under the load of the tests in parallel; it passes alone, in the crate's own
run (three times in three) and in the final whole run. The first slice's review listed it among the tests that assume timing. `risex-audit
shadow` of `origin/main` (a `git archive` built in a scratch directory) and of the head over `fixtures/replay` (100
blocks): `diff-snapshots` **0 different fields** (93,434 positions, 13,860 balances, 25,100 registry entries).
`docker build` and `docker compose config` succeed (nothing was run or pushed).

## 7. Not run

`typos`, `cargo machete`, `cargo deny` (not installed); the instruction counts of the gate (Valgrind, Linux only), so
the per-block and per-transaction cost on the pending thread is known from the allocation count and from the code, not
from instructions; the live latency comparison, ring on against ring off (a quiet host and `scripts/live-compare.sh`);
a join on the live chain (no snapshot copy near the tip); a join across a restart of the indexer; a reader of version 1
against a version 2 ring beyond the unit tests; a mainnet range with an inexact mark on the sealed side.
