# Latency of the live path on mainnet

Plan 10 (`docs/superpowers/plans/2026-11-13-risex-indexer-10-latency.md`). RISE mainnet, chain id 4153,
contracts v0.1.30. One run on 2026-11-13, 05:21:46 to 05:52:12 UTC. Nothing was optimised: this is the
first measurement.

**Result.** A shred is in the pending state 47 µs after it was read from the socket at the median, 639 µs
at p99, measured from the moment the stream task took the frame. The first shred of a block is the
exception: the stream holds it for 9.2 ms at the median and for 100 ms when no frame follows. That hold is
all of the 16 slowest shreds and can be the whole tail above p99.9. What makes p99 is not known.

## 1. The run and its conditions

`risex-audit bootstrap` at block 26,940,538 (969 s, 30,751 requests), then a release build of
`risex-indexer run --snapshot-every 600` from it, stopped with SIGTERM 30 minutes after the `caught up`
line. Exit code 0.

| | |
|---|---|
| Sealed blocks applied | 2,836 (26,940,539 to 26,943,374) |
| Catch-up | 1,033 blocks in 25 s |
| Blocks after catch-up | 1,803: 1,747 sealed from shreds, 56 from receipts (3.1 %) |
| Rollbacks | 44, all `Incomplete` (the sealed block came before the block's last shreds) |
| Reducer errors, sealed and pending | 0 and 0 |
| Pending equal to sealed at the end | yes |
| Transactions taken from shreds | 463,092; 257 per second between 05:22:46 and 05:51:46 |
| Shred stream, inbound | 1.62 MB/s mean, 1.32 to 1.91 MB/s by minute (05:22:48 to 05:43:26) |
| Stream gaps | 1 (a reconnect at 05:43:45) |
| Shreds that came after their block had sealed | 7,422 (1.6 %), 5,565 of them of a rolled-back block |
| Fetch errors, timeouts | 0, 0 |
| Link, to a neutral host, just before the run | 27 to 36 MB/s (three 30 MB downloads) |
| Host | Apple M4 Max, 14 cores, macOS 27.2.1, rustc 1.96.1 |

The stream was not starved: the link carried about twenty times the stream. Activity was about half of plan
9's peak window (3.4 MB/s). The stream's bytes are the inbound count of the process's one long-lived
connection, read with `nettop` once a minute; they include TLS and WebSocket framing.

The one disconnect came when that connection had received about 2.14 GB: 2,109,722,989 bytes 19 seconds
earlier, at 1.6 MB/s, which puts it within about 8 MB of 2^31 bytes (2,147,483,648). One observation, an
extrapolation from the last sample, cause not looked for. It cost a rollback (block 26,942,868) and two
blocks from receipts.

## 2. Where the time went

Microseconds. Every figure but the count and the maximum is the upper bound of a histogram bucket, so it is
at most 12.5 % above the true value; the maximum is exact. Shred figures cover only shreds taken after
catch-up. `on_tx`, `on_seal` and `on_rollback` cover the whole run, catch-up included.

| Stage | Count | p50 | p90 | p99 | p99.9 | Max |
|---|---|---|---|---|---|---|
| `shred_queue`: socket read to the loop taking the shred | 462,639 | 39 | 119 | 575 | 28,671 | 102,718 |
| `shred_queue_first`: the same, index-0 shreds only | 1,788 | 9,215 | 53,247 | 102,718 | 102,718 | 102,718 |
| `shred_to_applied`: socket read to pending holding the shred's transactions | 462,492 | 47 | 159 | 639 | 28,671 | 102,724 |
| `on_tx`: one pending transaction applied | 772,120 | 2 | 19 | 59 | 207 | 5,357 |
| `on_seal`: one sealed block applied | 2,836 | 703 | 1,535 | 2,559 | 7,679 | 17,848 |
| `on_rollback`: sealed state copied over pending | 44 | 3,327 | 5,119 | 9,733 | 9,733 | 9,733 |
| `snapshot_copy`: sealed state copied for a periodic write | 4 | 3,583 | 6,059 | 6,059 | 6,059 | 6,059 |

147 shreds released no transaction in their turn and were not timed (`shreds_untimed`). They are shreds
without transactions and shreds the orderer dropped, such as those of block 26,942,869, joined at shred 46
after the reconnect; the two were not counted apart. `on_seal` includes the snapshot copy in the four seals
that started one.

## 3. Views and the state copy, offline

`RISEX_SNAPSHOT=<the run's end snapshot> cargo bench -p risex-views --bench views`, criterion's middle
estimate. The snapshot is at block 26,943,374: 54 markets, 13,862 account views, 6,039 legs over all of
them, 53 legs in the widest account.

| Bench | Time |
|---|---|
| `sweep`: every account's view | 43.3 ms |
| `sweep_unhealthy`: the sweep and its unhealthy list | 43.6 ms |
| `account_view_widest`: one account, 53 legs | 441 µs |
| `market_view_all`: all 54 markets | 139 µs (2.6 µs per market) |
| `state_clone`: one copy of the state | 374 µs |

The copy costs ten times more in the live run than in the bench: 3.3 ms for a rollback and 3.6 ms for a
snapshot copy, against 374 µs. The bench copies the same state in a tight loop, with warm caches and an
allocator that hands back the blocks just freed; the live copies happen once in a while. A rollback also
copies the reducer's rows beside the state and frees the old pending state. Which of these makes the
difference was not measured.

## 4. The 16 slowest shreds

All 16 are the first shred of their block (`shred_idx` 0), each released one transaction, and each waited
101.1 to 102.7 ms before the loop took it and 4 to 17 µs after. That is the stream's hold of a `(block, 0)`
shred (`StreamConfig::dup_hold`, 100 ms) running to its end: the stream keeps the first shred of a block
until another frame arrives, so that a second copy of it can replace the first, and gives up after 100 ms.

| Block | Queue, µs | Total, µs | Block | Queue, µs | Total, µs |
|---|---|---|---|---|---|
| 26,942,308 | 102,718 | 102,724 | 26,941,575 | 101,585 | 101,590 |
| 26,942,448 | 102,357 | 102,374 | 26,942,929 | 101,481 | 101,495 |
| 26,943,172 | 102,057 | 102,066 | 26,942,542 | 101,465 | 101,473 |
| 26,942,392 | 101,971 | 101,976 | 26,942,073 | 101,461 | 101,467 |
| 26,941,969 | 101,929 | 101,933 | 26,941,866 | 101,407 | 101,413 |
| 26,942,721 | 101,788 | 101,799 | 26,942,312 | 101,374 | 101,379 |
| 26,941,975 | 101,725 | 101,732 | 26,942,246 | 101,345 | 101,351 |
| 26,942,213 | 101,617 | 101,626 | 26,942,156 | 101,129 | 101,139 |

The loop was not the cause in any of them. A slow shred carries its block and not a time, so the log was
matched by block: none of the 16 blocks, nor the block before or after, has a snapshot line. Two of them
(26,942,929 and 26,943,172) rolled back later, when they sealed, which is after their first shred was
applied.

The list holds nothing else, so it does not show the slowest shred that was not a first shred. The table of
section 2 bounds it: see section 5.

## 5. What dominates

Quantiles of two stages do not add up, so the shares below compare the same quantile of each.

**The median: the queue, 39 of 47 µs (83 %).** Applying a transaction is 2 µs (4 %). The queue stage is the
JSON parse of the frame, the channel to the loop and the wake of the loop's task; the three were not
separated.

**p99: still the queue, 575 of 639 µs (90 %).** First shreds are 0.39 % of the samples (1,788 of 462,639),
so at least 2,800 of the slowest 1 % are other shreds that waited more than about half a millisecond. The
cause is not known. The stages that were timed do not explain that many: seals took the loop for about
0.1 % of the time (1,803 after catch-up at 0.7 ms), rollbacks 44 times for 3.3 ms, snapshot copies 3 times.
Candidates that were not timed: the sealed fetch, which runs in the loop's own task, so the decompression
and decoding of each block's receipts (once a second) keep the loop from taking shreds; the parse of the
frame itself when it is large, such as an oracle push; and the wake of the loop's task. A frame waiting
behind the parse of an earlier one is not a candidate: that wait is before the receive time and in no
figure.

**p99.9 and above: the hold of a block's first shred.** The two stages have the same p99.9 (28.7 ms) and
the same maximum to within 6 µs. The slowest 0.1 % is 463 samples, and between 179 and 894 first shreds
waited longer than 28.7 ms (their p90 is 53 ms, their p50 9.2 ms), so the whole of it can be first shreds;
the 16 slowest are. Up to 284 of the 463 could be other shreds: the report does not tell.

**For a consumer the hold is not a tail.** It is what the first transaction of every block waits: 9.2 ms at
the median, 53 ms at p90, 100 ms at p99.

## 6. Not in these numbers

- The time from the sequencer executing a transaction to the frame reaching this machine. A shred carries
  only its block's timestamp, in whole seconds.
- The time a frame waits before the stream task takes it: in the kernel, in TLS and in the WebSocket buffer,
  while that task parses an earlier frame or waits for room in the channel. The receive time is taken when
  the task takes the frame. If the stream task falls behind, as it may at plan 9's peak, these figures stay
  flat while the real delay grows.
- Shreds that arrived after their block had sealed: 7,422, 1.6 % of all shreds and more than the 1 % that
  p99 describes. Pending never held them ahead of the chain; their transactions came from the receipts.
- The sealed fetch. It runs in the loop's task and is in no stage.
- The wait for a second copy of a first shred. When one arrives it replaces the first, and its own receive
  time is kept, so the hold of a replaced shred is measured from the second copy.
- Shreds taken during catch-up, by design, and shreds that released no transaction (147).
- Transactions the orderer held and a later shred released: they are timed against the later shred.
- The time a consumer takes to read a view. No consumer exists; section 3 is the cost of computing one.
- A split of the queue stage into parse, channel and wake.
- Peak activity. This run saw 257 transactions per second and 1.6 MB/s; plan 9 met 3.4 MB/s.
- Any host other than this one, and any link other than this one at this hour.
- More than one run. The figures are one half hour.

## 7. What to change next, ranked

1. **The hold of a block's first shred.** 9.2 ms at the median, 53 ms at p90 and 100 ms at p99 for the
   first transaction of every block, against 47 µs for every other shred. It is all of the 16 slowest
   shreds and can be the whole tail above p99.9. Deliver the first copy at once and let a later copy correct it, or shorten the hold; which is
   right depends on how often the two copies differ, which has to be counted first.
2. **The queue stage.** 83 % of the median (39 of 47 µs) and 90 % of p99 (575 of 639 µs), cause unknown.
   First split it: one more timestamp after the parse says whether the cost is the parse or the hand-over,
   and timing the sealed fetch's share of the loop says whether it is what p99 waits for. The frames are
   parsed twice (to a JSON value, then to a shred) and carry state changes that `run` does not read.
3. **The stream's one disconnect at about 2^31 bytes.** If the endpoint closes every connection there, the
   stream reconnects every 22 minutes at this activity and every 10 at plan 9's peak, and each reconnect
   costs what this one did: a rollback and two blocks from receipts. One observation: confirm it before changing anything.
4. **Views per shred.** A full sweep is 43 ms, so it fits once per block (4 % of a second) and not once per
   shred (257 a second would need 11 seconds per second). One account is 441 µs. Incremental views are
   needed only if a consumer wants every account fresh at every shred.
5. **The rollback copy: nothing yet.** 3.3 ms, 44 times in half an hour (2.4 % of blocks): 0.15 seconds in
   1,800, and thirty times below the hold. An undo journal would remove it and is not worth building before
   items 1 and 2.
6. **The seal: nothing.** 0.7 ms once a second, 2.6 ms at p99. The one 17.8 ms seal is the maximum of 2,836.
7. **Applying a transaction: nothing.** 2 µs at the median, 59 µs at p99. That is twice the design's
   targets (about 1 µs for a typical transaction, about 30 µs for an oracle push) and a twentieth of the
   median it is part of.
8. **The snapshot copy: nothing.** 3.6 to 6.1 ms once every 600 blocks.

## 8. Reproduce

```bash
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block <block> --relayers relayers.txt --out a.snap
```

```bash
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --snapshot a.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --snapshot-every 600 --out-snapshot r1.snap --out r1.out
```

```bash
RISEX_SNAPSHOT=r1.snap cargo bench -p risex-views --bench views
```

The relayer file is the one of `docs/audit/2026-11-bootstrap-shadow.md` section 7 (13 addresses, the last
event at block 8,549,133); it was not queried again for this run. The run's report is the JSON it prints;
its `latency` and `snapshot_copy` fields are section 2.
