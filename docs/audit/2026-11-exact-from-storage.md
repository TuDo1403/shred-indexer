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

## Tasks 5 and 6: the marks are set from storage words

`risex-indexer run --layout <layout.json> --roots <roots.toml>` (both or neither) turns on `StateChanges::Raw`
and `bin/risex-indexer/src/exact.rs`. The pending side settles the marks a shred's transactions raised after
the shred's last transaction, from the words the shred lists; the sealed side reads, at the end of the sealed
block (by block hash, `eth_getStorageAt`), the slots the marks of that block need and settles them. Per kind:

- `RestingGap`: the account's gaps word. A missing word leaves the mark (the state's gaps are unknown).
- `IsolatedMakerCredit`: the position's words that are listed; an unlisted word keeps the state's value.
- `TakerFlip`: the position (its first word must be listed, else the mark stays), every token's balance of
  the user and the market's open interest, from the words listed.

Report fields: `exact_patched`, `exact_unpatched` (pending), `sealed_exact_patched`, `sealed_exact_unpatched`.
Tests: `bin/risex-indexer/src/exact.rs` (each kind, words present and missing), `bin/risex-indexer/tests/exact.rs`
(a run whose resting placement is marked: settled on both sides and `states_equal`; a node that cannot be read
leaves the sealed mark and does not stop the run; a block with no mark makes no read). Workspace: 960 tests pass.

### Rulings

- The reducer takes its marks after every transaction (to count them), so `state.inexact()` is empty by the end
  of a shred. `Reducer::open` keeps the marks until their shred or block is settled and is cleared when a block
  begins; `Exact::patch` works on that list, not on `state.inexact()`. No `clear_inexact` or open-interest setter
  was needed: `set_position` clears the mark, the market goes through `set_market`.
- `BookConfigs` gained `storage_word` (default: an error) instead of a second `StorageAt` trait, so `run`'s
  signature and the tests' implementors stay as they are. It reads by block hash, not number.
- A sealed read that fails after its retries leaves the marks, counts them in `sealed_exact_unpatched` and
  logs a warning; it is not a cause to stop, because an unsettled mark never was one.
- A marks list without storage (a transaction applied from receipts) is never settled by a later shred's words:
  the list is cleared when the block begins and the sealed side settles the block.
- `Exact` has no `tokens` field: every token a balance was written in (`State::balance_tokens`) is read.
