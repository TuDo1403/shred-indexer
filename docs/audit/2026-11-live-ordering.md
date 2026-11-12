# Live ordering of shreds against sealed receipts on mainnet

Date: 2026-11-12. Tool: `risex-indexer follow` (plan 6). Chain: RISE mainnet (4153), shreds from
`wss://rpc.risechain.com/ws`, sealed blocks from `https://rpc.risechain.com` (`eth_getBlockReceipts` and
`eth_getBlockByNumber`, polled every 200 ms). Two runs of 600 seconds each. Run 2 is on the committed code and
is the record; run 1 is on the code before the review fixes, which changed no ordering rule, and is kept as a
second sample. Output files are not committed; regenerate them with the command in section 6.

The state followed is a digest, a running keccak over `(block, timestamp, tx hash, logs)` of every log-bearing
transaction applied. The reducer state is not followed yet (section 5).

## 1. Result

| | Run 1 | Run 2 |
|---|---|---|
| First block | 26,854,614 | 26,855,399 |
| Sealed blocks applied | 601 | 601 |
| Transactions taken from shreds | 117,651 | 117,696 |
| Log-bearing transactions in the final digest | 90,596 | 88,007 |
| Blocks sealed from shreds (pending already held exactly the block) | 597 | 597 |
| Blocks applied from receipts | 4 | 4 |
| Of those, at the start, before the stream delivered a block from its shred 0 | 3 | 3 |
| Rollbacks | 1 | 1 |
| Blocks with a shred index skipped or out of order | 0 | 0 |
| Stream gaps, reconnects | 0 | 0 |
| Frames that did not parse, JSON-RPC errors | 0 | 0 |
| Blocks whose shred timestamp differed from the sealed timestamp | 0 | 0 |
| Blocks sealed from shreds whose transaction lists differ in a log-less transaction | 547 | 547 |
| Shreds that arrived after their block had sealed | not counted | 4 |
| Seals from shreds where pending had not held the sealed digest | not checked | 0 |
| Pending digest equal to sealed digest at the end | yes | yes |
| Lead time, median / 99th percentile | 850 ms / 14,723 ms | 2,729 ms / 11,724 ms |

Rollback rate: 1 in 601 blocks in each run (0.17 %).

## 2. What the run answers

**Do shred logs equal sealed receipt logs?** Yes. In 1,194 blocks sealed from shreds, the sequence of
`(tx hash, logs)` of log-bearing transactions was identical to the receipts. No rollback was caused by a
transaction or a log that differed. In run 2 the check is made at every seal, not only at the end: 597 of 597
times the pending digest at the end of the block equalled the sealed digest.

**Do shred and sealed timestamps agree?** Yes, in all 1,194 blocks. A transaction in an unsealed shred can be
applied with the shred's `blockTimestamp`.

**Do shreds carry log-less transactions?** Yes, all of them. A separate check of eight blocks
(26,854,638 to 26,854,641 and 26,854,663 to 26,854,666) compared the shred transaction list with the receipts:
the same number of transactions in the same order, including failed ones and the system deposit transaction
(type `0x7e`, to `0x4200000000000000000000000000000000000015`). Shreds each held exactly one transaction.

**One difference, at position 0.** The hash a shred gives the system deposit transaction is usually not the
hash the sealed block gives it. A 60-second check of 55 blocks found shred 0 delivered once per block, carrying
in 51 blocks the hash of the deposit transaction of the *previous* sealed block and in 4 its own. The runs
count the same thing: 547 of 597 blocks (92 %) differ, 50 do not. The transaction has no logs, so the match
rule is unaffected and every transaction index is right. The cause is on the node side and was not found. The
rate, one block in twelve agreeing, would fit the hash being refreshed once per L1 block; that is a guess.
Consequence: a consumer must not key anything on the hash of a log-less shred transaction.

## 3. The rollbacks

| Run | Block | Cause | Evidence |
|---|---|---|---|
| 1 | 26,854,710 | `Incomplete`: the shreds seen were a strict prefix of the sealed block | no gap, no skipped index |
| 2 | 26,855,961 | `Incomplete` | shreds 43 to 46 of the block arrived 209 ms after its sealed receipts had been fetched |

Run 2 shows what an `Incomplete` rollback is here: the HTTP endpoint served the sealed block before the
WebSocket delivered the block's last shreds. Nothing was lost and nothing differed; the stream was late for
one block. Run 1 could not tell this from a lost shred, which is why the late-shred counter was added. The
rollback is correct: at the seal, pending held less than the block. It costs one state clone and a re-apply of
that block, and of any later block already emitted.

No rollback came from a gap, a reconnect, a changed log or a timestamp.

## 4. Lead time

Lead is measured per block sealed from shreds: from the receipt of the block's last shred to the moment its
sealed block was taken from the fetch. It is how much earlier pending had the block than this process could
have had it from receipts through this endpoint, so it includes the endpoint's delay and the 200 ms poll, and
it differs between the runs for that reason. The sealed side fell behind the stream for part of each run (run
1: 9 blocks behind after 180 s; run 2: 8 behind after 60 s) and caught up; those blocks make the tail.

## 5. Not exercised, not verified

- A stream gap, a reconnect, a node restart: none happened. The gap path (`Orderer::on_gap`, a broken
  buffer, the rollback that follows) rests on unit tests and the property test.
- A reorg of a sealed block: not handled by design, and none is detectable, since `Block` carries no parent
  hash.
- A sealed-side stall longer than 64 blocks (the buffer cap): not reached.
- The reducer state. The digest shows that pending is applied the same log-bearing transactions in the same
  order as the sealed chain; it does not show the reducer handles them. That needs a full start state.
- The 3 blocks applied from receipts at the start of each run are the block being built at launch and the
  blocks that passed while the WebSocket connected (1.7 s). Whether `eth_blockNumber` can name a block that is
  not yet sealed was not tested separately.
- Why the deposit hash in shred 0 is the previous block's.
- A peak-trading window. Both runs saw about 196 transactions per second.

## 6. Reproduce

```bash
cargo run --release -p risex-indexer -- follow --config config/mainnet.toml --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --seconds 600 --out follow.json
```

The command prints the report as JSON, logs each rollback with its block and cause at `warn`, and exits 1 if
pending ever differed from a block sealed from shreds or from the sealed state at the end.
