# risex-views: design

Computes from the reducer's state what a consumer would read from the contracts' views: an account's margin, balances
and health, a market's prices, funding and depth, and every account in one pass (`sweep`). It holds no formula of its
own (the arithmetic is `risex_state::margin`) and is pure: no I/O, clock, thread or queue, and the state is never
written. A number that depends on something the state does not know is `None` with the reason in `Unknown`, never a
guess. It depends on `risex-state`, `alloy` and `serde`; `risex-risk` (the monitor), `risex-index` (history),
`risex-api` and `risex-audit` use it.

## Files

| File | Responsibility |
|---|---|
| `src/account.rs` | Account views and records; `gather` (reads a leg's inputs), `join_row`, `stored`, `active_users`; `spot_amounts`, a read of `risex-state`'s |
| `src/market.rs` | `MarketView`, `market_view`, `best_ticks`, `size_until_price` |
| `src/row.rs` | `MarketRow`, `market_row`: what one market adds to every holder's fold; `MarketShape`, `market_shape` |
| `src/sweep.rs` | `sweep`: every account's view in one pass; `unhealthy`: the full pass the monitor is held to |
| `src/lib.rs` | The surface, and `HashMap`/`HashSet`, `risex-state`'s hash maps, which `risex-risk` shares |

## How it works

- **A view is a record joined with rows.** `account_record(state, user)` gathers an account's inputs to the fold with
  the market-wide values left out (`LegRecord::Known` holds only its `LegInput`; `Unknown` holds what `gather` left in
  the leg before it failed, which the view still shows); `view_of(record, row)` folds it against the `MarketRow`s of a
  point in time; `account_view` is `view_of(account_record, market_row)`. The split lets a stored history (the index's
  `hacc`, `hleg`, `hmkt`) keep a record per account and answer a view at any past point without the state.
- **`gather`** fills one `MarketLeg` in order: the market and its book (`NoBook`); a stored leverage of 0 becomes the
  market's maximum; the resting steps and the notional of the ordinary orders; the pending chunks projected onto the
  stored position (`Projection` when they cannot be); `Credit` for an Isolated position whose balance missed a maker
  credit; the gaps (`NoGaps` when unknown and the account has resting size). Then the market-wide values (`NoMark`).
- **Which markets are legs** is found three ways. `account_view` asks every market for a position or an order and
  counts a market without a book as a leg of every account; `sweep` makes one pass over balances, positions and each
  book's orders, projects each book's pending fills once, and adds the bookless markets to every account; the monitor's
  record asks the markets `State::user_markets` names for a position and the book's orders, a bookless market being a
  leg only with a position, since its table says which have no book.
- **`Unknown`** is `NoMark`, `NoBook`, `NoGaps`, `Projection` or `Credit`: in a view the leg's `facts` and the account's
  `total`, `balances` and `cross_health` are `None`.

## Invariants

- **`sweep` equals `account_view` for every user** (`tests/sweep.rs`), and `unhealthy(&sweep(..))` is the reference the
  monitor equals after every flush (`risex-risk`).
- **The views equal the contract's views at the same block**: eight numbers per account and twelve per market, 0
  different in three states (`bin/risex-audit/src/views.rs`, `docs/audit/2026-11-views-verification.md`), and the margin
  fold's 882 numbers of 126 accounts (`docs/audit/2026-11-mark-margin-verification.md`).
- **A record and a view cannot disagree about a leg**: one `gather`, one `join_row`, one arithmetic (a second copy of
  the margin formulas is an anti-goal), and `view_of` over a record equals the view over the state.

## Decisions and limits

- **`record` takes the book's running totals; the views and `sweep` keep the loop over the orders**, so the monitor's
  equality with the full pass is also an equality of the totals with the loop
  (`docs/audit/2026-11-monitor-loop-cost.md`, section 3).
- **`stored` sums every token with a balance**, where the contract walks its supported tokens, which the reducer does
  not track (`SupportedTokenUpdated`): they differ only for a balance left in a token whose support was removed.
- `market_view`'s depth scans every order of the book, as the per-side index of levels is not mirrored (`shortcut:` in
  `market.rs`). `sweep` does not find an account whose only trace is an order in a market without a book.
- **Spot is in the record and not in the view**: it takes no part in the margin, so no fold or market row changes it.
- Not compared with the chain, resting on unit tests: pending maker chunks, a stale or missing mark, a market without a
  book, Isolated health (`2026-11-views-verification.md`, sections 4 and 6).
