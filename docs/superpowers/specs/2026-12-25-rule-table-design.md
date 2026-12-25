# A table of rules, grouped by owner: design

## Why

The contracts' next releases (one ledger for all balances, portfolio margin, the lending pool, automatic lending, the spot
sale of a liquidation) are large and risky: 65 commits past v0.1.33 on the contracts' branch, 216 source files changed. The
indexer has to hold many more invariants for them, and today each invariant is wired by hand:

| Where | How it is written today | Limit |
|---|---|---|
| Live, per event | a `ReduceError` variant raised inside an event handler | only when the event carries the evidence (an old balance, a fee) |
| Live, whole state | one hard-coded pass, `check_accounts` in `bin/risex-indexer/src/glue.rs` | one rule |
| Against the chain | each `risex-audit` command writes its own comparison | spot added 627 lines there |
| Tests | a reference loop per test file | a rule is restated per file |

The contracts' new rules are mostly **state-only and cross-part** ("a healthy account's loan is never larger than its
credit", "the stored total equals the sum over all accounts, and the pool can cover it"). No event carries evidence for them,
so the per-event mechanism cannot express them, and nothing checks such a rule live except the one hard-coded pass.

The goal: **adding an invariant is adding one row**, and the row says who owns it. Success is that the first contracts
feature after this lands its invariants as rows, with no new runner, loop, metric or command.

## Decisions and the approaches behind them

**How invariants are defined: a table of rules, read by every runner.** One row per invariant: an id, the owner it is about,
a pure function of the state. Tests, the offline replay and the live run read the same table. Not picked: keep wiring by hand
(each invariant written two or three times, state-only rules with no live home), and tests only on fork fixtures as
`spot_fork.rs` does (nothing live, a fixture per feature).

**What a broken rule does in a live run** (the owner, 2026-12-25):

- **A broken protocol rule pages and the run goes on.** On a correct mirror it means the contracts are at fault, possibly
  under attack, which is when the indexer and the liquidation monitor are needed most.
- **A negative account balance does not page** (the account equity row, `alarm: false`). The contracts allow a negative
  Isolated balance while a position is liquidatable, so a price gap would page on a normal liquidation. It is counted in
  the negative-equity gauge, whose alert fires after five minutes as before.
- **A broken mirror rule stops the run**, exit 2, as every other mirror error does: the monitor must not act on a state known
  to be wrong, and the restart imports the state again.

**How fast a broken protocol rule pages: seconds where it is cheap, ten minutes otherwise** (the owner, 2026-12-25). The
reducer reports only the accounts and marks a transaction changed (`risex_state::Touched`), not books, open interest or
pools. So a plugin asks, at each flush, the cheap rules for the accounts touched and for **every** market, book and pool:
those are a few dozen owners, so they need no report. The rest waits for the full pass at each snapshot (600 blocks, about
ten minutes). Not picked: the full pass only (a drained pool seen ten minutes late), and fanning each price move out to the
market's holders as `risex-risk` does (closes the gap below at the price of the most work on the shred path).

**The gap this leaves, accepted:** an account whose rule breaks through a price move alone, with no transaction of its own,
is seen at the full pass. A break caused by an action is seen at the action. The liquidation monitor already rates every
account's health on each price move.

## What is built

### The table: a new crate `crates/risex/risex-rules`

Pure, as `risex-views` is: no I/O, clock or thread. It depends on `risex-state` and `risex-views`.

```rust
pub enum Owner { Account(u32), Book(Venue, u16), Market(u16), Pool(Address), Global }
pub enum Venue { Perps, Spot }
pub enum Level { Account, SpotAccount, Book, Market, Pool, Global }   // which owners a rule is asked about

/// Protocol: the contracts' own rule. Mirror: our derived values agree with each other.
pub enum Kind { Protocol, Mirror }

/// Cheap: reads only its owner's own data (an account's markets and orders), so its cost does not grow with the
/// number of accounts or orders in the state, and it may run at every flush. Full: only in a pass over the whole state.
pub enum Cost { Cheap, Full }

pub enum Verdict { Holds, Broken(String), Unknown }       // Unknown: the state cannot say (no mark, a dropped book)

pub struct Rule {
    pub id: &'static str,        // "account.equity_not_negative"; stable
    pub alert: &'static str,     // the same with '_' for '.', a metric label as it is
    pub level: Level,
    pub kind: Kind,
    pub cost: Cost,
    pub alarm: bool,             // a break pages (Protocol), stops (Mirror) and fails a replay; false: only counted
    pub cites: &'static str,     // the contracts' rule or invariant it mirrors, "" for a Mirror rule
    pub check: fn(&State, Owner) -> Verdict,
}

pub const RULES: &[Rule];
pub struct Broken { pub rule: &'static Rule, pub owner: Owner, pub detail: String }
/// What a pass found: the broken rules with their owners, and the `Unknown` verdicts counted by rule id.
pub struct Checked { pub broken: Vec<Broken>, pub unknown: Vec<(&'static str, u64)> }

/// Every owner of `level` in the state.
pub fn owners(state: &State, level: Level) -> Vec<Owner>;
/// Every rule for every owner.
pub fn check_all(state: &State) -> Checked;
```

- Rules read the state through its getters and `risex-views`, never a field, so the ledger merge can move fields under them.
- **A rule never guesses.** What the state cannot say is `Unknown`, counted and reported, never `Holds` and never `Broken`.
- A rule about both venues is two rows (`book.perps.…`, `book.spot.…`): an alert's subject is a bare id.
- **Pool and Global rules** need a sum over every account. One whose sum the state keeps as a running total (the pattern of
  the book's `RestingTotals` and of `State::manager_balance`) is `Cheap`; one that sums from scratch is `Full`. A running
  total comes with a `Mirror` rule that holds it to the from-scratch sum. This design adds no running total: each feature
  adds the ones its rules need.

### The first rows

The table starts with what today's state can say, to prove the shape before a feature needs it. The builder picks them from
the contracts' invariant suites at v0.1.33 (`tests/invariant/{Margin,Position,Orderbook,Custody,Solvency}Invariants.t.sol`)
where the state holds the inputs, at least one per level. Expected:

| Level | Rule | Kind | Cost |
|---|---|---|---|
| Account | Cross balance and each Isolated balance are not below zero (today's `check_accounts`) | Protocol | Cheap |
| Account | each spot token's available amount is not below zero | Protocol | Cheap |
| Book | best bid is below best ask (perps, spot) | Protocol | Full |
| Book | the running totals equal the from-scratch totals; the projected chunks equal the from-scratch ones | Mirror | Full |
| Market | open interest equals the sum of the positions' sizes | Protocol | Full |
| Pool | the manager's balance of a token covers what the accounts can withdraw of it (projected) | Protocol | Full |
| Global | `State::user_markets` is a superset of the markets each account is in | Mirror | Full |

The spot row does not ask the stored balance: the contracts let it stay below zero while the proceeds of a fill wait for their
chunk (`ITokenManager.updateTradingBalanceByUserId`).

Only the account rows are cheap today: a book's best price costs a walk of its orders. So in this first table the plugin's
pass over every market, book and pool has no row of its own; it is built and tested with a table made for the test, and the
first pool rule with a running total uses it.

A row is kept only if it holds on mainnet (acceptance, below). One that does not is a wrong rule or a finding: the builder
reports it and leaves it out, with the reason in the crate's `DESIGN.md`.

### The runners

1. **Tests.** `risex-testkit` gains `assert_rules(&State)` (`check_all`, panics naming the first broken rule and owner). The
   fork test `spot_fork.rs` calls it after every transaction, and a walk of the replay fixture after every block.
2. **Offline replay.** `risex-audit shadow` checks the `Cheap` rules after every transaction (touched accounts, every other
   owner) and every rule at the end. A broken rule of either kind is a row in its report with the transaction's position,
   and exit 1.
3. **Live, at each flush: plugin `crates/plugins/risex-rulewatch`** (`--plugin rules`). `note` collects the touched accounts
   (`Touched::users` and `Touched::spot`). `extract` asks the alarm `Protocol` rules of `Cost::Cheap` for them and for every owner
   of the other levels, and emits a record for each rule and owner whose verdict changed. The worker raises
   `Alert { name: rule.alert, subject: <account or market id, 0 otherwise>, severity: Page, value: 1 }`.
   - An alert is cleared only by `Holds`. `Unknown` after `Broken` leaves it on: a market that loses its mark in an incident
     must not clear the page.
   - While the pending state is suspect (`Frame::Suspect` to `Frame::Settled`) the worker raises and clears nothing; when
     the doubt ends it says what changed meanwhile.
   - Not critical: its death is reported (`PluginWorkerDead`) and the run goes on.
4. **Live, at each periodic snapshot** (every 600 blocks), in two halves.
   - **Protocol rules: the full pass.** `Glue::audit` asks them where it calls `check_accounts` today, on the copy written
     to the snapshot. The gauge `shred_indexer_rules_broken` counts the owners breaking any alarm rule among them, and
     `shred_indexer_rules_unknown` the unknown verdicts. A new Prometheus rule pages on `rules_broken > 0`. Which rule and
     which owners go to the log: one line per broken rule with its count and its first owners. No metric carries the
     rule's name, so a new row needs no new metric or alert rule. `shred_indexer_accounts_negative_equity` and its alert
     stay as they are, fed by the same row.
   - **Mirror rules: on the sealed state itself. The one engine change:** a copy of the state rebuilds every derived value,
     so a mirror rule asked there would check a value against itself. They are asked on the sealed loop, before the copy
     is made, through a new `Glue` hook that may return a cause. The cause goes the way of any sealed cause at that block:
     no snapshot is written, and the run stops with exit 2, or is condemned under `OnError::Continue`. A derived value is
     checked from the second pass of a run on: the first one builds it.

The per-event checks (`ReduceError`) are unchanged.

## Constraints

- **The shred path.** `note` and `extract` run on the pending thread. `extract` asks only `Cheap` rules and reuses its own
  buffers. The speed gate gets a case for it (`rules_extract`); with the plugin off no existing case moves.
- **No state revision.** Nothing is added to the encoded state, so snapshots, anchors and indexes stay valid.
- The layer rule holds: the plugin depends on `rise-plugin`, never on `rise-engine`.
- The repository's limits apply: `DESIGN.md` for each new crate, at most 60 lines; `Lines-Added:` trailers; every CI check.

## Acceptance

- Every row has a unit test with a state that holds it and one that breaks it.
- `risex-audit shadow`: 0 broken, with the count of `Unknown` per rule, over
  - the replay fixture and the windows before the upgrade in `docs/audit/2026-12-spot.md` (perps rows; spot is off there
    in a release build, so those windows say nothing about spot rows);
  - blocks 30,499,668 to 30,521,700 and the fork fixture of `spot_fork.rs` (spot rows).

  The imports are taken again from the archive node as that document describes; nothing saved from earlier runs is assumed.
- The plugin against the full pass, on the replay fixture with injected breaks, after every flush: every alert that is on is
  a rule `check_all` finds broken or unknown, and every broken `Cheap` rule of an owner the plugin asked is on.
- A broken `Mirror` rule when a snapshot is due: no snapshot file is written and the run ends with exit 2 (an engine test).
- A live run with `--plugin rules` ends with exit 0 and no alert.
- A results document in `docs/audit/`.

## Non-goals

- **The comparisons with the chain** (`risex-audit spot`, `views`, `diff-snapshots`). They have the same disease, a comparison
  written per command, and the same cure, a table of probes (our number, the call that asks the contract, the owner) read by
  one comparer. That is a second, separate design after this one.
- Rules for the features not yet released. Each arrives with its release, as rows.
- Moving the per-event checks into the table. They stay where the event is handled.
- A check that every numbered rule of the contracts' documents is cited by a row. `cites` makes it cheap later.
- Reporting books, markets or pools from the reducer, and fanning a price move out to holders.

## Left to the builder

The exact first rows beyond the expected ones, the record's wire format, the shape of what `Glue::audit` returns, the names
of private helpers, and whether `check_accounts` is removed or becomes a caller of the table, provided the gauge it feeds
does not change.

## Risk

- A rule that is wrong pages someone for nothing, and a wrong `Mirror` rule stops the service. The mainnet replay in the
  acceptance is the guard: a row ships only after it held over every window.
- The ledger merge will rewrite the balance state. Rows that read balances are rewritten against the new getters then, and
  their ids stay.
