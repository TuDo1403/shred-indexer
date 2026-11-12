# Hardening for unattended operation: measurements and soak run

Plan 9 (`docs/superpowers/plans/2026-11-12-risex-indexer-09-hardening.md`). RISE mainnet, chain id 4153,
contracts v0.1.30. All runs on 2026-11-12.

## 1. Size of the mainnet state

`risex-audit stats --snapshot <file>` on a fresh import and on the end snapshot of a 600-second
`risex-indexer run` started from it. Percentiles are over all levels of all 54 books (nearest rank).

| | Import at 26,880,976 | After the run, at 26,883,107 |
|---|---|---|
| Books | 54 | 54 |
| Levels, all books | 4,224 | 4,102 |
| Levels of the largest book | 505 | 465 |
| Resting orders | 4,411 | 4,275 |
| Entries of the longest level (tombstones included) | 19 | 19 |
| Entries per level, p99 | 3 | 3 |
| Leading tombstones of the worst level | 18 | 18 |
| Leading tombstones per level, p99 | 2 | 2 |
| Pending fill segments | 0 | 0 |
| Positions held | 93,063 | 93,071 |

The run between the two: 2,131 sealed blocks, 2,022 of them caught up from receipts in 511 s, 109 sealed
from shreds, 0 rollbacks, 0 reducer errors, pending equal to sealed at the end. The import took 1,515 s
(30,732 requests).

**What this decides (plan 9, task 6).**

| Index | Trigger | Measured | Built |
|---|---|---|---|
| First live entry per level | leading tombstones max > 1,000, or entries p99 > 500 | 18, 3 | No: not needed at this size |
| Ordered set of levels with pending segments | levels of one book > 2,000 | 505 | No: not needed at this size |

The review's 229 µs per cancel-and-rest was measured with 10,000 leading tombstones. Mainnet's worst level
has 18, and both snapshots hold no pending segment at all, so neither scan is long today. The numbers are
one afternoon's: `stats` is the command to run again when volume grows.

## 3. Fee tiers, checked per transaction

`risex-audit verify` now seeds and compares the fee-tier words an `UpdateFeeTier`-family event names (four
fields per tier: both rates and both `isSet` flags; the two default rates), and a written fee-tier or
default-fee slot that no event of the transaction names is reported as uncovered.

Which events of the family have fired on mainnet since block 26,616,862 (subgraph `indexedEvents`):

| Event | Rows in the subgraph | Last block | Fixture |
|---|---|---|---|
| `UpdateFeeTier` | 811 | 26,831,746 | `fixtures/verify/fee_tier`: transaction `0x7f5bb11d…52237f`, block 26,807,119, 15 events (tiers set for the first time and tiers overwritten); 0 mismatches, all 30 written slots covered |
| `UpdateRelayerFeeTier` | 26 | 8,549,133 | none since v0.1.30: unproven per transaction |
| `UpdateDefaultMakerFee` | 3 | 8,549,125 | none since v0.1.30: unproven per transaction |
| `UpdateDefaultTakerFee` | 3 | 8,549,126 | none since v0.1.30: unproven per transaction |
| `UpdateMarketFeeTier` | 0 | never | unproven per transaction |

The four without a fixture are seeded and compared by the same code, and rest on unit tests and on the
whole-state comparison of the bootstrap (`diff-snapshots` compares fee tiers and default fees with storage).
The attribution label of a fee slot does not carry the protocol, so a tier written for another protocol
than perps would be reported as uncovered; none exists on mainnet.

## 4. A market opened after the bootstrap

The reducer now creates a market from its `OpenMarket` event (empty book on the event's grid, zero gaps, zero
oracle words) and `run` confirms the grid with one `getBookConfig` call at the sealing block's hash.

- **No mainnet fixture exists.** The subgraph indexes no `OpenMarket` at all (0 rows, although 54 markets
  exist), so the archive node was asked instead: `eth_getLogs` for the perps manager's `OpenMarket` topic
  from block 26,616,862 to 26,882,142, in 54 ranges of 5,000 blocks, returned no log and no error. No market
  has been opened since v0.1.30. The onboarding path rests on unit tests.
- The `getBookConfig` call itself was run against mainnet (ignored test
  `mainnet_grid_of_market_1_is_read_by_block_hash`): market 1 returns the grid `(1e12, 1e17)` at a recent
  block's hash.
- **Request to the contracts team:** emit the stored grid. `openMarket` stores step size and step price from
  its `bookConfig` argument and emits `perpsConfig`; `setBookConfig` emits nothing. Either
  `OpenMarket` carrying `bookConfig`, or an event in `setBookConfig`, removes the one chain read `run` makes
  besides blocks, and the reason it can stop at a listing.
- Not exact for a new market: between its first funding call (which sets the funding cursors and emits
  nothing) and its first `SnapshotPremiumIndex`, the state holds `lastUpdatedAt = 0`. From that event on it
  is the contract's value. A feed binding made before the bootstrap for a market opened after it is not
  known, so that market has no mark until a `PerpsFeedsConfigured` is seen.

## 5. The position scan, checked in full

The bootstrap finds positions by reading the second position word of every (market, user) and treats a zero
there as "no position and no gap". Plan 7 sampled that (2,000 pairs and the active-market bitmaps). The
ignored test `mainnet_every_zero_second_slot_has_no_position_and_no_gap` reads, at block 26,708,573, the
second word of every pair, and the first position word and the gap word of every pair whose second word is
zero.

| | |
|---|---|
| Users, markets | 24,948, 54 |
| Pairs read | 1,347,192 |
| With a zero second word | 1,255,103 |
| Of those, with a non-zero first position word or gap word | 0 |
| With a non-zero second word | 92,089 |
| Requests, time | 38,652, 1,478 s |

The assumption holds for every pair at that block. It is one block: a contract path that writes a position
or a gap and leaves the second word zero would still have to be found by reading the code, as plan 7 did.

## 6. A peak window, and what it broke

The first soak attempt (binary at commit `6ba4ff6`) ran into a rise in chain activity at about 14:20 UTC.

| | Afternoon (section 1's run) | From 14:20 UTC |
|---|---|---|
| Receipts of one block, as JSON | 437 to 694 KB | 1.4 to 2.5 MB |
| The same, gzip | 33 to 46 KB | 97 to 162 KB |
| Transactions per second in shreds | about 170 (plan 7) | about 540 |
| Inbound bytes of the shred stream alone | not measured | 3.4 MB/s |

The sealed fetch asked for uncompressed answers. On this machine's link (1.2 to 2.6 MB/s to a neutral host,
0.5 MB/s from the public endpoint, measured idle) the stream and the receipts did not fit: in 22 minutes the
run applied 643 blocks, 89 requests timed out, one block took 497 s to arrive, and no block ever sealed from
shreds. A second run started beside it, to confirm the review fixes, shared the link and made it worse.

What the stalled run did show, on mainnet and not by design:

- It never died and never applied a wrong block: 0 reducer errors, pending equal to sealed.
- The log said so: a `sealed block fetch failed … no answer within 10 s` line at the first failure and a
  `sealed side stalled at block N seconds=…` line every 30 s.
- A periodic snapshot was written after 600 blocks.
- SIGTERM while the sealed side was stalled 319 s on one block: the process exited within one second and
  left the sealed state as a snapshot at its last block, 26,886,582.

**Fix (commit `9ac0472`).** The HTTP client now asks for gzip. Twenty consecutive sealed blocks fetched one
after another in that window: 152 s before, 19 s after. The shred stream is a WebSocket without
compression and is not changed: a consumer needs about 3.5 MB/s inbound for it at this activity.

The soak of section 2 is the second attempt, with the final binary.
