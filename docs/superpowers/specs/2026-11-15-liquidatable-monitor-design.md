# Liquidatable accounts, kept up to date as events arrive

Design for the project owner's approval. It adds one capability to the indexer and changes nothing it already
computes.

## 1. Intent

The indexer knows every account's margin numbers and can list the accounts that are not healthy, by a full pass
over all accounts (`risex_views::sweep` and `unhealthy`). The owner wants that list to be current within tens of
microseconds of any change, at a cost that follows the number of accounts near the line and not the number of
accounts, so that the liquidation keeper can take its state and its targets from the indexer and act sooner
than it does today.

Why now: a benchmark on one mainnet state (2026-11-15; 25,100 accounts, 6,017 active legs, 54 markets) put the
keeper's own detection at about 1.2 ms per price change and the indexer's full pass at about 16 ms. Both do a
full pass on every price change. Both flagged exactly the same accounts in five price scenarios.

## 2. Goals, non-goals, anti-goals

Goals:

- **Exact.** After every transaction the maintained set equals what the full pass gives on the same state:
  the same accounts, the same verdict (liquidatable or closeout), the same accounts reported as unknown.
- **Incremental.** A transaction costs work in proportion to the accounts it can have changed. A price change
  costs work in proportion to the accounts whose verdict it can have changed.
- **Scales by width.** (Owner's requirement, 2026-11-15.) Detection must use more cores, and more machines,
  as accounts grow: the accounts are split into shards that share nothing, each shard needs only its own
  accounts' risk records and the market prices, and a price change is worked on by all shards at once. The
  one thing that stays on a single thread is applying the chain's transactions in order.
- **Nothing on the loop grows with accounts.** The follow loop pays per transaction only for the accounts
  that transaction touched. A price change costs the loop a handful of numbers to publish, whatever the
  number of accounts. No copy of the state is made for detection.
- **In-process delivery.** The keeper links these crates and receives changes ("became unhealthy", "became
  healthy", "verdict changed") through a bounded queue the loop never waits on. (Owner's decision.)
- **No cost to the live path** beyond the detection itself, which is measured as its own stage.

Non-goals (now):

- The keeper's side: its executor, transaction sender and their integration live in another repository and are
  the project after this one. This design ends at the queue and a consumer that logs.
- Any other consumer (a stream to another process, an API endpoint for "who is liquidatable now").
- Predicting liquidation prices for display.
- Changing `sweep`: it stays as it is, as the reference and for the audit tools.

Anti-goals:

- A set that is ever silently stale. A missed trigger is a missed liquidation. Where the monitor cannot know, it
  says "unknown" for that account, as the views already do.
- A second copy of the margin formulas. The exact check is the existing fold (`risex_state::margin` through the
  views); the monitor only decides *whom* to check.
- Slowing the reducer measurably to feed the monitor.

## 3. What the code says today

- **A verdict is per risk unit:** an account's Cross balance against its Cross maintenance margin, and each
  Isolated position's own balance against its own maintenance margin. This is what `unhealthy` returns:
  `(user, None | Some(market), Health)`.
- **Health is linear in each mark price,** without condition (checked against the code by the reviewer of
  this document). For a Cross unit the balance depends on a market's mark only through
  `unsettled = trunc(size * mark) + quote` and the margin only through `ceil(skew * mark / factor)`, so its
  sensitivity to that mark is at most `|size| + skew / factor`, plus one unit of rounding per term. The sizes
  are the projected ones. The initial margin and the execution-loss reserve do not enter health, the reserve
  uses stored gaps and order notional uses tick prices, and an Isolated leg adds no mark term to the Cross
  unit. For an Isolated unit the sensitivity is `|size| * (1 + 1 / factor)` in its own market and zero
  elsewhere. The closeout verdict needs no bound of its own: it is only ever asked of a unit already
  unhealthy, and those are always re-checked.
- **A missing mark on any leg of an account makes its Cross verdict unknown,** an Isolated or order-only leg
  included.
- **The block time enters only through the served prices** (a feed's freshness). The fold uses the stored
  accumulated funding.
- **A market's mark has several causes.** It is a median of the index plus a premium average, an external
  feed, and the book's impact prices; and a feed that is too old at the block's time gives no mark at all. So
  the trigger is "this market's served prices changed", whatever the cause, including the block's time moving.
- **Everything else in health changes through the account:** its position, collateral, resting orders (size,
  notional, the execution-loss reserve), pending maker fills, resting gaps, leverage, margin mode; or through
  the market for all its holders: accumulated funding, the maintenance factor, the maximum leverage.
- **One event names nobody it changes.** A taker taking a level gives every maker resting there a pending fill
  that changes that maker's projected position; the event lists no maker. Only the order-book mirror knows.
- **The reducer already reports side facts per transaction** through lists the caller drains (`opened_markets`,
  `take_inexact`). The follow loop keeps a sealed and a pending state and copies sealed over pending on a
  rollback (`Follower`); there is no undo log.
- **One account's view is slow today** (about 31 µs by `account_view`): it probes every market for the
  account's orders and projects a copy of each active market's book. The sweep avoids both by doing them once
  for everyone. The monitor needs a third path: one account, its active markets already known.

## 4. Approaches considered

| | A. Lean full pass | B. Re-check what changed | C. B plus wake-up thresholds | D. Liquidation-price index |
|---|---|---|---|---|
| On a price change | every account with a leg | the accounts holding that market | only accounts whose safety budget is used up | a range query in that market's ordered index |
| On an account's own change | the next full pass | that account | that account | that account, in every market it holds |
| Cost grows with | accounts | holders of the market that moved | accounts near the line | holders, for Cross accounts: every move of one market shifts the account's price in all its others |
| Needs from the reducer | nothing | touched accounts and markets | the same | the same |
| Can run inline | no (about 1 ms, needs a state copy) | yes | yes | yes |

**Chosen: B first, then C on top of it, as two steps** (owner agreed). B holds most of the gain and creates the
one hard piece, the complete list of what a transaction touched; its proof against the full pass validates that
list. C then changes only which accounts a price change wakes, is judged on its own benchmark, and is dropped
if B already runs comfortably inline. A's two cheap gains (skip accounts with nothing at stake, a lean
per-account check) are part of B. D is the textbook structure for Isolated positions; for Cross accounts it needs
C's bookkeeping and is harder to prove exact.

## 5. The design

```
 pending transaction ──> reducer ──> state            (as today)
                            │
                            └─ touched: accounts, markets      (new, drained per transaction)
                                         │
              publisher (on the loop) <──┘   for each touched account: fold it once, emit its RISK RECORD
                    │                        for each touched market: emit its PRICES and shared factors
                    │   updates, in order, each stamped with (block, transaction)
        ┌───────────┼───────────┐
     shard 0     shard 1  …  shard N-1       account -> shard by user id. A shard holds its accounts'
        │           │           │            records, the market table, the verdicts, (step C) the
        └───────────┼───────────┘            wake-up thresholds. It never reads the state.
                    └─ changes ──> the keeper (in process), one executor per shard if wanted
```

The split that makes width possible: the loop turns state into **risk records**, and everything that grows
with accounts (who holds which market, re-checking on a price change, the thresholds) lives in the shards,
which are a pure function of the ordered updates they receive. A shard can therefore be a direct call on the
loop's thread (one shard, the lowest latency at today's size), a thread, or later a process on another
machine fed the same updates; the logic is the same code in all three. "The monitor" below means the
publisher and the shards together.

### 5.1 What the reducer reports

After each transaction the caller drains two small lists:

- **Accounts touched:** every user for whom any per-account input of the fold may have changed in any market:
  position, collateral balance, an order rested, cancelled, filled or expired, a pending fill created or
  settled (the makers of a taken level included), resting gaps, leverage, margin mode, the "isolated balance
  unknown" mark.
- **Markets touched:** every market for which an input shared by all its holders may have changed: anything
  its served prices are computed from (its oracle fields, either feed it is bound to, its impact prices), its
  accumulated funding (the dividend-yield event writes it too), its maintenance factor, its maximum leverage,
  its book appearing, **disappearing** (a book error drops the book) or its grid changing.

Over-reporting is allowed and costs a wasted check. Under-reporting is the bug this design exists to prevent,
so the lists are filled where the state's per-account and per-market fields are written, not per event kind.
Positions are written directly in several places of the reducer today, not through one setter; giving them
one is part of this work. When nothing drains the lists (a replay, the audit tools) they must cost nothing:
they are only filled when the caller has turned reporting on. The sealed and the pending state are the same
type and a rollback copies one over the other, so the flag and the lists must survive that copy correctly.

Feed events name a feed, not a market, and the oracle keeps no index from a feed to the markets bound to it.
(My call: after any transaction that wrote to the oracle, the monitor compares all markets' marks with the ones
it last saw, 54 comparisons, and treats each difference as that market touched. No new index.)

The block's time is not an event. The pending state's time moves in two places: when a transaction of a new
block is applied, and at a seal for a block that had no logs. At both, the monitor makes the same comparison
of all marks, presence included.

Not inputs, and so not reported (checked): fee tiers (the rate is frozen on the order when it is placed),
token decimals (used when reducing only), the per-transaction scratch lists; orders do not expire by time.

### 5.2 Risk records, the publisher and the shards (step B)

**A risk record** is one account's inputs to the margin fold with the market-wide values left out: its stored
collateral and, per active market, exactly what `MarketInput` holds for that account (projected position,
pending realized profit, resting sizes, order notional, gaps), or the reason that leg is unknown. The
market-wide values (`mark`, accumulated funding, the maintenance factor) come from a **market table**. A record
plus the table gives the account's verdicts by the existing functions (`market_facts`, `balances`, `isolated`,
`health`): the shards call the same arithmetic the views call, there is no second copy of a formula.

**The publisher** runs on the loop, beside the views (`risex-views`), pure logic. After each transaction it
folds each touched account once from the state (its active markets come from the state, as the sweep finds
them) and emits the record; for each touched market whose served prices or shared factors really changed it
emits that market's row of the table. It keeps the marks it last published, for the comparisons of 5.1. This
is all the loop pays: nothing in it grows with the number of accounts.

**A shard** owns the accounts whose user id maps to it. It keeps: their records; the market table; for each
market, which of its accounts are active there; the verdict of every unit that is not healthy and the units
whose verdict is unknown, so that "unknown" is reported and not dropped. On a record: it replaces the
account's record and re-checks that account. On a market row: it re-checks every account of its own that is
active in that market. A re-check that changes a unit's verdict produces a change. An account with no active
market is checked only when its record arrives (its balance alone can still put it below a zero margin).

Updates reach every shard in the order the loop produced them. Market rows go to all shards, a record to its
own shard only. Shards share nothing and never wait for each other.

**What "unknown" is compared with.** `unhealthy` drops units without a verdict, so the reference for them is:
an account whose `cross_health` is `None`, and an Isolated leg whose `unknown` is set, in the sweep's views.

**A market without a book.** Such a market is a leg of every account, so when a book is dropped every Cross
unit becomes unknown at once, about 25,000 changes. (My call: the monitor does not emit those. It keeps a set
of markets without a book and reports that set's changes, "market X has no book" and "has one again"; while
the set is not empty, every Cross verdict is unknown and the consumer is told so by that one message. The
equality proof compares the monitor's units with the sweep's on states where every market has a book, and on
a state with a book dropped it compares the market set and the Isolated units of the other markets.)

**A reducer error on the pending side.** Today it is counted and logged, and the pending state is put right
only at the next seal, where a pending state that differs from the sealed one is rolled back. The monitor
would otherwise report from a state known to be wrong. (My call: on a pending reducer error the monitor emits
"suspect since this block and transaction" and goes on; the seal's rollback publishes again what the block
touched and the consumer is told the doubt is over, so it lasts at most one block. The consumer decides whether to act while suspect.)

**Start-up** publishes every account that has anything at stake and the whole market table: one pass, split
over the cores, since folding an account only reads the state.

**A rollback** copies the sealed state over the pending one. The publisher keeps the set of accounts and
markets it published since the last seal; after a rollback it publishes those again from the restored state,
and the shards overwrite. The cost follows what one block touched, not the number of accounts. (My call, in
place of rebuilding everything: a full rebuild would grow with accounts and make a rollback expensive exactly
when the system is large.)

### 5.3 Wake-up thresholds (step C)

Only for healthy units; a unit that is unhealthy or unknown is always re-checked when one of its markets moves
(they are few).

Thresholds live inside each shard, for its own accounts; nothing about them crosses shards.

At each exact check of a healthy unit the shard computes its slack (balance minus margin) and, per market it
is exposed to, the sensitivity of section 3. The unit stays healthy while the sum over its markets of
`sensitivity * |mark move since the check|` is below the slack. The slack is split equally over the unit's
markets, which gives each market an allowed move; the unit registers in each of those markets a threshold: that
market's running total of absolute mark moves at the time of the check, plus the allowed move. Each market keeps
its running total and a queue ordered by threshold. When a market's mark moves, its total grows, and every unit
whose threshold is now reached is woken, re-checked exactly, and registered again. Registrations of a unit that
was re-checked for another reason are stale and skipped when popped.

This is a filter in front of the exact check, never a verdict: it may wake a unit that is still healthy, and by
construction it cannot leave asleep a unit that is not. That construction must hold for every term: the
sensitivity must bound how fast the balance and the margin can move with the mark, with the rounding of each
term covered. Any other change (the account touched, funding, the market's factors, a mark appearing or
disappearing) goes through step B's exact re-check, which also registers the unit again.

### 5.4 Delivery

Each shard passes its changes to the consumer through a bounded queue with a push that never waits. A message
is either a set of changes, with the block and transaction that caused it and the time the shred was
received, or that shard's full current set. If a push finds the queue full, the shard notes that the consumer
is behind, and the next message it manages to queue is the full set. The same rule holds between the loop and
a shard that runs on its own thread: the loop never waits for a shard; a shard that falls behind is told to
start over and is sent its accounts again. The orderer's output does not carry the shred's receive time today; the loop has to pass it along. Each
"became unhealthy" entry carries the unit's balance and margin and the account's address, so the
consumer needs nothing else to act.

Only the pending side is monitored. A consumer that wants "sealed" certainty waits for the block; this design
does not provide it.

### 5.5 How it scales, and where it does not

| Growth | What absorbs it |
|---|---|
| More accounts | More shards: each holds a fraction of the records and re-checks a fraction of a market's holders, all at once. Step C then cuts each shard's work to its accounts near the line. |
| A violent move that wakes thousands of accounts | The same: the woken set is spread over the shards, so the time is the largest shard's share. |
| More transactions a second | The loop's work per transaction is the reducer plus one fold per touched account; it does not depend on accounts. A faster core raises this ceiling directly. |
| More machines | A replica runs the whole indexer from the same chain stream and holds the same state. Shards are assigned to keepers by number, so two keepers never act on the same account, and execution, the slow part, spreads over machines. A shard fed over a socket on another machine is the same code; the transport is not built now. |
| A keeper or machine lost | Another replica takes its shard numbers; it is in step within its start-up time. |

What does not scale by width, stated so that nobody assumes otherwise:

- **Applying transactions.** The chain is one ordered sequence and each transaction depends on those before
  it, so the reducer is one thread. At 0.5 µs a transaction it is far from a limit, and the sequencer must
  execute the same transactions at a far higher cost each. Splitting the reducer by market is not designed.
- **The state is not sharded.** A Cross account spans markets, so every replica holds all of it (about 34 MB
  now, about 2 GB at fifty times the accounts).
- **The copy of the whole state on a rollback and for a snapshot** (about 3 ms now) grows with accounts. This
  design no longer adds to it, but does not remove it; that is its own project (an undo log, or a state that
  shares structure between copies).

## 6. What must stay true

- **Equal to the full pass.** In tests, after every transaction; on mainnet data, after every block: over the
  1,000 recorded blocks, over the state ranges of the event log on disk, and over the same replays with marks
  pushed by -20 %, -10 %, -5 % and +10 % through synthetic oracle transactions, so that hundreds of units cross
  the line in both directions. Verdicts and unknowns included. 0 differences.
- **The same under step C as under step B**, and a property test on random states and price paths holds both to
  the full pass.
- **The same for any number of shards:** 1, 4 and 16 give the same units and verdicts, whether a shard is
  called directly or runs on its own thread.
- **A record reproduces the fold:** for every account, the verdicts from its record and the market table equal
  the verdicts of its view.
- **A fresh start equals the maintained shards** at any point, and after a rollback the shards equal a fresh
  start from the restored state.
- **The reducer is not slower.** With reporting off: the replay and the reducer benchmark unchanged. With it
  on: measured and stated; the target is under 3 % of the reducer's time.
- **The live path is not slower** apart from the new stage, which is timed on its own (`detect`), and the time
  from a shred's arrival to its changes being queued is reported.

## 7. Targets

Measured on the benchmark's snapshot and on the same state with accounts multiplied by 4 and 16, against the
keeper's 1.2 ms, 5.0 ms and 19.5 ms. These are goals to measure against, not promises: they come from
per-account costs in that benchmark.

| | Step B | Step C |
|---|---|---|
| A transaction touching one account | a few microseconds | the same |
| A price change in one market, median | under 250 µs | under 50 µs |
| The same at 16 times the accounts | grows with the market's holders | under twice the 1x figure |
| Every market's mark moving in one transaction | about the lean full pass (1 ms) | follows the units near the line |
| The 16x state on 1, 4 and 8 shard threads | time falls close to in proportion to the shards | the same |
| What the loop pays for a price change | publishing the changed rows: under 2 µs | the same |

With one shard called directly there is no hand-over between threads; with several, each update crosses a
queue to a thread, which measured 9 to 25 µs for the shred hand-over in this codebase. So one shard is the
faster choice until a price change costs more than that, and the benchmark decides where that point is.

Measured (plan 20, `docs/audit/2026-11-liquidatable-monitor.md`; the fixture's state, 13,860 accounts, and copies of
it with 4 and 16 times the accounts; a price change is the mark of the market with the most holders, 5 % down and
back, one shard called directly, publisher and shard included):

| | Step B | Step C | The keeper's recorded detection |
|---|---|---|---|
| Price change, largest market, 1x / 4x / 16x | 0.64 / 2.84 / 10.5 ms | 0.44 / 1.90 / 7.4 ms | 1.2 / 5.0 / 19.5 ms |
| Median market | 110 us / 433 us / 1.66 ms | 51 / 200 / 729 us | |
| Smallest market | 51 / 189 / 731 us | 14 / 40 / 147 us | |
| Every market in one transaction | 1.5 / 6.0 / 26 ms | 1.6 / 7.1 / 28 ms | |
| A tick of 0.02 % in the largest market | 619 us / 2.69 ms / 10.6 ms | 9.9 / 25.9 / 87 us | |
| A transaction touching one account (two legs) | 1.1 us | 1.1 us | |
| What the loop pays for a price change | 5.5 / 6.3 / 9.7 us | the same | |
| Largest market at 16x on 2 / 4 / 8 threads, until done | 6.3 / 3.2 / 2.4 ms (loop pays 13 to 39 us) | | |

The targets of the first table were met except the loop's share of a price change (about 5 us, not 2: 4 us of it is
the 54 market rows compared because a feed names no market) and step C's cost at 16 times the accounts (it grows
with the accounts near the line, which grow with the accounts). Step C is the default. The full pass of this branch
costs 6.6 ms at 1x where the keeper's benchmark found 16 to 18 ms for the same view code before the order index.

## 8. Left to the builder

- The fast path for one account's fold: where the 31 µs goes today, and how to get pending fills for one maker
  without projecting the whole book (the sweep's per-book projection kept and invalidated when the book
  changes is one way). The target is about 1 µs per account; if it cannot be reached, say what it is.
- The exact places in the reducer where the two lists are filled, and their representation.
- The record's layout (it is sent on every touch, so it should be small and cheap to move), the map from a
  user id to a shard, and how updates reach shard threads in order without the loop waiting.
- The queue type and its length; the shape of the change message.
- Whether step C's budget is split equally or by sensitivity, decided by its benchmark.
- How the loop exposes the monitor to an in-process consumer (the `run` function's interface).

## 9. Order of work

1. The reducer's touched lists, proven complete by step B's equality with the full pass.
2. Step B with one shard called directly: records, the publisher, the shard, start-up, rollback, delivery,
   and the proof and timings of sections 6 and 7.
3. Several shards on threads: the same proof for 1, 4 and 16, and the width timings.
4. Step C inside the shard, kept only if its benchmark improves on B and the equality holds.

This comes after the cleanup plan (plan 19), which moves and splits the files it touches, and is independent of
the query API, which now comes after it.

## 10. Open items

Answered by plan 20:

- Which makers a taken level touches, and whether settlement finalizes orders without an event naming them: a take
  touches the makers whose queued steps lie in the steps it claims (by the level's prefix sums), and each head the
  walk finalizes is touched. The equality proofs found no transaction that changed state the fold reads without a
  report: 0 differences after every transaction of the fixture's 13,023, and after every block of 32,367 blocks
  (2.67 million transactions in the second range) of the event log.
- Whether an account can be made unhealthy by something that touches neither it nor a market it holds: none found
  in the same runs, which also push marks by 5 to 50 percent so that units cross the line in both directions.

Still open:

- The contracts' own liquidation gate may check more than the health predicate (pause flags, a minimum size). The
  monitor reports health only; what the keeper may act on is the keeper's.
- The keeper acts on pending data today. If a pending state is rolled back after a liquidation was sent, the
  transaction can fail on chain; how often is unknown and is the keeper's to measure.
- (Superseded by plan 22, `docs/audit/2026-11-monitor-loop-cost.md`: 2.0 us amortized with a batch of 32; live, still 150 us over the control.) On mainnet blocks the monitor's time per transaction is 47 us at the median, 191 us at the 99th percentile
  (one shard), more than the fixture's figures: most of it is folding the touched accounts, which the plan's 1 us
  target for one record does not reach (1.6 us on the fixture, more for accounts with many resting orders).
