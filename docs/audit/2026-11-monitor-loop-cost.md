# The monitor's cost on the follow loop (plan 22)

Results of `docs/superpowers/plans/2026-11-15-risex-indexer-22-monitor-loop-cost.md`. Branch `tudo/loop-cost-a12872`, from `main`
at `40ab287` (plan 20 is in `main`). Nothing is pushed or merged. Chain: RISE mainnet (4153), contracts v0.1.30. All figures are
from a clone-on-write copy of `data/mainnet`, range 2 (state 27,052,810, blocks 27,052,811 to 27,065,178: 12,368 blocks,
2,673,107 transactions) unless said otherwise.

## 1. Where the 47 microseconds go

### 1.1 The accounts a transaction touches

`bin/risex-indexer/tests/monitor_touched.rs` (ignored; `RISEX_MONITOR_LOG`, `_FROM`, `_TO`) applies the log with reporting on and
no monitor, takes the touched users after every transaction (once each, as the publisher folds them) and counts.

| | |
|---|---|
| Transactions / records (touched accounts, once per transaction) | 2,673,107 / 2,534,402 (0.95 a transaction; 167,341 transactions touch nobody; at most 13 in one) |
| Distinct accounts touched in the range | 1,778 |
| Records per block / **distinct** accounts per block | 204.9 / 15.7 |
| Distinct records if folded once per 10 transactions / once per 50 (windows never span a block) | 930,174 (2.7 times fewer) / 465,054 (5.4 times fewer) |
| Share of all records: the 10 / 20 / 50 busiest accounts | 90.4 % / 96.9 % / 99.0 % |
| The busiest accounts' touches | 1,323,379 (52 % of all records), 464,577, 92,307, 81,503, ... |
| Resting orders of the 20 busiest accounts at each touch (median / maximum) | 635 / 840 |
| Their pending fills at each touch (median / maximum) | 0 / 25; 6.3 % of the 50 busiest's touches have any |
| Resting orders of other touched accounts (a sample of 381 records, median / maximum) | 0 / 92 |

So the loop's cost is the cost of folding market makers, one of them for every second transaction, each with hundreds of resting
orders: a median of 635 orders against under 1 for an ordinary account. Batching can save at most what the distinct counts show
(2.7 times at 10 transactions, 5.4 at 50, 13 per block); no cache can save the first fold of an account after a change.

### 1.2 One fold, by size

`crates/risex-views/benches/risk.rs`, group `risk_by_size` (reads `RISEX_SNAPSHOT`; measures nothing without it, so CI is
unaffected). State: `risex-audit history state-at --block 27059000` (a sealed state; 297 accounts with an order, **none with a
pending fill**: three more states after a transaction in the middle of a block, 27,059,100, 27,059,700 and 27,060,300, had none
either, so pending fills are measured on the replay below). `record` for the 20 accounts with most orders, median of 200 calls:

| Resting orders | Legs | `record` |
|---|---|---|
| 780 | 28 | 21.1 us |
| 754 | 25 | 22.1 us |
| 636 | 53 | 25.9 us |
| 110 / 87 / 79 / 78 | 3 to 5 | 3.2 to 4.4 us |
| 58 / 57 / 52 / 50 | 3 to 21 | 2.3 to 5.5 us |
| 43 to 49 | 1 to 4 | 0.75 to 3.4 us |
| 1 to 2 (ordinary accounts) | 1 to 5 | 0.3 to 0.7 us |

About 0.4 us for the account plus 28 ns for each resting order. The group over 20 accounts with most orders: 138.8 us
(6.9 us each); the 20 with most pending fills in that state (none have any: they are the first 20 by account number, 82.7 us);
1,000 ordinary accounts with a leg: 1.377 ms (1.4 us each).

Over the replay (`monitor_touched`, the 50 busiest accounts at each of 2,510,000 touches, `record` timed on the state at that
moment): median **25.3 us without pending fills (2,351,253 touches), 26.4 us with (158,716 touches)**, maximum 2.2 ms and
0.73 ms. A pending fill adds about 1 us at the median; it is not what the median pays.

### 1.3 Where it goes

The replay of range 2 with the monitor, one shard called directly, thresholds on, no comparison (`monitor_log` with
`RISEX_MONITOR_NOCHECK=1`), 38 us a transaction on average (median 43 us as `detect`, 111 us at the 99th percentile), sampled
for 40 s with `/usr/bin/sample` while it ran. 31,570 samples are inside `Monitor::after_tx`; the table splits them by call tree:

| | Samples | Share | Mean us / tx |
|---|---|---|---|
| **Folding the touched accounts, `record`** | 17,420 | 55.2 % | 20.9 |
| of which: each order's notional (`mulWad`, one 256-bit division per order) | 6,633 | 21.0 % | 7.9 |
| each order's open steps (`claimable_of`, a scan of the order's level) | 3,858 | 12.2 % | 4.6 |
| pending fills (`projected_chunks`: copies the levels that have a pending segment, after a scan of every level of the book) | 3,483 | 11.0 % | 4.2 |
| gaps lookups | 577 | 1.8 % | 0.7 |
| finding the active markets, hashing, loops (`record` itself) | 2,469 | 7.8 % | 3.0 |
| projection, sort, allocation | 400 | 1.3 % | 0.5 |
| **The shard's check after the transaction** (`Shard::commit`) | 9,419 | 29.8 % | 11.3 |
| of which: the verdicts of the changed records (`verdicts`, `market_facts` per leg) | 6,285 | 19.9 % | 7.5 |
| thresholds, heaps, the rest | 3,134 | 9.9 % | 3.8 |
| **Market rows compared after a transaction that wrote to the oracle** (54 markets, `Oracle::prices`) | 3,560 | 11.3 % | 4.3 |
| Handing a record to the shard (`Shard::apply`), the publisher's bookkeeping | 1,112 | 3.5 % | 1.3 |
| The rest | 59 | 0.2 % | 0.1 |
| Total | 31,570 | 100 % | 37.8 |

The sampled run reported 37.8 us a transaction on average, the reducer 0.86 us, 2,534,402 records, 948,662 market rows; the
sums above are the same 100 %.

### 1.4 What Tasks 2 to 4 can save, by these numbers

- **Task 2, the pending fills:** at most 11.0 % of the loop (4.2 us on average); a median fold has none, and a fold with pending
  fills costs 1 us more at the median. It pays at the tail (the maximum fold with pending fills is 0.73 ms), not at the median. A
  cheap part of it is the scan of every level of the book that `pending_copy` makes even when nothing is pending.
- **Task 3, running totals:** the notionals and the open steps are 33.2 % of the loop (12.5 us on average) and what makes a fold
  grow with the account's orders (28 ns each). With them gone `record` is left at about 0.4 us plus the pending and the gaps: for
  the median transaction (one fold of an account with 635 orders) from about 25 us to about 3 us.
- **Beyond the plan's two changes the loop would still pay 60 % of what it pays now**: the shard's check (29.8 %, per record, not
  per order: 7.5 us a transaction in `verdicts` alone) and the market rows (11.3 %). Together with a fold of 2 to 3 us the median
  transaction stays near 10 us and cannot reach the target of 3 us without **Task 4: folding and checking each touched account once
  per batch**, which divides the folds and the checks by the distinct counts above (2.7, 5.4 and 13 times). Task 4 is needed unless
  Tasks 2 and 3 move the numbers far beyond this estimate; it is decided by the measurement after Task 3.
- **The market rows** (an index from a feed to its markets, or comparing only the feeds that were written): 4.3 us on average,
  every transaction that wrote to the oracle. A visible share; the plan leaves it unless it is, and it is. Left for the decision
  after Task 3, with the batch (a batch pays for the 54 comparisons once).

## Reproduce

```bash
cargo test --release -p risex-indexer --test monitor_touched -- --ignored --nocapture   # RISEX_MONITOR_LOG, _FROM, _TO
risex-audit history state-at --log <copy of data/mainnet> --block 27059000 --out-snapshot s.snap
RISEX_SNAPSHOT=s.snap cargo bench -p risex-views --bench risk -- risk_by_size
RISEX_MONITOR_LOG=... RISEX_MONITOR_FROM=27052810 RISEX_MONITOR_TO=27065178 RISEX_MONITOR_NOCHECK=1 \
  target/release/deps/monitor_log-<hash> --ignored --nocapture &  /usr/bin/sample <pid> 40
```
