# risex-rules: design

The state-only invariants as a table, so that adding one is adding a row and every runner (tests, the offline replay,
the live run) reads the same rows. Pure, as `risex-views` is: no I/O, clock or thread.

## Files

- `src/lib.rs`: the types, the owners of a state, and the passes (`check_all`, `check_cheap`).
- `src/rows.rs`: `RULES` and the function behind each row.

## A rule

One row: an id, an alert name (the id with `_` for `.`), the owners it is asked about (`Level`), its `Kind`, its
`Cost`, the contracts' invariant it mirrors (if any), and a pure function of the state and one owner that answers
`Holds`, `Broken` with the figures, or `Unknown`. It reads the state through public getters and `risex-views` only.

**A rule never guesses.** What the state cannot say (no mark, a dropped book, a sum that does not fit) is `Unknown`,
counted by rule: never `Holds`, never `Broken`.

## Levels

| Level | Owners |
|---|---|
| `Account` | every account with a balance, a position or an order in perps, as `sweep` lists them |
| `SpotAccount` | every account with a balance or an order in spot |
| `Book` | each perps and each spot order book held |
| `Market` | each perps market |
| `Pool` | each collateral token the manager follows |
| `Global` | one, the state itself |

## Rows

- A rule about one venue holds for a book of the other, as an alert's subject is a bare id. Spot rows hold in a state
  that does not follow spot. A spot account row is `Unknown` for every account while any spot book is dropped.
- `pool.manager_covers_collateral` sums what each account can withdraw, not the stored balances: a close credits the
  winner at once and the loss stays in the open position. For a market's quote token it is the contracts'
  `LibCollateralValuation.withdrawable` over the account's view (which sums every token's balance: USDC is the only
  collateral); for another token, the positive balances. Nothing is netted.
- The `Mirror` rows only mean something on a state that kept its derived values: a loaded or cloned state has none,
  so the check builds what it then compares. The live run asks them on the sealed state itself, not a copy.
- A `Mirror` row compares two values in one function (`agree`, `listed`). No public call makes a state disagree with
  itself, so those functions are tested on two values, and the rows on states that hold.
- `cites` names an invariant of a suite at contracts v0.1.33, or a guard where no suite covers the rule, as for spot.
  The spot row asks what is available only: what is stored may be below zero while a fill's proceeds wait for a chunk.

## Kinds

- `Protocol`: the state is acceptable, by the contracts' rule or by the indexer's own safety check. On a correct mirror,
  a break is a fact about the chain: page, and go on.
- `Mirror`: our derived values disagree with each other. The state is wrong: a live run stops.

A rule with `alarm: false` is only counted: it neither pages nor fails an offline replay. A `Mirror` rule always has
`alarm: true`. The equity rule has `false`: the contracts allow a negative Isolated balance while the position is
liquidatable, so it is counted by the existing negative-equity gauge and alert.

## Costs

- `Cheap`: reads only its owner's own data and its books' pending fills, not all accounts, so it may run at every flush:
  `check_cheap` takes the accounts of both account levels from the caller, and lists the other owners itself.
- `Full`: walks all accounts or all orders, so only `check_all` runs it.
