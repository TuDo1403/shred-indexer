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
- **Inline.** Cheap enough to run in the follow loop on the pending state, right after the transaction that
  caused the change, with no copy of the state and no second thread for detection.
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
                       monitor  <────────┘   reads the state, owns: who holds which market,
                          │                  the current verdict of every unhealthy or unknown unit,
                          │                  (step C) each healthy unit's wake-up thresholds
                          └─ changes ──> bounded queue ──> the keeper (in process)
```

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

### 5.2 The monitor (step B)

Lives beside the views (`risex-views`), pure logic, no IO. It owns:

- for each market, the accounts active in it (a position with a size, or an order), and for each account its
  active markets: the same definition the sweep uses, maintained from the touched accounts;
- the current verdict of every unit that is not healthy, and the units whose verdict is unknown (a market
  without a mark, a book or gaps: the views' `Unknown`), so that "unknown" is reported and not dropped;
- for each market, the served prices it last saw.

After a transaction: every touched account is re-checked exactly (one fold over its active markets); for every
touched market whose served prices or shared inputs really changed, every account active in it is re-checked.
A re-check that changes a unit's verdict produces a change. An account with no active market is checked only
when touched (its balance alone can still put it below a zero margin).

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
"suspect since this block and transaction" and goes on; the seal's rollback rebuilds it and the consumer gets
the full set, so the doubt lasts at most one block. The consumer decides whether to act while suspect.)

On start-up and after a rollback the monitor is rebuilt from the state by one pass over the accounts that have
anything at stake. (My call: a rollback copies the sealed state over the pending one, so the monitor would
need the same copy or an undo log; a rebuild is simpler and rollbacks have been zero in recent runs. If
rollbacks return, the rebuild's cost is the thing to revisit.)

### 5.3 Wake-up thresholds (step C)

Only for healthy units; a unit that is unhealthy or unknown is always re-checked when one of its markets moves
(they are few).

At each exact check of a healthy unit the monitor computes its slack (balance minus margin) and, per market it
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

The loop owns the monitor and, after each pending transaction, passes its changes to the consumer through a
bounded queue with a push that never waits. A message is either a set of changes, with the block and
transaction that caused it and the time the shred was received, or the full current set. If a push finds the
queue full, the loop notes that the consumer is behind, and the next message it manages to queue is the full
set. The orderer's output does not carry the shred's receive time today; the loop has to pass it along. Each
"became unhealthy" entry carries the unit's balance and margin and the account's address, so the
consumer needs nothing else to act.

Only the pending side is monitored. A consumer that wants "sealed" certainty waits for the block; this design
does not provide it.

## 6. What must stay true

- **Equal to the full pass.** In tests, after every transaction; on mainnet data, after every block: over the
  1,000 recorded blocks, over the state ranges of the event log on disk, and over the same replays with marks
  pushed by -20 %, -10 %, -5 % and +10 % through synthetic oracle transactions, so that hundreds of units cross
  the line in both directions. Verdicts and unknowns included. 0 differences.
- **The same under step C as under step B**, and a property test on random states and price paths holds both to
  the full pass.
- **A rebuild equals the maintained monitor** at any point (start-up and rollback are the same code).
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

## 8. Left to the builder

- The fast path for one account's fold: where the 31 µs goes today, and how to get pending fills for one maker
  without projecting the whole book (the sweep's per-book projection kept and invalidated when the book
  changes is one way). The target is about 1 µs per account; if it cannot be reached, say what it is.
- The exact places in the reducer where the two lists are filled, and their representation.
- The queue type and its length; the shape of the change message.
- Whether step C's budget is split equally or by sensitivity, decided by its benchmark.
- How the loop exposes the monitor to an in-process consumer (the `run` function's interface).

## 9. Order of work

1. The reducer's touched lists, proven complete by step B's equality with the full pass.
2. Step B: the monitor, the rebuild, delivery, and the proof and timings of sections 6 and 7.
3. Step C, kept only if its benchmark improves on B and the equality holds.

This comes after the cleanup plan (plan 19), which moves and splits the files it touches, and is independent of
the query API (plan 20).

## 10. Open items

- Which makers a taken level touches, and whether settlement finalizes orders in a way that changes a
  maker's resting sizes without an event naming it: the reviewer did not read the take and settlement walk.
  The equality proof covers it; the cost of listing those makers per take is unmeasured.
- Whether an account can be made unhealthy by something that touches neither it nor a market it holds. None is
  known; the equality proof over mainnet data is how one would be found.
- The contracts' own liquidation gate may check more than the health predicate (pause flags, a minimum size).
  The monitor reports health only; what the keeper may act on is the keeper's.
- The keeper acts on pending data today. If a pending state is rolled back after a liquidation was sent, the
  transaction can fail on chain; how often is unknown and is the keeper's to measure.
