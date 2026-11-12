# Mark price, resting gap and margin verification against mainnet (contracts v0.1.30)

Date: 2026-11-12. Tool: `risex-audit replay` (plan 5). Input: the 240 recorded blocks 26,708,334 to 26,708,573
(`recordings/`), all after the v0.1.30 upgrade block 26,616,862. Markets with a mirrored book and imported gaps:
1, 2, 16, 12, 17, 47. The oracle is mirrored for all 54 markets. Output files are not committed; regenerate them
with the command in section 5.

M§x, Q§x and R§x cite `docs/research/2026-11-mark-price-margin.md`, `2026-11-order-book-queue.md` and
`2026-11-settled-state-transitions.md`. The order-book results of plan 4
(`docs/audit/2026-11-queue-verification.md`) were reproduced unchanged by this run and are not repeated.

## Result

| | Count |
|---|---|
| Recorded transactions applied, in order, each with its block's timestamp | 58,185 |
| Of those, verified against their pre-state and diff | 5,981 (477 in plan 4) |
| `OracleData` checkpoints compared (market seeded) / mirrored mark and index equal to the event / ignored | 25,920 / 25,920 / 0 |
| Markets whose prices at block 26,708,573 equal `getPerpsPrices` (index, mark, both impact prices) | 54 of 54 |
| Oracle parts (market words, bound feeds, Stork values) differing from a second import at block 26,708,573 | 0 |
| Transactions with a Stork update followed by an oracle read (the pin corner, M§2.2) | 0 |
| Resting placements, each a gap write | 20,265 |
| Gap writes computed (all in the six listed markets) / of which compared with storage after the transaction | 5,519 / 5,519 |
| Gap writes reported `RestingGap` (all in markets without a book; none in a listed market) | 14,746 |
| Carried gaps that differ from a transaction's pre-state | 0 |
| Accounts with a non-zero gap in storage at block 26,708,573, listed markets / differing from the mirror / unknown to the mirror | 739 / 0 / 0 |
| Maker chunks of Isolated positions settled with known gaps (closing and zero-gap chunks included, which credit nothing) | 33, in 21 transactions |
| Transactions left `IsolatedMakerCredit` | 0 (20 in plan 4) |
| Settled values compared / of which the transaction changed | 17,746 / 2,010 |
| Settled values that differ | 0 |
| Transactions with an error | 0 |
| Accounts whose margin numbers were compared with the views at block 26,708,573 | 126 |
| Margin numbers compared / differing | 882 / 0 |

- The mark is exact from events. Starting from one storage read of the oracle, 25,920 keeper checkpoints and all
  54 end-of-window views agree to the wei, and the mirrored oracle ends equal to storage.
- The gap rule is exact where the mirror has a book. Every one of the 5,519 resting placements in the listed
  markets wrote the gap the reducer computed from the mark at its `PlaceOrder` log and the account's resting
  sizes before the order. The last inexact case of plan 4 is closed: all 33 Isolated maker chunks were
  settled with known gaps and `isolatedUsdcBalance` equals storage.
- The margin fold is exact on the sample: initial and maintenance margin, unsettled profit, Isolated usage,
  funding, total collateral and the Cross balance of 126 accounts.

## 1. How the window is replayed

Additions to plan 4's procedure (its section 1):

1. At block 26,708,333 the oracle is imported for markets 1 to `maxMarketId` (54): each market's two words, the
   price id and policy word of each bound feed, and Stork's word for that id. For each listed market the
   `restingGaps` slot of every user id is read; 741 accounts held a non-zero gap.
2. Books, oracle and gaps are carried between transactions. Each transaction is applied with its block's
   timestamp from the recorded envelope.
3. A transaction is traced when it names settled state or rests an order in a listed market. Where its pre-state
   holds an account's gap slot, the carried gap must equal it, and the gap is compared again with the diff
   after the transaction.
4. `OracleData(marketId, markPrice, indexPrice)` is a checkpoint: the mirrored mark and index at that log must
   equal it. A failure is recorded and the transaction's other events are still applied.
5. At block 26,708,573: the gaps and the oracle are imported again and compared; every market's
   `getPerpsPrices` is compared with the mirror at that block's timestamp (a reverting view must match "no
   mark"); margin is compared for every user holding an order in a listed book whose active markets are all
   listed, up to 200 accounts.

Margin inputs. From the mirror: resting sizes and order notional (the books), gaps, marks. From storage: each
market's accumulated funding and maintenance factor. From views, as inputs: `getPosition` per market, the
stored collateral (`getStoredTotalTokenBalanceInUSDCByUserId`) and the pending realized profit
(`getProjectedRealizedPnlAndFunding`). Compared: `getTotalCrossInitialMargin`,
`getTotalCrossMaintenanceMargin`, `getTotalCrossUnsettledUsdc`, `getTotalIsolatedMarginUsage`, the funding of
`getProjectedRealizedPnlAndFunding`, `getTotalTokenBalanceInUSDC` and `getCrossMarginBalance`.

## 2. What the window exercised, and what it did not

| Path | In the window | Evidence |
|---|---|---|
| Mark as the median of the three inputs, Stork served for both feeds | Yes | 25,920 checkpoints, 54 views |
| Impact price and premium EMA events, in order around placements | Yes | the checkpoints and the 5,519 gap writes use the state at their own log |
| Gap write at a resting placement, Cross and Isolated accounts | Yes | 5,519 compared with storage, 0 differing |
| A gap that outlives its orders | Yes | 739 accounts with a gap at the end, equal to the mirror |
| Isolated maker credit, single and multi-chunk | Yes | 33 chunks in 21 transactions, margin balance equal |
| Cross margin with orders (skew and reserve) | Yes | 89 accounts with a non-zero initial margin |
| Isolated usage | Yes | 40 accounts with non-zero usage |
| Accounts active in more than one listed market | Yes | 30 of 126 |
| Fallback price served, a halted feed, a fallback-only feed, a stale feed ("no mark") | No: every market had a mark on both sides | unit tests only |
| A Stork update and an oracle read in one transaction (the pin) | No | counted: 0 |
| A gap lowered because its side was empty (re-base to zero) | Not identified: the run does not count which writes lowered a gap | unit tests; any wrong re-base would have differed from storage |
| The account's own order cancelled earlier in the transaction, emptying a side with a gap | No: no gap write in a listed market was reported inexact | unit tests only |
| Post-only batch | Not identified | M§4.4 |
| `RestingGapsBackfilled` | No | unit tests only |
| An unhealthy account: liquidatable or closeout | No: all 126 are healthy | unit tests only; no view returns the predicate |
| Margin of an account with pending chunks | No: no listed market had a pending segment at the last block | projection check of plan 4 |
| Isolated position balance and maintenance margin (`margin::isolated`) | Not compared: no view returns them | unit tests only |

## 3. Defects found

None by the replay: the first mainnet run had no failed checkpoint, no differing gap, mark or margin number
and no settled mismatch. Three by the code review, fixed before the run of record:

- A feed or market the mirror knew only from events could produce a mark from default policy values (a 150 s
  age limit, not halted, empty impact prices). The oracle now has no mark until the market and both bound
  feeds are seeded from storage, or the feed was announced by `FeedRegistered`
  (`binding_to_a_feed_known_only_from_stork_is_inexact`, `events_alone_do_not_seed_a_market`).
- "Checkpoints passed" counted `OracleData` logs, not comparisons. Compared, failed and ignored are now
  counted apart (`a_checkpoint_of_an_unseeded_market_is_counted_apart`).
- "Gap writes compared" was inferred. A write now counts as compared only when its check against the
  transaction's diff ran, and a missing layout location is an error
  (`a_gap_write_counts_as_compared_only_when_its_check_ran`).

The first run, before these fixes, gave the same totals.

## 4. M's open questions

| # | Question | Verdict |
|---|---|---|
| 1 | The Isolated credit end to end | Closed. 5,519 gap writes with mirrored sizes and 33 credited chunks equal storage; 0 of the 20 plan 4 transactions remain inexact |
| 2 | Start state | Closed by `import_oracle` and `import_gaps`; both were checked against a second import at the end |
| 3 | Block timestamp inside a shred | Open. Owner: the shred-source plan |
| 4 | Size rule when the account's own order is removed inside the same book call | Not exercised: no such placement in a listed market. Reported, not computed, when the emptied side has a gap |
| 5 | Stork: every stored change emits `ValueUpdate` | Supported: the mirrored Stork values of every bound feed equal storage at the end of the window. Stork's source is still unread |
| 6 | Telling a post-only batch from single placements | Open; no difference appeared in 5,519 writes |
| 7 | Order-risk route against book route for sizes; `orderNotional` dust | Sizes: supported by 882 equal margin numbers. Dust: not exercised; the sampled accounts are active in markets 1, 2, 12, 16 and 17 |
| 8 | A lagging active-market bit adds zero | Supported on the sample; not isolated as a case |
| 9 | Risk resolution, takeover, ADL gates | Not analysed |
| 10 | The impact-price walk | Not ported; the event values gave 25,920 equal marks |
| 11 | Halt logic | Not modelled; no halt in the window |
| 12 | The risk bot replica and a fallback-only index | Not checked |
| 13 | Section 5 beyond five accounts | Confirmed for 126 accounts including Isolated usage and the balances. Not covered: pending chunks, the predicates on an unhealthy account, the zero price |
| 14 | Fallback, halted and fallback-only feeds | Not exercised |

## 5. Reproduce

```bash
cargo run --release -p risex-audit -- replay --config config/mainnet.toml --roots audit/roots.toml --layout audit/layout/layout.json --rpc https://archive.rpc.risechain.com --dir recordings --from 26708334 --to 26708573 --market 1 --market 2 --market 16 --market 12 --market 17 --market 47 --out recordings/replay
```

It writes plan 4's files plus `mark-errors.jsonl`, `gaps-diff.jsonl`, `oracle-diff.jsonl`, `marks.jsonl` and
`margin.jsonl`, and prints the totals above. The run of record took about nine hours on the archive node:
it traces 5,981 transactions instead of 477, two `debug_traceTransaction` calls each. An earlier run of the
unfixed binary against `https://rpc.risechain.com`, while the archive node answered 503, took four and a
half hours and gave the same totals.

## 6. Limits of this evidence

- 240 consecutive blocks of one day, in which every feed was fresh and every sampled account healthy. The
  branches of section 2 marked "No" rest on unit tests.
- A gap in a pre-state seeds the mirror when the mirror holds none for that account. In this run that never
  replaced a computed value (0 carried gaps differed, 0 accounts were unknown in a listed market), but a
  consumer without pre-states would keep such an account unknown until a backfill.
- Margin takes the projected position, the stored collateral and the pending profit from views. The fold of a
  whole account from mirrored state alone is the views plan.
- Total collateral in the margin comparison is the stored collateral and pending profit from views minus the
  mirrored funding, so it adds little beyond the funding number.
- The 14,746 gap writes in markets without a book are not computed, so an Isolated maker there would still be
  reported `IsolatedMakerCredit`; the window had none.
