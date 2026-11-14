# Backfill of the event log and state for the v0.1.30 range

Plan 17 (`docs/superpowers/plans/2026-11-14-risex-indexer-17-backfill.md`), step 3 of
`docs/superpowers/specs/2026-11-13-history-design.md`. RISE mainnet, chain id 4153.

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

**The owner's decision, 2026-11-14:** the full fetch of the v0.1.30 range (section 8: about 435,000 blocks, 330 GB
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
node's rate varies by hour by a factor of several, and the projections of section 8 give both.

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
section 9.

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
