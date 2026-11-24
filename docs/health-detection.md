# Account health detection: algorithm and scalability

How the indexer finds the accounts below their maintenance margin, what that costs as the exchange grows,
and how it compares with `risex-liquidator`, the Go backend and other exchanges. Figures are the recorded
ones (`docs/audit/2026-11-liquidatable-monitor.md`, `2026-11-monitor-loop-cost.md`,
`2026-11-hot-loop-split.md`); nothing here is a new measurement. Code: `crates/risex/risex-views`
(`risk.rs`, `publish.rs`, `shard.rs`, `wake.rs`), driven from `crates/rise/rise-engine/src/pending.rs` through `Watch` (`bin/risex-indexer/src/glue.rs`).

Names: the **exact recheck** and the **wake filter** were called step B and step C in the plans and audit
documents, and still are in some code comments and test names.

## 1. The problem

A risk unit (an account's Cross unit, or one Isolated position) is unhealthy when `balance < margin`. Both
sides depend on the account's own inputs (collateral, positions, resting orders, pending fills, gaps) and
on market-wide values (mark, accumulated funding, maintenance factor). Two kinds of event can change a
verdict:

- a transaction that changes an account's inputs: it concerns the accounts it touched;
- a change of a market-wide value, above all a mark: it concerns every holder of that market.

The second is the hard one. A naive detector re-evaluates every account at every price change, so its cost
is accounts times price updates, on the path that must be fastest.

## 2. The algorithm

```mermaid
flowchart LR
  TX[pending transaction] --> R[reducer]
  R -->|touched users, markets| P[publisher]
  P -->|risk record of each touched account| S[shard]
  P -->|row of each changed market| S
  S --> E{what changed?}
  E -->|an account's record| X[exact recheck]
  E -->|a market row, not only its mark| H[every holder] --> X
  E -->|only a mark moved| W[wake filter:<br/>thresholds the move reached] --> X
  X --> V[verdict changes]
  X -->|healthy: new thresholds| W
```

1. **Report what was touched.** While it applies a transaction, the state lists the users and markets
   whose fold inputs were written (`risex-state/src/touched.rs`). The lists are filled where fields are
   written, so a new event writing an old field is reported without anyone remembering to.
2. **Split account from market.** A *risk record* is one account's inputs with the market-wide values left
   out; a *market row* is what one market gives every holder. A record changes only when its account does,
   a row only when its market does.
3. **Exact recheck.** `verdicts(record, table)` joins the two with the contracts' own margin arithmetic
   (`risex_state::margin`, ported line for line). It runs for a touched account, and for every holder of
   a market whose row changed in anything but its mark.
4. **Wake filter**, for a pure mark move. After each exact check of a healthy unit its slack (balance
   minus margin) is divided among the markets it is exposed to, and in each it registers how far that
   mark may travel before the unit must be checked again:
   `allowed = (slack - 2·legs) · 1e18 / (legs · sens)`, with `sens = |size| + ceil(skew · 1e18 / factor)`.
   Each market keeps the running total of its mark's absolute moves and a min-heap of thresholds in terms
   of that total, so a move pops exactly the units it reached. An unhealthy unit, or one that cannot be
   bounded, is on an alert list and checked at every move of its markets.
5. **It is a filter, never a verdict.** A woken unit goes through the exact recheck. The bound is
   conservative (the proof is in `wake.rs`'s header): it can wake a unit that is still healthy, never
   leave asleep one that crossed.
6. **Shards.** Accounts are divided by user id. A shard holds records, the market table, holders per
   market, thresholds and the unhealthy set, and never reads the state: it is a function of the ordered
   updates it is given.
7. **Batches, doubt, rollbacks.** Touched accounts are folded once per batch (at most 32 transactions,
   always at the end of a burst of shreds, before a seal and before the block's time moves). A reducer
   error or a stop on the sealed side is told to the consumer as *suspect*; after a rollback everything
   published since the last seal is published again from the restored state.

## 3. Cost

`a` = accounts a transaction touched, `H(m)` = holders of market `m`, `w` = units a move woke, `L` = legs
of an account, `N` = accounts.

| Event | Work | Grows with |
|---|---|---|
| Transaction touching accounts | `a` records (each `O(L)`), `a` rechecks | what was touched |
| Mark tick | `O(w log H)` heap pops, `w` rechecks | units near the line in that market |
| Market row change other than the mark | `H(m)` rechecks | holders of one market |
| Start, or a shard that fell behind | every account once | `N`, off the steady state |
| Full pass (`sweep`, the reference) | `N` folds | `N` |

Recorded, one shard, at 1, 4 and 16 times mainnet's accounts (`liquidatable-monitor` §3, §4, §7):

| | 1x | 4x | 16x |
|---|---|---|---|
| One transaction touching one account (two legs) | 1.08 µs | 1.09 µs | 1.15 µs |
| A tick of 0.02 % in the largest market, wake filter | 9.9 µs | 25.9 µs | 87 µs |
| The same tick, exact recheck of every holder | 619 µs | 2.69 ms | 10.58 ms |
| Units checked for that tick, holders / woken | 1,121 / 3.75 | 4,484 / 15 | 17,936 / 60 |
| Largest market 5 % and back, wake filter | 0.44 ms | 1.90 ms | 7.4 ms |
| Every market 5 % at once, wake filter | 1.62 ms | 7.12 ms | 28.2 ms |
| Full pass | 6.6 ms | 34 ms | 172 ms |

![Units rechecked for a small price tick, with and without the wake filter](img/wake-filter.png)

Read these rows together. The wake filter's gain is in the common case, a small tick: 3.75 units checked
instead of 1,121. On a large move in one market it still helps (0.44 against 0.64 ms). When every market
moves 5 % at once it is about 7 % slower than rechecking every holder, because nearly everyone is woken
and the thresholds are overhead.

## 4. How it scales

| Growth in | Effect | What absorbs it |
|---|---|---|
| Accounts | a transaction's cost does not change (1.08 to 1.15 µs across 16x) | nothing needed |
| Accounts | a tick's cost grows with the units near the line (9.9 to 87 µs across 16x) | shards |
| Markets | one row and one heap each; a tick in one market does not look at the others | nothing needed |
| Open orders per account | the fold reads the book's running totals, not each order | `book/totals.rs` |
| Price updates per second | each costs the units it reached | wake filter |
| A market-wide shock | every holder is rechecked once | shards, in parallel |

Width, at 16x accounts, time until every shard has finished a 5 % move of the largest market
(`liquidatable-monitor` §3): 12.5 ms on one shard, 6.3 ms on two threads, 3.2 ms on four, 2.4 ms on eight.
Close to proportional up to four. With threads the pending thread pays tens of microseconds for a move
instead of the whole recheck.

![Time for a 5 % move at 16 times the accounts, by number of shards](img/shards.png)

What does not scale, stated plainly:

- **The tick at 16x is 9 times the 1x figure, not flat.** Units near the line grow with accounts. Sharding
  divides it; a sorted liquidation-price index would not remove it, since the units near the line are
  exactly the ones that must be rechecked.
- **Cross-margin accounts have no single liquidation price.** A unit's boundary in one market moves with
  the others, so the per-market threshold is a bound, re-registered after every check. Splitting the slack
  equally among the legs is simple and not optimal: a unit can be woken by a market that barely affects it.
- **The publisher is on the pending thread.** Its flush still compares every market row after an oracle
  write and the shard recomputes every leg of a rechecked account; plan 25 cuts both.
- **A hand-over to a shard thread costs about 10 to 25 µs**, so threads pay off only when a recheck costs
  more than about 50 µs: at 16x always, at 1x only in the larger markets.
- **Shards on other machines are designed for, not built**, and the latency stamp for threaded shards
  currently stops at the publisher (also plan 25).

## 5. Compared with the other two RISEx detectors

| | This indexer | `risex-liquidator` (Rust) | `risex-app-backend` liquidation (Go) |
|---|---|---|---|
| Read and measured at | `main`, 2026-11-17 | `345f7307`, 2026-11-17 | `a0889cc6`, 2026-11-17 |
| Trigger | every transaction; every mark move | a price change | an oracle event, or a 15 s timer |
| An account change with no price move | rechecked at once | not compared | waits for the next trigger |
| Work per price change | units the move reached | every account | every portfolio, even for one market |
| Result | exact, equal to the full pass | full pass in memory | candidates, each re-read with three `eth_call`s |
| A recorded price transaction, 1x / 4x / 16x | 7.1 / 8.2 / 8.5 µs | 1.20 / 4.95 / 21.4 ms | 6.2 / 27.3 / 105 ms |
| The largest market down 5 %, 1x / 4x / 16x | 0.37 / 1.51 / 6.4 ms | 1.24 / 5.19 / 22.1 ms | 3.56 / 12.1 / 46.5 ms |
| A full pass, 1x / 4x / 16x | 6.1 / 19.3 / 77 ms | 1.21 / 5.02 / 21.9 ms | 6.6 / 23.6 / 93 ms |
| Parallel | shards by user id | not compared | one detection goroutine; verification 10 at a time |

Measured on one population with the three programs interleaved, and all three flag the same units
(`docs/audit/2026-11-state-update-benchmark.md` §9). The gain is on small moves: on a 5 % move it is two to three and a half times,
and this indexer's full pass is 3.5 to 5.1 times slower than the liquidator's. Offline: the Go service's `eth_call`s per
candidate, every program's stream latency and all transaction sending are outside these figures.

![Detection time of the three programs at 1, 4 and 16 times mainnet's accounts](img/detection.png)

## 6. Compared with other exchanges

What is public, by how it was established. "Source" means read in the project's repository; "docs" means
its official documentation. Closed systems publish rules, not algorithms.

| Venue | Trigger | Work per trigger | Exact, or filter then recheck | Basis |
|---|---|---|---|---|
| dYdX v4 | each new block; daemon loop every 1.6 s | every subaccount with a perpetual position, full margin each | candidate list from a daemon; the chain rechecks, at most 50 attempts a block | source |
| Drift, TypeScript keeper | every 5 s | every user in memory | filter; simulated, then checked by the program | source |
| Drift, Rust keeper | account update: that user; oracle update: a high-risk set; full sweep periodically | the high-risk set (free margin under 20 % of the requirement), whichever market moved | filter; checked by the program | source |
| Synthetix Perps v3 | any caller | one account per call; finding it is the keeper's job | eligibility computed on-chain at the call | source |
| GMX v2 | the keeper's choice | not published | permissioned keeper; the contract rechecks | source (contract side) |
| Paradex | a health check every 5 s | not stated | internal | docs |
| Jupiter Perps | oracle price reaches a position's liquidation price | not stated; positions are isolated | per-position price | docs |
| Hyperliquid | not documented; mark price is the reference | not documented | in the node, closed | docs for the rule only |
| Lighter | account value below the requirement at mark | not stated | not stated | docs for the rule only |
| Binance, OKX, Bybit, BitMEX, Deribit | not published | not published | not published | nothing found |

Sources: [dYdX v4 chain](https://github.com/dydxprotocol/v4-chain) (`protocol/daemons/liquidation`,
`protocol/x/clob`), [Drift keeper bots](https://github.com/drift-labs/keeper-bots-v2),
[Drift keep-rs](https://github.com/drift-labs/keep-rs),
[Synthetix v3](https://github.com/Synthetixio/synthetix-v3),
[GMX synthetics](https://github.com/gmx-io/gmx-synthetics),
[Paradex risk checks](https://docs.paradex.trade/risk/paradex-risk-checks),
[Jupiter Perps liquidation](https://docs.jup.ag/user-docs/trade/perps/liquidation),
[Hyperliquid liquidations](https://hyperliquid.gitbook.io/hyperliquid-docs/trading/liquidations),
[Lighter liquidations](https://docs.lighter.xyz/trading/liquidations-and-llp-insurance-fund). Collected on
2026-11-17 by one pass of web research; each should be re-read before it is quoted elsewhere.

What the public designs have in common, and where this one differs:

- **Most scan on a timer or per block.** dYdX v4 walks every subaccount with a position each block; the
  Drift TypeScript keeper and Paradex check every 5 seconds. Cost is accounts per tick, and an account can
  be unhealthy for up to a tick before anyone looks.
- **The closest design is Drift's Rust keeper**: an account update rechecks that account, and a price
  update rechecks only a watch list of accounts near their requirement, with a periodic full sweep for the
  rest. Two differences: its watch list is one set for all markets, so a tick in any market scans all of
  it, and an account outside the list that gaps past the buffer waits for the sweep. Here the thresholds
  are per market and are a proven bound, so there is no sweep to wait for and equality with the full pass
  is tested on mainnet data.
- **A sorted liquidation-price index** is exact only where a position has its own price: isolated margin
  (Jupiter Perps states its trigger this way). For cross margin the only public description found of
  per-market conservative bands with an exact recheck is a personal project, not a production exchange;
  it is the same idea as the wake filter.
- **Nearly all are a filter followed by an on-chain or in-consensus check.** That is right for them: the
  chain is the authority at execution. Here the monitor's set is itself exact, which matters for what
  comes before execution: ranking, pre-building transactions, and not sending ones that would revert.
- **No centralized exchange publishes its risk engine.** Nothing here should be read as a comparison with
  Binance or Hyperliquid internals; only their published rules are known.

## 7. Where this goes next

In order of expected effect on time from shred to verdict:

1. Plan 25: stamp the verdict at the shard, compare only the rows a feed is bound to, keep each leg's
   contribution in the shard.
2. One queue message per shard per flush: tried (plan 26) and reverted twice. On a verdict stamped once per flush the
   two shard median was not lower than the stamp-only binary's (`docs/audit/2026-11-shard-handover.md`).
3. Divide the slack by sensitivity rather than equally, to wake fewer units per tick; needs a benchmark
   and the same equality tests.
4. Shards as separate processes fed the ordered updates, when one machine's cores are not enough.
