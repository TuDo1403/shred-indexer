# Exact from the shred's storage changes: proof and numbers

Date: 2026-11-17. Plan: `docs/superpowers/plans/2026-11-17-risex-indexer-27-exact-from-storage.md`.
Tool: `risex-audit shreds record` and `shreds check` (this branch).

## Task 1: are a shred's storage words complete and equal to the state?

The plan rests on one assumption: a shred's `state_changes` list every storage slot of a tracked contract
that the shred wrote, as post-shred values. This was checked on mainnet before anything depended on it.

### Method

1. `shreds record --ws wss://rpc.risechain.com/ws --seconds 600` wrote the text frames in arrival order:
   134,406 frames, 828 MB, blocks 27,317,395 (first shred 0 seen) to 27,317,994.
2. `risex-audit bootstrap --block 27317394` from the archive RPC: 25,267 users, 57 markets, 95,088
   positions, 13,976 balances, 57 books (none failed), 2,237 gap entries; 1,106 s.
3. `shreds check` applied the 134,338 recorded shreds to that snapshot with the reducer. After each shred,
   for the fields its events name (`Entities`, as `verify` seeds them) it compared the reducer's value with
   the word the shred lists, and, for a field the reducer changed whose slot the shred does not list,
   reported an `unlisted` row. A word is the value after the whole shred, so the comparison is once per
   shred. Machine load average 6 to 9 throughout (`uptime`, before and after).

### Result

| | |
|---|---|
| shreds applied, continuous, no gap | 134,338 |
| reducer errors | 0 |
| fields compared (slot listed by the shred) | 6,653 |
| of those, different | **0** |
| fields the reducer changed whose slot the shred does not list | **0** |
| members the layout could not place | 0 |
| inexact marks raised | 0 |

Compared, by storage member: `size` 1,105, `quoteAmount` 1,105, `lastFundingPayment` 151, `leverage` 151,
`marginMode` 151, `isolatedUsdcBalance` 151, `restingGaps.bid` 1,344, `restingGaps.ask` 1,344, `openInterest`
1,043, collateral `balance` 108.

Slots listed over the window, by contract: `orders_manager` 938,064, `perps_manager` 189,781,
`stork` 136,344, `authorization` 94,089, `oracle` 49,797, `funding` 13,580, `fee_manager` 1,178,
`collateral_manager` 117; the rest of the contracts a shred wrote list 0 to 791 each.

`slots_not_attributed` is 186,147: slots of the perps or collateral manager that none of the compared
fields reaches. They are not a finding: the compared fields are those the shred's events name, and the
perps manager's other slots (market prices, funding accumulators, order bookkeeping) are not fields of
this plan. The count says what was not looked at.

### Verdict: the gate passes

Every compared word equals the reducer's value and no changed field was missing from a shred. The
assumption holds on this window for positions, resting gaps, open interest and collateral balances.

What it does not show, stated so the next tasks do not lean on it: no inexact mark occurred in the window
(every book mirrored), so a marked field's words were not compared, only the unmarked fields the same
events name. The words of a marked field are tested in Task 5 against fixtures and in Task 7 with books
dropped on purpose.

### Rulings

- The command reads the recorded text frames itself with `tokio-tungstenite` (already in the lock file,
  through `risex-source`), because the stream client parses frames and keeps no text.
- Fields are found by the forward walk of the layout from the shred's events, not by naming a listed slot
  backwards: a slot hash cannot be unwound without the preimages the node does not send.

## Task 3: the stream keeps a shred's storage changes as raw text

`StreamConfig::state_changes` is `Skip`, `Raw` or `Parsed`; `Raw` delivers the shred without its changes and
the text of `stateChanges` beside it (`StreamItem::Shred::storage`, a `RawStorage` that decodes one
contract's words when asked). `cargo bench -p risex-source --bench shred_parse`, 200 mainnet frames per
iteration, load average 8.7 before and 6.5 after:

| mode | time for 200 frames | per frame |
|---|---|---|
| `Skip` (`one_pass_no_state`) | 676.3 µs | 3.4 µs |
| `Raw` (`one_pass_raw`) | 685.8 µs | 3.4 µs |
| `Parsed` (`one_pass`) | 1,479 µs | 7.4 µs |

`Raw` costs 1.4 % over `Skip` (target: within 5 %); `Parsed` costs 2.2 times `Skip`. The text is copied once
per shred into an `Arc<str>` (about 3 KB); that copy is in the figure.

## Task 4: the words travel with the shred's last transaction

`Orderer::on_shred(shred, storage, out)` keeps a shred's storage text beside the position of its last
transaction in the block's buffer, and `Ordered::Tx` carries it on that transaction (and nowhere else, never on
a transaction applied from receipts). Tests: `crates/risex-order/tests/storage.rs` (three-transaction shred, a
shred buffered behind an earlier block, the replay after a rollback, a block completed from receipts).

`cargo bench -p risex-order --bench orderer` (`shreds_then_seal`, no storage given, so this is the cost of the
empty map), `main` and the head interleaved, machine load average 16 to 49 (shared with other sessions):

| run | main | head |
|---|---|---|
| 1 | 3.059 ms | 3.084 ms |
| 2 | 2.923 ms | 2.984 ms |
| 3 | 2.900 ms | |

`main` against itself spreads 5 % (3.059 against 2.900); the head is 1 to 3 % above the run of `main` next to it,
inside that spread.
