# risex-views: design

`risex-views` computes from the reducer's state what a consumer would read from the contracts' views: an
account's margin, balances and health, a market's prices, funding and depth, and every account in one pass
(`sweep`). It also holds the pure half of the liquidatable monitor: risk records, market rows, `verdicts`,
the `Publisher`, the `Shard` and the thresholds of the wake filter. It deliberately holds no formula of its own
(the arithmetic is `risex_state::margin`), no I/O, no clock, no thread and no queue: shard threads, delivery
to a consumer and the decision when to flush are the host's (`crates/rise/rise-engine/src/host`) and `risex-risk`'s. A number that depends
on something the state does not know is `None` with a reason, never a guess (`src/lib.rs`). The system around
it is in [`docs/architecture.md`](../../../docs/architecture.md) §5; "the spec" below is the monitor's design,
[`2026-11-15-liquidatable-monitor-design.md`](../../../docs/superpowers/specs/2026-11-15-liquidatable-monitor-design.md).

The publisher, the shard, the wake filter and the risk records are the monitor's, and live in
[`risex-risk`](../../plugins/risex-risk/DESIGN.md) (`src/plugin.rs`, `worker.rs`, `wake.rs`, `risk.rs`, with their tests and
benches); the sections below that describe them stay here until the docs are cut, and name their old files.

## Boundaries

- **Depends on** `risex-state`, `rise-plugin` (`At`), `alloy` primitives and `foldhash` (the hash maps `risex-risk`
  shares). `risex-abi`, `rise-store` and `criterion` are test and benchmark dependencies.
- **Used by** `risex-risk` (`gather`, `stored`, `LegInput`, `MarketLeg`, `Unknown`), `bin/risex-indexer` (`src/glue.rs`)
  and `bin/risex-audit` (`src/views.rs`, the comparison with the chain's views).
- **Pure.** Every function reads a `&State` or its own data. The one `&mut State` is
  `Publisher::note_tx` and `after_tx`, which drain the state's touched lists (`State::take_touched_into`);
  those lists are not encoded and not compared
  ([`2026-11-liquidatable-monitor.md`](../../../docs/audit/2026-11-liquidatable-monitor.md) §1).
- **`Shard` and `Wake` never see the state.** `src/shard.rs` and `src/wake.rs` do not import `State`; a
  shard is a function of the ordered `Update`s it is given.

## Modules

| File | Responsibility |
|---|---|
| `src/lib.rs` | The public surface; the rule that an unknown number is `None` |
| `src/account.rs` | `AccountView`, `MarketLeg`, `Unknown`; `gather`, the one place a leg's inputs are read from the state |
| `src/market.rs` | `MarketView`, best prices, `size_until_price` |
| `src/sweep.rs` | Every account's view in one pass; `unhealthy` |
| `src/row.rs` | `MarketRow` and `market_row`: what one market contributes to every holder's fold |
| `src/lib.rs` also | `LegInput` (a leg's inputs to the fold), `gather` and `stored` (public, for `risex-risk`), `HashMap` and `HashSet` |
| in `risex-risk` | `risk.rs`: `RiskRecord`, `Leg`, `MarketTable`, `record`, `verdicts`; `plugin.rs`: `Publisher`, `Update`; `worker.rs`: `Shard`, `Change`; `wake.rs`: the wake filter |

## Key types and functions

- `account_view(state, user)`, `fold_account(state, user, markets)` → `AccountView`: the legs, stored
  collateral, the fold's sums (`total`), `balances` and `cross_health`. Each is `None` when an input is
  unknown; each leg names the first unknown input (`MarketLeg::unknown`).
- `market_view(state, market)` → `MarketView`; `size_until_price(state, market, side, price)`.
- `sweep(state)` → the view of every account with a position with a size, an order or a collateral balance,
  ascending user id. `unhealthy(views)` → `(user, None | Some(market), Health)` for every unit not healthy.
  This pair is "the full pass", the reference the monitor is held to.
- `record(state, user)` → `RiskRecord`: the account's inputs to the fold without the market-wide values.
  `market_row(state, market)` → `MarketRow`: mark, accumulated funding, maintenance factor, `has_book`.
- `verdicts(record, table, out)`: the Cross unit first, then each Isolated unit by ascending market; nothing
  for an account the full pass does not list. Uses only `risex_state::margin` functions.
- `Publisher`: `start`, `note_tx`, `flush`, `after_tx` (a batch of one), `time_moved`, `sealed`, `suspect`,
  `settled`, `rolled_back`, `republish`. It emits `Update::{Record, Market, Suspect, Settled, Reset, Commit}`
  through `emit(Option<shard>, update)`; `None` means every shard. `shard_of(user, shards)` is
  `user % shards`.
- `Shard`: `apply(update, changes)` pushes a `Change` for every unit whose verdict changed; `units()` lists
  the units not healthy, unknown included; `bookless()` and `take_bookless_change()`; `suspect()`;
  `with_wake(bool)` turns the wake filter on. `Change` carries the address, the verdict, the balance and the margin.

## How it works

```mermaid
flowchart LR
  ST[(pending state)] -->|take_touched_into| N[Publisher::note_tx]
  N -->|at a flush| F[Publisher::flush]
  ST -->|record, market_row| F
  F -->|Suspect, Market rows, Records, Commit| A[Shard::apply]
  A -->|Commit| C[commit: whom to recheck]
  W[Wake: thresholds] -->|woken by a mark move| C
  C --> R[recheck = verdicts]
  R -->|verdict differs from tracked| CH[Change]
  R -->|register| W
```

### Gathering an account's inputs (`account.rs`)

`gather` fills one `MarketLeg` and returns a `LegInput` or the first `Unknown`. In order: the market and its
book (`NoBook` when either is missing); a stored leverage of 0 becomes the market's maximum; the resting steps
by side and the notional of the ordinary orders; the pending chunks projected onto the stored position
(`risex_state::projection::project`; `Projection` when they cannot be, when the credit is unknown or when
the arithmetic fails); `Credit` for an Isolated position whose balance missed a maker credit
(`State::isolated_unknown`); the gaps (`NoGaps` when they are unknown and the account has resting size, zero
gaps when it has none). `fill` then adds the market-wide values (`NoMark` when the state has no prices at
its block time) and calls `market_facts`, and `isolated` and `health` for an Isolated position with a size.

Which markets are legs is found three ways. `account_view` asks every market for a position or an order and
counts a market without a book as a leg of every account. `sweep` makes one pass over balances, positions and
each book's orders, projects each book's pending fills once, and adds the bookless markets to every account.
`record` asks every market for a position and the book's owner index (`Book::has_orders`); a bookless market
is a leg only where the account has a position, because the table says which markets have no book.

### The record and row split (`risk.rs`)

`MarketInput` has three market-wide fields: the mark, the accumulated funding and the maintenance factor.
`LegInput` is `MarketInput` without them; a `MarketRow` holds them once per market. `verdicts` joins a leg
with its row (`joined`) and calls the functions the view calls. A leg whose row is missing, has no book or no
mark makes the Cross sum `None`; an Isolated leg is a unit of its own even when its inputs are unknown, which
is why `Leg` carries `margin_mode` outside `input`. A table with any bookless row makes every Cross unit
`Unknown`.

### The publisher's note and flush (`publish.rs`)

`note_tx` drains the state's touched lists into `noted` (users, markets, an `oracle` flag) and remembers the
first transaction of the batch that had a reducer error. It publishes nothing. `flush` publishes from the
state as it is then, in this order:

1. `Suspect(at)` if a noted transaction had a reducer error.
2. Market rows: every market when `oracle` is set (a feed names no market, and the block's time moves every
   mark), else the noted markets. A row is emitted only if it differs from the last one published
   (`publish_market`). If the market's shape (maximum leverage, grid, whether it has a book) changed and it
   has a book, every holder of the market is added to the users (`publish_checked`, `holders_of`).
3. One `Record` per user, sorted and deduplicated, each to `shard_of(user)`.
4. `Commit`.

When to flush is the caller's. The caller must flush before the block's time moves, before a seal and before
a rollback (`note_tx`); the binary also flushes at 32 notes by default (`--monitor-batch`) and when no more
transactions are ready ([`2026-11-monitor-loop-cost.md`](../../../docs/audit/2026-11-monitor-loop-cost.md) §4).
A change that appears and disappears inside a batch is not reported (`flush`).

Other entry points: `start` emits `Reset`, every row, the record of every active account and `Commit`.
`time_moved` (a seal of a block without transactions) compares every market's row. `republish(state, shard)`
sends one shard the last published rows and its accounts' records, for a shard that was reset.

**Rollback republish.** Each published user and market is remembered with the block that published it
(`users_since_seal`, `markets_since_seal`). `sealed(block)` drops the entries of blocks up to `block` and
keeps later ones. `rolled_back(state)` publishes again, from the restored state, everything still remembered
plus what was noted and not yet flushed, then clears both sets and emits `Settled` and `Commit`.

**Suspect and settled.** `Suspect(at)` reaches the shards from a flush (a pending reducer error) or from
`suspect(at)` (a cause only the sealed side saw). A shard keeps the first one (`get_or_insert`) and
`Shard::suspect()` returns it until `Settled`, which `settled()` and `rolled_back` emit. The caller decides
when a doubt is over: the binary settles only once the sealed side's checks have passed the block the doubt
began at (`Monitor::sealed_through`,
[`2026-11-hot-loop-split.md`](../../../docs/audit/2026-11-hot-loop-split.md)).

### The shard's apply and commit (`shard.rs`)

`apply` only notes. A `Record` replaces the account's record, updates `holders` (which accounts have a leg in
which market) and marks the user dirty. A `Market` row replaces the table's row and marks the market dirty
with `moved`: the absolute mark difference when both marks are known and funding, factor and `has_book` are
unchanged, else `None`. `Reset` empties the shard and keeps the wake filter setting.

`Commit` decides whom to recheck, then rechecks each once:

- the dirty users;
- if the last bookless market just got a book: every account of the shard;
- otherwise, for each dirty market with `moved == None`, or with any move when the wake filter is off: every holder;
  with the wake filter on and a pure mark move: only what `Wake::moved` returns.

`recheck` runs `verdicts` on the record and the table, compares each unit with the tracked one (a unit not
tracked is healthy), pushes a `Change` per difference, reports a unit that no longer exists as `Healthy` with
no balance, and tracks the units that are not healthy, unknown included.

### The exact recheck, the wake filter, and why the second is only a filter

The exact recheck is the rule above without `Wake`: a touched account, or every holder of a market whose row changed, is
rechecked exactly. The wake filter (`wake.rs`) narrows one case, a row in which only the mark moved.

After every exact check `Wake::register` bumps the user's epoch. For a healthy unit it computes the slack
(balance minus margin) and, per exposed market, `sens = |size| + ceil(skew * 1e18 / factor)` (for an Isolated
unit the skew is the size). The allowed move in each market is `(slack - 2 * legs) * 1e18 / (legs * sens)`,
and the threshold pushed into that market's heap is the market's running total of absolute mark moves plus the
allowed move. A unit that is not healthy, or that cannot be bounded (an unknown leg, a zero factor, an
overflow), is put in the market's `alerts` and woken at every move. `Wake::moved` adds the move to the total,
pops every threshold at or under it, skips entries of an older epoch, and adds the alerts.

It is only a filter because `Wake` returns user ids and nothing else: every woken user goes through
`recheck`, and every `Change` comes from `verdicts`. It may wake a unit that is still healthy. That it cannot
leave asleep a unit that crossed is argued in the module header of `wake.rs`: the two mark terms of a unit
change by at most `d * sens / 1e18 + 2` for a move `d`, nothing else in health reads a mark, and the distance
between two marks is at most the growth of the running total. Every other change goes through the exact recheck, which
registers the unit again.

### Unknown values

`Unknown` is `NoMark`, `NoBook`, `NoGaps`, `Projection` or `Credit`. In a view the leg's `facts` are `None`
and so are the account's `total`, `balances` and `cross_health`. In the monitor the unit's verdict is
`Verdict::Unknown` with no balance and no margin; it is tracked and reported like an unhealthy one. A
`Leg::input` is never `NoMark`, since the mark is joined from the table. While a market has no book the shard
tracks no Cross unit and reports the set of bookless markets instead (`Shard::bookless`).

## Invariants

- **The monitor equals `sweep`.** After every transaction (or every flush) the shards' units equal the units
  of `sweep` on the same state, verdicts and unknowns included: `crates/plugins/risex-risk/tests/monitor_replay.rs`,
  `crates/plugins/risex-risk/tests/monitor_batch.rs`, `crates/plugins/risex-risk/tests/common/mod.rs` (`assert_equals_sweep`); on mainnet blocks
  `bin/risex-indexer/tests/monitor_log.rs`.
- **A record reproduces the view.** `verdicts(record, table)` equals the verdicts of the account's view:
  `tests/risk.rs`. Both are gathered by the one `gather` (`src/account.rs`).
- **The wake filter equals the exact recheck** after every update, and its heaps stay bounded (`Wake::push`): `tests/wake.rs`.
- **A fresh start equals the maintained shard, and a rollback equals a fresh start from the restored state:**
  `crates/plugins/risex-risk/tests/monitor.rs`.
- **A verdict that exists only between two updates of one transaction is never reported:** `Shard::apply`
  checks at `Commit`; `crates/plugins/risex-risk/tests/monitor.rs`.
- **A touched account is folded once per flush:** `publish_users` sorts and deduplicates;
  `crates/plugins/risex-risk/tests/monitor_batch.rs`.
- **A seal keeps what pending published for later blocks:** `Publisher::sealed`; `crates/plugins/risex-risk/tests/monitor.rs`
  (`a_seal_leaves_what_pending_published_for_later_blocks_to_a_rollback`).
- **A batch of notes is of one block, and the time does not move with notes unflushed:** `debug_assert` in
  `note_tx` and `time_moved`; `bin/risex-indexer/tests/monitor_batch.rs`.
- **`sweep` equals `account_view` for every user:** `tests/sweep.rs`.
- **The views equal the contract's views** at the same block: `bin/risex-audit/src/views.rs`,
  [`2026-11-views-verification.md`](../../../docs/audit/2026-11-views-verification.md).

## Decisions

- **Recheck what changed (B), then thresholds (C), in two steps.** Why: B holds most of the gain and its
  proof validates the touched lists; C changes only whom a price change wakes (spec §4). Not done: a lean full
  pass on every change (grows with accounts), a liquidation-price index (for Cross accounts it needs C's
  bookkeeping and is harder to prove exact).
- **The record and row split.** Why: what grows with accounts can then live apart from the state
  (`src/risk.rs`), which is what lets a shard be a call, a thread or another machine (spec §5).
- **One arithmetic, one `gather`.** Why: "so that a record and a view cannot disagree about a leg"
  (`src/account.rs`); a second copy of the margin formulas is an anti-goal (spec §2).
- **Only `record` takes the book's running totals; the views and `sweep` keep the loop over the orders.**
  Why: the loop stays the reference, so the monitor's equality with the full pass is also an equality of the
  totals with the loop (`gather`; `2026-11-monitor-loop-cost.md` §3).
- **A bookless market is a row, not a leg of every record, and is reported as a set.** Why: a dropped book
  would otherwise be about 25,000 changes at once (spec §5.2).
- **The shard checks at `Commit`, not per update.** Why: `Shard::apply`'s comment, the invariant above.
- **Note and flush in batches.** Why: after the other savings the per-transaction cost was 17.8 µs on average
  against a target of 3; a batch of 32 gave 2.03 µs (`2026-11-monitor-loop-cost.md` §4, replay of 2,673,107
  transactions). Not done: one flush per block (it delays a verdict by up to 5 ms, same section); a timer
  that defers the flush live (§7, "Not built here").
- **Rows before records inside a flush.** Why: a market whose shape changed adds its holders to the accounts
  to publish (`2026-11-monitor-loop-cost.md` §4, ruling).
- **A rollback republishes what was published since the last seal.** Why: a full rebuild "would grow with
  accounts and make a rollback expensive exactly when the system is large" (spec §5.2).
- **The since-seal sets are keyed by block.** Why: pending is routinely ahead of the seal (`Publisher`
  field comment); found as a critical review finding (`2026-11-liquidatable-monitor.md` §8).
- **After an oracle write every market's row is compared.** Why: a feed names no market and the oracle keeps
  no index from a feed to its markets; no new index was added (spec §5.1).
- **The wake filter is kept and is the default.** Why: faster on small moves at 1x and 16x and equal to the exact recheck
  everywhere compared; about 7 % slower only when every mark moves 5 % at once
  (`2026-11-liquidatable-monitor.md` §4).
- **The slack is split equally over a unit's markets.** The spec (§5.3) says so and §8 left "equally or by
  sensitivity" to a benchmark; the reason for the final choice is not recorded. Nor is the reason that
  `shard_of` is `user % shards`.
- **Stale heap entries are dropped when a heap doubles (from 1,024).** Why: an account checked again and
  again would leave an entry each time (`Wake::push`; review finding, `2026-11-liquidatable-monitor.md` §8).
- **Stored collateral sums every token with a balance.** Why: the reducer does not track
  `SupportedTokenUpdated`, which the contract's walk uses (`stored`).

## Failure modes

| What goes wrong | How it shows | What the caller does |
|---|---|---|
| An input the state does not know | `None` and `MarketLeg::unknown` in a view; `Verdict::Unknown` in the monitor | reports it; it is not a verdict |
| A market loses its book | every Cross unit unknown; `take_bookless_change` returns the set | tells the consumer the set (`monitor.rs`, `Outbox::deliver`) |
| A reducer error on pending | `Suspect(at)` first in the flush; `Shard::suspect()` is `Some` | tells the consumer; settles after a cleared seal or a rollback |
| Pending replaced by sealed | the shards hold records of a state that is gone | calls `rolled_back` with the restored state |
| A shard misses an update | nothing in the shard shows it: it is only as right as its updates | sends `Reset` and `republish`, which carries the monitor's doubt as well (`Monitor::recover`); a thread that ended is `shards_dead`, not a full queue |
| Arithmetic that fails where the contract's would revert | `Unknown::Projection`, or no verdict; in the wake filter an alert | none needed |
| Notes spanning two blocks | `debug_assert` only; not checked in release | flushes first (`Monitor::before_tx`) |
| Time moved with notes pending | `debug_assert` in a debug build; in release `time_moved` flushes them first | the caller flushes first all the same |
| A record given fewer units than legs | `debug_assert` in a debug build; in release the Cross unit is `Unknown`, no partial sum | none needed |
| Zero shards | `shard_of` divides by zero | the binary refuses it (`Monitor` construction, `ensure!`) |

## Tests and proofs

| File | What it proves |
|---|---|
| `tests/account.rs`, `tests/market.rs`, `tests/sweep.rs` | The views on built states: health bands, each `Unknown`, best prices and depth, `sweep` equal to `account_view` |
| `tests/risk.rs` | A record and the table reproduce the view, on the fixture, with the mark moved and with fills pending |
| `crates/plugins/risex-risk/tests/monitor.rs` | The exact recheck case by case: recheck, stale feed, leverage change, dropped book, suspect, rollback, fresh start |
| `crates/plugins/risex-risk/tests/monitor_batch.rs` | Note and flush: folded once, a batch of one is `after_tx`, a rollback with notes unflushed, equality at every flush for batches of 1, 8 and 32 |
| `crates/plugins/risex-risk/tests/monitor_replay.rs` | Equality with the full pass over the replay fixture; ignored tests after every transaction, 1 and 4 shards, the exact recheck and the wake filter |
| `tests/wake.rs` | The wake filter equal to the exact recheck and to `verdicts` on 1,500 random populations (20,000 ignored), and its corner cases |

Benchmarks: `benches/views.rs` (the views and a state clone over `RISEX_SNAPSHOT`), `benches/risk.rs`
(`record`, `verdicts`, `risk_by_size`), `benches/monitor.rs` (1, 4 and 16 times the accounts, beside `sweep`).

Documents:

- [`2026-11-views-verification.md`](../../../docs/audit/2026-11-views-verification.md): eight numbers per account
  and twelve per market equal to the chain's views in three states, 0 different.
- [`2026-11-mark-margin-verification.md`](../../../docs/audit/2026-11-mark-margin-verification.md): the margin
  fold the views call, 882 numbers of 126 accounts, 0 differing.
- [`2026-11-liquidatable-monitor.md`](../../../docs/audit/2026-11-liquidatable-monitor.md): the costs of the exact recheck and the wake filter,
  equality over two mainnet ranges, the review fixes.
- [`2026-11-monitor-loop-cost.md`](../../../docs/audit/2026-11-monitor-loop-cost.md): where the cost went,
  batching, and §5: 0 differences over 12,368 blocks with 247 injected rollbacks, 1 and 4 shards.
- `crates/plugins/risex-risk/tests/monitor_property.rs`: the monitor equals the full pass after every flush over random populations and histories of changes, flushes, seals, rollbacks, resets of one shard (with and without a doubt held) and stale reads, for 1, 2 and 4 shards, wake on and off; counters assert every branch was reached. `crates/plugins/risex-risk/tests/monitor_batch_span.rs`: what a release build does with a batch that spans two blocks. [`2026-11-types-and-proofs.md`](../../../docs/audit/2026-11-types-and-proofs.md).

## Known limits

- `shortcut:` comments: depth scans every order of the book, since the per-side index of levels is not
  mirrored (`src/market.rs`); `MarketTable` is a vector indexed by market id, to become a map if ids become
  sparse (`src/risk.rs`).
- `sweep` does not find an account whose only trace is an order in a market without a book, and `stored`
  differs from the contract for a balance left in a token whose support was removed (their doc comments).
- `Publisher::start` folds on one thread (458 ms at 16 times the accounts), and a book that is dropped and
  comes back is not covered (`2026-11-liquidatable-monitor.md` §9).
- The market rows are not indexed by feed: one comparison of every market per flush that wrote to the oracle
  (`2026-11-monitor-loop-cost.md` §8).
- Live, a batch holds about 1.4 transactions, so batching saves little there; the live target is not met
  (`2026-11-monitor-loop-cost.md` §7).
- The wake filter does not meet "under twice the 1x figure" at 16 times the accounts, and the 2 units of rounding per
  market are proven but no test fails without them (`2026-11-liquidatable-monitor.md` §4).
- Not compared with the chain, resting on unit tests: pending maker chunks, a stale or missing mark, a market
  without a book, Isolated health (`2026-11-views-verification.md` §4, §6).
- The monitor reports health only; the contracts' liquidation gate may check more (spec §10).
