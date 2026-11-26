# Bootstrap, snapshot and shadow run on mainnet

Date: 2026-11-12. Tools: `risex-audit bootstrap`, `shadow`, `diff-snapshots` and `risex-indexer run` (plan 7).
Chain: RISE mainnet (4153), contracts v0.1.30. Storage from `https://archive.rpc.risechain.com`
(`eth_getStorageAt` in batches of 100). Output files are not committed; regenerate them with the commands in
section 7.

Every number below is from the committed code (`3867e1b`). The recorded-window proof was first run before the
review fixes and repeated after them with the same result; the repeat is the record.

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
| Time | 1,067 s | 1,071 s |
| Snapshot on disk | 4,259,917 bytes | 4,259,209 bytes |

The two imports ran at the same time, 32 batches in flight each, beside a third import and another
session's replay on the same node. No read had to be retried in any of the six imports of this plan. The first
pair, run alone, took 1,550 s and 1,531 s; section 4 has the two imports of the live proof.

**Enumeration of positions.** The second position word of every (market, user) is read: 54 × 24,948 =
1,347,192 words. It holds leverage and margin mode, which outlive a flat position, so 92,088 positions are kept
of which only 6,346 have a size. The first word and the gap word are read only where the second is non-zero.
This rests on "second word zero implies no position and no gap". Checked at block 26,708,333
(`mainnet_zero_second_slot_means_no_position_and_no_gap`, removed in plan 19 for the full `mainnet_every_zero_second_slot_has_no_position_and_no_gap`; present at the git tag `pre-cleanup`): 2,000 pairs with a zero second word, chosen with a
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
flight: 32 gives 18 to 26 minutes; the 8 used before this plan would have taken about 100.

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
decoding the body. The reducer version is the `risex-state` crate version, the contracts tag and
`STATE_REVISION`, a number bumped by hand. A test pins the encoding of a fixed state to that number, so a
field added, removed or reordered fails the test until it is bumped; a change of meaning that keeps the
encoding still depends on whoever makes it.

## 4. Live run from a snapshot

`risex-indexer run` loaded a snapshot imported at block 26,867,620 into plan 6's follower (a sealed and a
pending copy of the reducer state), caught up from receipts the blocks that had passed during the import,
then followed shreds for the rest of 1,800 seconds and wrote the sealed state as a snapshot at its last
block. A second import at that block was compared with it. Shreds from `wss://rpc.risechain.com/ws`, sealed
blocks from `https://rpc.risechain.com`.

| | |
|---|---|
| Import at the start, block 26,867,620 | 1,084 s, 30,729 requests, 25,064 users, 92,964 positions, 54 books |
| First block applied | 26,867,621 |
| Blocks caught up from receipts before the first seal from shreds | 1,172 in 61 s, 16 fetched at once |
| Rollbacks during catch-up | 0 |
| Last block (the written snapshot) | 26,870,440 |
| Sealed blocks applied | 2,820 |
| After catch-up | 1,648 |
| Of those, sealed from shreds (pending already held exactly the block) | 1,508 |
| Of those, applied from receipts | 140 |
| Transactions taken from shreds | 279,973 |
| Rollbacks | 32: 31 `Incomplete`, 1 `Broken` |
| Stream gaps, reconnects | 1 |
| Blocks whose shred timestamp differed from the sealed timestamp | 0 |
| Shreds that arrived after their block had sealed | 11,625 |
| Reducer errors (sealed side) | 0 |
| Positions reported inexact | 0 |
| Pending state equal to sealed state at the end | yes |
| Import at the end, block 26,870,440 | 1,229 s, 30,732 requests, 25,065 users, 92,990 positions, 54 books |
| Snapshot written by the run / by the import | 4,298,998 / 4,296,950 bytes |

| Area | Keys compared | Fields that differ |
|---|---|---|
| Registry | 25,065 | 0 |
| Markets | 54 | 0 |
| Positions | 92,990 | 0 |
| Collateral balances | 13,832 | 0 |
| Fee tiers and default fees | 396 | 0 |
| Order books | 54 | 0 |
| Resting gaps | 2,117 | 0 |
| Oracle | 54 | 0 |
| Excluded as inexact | 0 | |

The state the reducer carried live over 2,820 blocks, through 32 rollbacks, equals the fresh import in every
compared field.

**Catch-up.** The snapshot was 1,172 blocks old when shreds took over. One sealed block takes most of a
second to fetch from this endpoint, so fetched one by one catch-up gains about 0.3 blocks per second on the
chain and would not have finished (measured in a 90-second trial: 119 blocks). The run fetches 16 consecutive
blocks at once until the node does not have the next one, then one at a time. Catch-up from receipts cost no
rollback, as plan 6's rule says. A run that stops before a block seals from shreds exits 1.

**Rollbacks.** 32 in 1,648 live blocks (1.9 %), against 1 in 601 in plan 6's runs. The 31 `Incomplete` ones
are the case plan 6 found: the sealed block was fetched before the block's last shreds arrived, and those
shreds were then counted late. All 31 fall in the first 20 minutes; the last 9 minutes had none. The one
`Broken` is block 26,868,959: the stream disconnected, reconnected a second later and reported a gap from
shred 74 of that block to block 26,868,966. Why the stream ran behind the HTTP endpoint so much more often
than in plan 6's runs was not investigated; two other imports were using this machine's connection for the
first minute only. Each rollback copied the sealed state over the pending one and re-applied the block; the
comparison shows none of them left a trace.

## 5. What the two proofs answer

- The import reads a state the reducer can continue from: no reducer error and no inexact report in 240
  recorded blocks (58,185 transactions) and 2,820 live blocks.
- The reducer carried that state exactly: every position, balance, market, fee tier, registry entry, order
  book, resting gap and oracle input equals storage at the end of both windows.
- With every market's book mirrored, no position was inexact: a taker placement through zero is settled
  exactly, and every Isolated maker credit had its gap.
- Fee tiers are now compared with storage (they were reduced but never compared before).

## 6. Not exercised, not verified

- A market without a book. All 54 imported, so "imported without a book and listed", the legacy-entry
  failure and a grid mismatch rest on unit tests.
- An inexact position. Neither window produced one, so the exclusion rules of `diff-snapshots` rest on unit
  tests. A liquidation whose taker level flips stays reported inexact by decision; none occurred.
- Which event classes the two windows contained was not tabulated. Events with no mainnet transaction since
  v0.1.30 (ADL, collateral transfer, market config and market fee-tier changes, market lock, failed batch
  items) are still unaudited.
- A relayer the subgraph does not know. No relayer holds a tier now, so relayer tiers were compared as empty.
- A position found only through the active-market bitmaps: none exists at the blocks read.
- The comparison does not cover the block timestamp the state holds, token decimals, the contracts the state
  was created for, or whether an oracle market counts as seeded when its fields are equal.
- A reducer error on the live path: none occurred, so "record and continue" was exercised only in tests and
  in the control of section 2.
- A sealed-block reorg, a stall of the sealed side past the 64-block buffer, a stream gap longer than one
  reconnect.
- Whether the archive node's historical storage is right. Both sides of the live comparison come from
  different sources (events against storage), the two sides of an import do not.
- Compression, periodic snapshots while running, snapshot retention, a state hash that is equal across
  machines.
- A peak-trading window. The live run saw about 170 transactions per second from shreds.

## 7. Reproduce

The relayer file is one address per line: every `payload.relayer` of the subgraph's `indexedEvents` with
`eventName: "UpdateRelayerFeeTier"`.

```bash
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 26708333 --relayers relayers.txt --out a.snap
```

```bash
cargo run --release -p risex-audit -- shadow --config config/mainnet.toml --snapshot a.snap --dir recordings --from 26708334 --to 26708573 --out-snapshot b.snap --out shadow
```

```bash
cargo run --release -p risex-audit -- bootstrap --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --block 26708573 --relayers relayers.txt --out c.snap
```

```bash
cargo run --release -p risex-audit -- diff-snapshots b.snap c.snap --inexact shadow/inexact.jsonl --out diff.jsonl
```

Live: bootstrap at the latest sealed block into `s.snap`, then

```bash
cargo run --release -p risex-indexer -- run --config config/mainnet.toml --snapshot s.snap --ws wss://rpc.risechain.com/ws --rpc https://rpc.risechain.com --seconds 1800 --out-snapshot e.snap --out live
```

then bootstrap at the `end_block` the run prints and `diff-snapshots e.snap <that import> --inexact
live/inexact.jsonl`. `diff-snapshots` exits 1 when anything differs; `run` exits 1 on a reducer error, if
pending differed from sealed at the end, or if it stopped before a block sealed from shreds.
