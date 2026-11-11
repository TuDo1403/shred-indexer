# Order-book mirror verification against mainnet (contracts v0.1.30)

Date: 2026-11-11. Tool: `risex-audit replay` (plan 4). Input: the 240 recorded blocks 26,708,334 to 26,708,573
(`recordings/`), all after the v0.1.30 upgrade block 26,616,862. Markets with a mirrored book: 1, 2, 16 (the
plan's choice) and 12, 17, 47 (added because the window's position-crossing placements are in them, section 3).
Output files are not committed; regenerate them with the command in section 6.

Q§x and R§x cite `docs/research/2026-11-order-book-queue.md` and
`docs/research/2026-11-settled-state-transitions.md`.

## Result

| | Count |
|---|---|
| Recorded transactions applied, in order | 58,185 |
| Of those, with settled state verified against their pre-state and diff | 477 |
| Books imported at block 26,708,333 and still held at block 26,708,573 | 6 of 6 |
| Book errors (a prediction that differs from an event, a state the model does not cover) | 0 |
| `OnSettleMakerChunk` checkpoints passed (maker, tick, size, funding, fully-claimed flag, fee) | 243 |
| `SettlementProgressed` calls whose counters the walk reached exactly | 121 |
| Taker levels applied to a book | 224 |
| Resting placements / cancels of resting orders applied | 5,519 / 5,383 |
| Reduce-only adjustments | 0 |
| Book fields differing from a second import at block 26,708,573 (1,113 levels, 1,184 orders) | 0 |
| Settled values compared / of which the transaction changed | 5,847 / 1,638 |
| Settled values that differ | 0 |
| Transactions with an error | 0 |
| Taker placements settled in slices and compared exactly | 17 (5 cross through zero, 12 buy a short exactly to zero) |
| Transactions with a position reported inexact | 20, all `IsolatedMakerCredit` in market 1 |
| Users whose projected chunk list equals `getProjectedFillChunksV2` | 516 of 516 (515 of them empty on both sides) |
| Users with projected chunks whose projected position equals `getPosition` | 1 of 1 |

- The mirror followed six books through the window without one disagreement with an event, and ended equal to
  storage on every field it holds: FIFO entries with tombstones, the level counters, segment cursors and
  segments, and every order's size, filled and claimed steps, fee rate, tick, `seqId` and reduce-only flag.
- No `TakerFlip` remains. In plan 3 a placement that crossed a position through zero was reported and not
  applied; with a book it is settled in the contract's slices and all five in the window match storage.
- The strict cancel rule held: none of the 5,383 cancels named an order the mirror did not hold.
- The same run with markets 1, 2 and 16 only gave 0 book errors, 0 differing fields over 799 levels and 854
  orders, 176 checkpoints, 100 settlement calls and 0 settled mismatches; the five crossings were then in
  markets without a book and were reported as `TakerFlip`.

## 1. How the window is replayed

1. Each listed market's book is imported from raw storage at block 26,708,333 (`eth_getStorageAt`, one block
   number for every read): every user id up to the registry's counter, its two slot bitmaps, each order's
   metadata, then each level's `orderIds[]`, counters and pending segments. An import takes about 40 seconds and
   270 batched requests per market.
2. The books are the only state carried between transactions. For each recorded transaction they are moved into
   a fresh reducer state, the events are applied in log order, and they are moved back out.
3. A transaction that names settled state (a fill, a deposit, a funding settlement, and so on) is verified as in
   plan 3: positions, balances and markets are seeded from its `prestateTracer` pre-state and compared with the
   tracer's diff. The other 57,708 transactions need no network.
4. A book the reducer drops after an error, and every book a transaction has events for when that transaction
   was not applied in full, leaves the run and is listed in `book-errors.jsonl`. None was.
5. At block 26,708,573 the books are imported again and compared field by field with the mirrored ones.
6. The projection is compared at both ends of the window for every user holding an order in a listed book:
   `projected_chunks` against `getProjectedFillChunksV2`, and for a user with chunks `project` of the stored
   position against `PerpsManager.getPosition`.

## 2. What the window exercised, and what it did not

| Path | In the window | Evidence |
|---|---|---|
| Rest, take, cancel, retain or remove, trim, level reset | Yes | 0 differing fields after 5,519 rests, 5,383 cancels, 224 takes |
| Settlement walk, silent finalizations and segment advances | Yes | 243 chunks predicted, 121 calls reconciled |
| Maker settled by another user's or a keeper's call | Yes | chunk order is by match sequence over the whole book and every chunk matched |
| Taker level crossing a position through zero, both directions | Yes, 5 placements | section 3 |
| Short bought exactly to zero in slices | Yes, 12 placements | equal to storage |
| Projection with pending chunks | Once | user 0x455 (1109) in market 1 at block 26,708,333: one chunk, chunk and position equal to the views |
| Reduce-only adjustment (`ReduceOnlyOrderAdjusted`) | No | unit tests only |
| A settlement call stopped by its budget (a call with no chunk, or `done == false`) | No: all 121 calls in the listed markets dispatched chunks and ended `done` | unit tests only |
| Liquidation in a listed market | No (`Liquidate` is in no traced transaction) | unit tests only; a liquidation whose level flips stays reported |
| Compaction at 32,768 entries, self-trade cancels, a level holding both sides | Not identified | unit tests only |
| Legacy entries | None in the six books at either block | the import fails on one by design |

The projection evidence is thin: at the last block no listed market had a pending segment, so 515 of the 516
comparisons are "both sides project nothing". The one user with a chunk matched on the chunk list and on every
position field.

## 3. The crossing placements

| Transaction | Market | User | Size before | Size after |
|---|---|---|---|---|
| `0xf1b79bd6…dfa825` | 17 | 0x36ef | -0.3003 | 0.3082 |
| `0x5b72ffea…516d4a` | 17 | 0x36ef | 0.1638 | -0.4362 |
| `0xae576e03…c7db` | 12 | 0xff4 | -4.8 | 1.6 |
| `0x6851b1a7…b974` | 47 | 0x36ef | 11.73 | -3.6 |
| `0x51dfd76f…9d62` | 47 | 0x455 | 34.35 | -24.31 |

For each, the trigger step came from the stored position and the placement's pending size, the three runs from
the mirrored level at the `OnTakeLevel` log, the slice fees from the taker's composite rate, and the slices'
trading fees had to add up to the level's `takerFee` in the event. Position, collateral balance and open
interest then equal storage. Both a short crossing up and a long crossing down occur.

## 4. Defects found

None by the replay: the first mainnet run had no book error, no differing field and no settled mismatch. Two
defects in how the audit tool reports were found by the code review and fixed before the run of record:

- A transaction that failed seeding, or errored before its book operation, left its books carried as if they
  had seen its events (`a_transaction_that_is_not_fully_applied_drops_the_books_it_names`).
- A `CancelOrder` for an order the mirror did not hold was accepted silently
  (`cancel_of_an_order_the_mirror_does_not_hold_is_a_book_error`,
  `cancel_after_a_reduce_only_removal_is_expected`).

One operational change: the audit tool now retries a failed RPC call, after a run died on a connection reset.

## 5. Q's blocking open questions

| # | Question | Verdict |
|---|---|---|
| 1 | A cleaner call's effect is fixed by its chunk events plus `finalizedOrders` and `completedSegments` | Confirmed on 121 calls and 243 chunks in six markets, with the books equal to storage afterwards. Not tested where it matters most: no call in the window was stopped by a budget |
| 2 | Legacy state on mainnet | None in markets 1, 2, 12, 16, 17, 47 at blocks 26,708,333 and 26,708,573: no entry without metadata, no sentinel claimed counter, `dirtyLevelCount` equal to the levels found. The other 48 markets were not read. The orphan finalization path stays unported |
| 3 | The segment's funding snapshot equals `OnTakeLevel.accumulatedFundingPayment` | Confirmed: all 243 chunks carried the funding value the mirror stored at the take |
| 4 | Resting gaps during a multi-chunk drain of an Isolated maker | Still open. Owner: plan 5. The 20 `IsolatedMakerCredit` transactions are that gap |
| 5 | The mainnet books satisfy the exact-grid check | Confirmed for markets 1, 2 and 16: `stepSize * stepPrice` is 1e29, 1e31 and 1e30, each a multiple of 1e24. Not read for the other markets; the slice fee check, which depends on it, held in 12, 17 and 47 |

## 6. Reproduce

```bash
cargo run --release -p risex-audit -- replay --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --dir recordings --from 26708334 --to 26708573 --market 1 --market 2 --market 16 --market 12 --market 17 --market 47 --out recordings/replay
```

About 13 minutes. It writes `verdicts.jsonl` (plan 3 format, plus `sliced`), `book-errors.jsonl`,
`book-diff.jsonl` and `projection.jsonl`, and prints the totals above.

## 7. Limits of this evidence

- 240 consecutive blocks of one day. It exercises what that window contains (section 2).
- "0 differing fields" also counts levels and orders that no event of the window touched; those come from the
  same importer at both ends. The run does not print how many were created or changed.
- The importer finds levels through the orders of users' slot bitmaps. A level with pending segments and no
  live order would be missed, and is detected only through `dirtyLevelCount`.
- Replay does not run plan 3's check for in-scope writes that no event names; `risex-audit verify` does.
- Mark price, oracle, margin and the Isolated maker credit are not mirrored and were not compared.
