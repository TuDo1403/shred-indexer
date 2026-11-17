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
