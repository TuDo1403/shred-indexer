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
feature after this lands its invariants as rows, with no new runner, loop or command.

## Approaches

How invariants are defined:

- **A table of rules, read by every runner (picked).** One row per invariant: an id, the owner it is about, a pure function
  of the state. Tests, the offline replay and the live run read the same table. Costs one new crate and a plugin up front.
- **Keep wiring by hand.** No up-front cost. Each invariant is then written two or three times, and state-only rules still
  have no live home.
- **Tests only: port the contracts' Foundry invariants onto fork fixtures**, as `spot_fork.rs` does. Strong offline, nothing
  live, and a fixture per feature.

What a broken rule does in a live run (the owner's decision, 2026-12-25): **a broken protocol rule pages and the run goes
on; only a mirror error stops the run.** A protocol rule broken on a correct mirror means the contracts are at fault,
possibly under attack, which is when the indexer and the liquidation monitor are needed most. The alternatives were to stop
on any broken rule, and to keep rules offline at first.

Where the live check runs:

- **A plugin on the pending state for the owners a transaction touched, plus the full pass at every snapshot (picked).** The
  plugin seam already gives the touched owners (`TxView::touched`), alerts at page severity (`PluginAlertPage`),
  `alerts.jsonl` and `shred-indexer replay`. The full pass (`Glue::audit`, every 600 blocks) is the reference the plugin is
  held to, as `unhealthy(&sweep(..))` is for the monitor.
- **A hook on the sealed side.** The state there is final, but the sealed side reports no touched owners and raises only
  gauges: both would be new engine code.
- **The full pass only.** Nothing new, but a broken rule is seen up to ten minutes late.

## What is built

### The table: a new crate `crates/risex/risex-rules`

Pure, as `risex-views` is: no I/O, clock or thread. It depends on `risex-state` and `risex-views`.

```rust
pub enum Owner { Account(u32), Book(Venue, u16), Market(u16), Pool(Address), Global }
pub enum Venue { Perps, Spot }
pub enum Level { Account, Book, Market, Pool, Global }   // which owners a rule is asked about

/// Protocol: the contracts' own rule. Mirror: our derived values agree with each other.
pub enum Kind { Protocol, Mirror }

/// Touched: cheap enough to ask for every owner a transaction touched. Full: only in a pass over the whole state.
pub enum Cost { Touched, Full }

pub enum Verdict { Holds, Broken(String), Unknown }       // Unknown: the state cannot say (no mark, a dropped book)

pub struct Rule {
    pub id: &'static str,        // "account.equity_not_negative": letters, digits, '.', '_'; stable, it is a label
    pub level: Level,
    pub kind: Kind,
    pub cost: Cost,
    pub cites: &'static str,     // the contracts' rule or invariant it mirrors, "" for a Mirror rule
    pub check: fn(&State, Owner) -> Verdict,
}

pub const RULES: &[Rule];
pub struct Broken { pub rule: &'static str, pub owner: Owner, pub detail: String }

/// Every owner of `level` in the state, for the full pass.
pub fn owners(state: &State, level: Level) -> Vec<Owner>;
/// The owners of what a transaction touched: its users as accounts, its markets as markets and books.
pub fn touched_owners(touched: &Touched, out: &mut Vec<Owner>);
/// The rules of `cost` or cheaper for these owners.
pub fn check(state: &State, owners: &[Owner], cost: Cost, broken: &mut Vec<Broken>, unknown: &mut u64);
/// Every rule for every owner.
pub fn check_all(state: &State) -> (Vec<Broken>, u64);
```

Rules read the state through its getters and `risex-views`, never a field, so the ledger merge can move fields under them.

**A rule never guesses.** What the state cannot say is `Unknown`, counted and reported, never `Holds` and never `Broken`.

**Pool and Global rules** need a sum over every account. A rule whose sum the state keeps as a running total (the pattern of
the book's `RestingTotals` and the manager's TVL) is `Cost::Touched`; one that sums from scratch is `Cost::Full`. A running
total comes with a `Mirror` rule that holds it to the from-scratch sum. No running total is added by this design: each
feature adds the ones its rules need.

### The first rows

The table starts with what today's state can say, to prove the shape before any feature needs it. The builder picks them from
the contracts' invariant suites at v0.1.33 (`tests/invariant/{Margin,Position,Orderbook,Custody,Solvency}Invariants.t.sol`)
where the state holds the inputs, at least one per level. Expected:

| Level | Rule | Kind |
|---|---|---|
| Account | Cross balance and each Isolated balance are not below zero (today's `check_accounts`) | Protocol |
| Account | each spot token's stored balance and available amount are not below zero | Protocol |
| Book | best bid is below best ask, perps and spot | Protocol |
| Book | the running totals equal the from-scratch totals; the projected chunks equal the from-scratch ones | Mirror |
| Market | open interest equals the sum of the positions' sizes | Protocol |
| Pool | the manager's balance of a token covers the collateral balances in it | Protocol |
| Global | `State::user_markets` is a superset of the markets each account is in | Mirror |

A row is kept only if it holds on mainnet (acceptance, below). One that does not is a wrong rule or a finding: the builder
reports it and leaves it out, with the reason in the crate's `DESIGN.md`.

### The runners

1. **Tests.** `risex-testkit` gains `assert_rules(&State)` (`check_all`, panics naming the first broken rule and owner). The
   tests that already walk a fixture transaction by transaction call it: the replay fixture's and `spot_fork.rs`.
2. **Offline replay.** `risex-audit shadow` checks the `Touched` rules for the touched owners after every transaction and
   every rule at the end. A broken rule of either kind is a row in its report with the transaction's position, and exit 1.
3. **Live, touched owners: plugin `crates/plugins/risex-rulewatch`** (`--plugin rules`). `note` collects the touched owners,
   `extract` asks the `Protocol` rules of `Cost::Touched` for them and emits a record per rule and owner whose verdict
   changed, and the worker raises `Alert { name: <rule id with '.' as '_'>, subject: <account or market id, 0 otherwise>,
   severity: Page, value: 1 }`, clearing it when the rule holds again. Not critical: its death is reported and the run goes
   on. `Mirror` rules do not run live.
4. **Live, full pass.** `Glue::audit` calls `check_all` where it calls `check_accounts` today and returns the gauge
   `shred_indexer_rules_broken{rule}` (owners breaking each `Protocol` rule) and `shred_indexer_rules_unknown`. A new
   Prometheus rule pages on `shred_indexer_rules_broken > 0`. `shred_indexer_accounts_negative_equity` and its alert stay as
   they are, fed by the same row.

A `Mirror` rule broken in a test or in `shadow` is a bug of ours and fails that run. Nothing in this design adds a live stop:
the per-event checks (`ReduceError`) keep that job unchanged.

## Constraints

- **The shred path.** `note` and `extract` run on the pending thread. The plugin asks only `Cost::Touched` rules, for touched
  owners only, and allocates nothing when no verdict changed. The speed gate gets a case for it (`rules_extract`), and the
  existing cases must not move beyond the gate's bounds with the plugin off.
- **No state revision.** Nothing is added to the encoded state, so snapshots, anchors and indexes stay valid.
- The layer rule holds: the plugin depends on `rise-plugin`, never on `rise-engine`.
- The repository's limits apply: `DESIGN.md` for each new crate, at most 60 lines; `Lines-Added:` trailers; every CI check.

## Acceptance

- Every row has a unit test with a state that holds it and one that breaks it.
- `risex-audit shadow` over the mainnet windows of `docs/audit/2026-12-spot.md` and the replay fixture: 0 broken, and the
  count of `Unknown` reported per rule.
- The plugin equals the full pass: after every flush of the replay fixture, the alerts that are on are exactly the `Protocol`
  `Touched` rules `check_all` finds broken. Shown on a state with injected breaks, since mainnet should have none.
- A live run with `--plugin rules` ends with exit 0 and no alert.
- A results document in `docs/audit/`.

## Non-goals

- **The comparisons with the chain** (`risex-audit spot`, `views`, `diff-snapshots`). They have the same disease, a comparison
  written per command, and the same cure, a table of probes (our number, the call that asks the contract, the owner) read by
  one comparer. That is a second, separate design after this one.
- Rules for the features not yet released. Each arrives with its release, as rows.
- Moving the per-event checks into the table. They stay where the event is handled.
- A check that every numbered rule of the contracts' documents is cited by a row. `cites` makes it cheap later.
- Stopping the run on a broken state-only rule.

## Left to the builder

The exact first rows beyond the expected ones, the record's wire format, the names of private helpers, and whether
`check_accounts` is removed or becomes a caller of the table, provided the gauge it feeds does not change.

## Risk

A rule that is wrong pages someone for nothing. The mainnet replay in the acceptance is the guard: a row ships only after it
held over every window. The ledger merge will rewrite the balance state; rows that read balances are rewritten against the
new getters then, and their ids stay.
