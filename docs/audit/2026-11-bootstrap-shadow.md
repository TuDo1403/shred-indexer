# Bootstrap, snapshot and shadow run on mainnet

Date: 2026-11-12. Tools: `risex-audit bootstrap`, `shadow`, `diff-snapshots` and `risex-indexer run` (plan 7).
Chain: RISE mainnet (4153), contracts v0.1.30. Storage from `https://archive.rpc.risechain.com`
(`eth_getStorageAt` in batches of 100). Output files are not committed; regenerate them with the commands in
section 7.

The claim tested: a state imported at one block and carried by the reducer over every transaction of a window
equals a fresh import at the window's end, field by field. Until now every mainnet check re-seeded the state
per transaction.

## 1. The imports

`risex-audit bootstrap` reads every field of the reducer state from raw storage at one block: the registry,
the markets with their funding, every position, balance and fee tier, the oracle, and each market's order
book and resting gaps. No `eth_call`.

| | Block 26,708,333 | Block 26,708,573 |
|---|---|---|
| User ids (the registry's counter) | 24,948 | 24,948 |
| Markets | 54 | 54 |
| Positions with any non-zero field | 92,088 | 92,089 |
| Of those, with a size | 6,346 | 6,342 |
| Non-zero collateral balances | 13,766 | 13,766 |
| Order books imported | 54 | 54 |
| Order books that failed | 0 | 0 |
| Accounts with a non-zero resting gap | 1,744 | 1,741 |
| Fee tiers set (users and markets) | 392 | 392 |
| Relayers holding a tier, of 13 named | 0 | 0 |
| HTTP requests | 30,581 | 30,581 |
| Time | 1,550 s | 1,531 s |
| Snapshot on disk | 4,259,909 bytes | 4,259,201 bytes |

The two imports ran at the same time, 32 batches in flight each. No read had to be retried.

**Enumeration of positions.** The second position word of every (market, user) is read: 54 × 24,948 =
1,347,192 words. It holds leverage and margin mode, which outlive a flat position, so 92,088 positions are kept
of which only 6,346 have a size. The first word and the gap word are read only where the second is non-zero.
This rests on "second word zero implies no position and no gap". Checked at block 26,708,333
(`mainnet_zero_second_slot_means_no_position_and_no_gap`): 2,000 pairs with a zero second word, chosen with a
fixed seed, all have a zero first word and a zero gap word; and of the 11,945 pairs the accounts'
active-market bitmaps name, none has a zero second word. A position opened before a market's first funding
settlement with no leverage set would have one, so the import also reads the first word and the gaps of every
pair a bitmap names (49,896 more words). At these blocks that found nothing the scan had not.

**Relayer fee tiers** are keyed by address and cannot be enumerated from storage. The set is every address
named by an `UpdateRelayerFeeTier` event in the subgraph (`indexedEvents`, head at block 26,864,422 when
queried): 26 events, 13 relayers, the last at block 8,549,133. None of the 13 holds a tier at either block.
The set is only as complete as the subgraph: a relayer it misses has no tier in the snapshot.

**Order books.** All 54 imported, so no market holds a legacy queue entry or a level with pending segments
and no live order at these blocks. Before this, six books had been read.

**Market grid.** Step size and step price are read from the market config and must equal the book's own
config, or the import fails. They were equal in all 54 markets.

**Cost.** 30,581 requests: about 13,500 for the position scan, about 500 per order book (the two order
bitmaps of every user), the rest for balances, fee tiers and bitmaps. The node answers a batch in about two
seconds whatever the load (measured at 8, 32 and 64 batches in flight), so the time is set by how many are in
flight: 32 gives 25 minutes; the 8 used before this plan would have taken about 100.

## 2. Shadow of the recorded window

`risex-audit shadow` loaded the snapshot of block 26,708,333 and applied the 240 recorded blocks
26,708,334 to 26,708,573 to it, one state for the whole window, with no network. `diff-snapshots` then
compared the result with the import at block 26,708,573.

| | |
|---|---|
| Blocks applied | 240 |
| Transactions applied | 58,185 (43,156 with logs, 168,280 logs) |
| Reducer errors | 0 |
| Positions reported inexact | 0 |
| Time | 0.46 s |

| Area | Keys compared | Fields that differ |
|---|---|---|
| Registry (user id to address) | 24,948 | 0 |
| Markets (config, open interest, funding) | 54 | 0 |
| Positions | 92,089 | 0 |
| Collateral balances | 13,766 | 0 |
| Fee tiers and default fees | 393 | 0 |
| Order books (every level, entry, segment and order) | 54 | 0 |
| Resting gaps | 1,861 | 0 |
| Oracle (market inputs and the feeds they are bound to) | 54 | 0 |
| Excluded as inexact | 0 | |

The carried state equals the fresh import in every compared field. Nothing was excluded.

**Control.** The same run with the transactions of one block (26,708,450: 368 transactions, 951 logs)
removed ends with 79 reducer errors, 6,708 inexact reports and 29 differing fields (24 books dropped, 3
markets' open interest, 2 position fields), and `diff-snapshots` exits 1. So the comparison is not vacuous.

**Not compared.** The block timestamp the state holds and the token decimals (configuration). An account
whose gaps the carried state reports as unknown is skipped by the gap comparison; there was none.

## 3. Snapshot

bincode 2 (serde mode, standard configuration), not compressed. Layout: a `u32` header length, the header
(schema version, reducer version, chain id, block number, hash and timestamp, keccak of the body), the body.
4.26 MB for the mainnet state above; `zstd` at its default level would make it 2.5 MB. `read` refuses another
schema version, another reducer version and a body that does not match its checksum, in that order, before
decoding the body. The reducer version is the `risex-state` crate version plus the contracts tag: a change to
the reducer that does not change the crate version is not detected.
