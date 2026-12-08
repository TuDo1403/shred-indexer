# Backfill of the event log and state for the v0.1.30 range

Plan 17 (`docs/superpowers/plans/2026-11-14-risex-indexer-17-backfill.md` at `81f3780c`), step 3 of
`docs/superpowers/specs/2026-11-13-history-design.md` at `81f3780c`. RISE mainnet, chain id 4153.

What changed in the code: `config/versions.toml` and `risex-indexer/src/versions.rs` (which contracts version and
tracked list apply from which block); `risex_log::write_segment` (a whole sealed segment, byte for byte what
`OpenSegment::seal` writes); `risex-indexer backfill` (`bin/risex-indexer/src/backfill.rs`): a fetch pass from
the archive node that writes whole sealed segments newest gap first and never touches `open.rxl`, and a `--replay`
pass; `History::fill_snapshots_with` with a check after every replayed block and a marker beside the snapshots
(`snapshots/checked.json`). The live writer and `risex-audit log pack` take their segment header from the versions
file (`--versions`, default `config/versions.toml`); with the shipped file it is what it was before.

## 1. The archive node's fetch rate

`https://archive.rpc.risechain.com`, one block = `eth_getBlockByNumber` + `eth_getBlockReceipts` (what
`RpcSource::block_and_receipts` sends). A throwaway script (Python, threads), 300 consecutive blocks per cell and
40 at concurrency 1 (the plan said 2,000: at 0.2 blocks/s that would have been three hours of one cell, and the
node is shared), every cell on its own block range so that none reads another's cache. Not measured: JSON-RPC
batches of 50 (not tried). Other sessions were running on the machine (load average 3 to 14).

Blocks per second (errors, of 300 blocks, in parentheses; bytes received per block):

| Place | c=1 | c=8 | c=16 | c=32 | c=64 |
|---|---|---|---|---|---|
| after the upgrade, ~26.62M | 0.2 (0), 0.82 MB | 1.7 (0), 0.93 MB | 1.6 (0), 1.01 MB | 3.4 (1), 0.74 MB | 3.2 (2), 0.69 MB |
| ~17.0M | 0.2 (0), 0.52 MB | | 1.6 (16), 0.49 MB | 3.1 (0), 0.58 MB | 5.2 (0), 0.52 MB |
| ~9.0M | 0.3 (0), 0.30 MB | | 2.7 (0), 0.42 MB | 4.0 (0), 0.38 MB | 6.7 (0), 0.39 MB |

(The c=8 cell is of 200 blocks at the first place only.) The errors were rejected or reset connections, answered
by the retry. **Receipts are 0.3 to 1.0 MB a block, and one block costs 1.5 to 3.5 seconds at the node whatever the
link: a single receipts call of 241 KB took 1.5 s.** The rate rises with concurrency up to 32 to 64 and no further
at the first place.

**Default concurrency: 32.** The plan's rule (the highest with no errors whose rate is at least 90 % of the best)
has no answer at the first place (the two best cells each had a retried error), and at the third place 64 is 68 %
faster than 32. 32 is the highest at which the node answered cleanly at two places out of three. It is the
default of `--concurrency`.

**`eth_getLogs`** (recorded only; the plan does not use it): the node refuses a range of more than 5,000 blocks,
and answers at most 5,000 logs ("query exceeds max results 5000, retry with the range 26950000-26950008"). With
the 11 tracked addresses there are about 1,200 logs a block now (3 blocks gave 3,564) and about 280 a block at
9.0M (18 blocks), so one call covers 9 to 18 blocks, at 0.4 to 0.5 s a call: about 20 to 40 blocks a second,
six to ten times the receipts. A log carries `blockHash`, `blockNumber`, `blockTimestamp`, `transactionHash`,
`transactionIndex` and `logIndex`, and not the transaction's sender; a segment stores the sender, so a segment
built from logs would not be byte-for-byte the one the live writer stores.

## 2. First deployment and versions

First block with code (binary search on `eth_getCode` at the archive node), and the implementation each proxy
had at the end of block 26,616,862 (EIP-1967 slot read with `eth_getStorageAt`):

| Address | Name | First code | At the end of 26,616,861 | At the end of 26,616,862 | At the head |
|---|---|---|---|---|---|
| `0x0d919daa…` | authorization | 7,345,352 | `cccb0483…` | `cccb0483…` | `cccb0483…` |
| `0x53f10fac…` | perps manager | 7,345,355 | `45b367b4…` | `5562ab69…` | `5562ab69…` |
| `0x8fc4d0cf…` | oracle | 7,345,357 | `ee0f8694…` | `ee0f8694…` | `ee0f8694…` |
| `0x11541dc3…` | fee manager | 7,345,361 | `379a6321…` | `379a6321…` | `379a6321…` |
| `0x2c03c7d7…` | collateral manager | 7,345,363 | `13143dd1…` | `13143dd1…` | `13143dd1…` |
| `0x1238991c…` | account registry | 7,345,365 | `531a0c76…` | `531a0c76…` | `531a0c76…` |
| `0xe03c1d50…` | orders manager | 7,345,367 | `9f1b3342…` | `0c041ffb…` | `0c041ffb…` |
| `0x069edf2c…` | funding | 7,345,369 | `538a40ef…` | `35d57191…` | `35d57191…` |
| `0xaadde0ce…` | router | 7,345,376 | `ce1be14b…` | `ce1be14b…` | `ce1be14b…` |
| `0x9b168583…` | fallback oracle | 21,278,056 | `36996d27…` | `36996d27…` | `36996d27…` |
| `0xacc0a0cf…` | stork (third party) | 24,131 | not a RISEx proxy | | |

**The v0.1.30 upgrade is block 26,616,862 for all three proxies it changed** (perps manager, orders manager,
funding), in that one block; the others kept their implementation across it and are at the same one at the head. So
`from = 26616862` and every tracked proxy was on its v0.1.30 implementation at the end of that block. **The first
deployment is block 7,345,352** (the authorization proxy), 24 blocks before the router's; the spec's "events as old
as 8,549,133" was the first event the subgraph held, not the first deployment.

Upgrades before v0.1.30 (the subgraph does not carry `Upgraded` events, and `eth_getLogs` is capped at 5,000
blocks, so these are the changes of the implementation slot between samples one million blocks apart, found by
bisection, hence a lower bound that misses a change undone inside one interval): the perps manager at least 12
times (7,345,420; 8,828,785; 9,739,442; 10,524,806; 12,085,782; 13,906,377; 16,937,782; 21,403,779; 22,743,811;
23,572,180; 26,068,740; 26,616,862), the orders manager at least 9, the oracle at least 5, funding at least 7, the
fee manager at least 5, the collateral manager at least 6, the router at least 7, the authorization proxy at
least 4, the account registry at least 2, the fallback oracle 1 (26,068,740). **No upgrade changed which address emits, and the log stores raw logs**, so
`config/versions.toml` has two entries: `pre-v0.1.30` from 7,345,352 (no reducer), and `v0.1.30` from 26,616,862
(`reducer = true`; its label is `risex_store::CONTRACTS_TAG`, tested). The implementations were not matched to
tags of `risex-contracts`: no deployment record there names the earlier ones, so the label is `pre-v0.1.30`.
The one list tracks the 11 addresses of `config/mainnet.toml` from the first block, including the ones that
have no code yet (the fallback oracle, from 21,278,056): a log filter on an address without code matches
nothing.

## 3. What this run proves, and what it does not

**The owner's decision, 2026-11-14:** the full fetch of the v0.1.30 range (section 7: about 435,000 blocks, 330 GB
over the link) was not run. In its place this plan proved the chain of steps on a bounded range: an anchor
imported from the archive node at block **27,032,810** (20,000 blocks before the start of the live log,
27,052,811), the plain fetch of 27,032,811 to 27,052,810, and the replay. **The anchor is therefore not at the upgrade
block (26,616,862): state before 27,032,810 is not covered, and neither is the log before it.** Everything in
sections 4 to 6 is about 27,032,810 to 27,055,538. What is proven for that range holds for the rest of the
v0.1.30 range only as far as the reducer's earlier proofs go (plans 3 to 9, 16); the fetch and the replay of it were
not run there.

The data directory is `/Users/tudo/repo/rise/risex-indexer/data/mainnet` (git-ignored, `data/` in `.gitignore`).

## 4. Step 1 and 2: the live end, and identical bytes

`risex-audit bootstrap` at block 27,052,810 (30,851 requests, 678 s: 25,152 users, 54 markets, 93,930 positions,
13,892 balances), then `risex-indexer run --log data/mainnet --snapshot boot-live.snap --history-every 300` for 10
minutes, 12:51 to 13:01 UTC: 2,728 blocks (27,052,811 to 27,055,538), 2,201 of them catch-up, **`states_equal`
true, 0 reducer errors, 0 pending errors, 0 undecodable, 0 unconfirmed grids, 0 gaps and 0 dropped in the log**, 9
history snapshots, 4 snapshots, the bootstrap registered as the anchor 27,052,810. The link was not clean in that
window (17 fetch errors, 2 timeouts, one stream gap): this run was made to seed the log, and its latency is not
used anywhere.

**Identical bytes.** `backfill --once --floor 27052811 --ceiling 27053810 --concurrency 8` into an empty scratch
directory over the 1,000 blocks the live writer had sealed as `27052811-27053810.rxl`: **the two files are
byte-for-byte identical** (`cmp`; SHA-256 `b882de98…5d1` both). The live writer's block, fetched from the public node
at the live tip, and the backfill's, fetched from the archive node, are the same bytes: same fetch routine, same
`LoggedBlock::from_block`, same encoder and compressor, same segment header from `config/versions.toml`.

## 5. Step 3 and 4: the anchor and the fetch

`risex-audit bootstrap --block 27032810` on the archive node (30,841 requests, 734 s) and `history anchor`. The
import held at that block: it did not need a different layout, so there was no first block to look for.

`risex-indexer backfill --once --floor 27032811 --concurrency 32` (the log then held 27,052,811 and above):

| | Fetch 1 | Fetch 2 (after SIGKILL) |
|---|---|---|
| Segments written | 4 (27,048,811 to 27,052,810, newest first) | 16 |
| Blocks, transactions, logs | 4,000 | 16,000, 1,669,408, 9,253,388 |
| Bytes written | | 168,450,430 (10,528 a block) |
| Rate | 14.2 to 16.4 blocks/s | 16.0 blocks/s (999 s) |
| Retries, failed segments | 0, 0 | 0, 0 |

**SIGKILL and resume.** The first run was killed with `kill -9` after 13:34:13, mid-segment: `log stat` then showed one
range, 27,048,811 to 27,055,538, 6 segments, and `segments/` held no file that was not a whole segment (no
temporary file). The second run listed one gap, 27,032,811 to 27,048,810 (16,000 blocks), and its first segment was
27,047,811 to 27,048,810: **the finished segments were not fetched again**, and the segment in progress when the
process was killed was the only loss. After it, `log stat`: one range, 27,032,811 to 27,055,538, no gaps, 22,728
blocks, 2,298,022 stored transactions, 12,959,275 logs, 22 segments, read and checksum of all of it 1.4 s.

The rate was 14 to 16 blocks a second in this hour, five times what the plan-time measurements of section 1 gave
at concurrency 32 (3.1 to 4.0). Section 1 was taken while other sessions loaded the machine and the node; the
node's rate varies by hour by a factor of several, and the projections of section 7 give both.

## 6. Step 5: replay, and the proof

`risex-indexer backfill --replay --history-every 3600` over the whole directory: 22,727 blocks replayed in **3 s**
(the range of the anchor 27,032,810 to 27,052,809, 19,999 blocks, and the range of the anchor 27,052,810 to the
log's end, 2,728), 5 history snapshots written (14 in the directory with the live run's), **0 stops**, 0 markets
opened in these blocks (so `confirm_grid` made no call in this range; its call and its stop are proven by the two
tests `a_new_market_is_confirmed_at_its_block_and_the_range_is_filled` and `a_grid_the_book_does_not_confirm_stops_state_before_the_block`
only).

**Every comparison below is `risex-audit diff-snapshots` against a fresh `risex-audit bootstrap` on the archive
node.**

| State | Reached by | Against | Compared | Different |
|---|---|---|---|---|
| Block 27,052,810, the live start (step 1's bootstrap) | replay of 20,000 backfilled blocks from the anchor 27,032,810, in a copy of the directory with only that anchor (2.7 s) | step 1's bootstrap | 13,892 balances, 54 books, 406 fee tiers, 2,658 gaps, 54 markets, 54 oracles, 93,930 positions, 25,152 accounts | **0** |
| Block 27,042,777 (not a multiple of 300 or 3,600) | from the history snapshot 27,039,600, 3,177 blocks (454 ms) | fresh bootstrap at 27,042,777 (30,841 requests, 703 s) | 13,886 balances, 54 books, 406 fee tiers, 2,475 gaps, 54 markets, 54 oracles, 93,912 positions, 25,140 accounts | **0** |
| Block 27,042,777 | from the anchor alone, 9,967 blocks (1.3 s) | the same bootstrap | the same | **0** |

The first row is the design's own proof: the end of a replay of backfilled blocks equals the state a fresh import
reads from the chain at that block. The anchor 27,052,810 is also registered in the real directory (the live
run's start), so the proof used a copy (`data/proof`: a link to the segments and the one earlier anchor); an
anchor is never deleted.

## 7. A faster fetch? Measured, no product code

Asked: would a fetch of `eth_getLogs` (tracked addresses) plus the full block (`eth_getBlockByNumber(n, true)`,
which has each transaction's `from`, the block's hash and timestamp), without receipts, be cheaper than the receipts
path? One thread, the node otherwise idle (the second pass, taken after the replay; the first pass, with seven
threads and an import running at once, gave the same sizes and two to four times the times, and is not used).

**(a) `blockTimestamp`: yes.** Every log of every sample carries `blockHash`, `blockNumber`, `blockTimestamp`,
`transactionHash`, `transactionIndex` and `logIndex`; not the sender.

**(b) `eth_getLogs` over 5,000 blocks.** It cannot be asked: the node answers "query exceeds max results 5000" and
names the range it would answer, so a call returns at most 5,000 logs and covers a few blocks. Following its hints
for 6 pages of 5,000 logs from the places below (a page is the refused call and the retry, 8.5 s together):

| From block | Blocks per page | Logs per block | Bytes per block | Seconds per page | MB per page |
|---|---|---|---|---|---|
| 26,700,000 | 6.5 | 676 | 519 KB | 8.6 | 3.4 |
| 17,000,000 | 8 | 568 | 437 KB | 8.7 | 3.5 |
| 9,000,000 | 15 | 316 | 246 KB | 8.4 | 3.7 |
| 7,400,000 | 43 | 114 | 73 KB | 7.7 | 3.2 |

5,000 blocks therefore cost 770 pages at the tip (110 minutes of one thread, 2.6 GB) and 115 pages near the first
deployment. A page costs about the same whatever it holds: the node's time goes in building 5,000 logs.

**(c) `eth_getBlockByNumber(n, true)` against `eth_getBlockReceipts`**, mean of 20 blocks:

| At block | Transactions | Full block | Receipts | Full block seconds | Receipts seconds |
|---|---|---|---|---|---|
| 26,700,000 | 235 | 369 KB | 775 KB | 2.45 | 3.04 |
| 17,000,000 | 151 | 239 KB | 606 KB | 2.15 | 3.03 |
| 9,000,000 | 80 | 127 KB | 287 KB | 1.70 | 2.09 |

**(d) Blocks with a tracked log: all of them.** In every sample, every block of the span held at least one tracked
log (the Stork feed alone writes each block): 7 places from block 7.4M to 26.7M, 100 % each. Skipping blocks
without a tracked log, the saving the plan hoped for, saves nothing.

**Projection.** Logs plus full block, per block, against receipts alone (and the header, 4 KB, which both need):

| At block | Logs + full block | Receipts | Time per block, one thread: logs (page / blocks) + full block | Receipts + header |
|---|---|---|---|---|
| 26.7M | 888 KB | 775 KB | 1.3 + 2.45 = 3.8 s | 3.0 + 1 = about 4 s |
| 17.0M | 676 KB | 606 KB | 1.1 + 2.15 = 3.2 s | 3.0 + 1 = about 4 s |
| 9.0M | 373 KB | 287 KB | 0.6 + 1.7 = 2.3 s | 2.1 + 1 = about 3 s |
| 7.4M | | | 0.2 + (the full block, not measured) | |

So **the fast path moves 10 to 30 % more data and costs the node about the same time per block**, except in the
oldest blocks, where a page covers 40 blocks and logs are cheap. It would not shorten the fetch of either range, and it
would add a second path to keep identical. **The projection of the receipts path** (the code of this plan), for
the two ranges:

| Range | Blocks | Rate | Time | Transfer | Stored |
|---|---|---|---|---|---|
| The v0.1.30 range, 26,616,862 to the live start 27,052,810 | 435,949 | 16 blocks/s (this plan's fetch, quiet node) to 3.4 (the measurement of section 1) | 7.6 h to 36 h | about 330 GB (0.75 MB a block) | 4.6 GB (10.5 KB a block) |
| First deployment 7,345,352 to 26,616,861 | 19,271,510 | 24 blocks/s (1,000 blocks at 9.0M, 42 s) to 5 | 9 days to 45 days | about 8 TB (averaging the three sizes: 0.45 MB a block) | about 135 GB (7 KB a block; 8.7 KB at 9.0M, which decodes to 339 logs a block) |

The older range is the owner's decision (section 3); the sample of 1,000 blocks at 9.0M it is projected from is
section 8.

**Could the stored bytes be identical?** Yes for what is stored: a block's number, hash and timestamp (block header),
each transaction with a tracked log: index, hash, sender (full block), and its logs' chain index, address, topics and
data (the log). `LoggedBlock::from_block` would be fed the same values, and the segment would be the same bytes. What the path
loses is the check that receipts allow: `block_from_rpc` refuses receipts of another block hash and a transaction
count that differs from the header's, so a response cut short is an error. A logs answer carries `blockHash` per log
(that check stays), but it lists tracked logs only, so a node that returned fewer logs than it should is not caught by
a count; only the node's own cap error is. It also never sees a transaction that has no tracked log.

## 8. The older range: a sample

Not run as a standing backfill (section 3). The plan's design question, "do the events of older versions decode
with today's ABI", and the check that `log stat` and a decode work on old blocks, were answered on **1,000 blocks
at 9,000,000** (a pre-v0.1.30 block; entry `pre-v0.1.30` of `versions.toml`).

- `backfill --once --floor 9000000 --ceiling 9000999 --concurrency 32` into an empty directory: **42 s, 1 segment,
  0 retries, 0 failed**, 1000 blocks, 96,160 stored transactions, 339,343 logs, 8,671,119 bytes (**8,671 bytes a
  block**, 24 blocks/s). `log stat` read and checksummed it in 35 ms.
- `risex-indexer scan --rpc archive --from 9000000 --to 9000999` over the same blocks: **247,347 of the 339,343
  tracked logs decode (72.9 %)** and **91,996 do not (27.1 %)**, all of them an `unknown topic0` of the orders manager:
  91,819 with `0xf7b18698…` and 177 with `0x52a57fd6…`. No log of an unconfigured emitter. What decodes, by
  event: `OracleData` 16,000, `PlaceOrder` 46,635, `CancelOrder` 46,456, `OrderWithClientId` 46,519, Stork
  `ValueUpdate` 89,865, `SnapshotPremiumIndex` 1,226, `CollectedFees` 292, `OnSettleMakerChunk` 177, `OnTakeLevel`
  177. **So today's ABI reads most, not all, of an old block's logs; the share that it cannot read is one event
  of the orders manager that today's contracts no longer emit, which would need the older ABI.** The log stores
  every log either way (raw, with the topic, as the design says). One sample at one place: the share at other
  places is not known.

## 9. Beside the live indexer

`risex-indexer run --log data/mainnet` (20 minutes, `--snapshot-every 600`) with a standing `risex-indexer backfill`
(no `--once`, `--floor 26996811`, default concurrency 32, `--idle 60`) running beside it on the same machine and link,
against a control: the same indexer and log, no backfill, started from the end of the run before it. 2026-11-14, 14:31 to
16:00 UTC.

**This is not a clean hour, and the comparison is weaker than the plan asked for.** The link was measured with a
20 MB download before and after: 0.85 MB/s (during the old-range scan), 4.6 MB/s (quiet), then 1.9 and 0.36 MB/s
with the backfill running (its own traffic shares the link, so these two do not say how the link was by itself);
plan 16's good link was 12 to 33 MB/s and its degraded one 0.4 to 1.8. The machine's load average was 11 to 34 from other
sessions. Every run met stream gaps (3 to 4) and one fetch timeout. The first attempt at run A (below) is not used.

Microseconds, p50 / p90 / p99 / p99.9 / max, histogram upper bounds, shreds after catch-up, with the number of
samples in parentheses:

| Stage | Run A2 (backfill beside) | Control C (no backfill) |
|---|---|---|
| `shred_queue` | 11 / 27 / 223 / 767 / 1,087 (14,628) | 12 / 27 / 143 / 3,583 / 14,758 (20,809) |
| `shred_queue_first` | 10 / 51 / 212 / 212 / 212 (38) | 15 / 31 / 374 / 374 / 374 (93) |
| `shred_parse` | 3 / 9 / 31 / 71 / 246 (14,628) | 3 / 10 / 35 / 79 / 4,097 (20,809) |
| `shred_handover` | 7 / 15 / 207 / 703 / 1,069 (14,590) | 8 / 17 / 111 / 2,815 / 14,753 (20,716) |
| `shred_to_applied` | 13 / 35 / 87 / 223 / 1,242 (10,415) | 15 / 39 / 159 / 3,583 / 14,773 (19,868) |
| `on_tx` | 0 / 1 / 8 / 17 / 3,105 (556,348) | 0 / 1 / 10 / 27 / 3,752 (317,207) |
| `on_seal` | 255 / 479 / 831 / 3,071 / 4,378 (1,387) | 191 / 351 / 767 / 4,095 / 14,350 (1,258) |
| `tail_shred_late` | 524,287 / 1,441,791 / 1,956,103 / 1,956,103 / 1,956,103 (573) | 589,823 / 1,179,647 / 1,966,079 / 2,136,372 / 2,136,372 (1,900) |

Both runs: exit state `states_equal` true, 0 reducer errors, 0 pending errors, 0 rollbacks, 0 gaps and 0 dropped in the log.
The backfill beside A2 wrote 20 segments (19,386 blocks, 2,654,609 transactions, 12,753,702 logs, 247.8 MB, 0
retries, 0 failed) in 2,213 s, 8.8 blocks/s with its idle waits (13 to 16 while fetching).

**What it shows.** The stages a shred passes through are the same with the backfill beside the indexer as without: the
median of `shred_to_applied` is 13 and 15 µs, the 90th percentile 35 and 39, the 99th 87 and 159 (the control is the
higher), and the 99.9th is lower beside the backfill (223 against 3,583, which is the control's hour). Plan 16's two
controls differed by 0 at the median and the 99th percentile (39 / 39, 447 / 447) and by 640 µs at the 99.9th; this pair
differs in the other direction. **The backfill at concurrency 32 did not move the live p50 or p99, so the default stays 32.**

**What it does show is the catch-up.** The blocks an indexer has to fetch from receipts before it can follow shreds
arrive from the public node over the same link the backfill fills:

| Run | Blocks of catch-up | Seconds | Blocks/s |
|---|---|---|---|
| Plan 16, run 2 (no backfill) | 1,137 | 24 | 47 |
| Control C (no backfill) | 64 | 4 | 16 |
| Run A, first attempt (backfill beside) | 5,994 | 583 | 10 |
| Run A2 (backfill beside) | 432 | 242 | 1.8 |

Run A (the first attempt, not in the table: it started 7,000 blocks behind the tip) had 3,568 shreds after catch-up
and sealed 606 of its 616 later blocks from receipts: it never got to follow shreds. **With the backfill beside it, an
indexer that restarts behind the tip takes five to ten times as long to catch up, and until it has, it is not following
shreds.** This is the link, not the code: it needs a rate limit or a pause while an indexer catches up. Not done here (a
lower `--concurrency` is the existing lever; not measured at another value, so no figure is claimed for it).

**A gap in the log is filled by the standing backfill.** To leave a gap, an indexer ran for 5 minutes without `--log`
(run E, 27,064,794 to 27,065,179), and was then started with `--log` from its own end snapshot (run D, 10 minutes,
exit state `states_equal` true, 0 reducer errors): the writer reported `event log gap: these blocks are not in the log
from=27064794 to=27065179` at 15:42:38 UTC, and **the standing backfill wrote that segment at 15:43:53, 75 s later**
(it had finished its floor at 15:37 and was idling at its 60 s list interval). Afterwards `log stat`: one range, **26,996,811 to
27,065,797, no gaps**, 69 segments; `history status`: anchors 27,032,810, 27,052,810 and 27,065,179 (the last is run D's
own snapshot, registered by the start-up), 3 state ranges, **no stops**, 16 history snapshots (42 MB). The stop was
simulated by a run without the log, because a stopped indexer's own snapshot is already the log's end and its
catch-up writes the blocks it missed.

**That test found a defect, fixed in this plan.** The first version of the standing mode listed the log once per
pass, so a gap the live writer left while the backfill was busy on the old range would have waited for the whole
pass (9 to 45 days for the older range). `a_standing_run_fills_a_new_gap_before_the_old_ones` failed (the old range
first, the new gap last) and passes now: a standing run lists the log again after every segment it writes (a piece
that failed is then tried again once per segment, 5 tries each).

## 10. The replay is not slower

`risex-audit shadow --snapshot recordings/replay-26946853/start.snap --dir recordings/replay-26946853/blocks --from
26946853 --to 26947852` (1,000 blocks, 238,778 transactions), `main` (`cbb1a21`, a clean export built into its own target
directory) against this branch, 15 runs each, interleaved with the order alternated each pair, microseconds of
`apply_micros_total`:

| | Median | Minimum | Maximum |
|---|---|---|---|
| `main` | 116,994 | 111,269 | 125,006 |
| Branch | 115,264 | 105,993 | 119,934 |

The branch is 1.5 % below `main`, inside the spread of either set; load average 10 to 14 from other sessions. The
change to the code the replay runs is nil: `git diff main` over `crates/risex-state` and `bin/risex-indexer/src/follow.rs`
is empty, and `run.rs` differs by one word (`pub(crate)` on `confirm_grid`). The live writer's header comes from
`versions.toml` once at start-up.

## 11. Rulings, deferred minors, what was not covered

Rulings:

- **Task 3's hash check was already there.** `block_from_rpc` refuses receipts of another block hash, with the test
  `receipts_from_another_block_hash_are_malformed`; `rpc.rs` is unchanged. A block the node answers for another number
  is refused one level up, in the fetch (`a_block_of_another_number_is_not_stored`).
- **Concurrency default 32** (section 1), and measurements on 300 blocks a cell, not 2,000, and none by JSON-RPC batch.
- **A bounded proof in place of Task 5's steps 3 to 5** (the owner's decision, section 3): anchor 27,032,810 and not the upgrade.
- **Two entries in `versions.toml`**, `pre-v0.1.30` from the first deployment (7,345,352) and `v0.1.30` from 26,616,862;
  the earlier implementations were not matched to tags, and no upgrade changed the tracked list, so no further boundary.
  `Versions` sorts and de-duplicates each `tracked` list: the list is part of a segment's identity.
- **`confirm_grid` is `pub(crate)` in `run.rs`, not moved**: the plan said it moves; making it visible is the smaller diff and
  changes no behaviour.
- **The check finds opened markets by decoding the block's `OpenMarket` logs of the perps manager**, since `apply_block` drains
  `opened_markets` (plan 16). It checks every such event, including one for a market the state already held; the grid it
  compares is the state's, as the live loop does.

  > **Note, 2026-12-02: the replay reads the reducer's record of opened markets.** It takes a block's new markets from
  > `Risex::opened` (`opened_in`, `backfill.rs`), the entries the reducer appended for a market it created, and does not
  > decode `OpenMarket` logs: a market the state already held is no new market and is not asked of the node again.
- **`backfill --replay` is a separate run, not an automatic second pass**, and `BackfillConfig` has a `ceiling` the plan's
  struct lacks (an empty log needs one).
- **`fill_snapshots` does not end at the first reducer error any more**: it records the stop, goes on to the other ranges and
  returns the first error (the plan's text for the check version says "goes on to the next range"); a single range behaves as before.
- **The marker `snapshots/checked.json` names the last snapshot a checked fill wrote**, per anchor; a snapshot of another origin
  never starts a checked fill, and a marker that does not parse means "start from the anchor".
- **The backfill's block request times out after 60 s** (`ARCHIVE_TIMEOUT`), not the live loop's 10 s: a loaded archive node took up to
  15 s for a page of logs.
- **A standing run lists the log after every segment** (section 9).

Deferred minors:

- The replay does not stop on a tracked log that does not decode, as the live loop does (an old-version log in a replayed
  range would be applied as ignored); only reducer errors and unconfirmed grids stop it.

  > **Note, 2026-12-02: the replay stops on all four causes the live run stops on.** A reducer error, an undecodable
  > log of a contract of ours, an upgrade to an implementation `versions.toml` does not list, and a market grid the node
  > does not store; the log and the upgrade are read from a block by `block_causes::of_block`, which the live run calls too.
- Each list of the log reads every sealed segment's head; at 19,000 segments (the older range) and one list per segment
  written, that cost is not measured.

  > **Note, 2026-11-29: measured, and gone after a standing run's first list.** A standing run keeps its listing and
  > refreshes it (`Reader::refresh_lenient`), so it reads the head of no segment it has listed. On 19,000 one-block
  > segments a list took 345 ms before and 19 ms after (median of three runs of 10 s each, passes timed between two calls
  > of the fetch). The first list of a process, and so a `--once` run's, still opens the log whole (340 to 390 ms).
- `FillReport.blocks_replayed` counts the block whose reducer error stopped a range.
- A checked fill that stopped is not retried on its own: `coverage.json` holds the stop until it is removed by hand.
- The fetch has no throttle against the archive node beyond `--concurrency` (section 9, the catch-up).
- The inexact marks (design 6.2) are not counted by the replay report; they are plan 18's.

Not covered:

- The v0.1.30 range from its upgrade block (26,616,862) to 27,032,810, and the range before it: not fetched, no anchor there.
  The fetch is projected (section 7), not run.
- The replay across an upgrade boundary and a market opened in a replayed range on mainnet: no block of this range opened one,
  so `confirm_grid` was not called by the replay on mainnet (tests only).
- A stop on mainnet (tests only), the checked fill's resume (tests only), and a rate limit for the backfill.
- A clean-link latency comparison (section 9).
- The order of the standing backfill when the live writer's open segment is near a gap (its segments overlap by design and `Reader` gives each
  block once; tested with two sealed segments, not with the writer sealing while the backfill writes).

## 12. Reproduce

```bash
cargo build --release -p risex-audit -p risex-indexer
D=data/mainnet
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 27052810 --out $D/boot-live.snap
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --snapshot $D/boot-live.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --history-every 300 --log $D --out-snapshot $D/end.snap --out $D/run --seconds 600
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 27032810 --out $D/anchor-27032810.snap
cargo run --release -p risex-audit -- history anchor --log $D --snapshot $D/anchor-27032810.snap
cargo run --release -p risex-indexer -- backfill --config config/mainnet.toml --versions config/versions.toml --log $D --rpc https://archive.rpc.risechain.com --floor 27032811 --once --out $D/fetch.json
cargo run --release -p risex-indexer -- backfill --replay --config config/mainnet.toml --versions config/versions.toml --log $D --rpc https://archive.rpc.risechain.com --history-every 3600
# the state at the live start from the anchor alone: a directory with the segments and only that anchor
mkdir -p data/proof/anchors && ln -s $PWD/$D/segments data/proof/segments && cp $D/anchors/27032810.snap data/proof/anchors/
cargo run --release -p risex-audit -- history state-at --log data/proof --block 27052810 --out-snapshot at.snap
cargo run --release -p risex-audit -- diff-snapshots at.snap $D/boot-live.snap --out diff.jsonl
cargo run --release -p risex-audit -- shadow --snapshot recordings/replay-26946853/start.snap --dir recordings/replay-26946853/blocks --from 26946853 --to 26947852 --out-snapshot shadow.snap --out shadow.out
```
