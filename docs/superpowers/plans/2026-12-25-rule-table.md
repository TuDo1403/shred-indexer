# Rule Table Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans
> to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every state-only invariant is one row of a table that names its owner, and tests, the offline replay and the live
run all read that table.

**Architecture:** A pure crate `risex-rules` holds the rows and the passes over them. The live run reads it twice: a plugin
asks the cheap protocol rules at each flush and pages, and the full pass at each periodic snapshot counts broken protocol
rules and stops the run on a broken mirror rule. `risex-audit shadow` and the tests call the same passes.

**Tech Stack:** Rust 2024 workspace; `rise-plugin` for the plugin; `rise-engine`'s `Glue` for the full pass; iai-callgrind
for the speed gate; Prometheus rules in `deploy/prometheus/alerts.yml`.

**Spec:** `docs/superpowers/specs/2026-12-25-rule-table-design.md`

## Global Constraints

- A broken protocol rule pages and the run goes on. A broken mirror rule stops the run, exit 2. Nothing else stops a run.
- `Rule::alarm` is false only on `account.equity_not_negative` (a negative balance does not page): such a break is counted
  and reported, but never pages, never raises `shred_indexer_rules_broken`, and fails no replay or test.
- A rule never guesses: what the state cannot say is `Verdict::Unknown`, counted, never `Holds`, never `Broken`.
- Rules read the state through its public getters and `risex-views`, never a field.
- `Cost::Cheap` reads only its owner's own data. A rule that walks all accounts or all orders is `Cost::Full`.
- No state revision: nothing is added to the encoded state (`STATE_REVISION` stays 8, `BUILDER_VERSION` stays 6).
- A plugin depends on `rise-plugin`, never on `rise-engine` (`scripts/check-layers.sh`).
- With `--plugin rules` off, no existing speed-gate case moves.
- Each new crate has a `DESIGN.md` of at most 60 lines; source files stay under 800 lines; `docs/architecture.md` under 150.
- Commit messages: `type(scope): subject`, at most 100 characters, no AI or tool named as author. Commit with
  `git -c commit.gpgsign=false commit`; the branch is signed once, when the pull request is opened.
- A commit that raises the source line total ends with a `Lines-Added: <n> <reason>` trailer; `scripts/check-loc.sh
  origin/main` must pass after every task.
- Code is read and edited through Serena (`activate_project` on this worktree first); shell commands go through `rtk`.
- Before each commit: `cargo fmt --all`, `cargo clippy --locked --workspace --all-targets -- -D warnings`, `typos`.

## Review Focus

Each line is an input the spec implies; the test that pins it is in the task named.

1. **A state that does not follow spot** (`state.spot()` is `None`): the spot rows hold and the spot books have no owner.
   Task 2, `a_state_without_spot_has_no_spot_owner_and_breaks_no_spot_rule`.
2. **An account whose balances are unknown** (`AccountView::balances` is `None`): `Unknown`, counted, never a page.
   Task 1, `an_account_with_unknown_balances_is_unknown_not_broken`; Task 6, `unknown_after_broken_leaves_the_alert_on`.
3. **A sum that overflows** (a pool's balances): `Unknown`, no panic. Task 2, `a_sum_that_overflows_is_unknown`.
4. **A rollback of the pending state while an alert is on:** the worker ends with the alerts a fresh worker has.
   Task 6, `after_a_rollback_the_alerts_are_those_of_a_fresh_worker`.
5. **A derived value built only by the check itself:** a mirror rule must be asked on a state that kept its values.
   Task 2, `the_mirror_rows_hold_on_a_state_that_kept_its_derived_values`; Task 5 asks them on the sealed state.

---

### Task 1: The table and its first row

**Files:**
- Create: `crates/risex/risex-rules/Cargo.toml`, `crates/risex/risex-rules/DESIGN.md`,
  `crates/risex/risex-rules/src/lib.rs` (types and passes), `crates/risex/risex-rules/src/rows.rs` (`RULES` and checks)
- Modify: `Cargo.toml` (`[workspace.dependencies]`: `risex-rules = { path = "crates/risex/risex-rules" }`)
- Test: `crates/risex/risex-rules/tests/table.rs`

**Interfaces:**
- Consumes: `risex_state::State`, `risex_views::{account_view, active_users}`.
- Produces (all `pub`, in `risex_rules`):

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Venue { Perps, Spot }
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Owner { Account(u32), Book(Venue, u16), Market(u16), Pool(Address), Global }
impl Owner { pub fn subject(&self) -> u64 }      // the account or market id, 0 for Pool and Global
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Level { Account, SpotAccount, Book, Market, Pool, Global }
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Kind { Protocol, Mirror }
#[derive(Clone, Copy, Debug, PartialEq, Eq)] pub enum Cost { Cheap, Full }
#[derive(Clone, Debug, PartialEq, Eq)] pub enum Verdict { Holds, Broken(String), Unknown }
pub struct Rule { pub id: &'static str, pub alert: &'static str, pub level: Level, pub kind: Kind, pub cost: Cost,
                  pub alarm: bool, pub cites: &'static str, pub check: fn(&State, Owner) -> Verdict }
pub struct Broken { pub rule: &'static Rule, pub owner: Owner, pub detail: String }
pub struct Checked { pub broken: Vec<Broken>, pub unknown: Vec<(&'static str, u64)> }   // unknown: rules with a count > 0
pub const RULES: &[Rule];
pub fn owners(state: &State, level: Level) -> Vec<Owner>;                 // sorted, no duplicate
pub fn check_all_with(rules: &'static [Rule], state: &State) -> Checked;  // broken in table order, then owner order
pub fn check_all(state: &State) -> Checked;                               // check_all_with(RULES, state)
/// Every `Cheap` rule of `rules` that `wanted` accepts, for each of `accounts` and every owner of the other levels.
pub fn check_cheap(rules: &'static [Rule], wanted: fn(&Rule) -> bool, state: &State, accounts: &[u32],
                   each: &mut dyn FnMut(&'static Rule, Owner, Verdict));
```

`owners`: `Account` is `active_users(state)`; `SpotAccount` is `Spot::users()`; `Market` is `state.markets()`; `Book` is `(Perps, id)` of
`state.books()` and `(Spot, id)` of each spot market that has a book; `Pool` is `state.manager_tokens()`; `Global` is one.

The row: `account.equity_not_negative` (`alert: "account_equity_not_negative"`, Account, Protocol, Cheap). It is
`below_zero` of `bin/risex-indexer/src/glue.rs`: `Unknown` when `account_view(state, user).balances` is `None`, `Broken` when
`cross_balance` or any leg's `isolated.balance` is negative, with the value in the detail.

- [ ] **Step 1: Write the failing tests** in `tests/table.rs`. Build states as `bin/risex-indexer/tests/status.rs` does for
  `an_account_below_zero_is_counted` and `an_account_is_below_zero_by_its_margin_balance_not_its_settled_collateral`.

```rust
#[test] fn an_account_above_zero_holds()                       // check == Verdict::Holds
#[test] fn a_cross_balance_below_zero_breaks_the_equity_rule() // matches!(.., Verdict::Broken(_))
#[test] fn an_isolated_balance_below_zero_breaks_it_too()
#[test] fn settled_collateral_below_zero_alone_does_not()      // unsettled value covers it: Holds
#[test] fn an_account_with_unknown_balances_is_unknown_not_broken()
#[test] fn check_all_names_the_rule_and_the_owner_and_counts_unknowns() {
    // one broken account 7, one unknown account 9
    assert_eq!(checked.broken.len(), 1);
    assert_eq!((checked.broken[0].rule.id, checked.broken[0].owner), ("account.equity_not_negative", Owner::Account(7)));
    assert_eq!(checked.unknown, [("account.equity_not_negative", 1)]);
}
#[test] fn check_cheap_asks_the_given_accounts_and_every_other_owner() {
    // a test table: one Cheap Account rule, one Cheap Pool rule, one Full Global rule; accounts = [7]
    // `each` is called for (account rule, Account(7)) and (pool rule, each manager token), never for the Full rule
}
#[test] fn every_id_is_unique_and_its_alert_is_the_id_with_underscores() // over RULES
#[test] fn owners_are_sorted_and_without_duplicate()
```

- [ ] **Step 2: Run** `cargo nextest run -p risex-rules`. Expected: does not compile (`risex_rules` not found).
- [ ] **Step 3: Implement** the crate. `check_all_with` computes `owners` once per level. Above the Account loop put
  `// shortcut: each account rule builds its own view, share one view per account when the table has many account rows`.
- [ ] **Step 4: Run** `cargo nextest run -p risex-rules`. Expected: 9 passed.
- [ ] **Step 5: Write `DESIGN.md`** (what a rule is, the levels, the two kinds, the two costs, that a rule never guesses).
- [ ] **Step 6: Commit** `feat(rules): a table of state rules by owner, with the account equity rule`.

### Task 2: The other first rows

**Files:**
- Modify: `crates/risex/risex-rules/src/rows.rs`; `crates/risex/risex-views/src/market.rs` (`pub fn best_ticks`)
- Test: `crates/risex/risex-rules/tests/rows.rs`

**Interfaces:**
- Consumes: Task 1's types.
- Produces: `risex_views::best_ticks(book: &Book) -> (Option<u32>, Option<u32>)`, the best bid and ask ticks among orders
  with open steps; `market_view` uses it. Seven rows appended to `RULES`:

| id | Level, Kind, Cost | Holds when |
|---|---|---|
| `account.spot_not_negative` | SpotAccount, Protocol, Cheap | every token's `available` of `Spot::amounts(user)` is at least 0 (not `stored`: the contracts let it stay below zero while a fill's proceeds wait for their chunk). No spot: `Holds`. `amounts` fails: `Unknown` |
| `book.perps.bid_below_ask`, `book.spot.bid_below_ask` | Book, Protocol, Full | `best_ticks` gives bid < ask, or a side is empty |
| `book.perps.totals_match_scratch`, `book.spot.totals_match_scratch` | Book, Mirror, Full | for each user with an order: `resting_totals(user)`, when built, equals `resting_totals_from_scratch(user)`, and `projected_chunks(user)` equals the from-scratch chunks, compared as `risex-state/tests/order_totals.rs` and `pending_view.rs` do |
| `market.open_interest_is_positions` | Market, Protocol, Full | `Market::open_interest` equals the sum of `size.unsigned_abs()` over `state.positions()` of that market |
| `pool.manager_covers_collateral` | Pool, Protocol, Full | `toWad(manager_balance(token), decimals)` is at least the sum over all accounts of what each can withdraw of it: for a market's quote token `max(min(collateral - isolated usage, free_cross), 0)` of its `account_view` (the contracts' `LibCollateralValuation.withdrawable`), else its positive balance. A known sum over the balance is `Broken`; else a balance, decimals or account unknown, or an overflow, is `Unknown` |
| `global.user_markets_superset` | Global, Mirror, Full | every `(market, user)` with a position of size not 0 or a resting order has `market` in `state.user_markets(user)` |

A rule about one venue returns `Holds` for a book of the other. `cites` names the suite and function at contracts v0.1.33
(`tests/invariant/{Orderbook,Position,Solvency,Custody}Invariants.t.sol` in `/Users/tudo/repo/rise/risex-contracts`,
read-only), and is `""` for a Mirror row.

- [ ] **Step 1: Write the failing tests.** For each Protocol row a state that holds it and one that breaks it, built
  with the setters of `State`, `Book` and `Spot` (`risex-views/tests/common` and `risex-state/tests/reduce_spot.rs` show
  how). No public call makes the state disagree with itself, so each Mirror row keeps its comparison in a function of
  the two values (`fn agree<T: PartialEq + Debug>(running: &T, scratch: &T) -> Verdict`) and its breaking test feeds
  that function two values that differ; its holding test runs the rule on the replay fixture's state. Also:

```rust
#[test] fn a_state_without_spot_has_no_spot_owner_and_breaks_no_spot_rule()
#[test] fn a_market_without_a_book_has_no_book_owner()
#[test] fn a_sum_that_overflows_is_unknown()               // two balances of I256::MAX in one token
#[test] fn the_first_table_holds_on_the_replay_fixture() { // risex_testkit::replay_state()
    assert!(check_all(&state).broken.is_empty());
}
```

- [ ] **Step 2: Run** `cargo nextest run -p risex-rules`. Expected: the new tests fail (rows missing).
- [ ] **Step 3: Implement** the rows and `best_ticks`.
- [ ] **Step 4: Run** `cargo nextest run -p risex-rules -p risex-views`. Expected: all pass.
- [ ] **Step 5: Commit** `feat(rules): the first book, market, pool and global rules`.

### Task 3: The rules in the tests

**Files:**
- Modify: `crates/dev/risex-testkit/Cargo.toml` (`risex-rules.workspace = true`), `crates/dev/risex-testkit/src/lib.rs`,
  `crates/risex/risex-state/tests/spot_fork.rs`, `crates/risex/risex-rules/Cargo.toml` (dev-dependency `risex-testkit`)
- Test: `crates/risex/risex-rules/tests/fixture.rs`

**Interfaces:**
- Produces: `risex_testkit::assert_rules(state: &State)`: panics with the first broken alarm rule's id, owner and detail.

- [ ] **Step 1: Write the failing test** `the_rules_hold_after_every_block_of_the_replay_fixture`: apply the 100 blocks of
  `replay_fixture(100)` as `risex-state/tests/pending_view.rs` does and call `assert_rules` after every tenth block and
  after the last one (a full pass takes about 3 s in a debug test build).
- [ ] **Step 2: Run** `cargo nextest run -p risex-rules fixture`. Expected: does not compile (`assert_rules` not found).
- [ ] **Step 3: Implement** `assert_rules`, and call it in `spot_fork.rs` after every transaction.
- [ ] **Step 4: Run** `cargo nextest run -p risex-rules -p risex-state --test spot_fork --test fixture`. Expected: pass.
  A row that breaks here is a wrong row or a finding: stop and report it, do not weaken the row.
- [ ] **Step 5: Commit** `test(rules): every rule holds through the replay fixture and the spot fork`.

### Task 4: The rules in the offline replay

**Files:**
- Modify: `bin/risex-audit/src/shadow.rs`, `bin/risex-audit/Cargo.toml`, `bin/risex-audit/DESIGN.md`
- Test: `bin/risex-audit/tests/shadow.rs`

**Interfaces:**
- Consumes: `check_cheap`, `check_all_with`, `RULES`.
- Produces: `ShadowReport` gains `rules_broken: u64` (distinct pairs of an alarm rule and owner found broken), `rules_noted: u64` (the same for rules
  that are not alarms) and
  `rules_unknown: BTreeMap<String, u64>` (by rule id, from the pass at the end); `ShadowReport::failed` is true when
  `rules_broken > 0`; rows `{"block", "tx_index", "tx", "rule", "owner", "detail"}` go to `rules.jsonl` under `--out`.

- [ ] **Step 1: Write the failing tests.** `apply` takes the table as a parameter (`run` passes `RULES`) so a test can
  pass one whose Account rule breaks on the fixture's first deposit.

```rust
#[test] fn a_window_that_breaks_no_rule_reports_none_and_passes()  // rules_broken == 0, !failed()
#[test] fn a_rule_broken_at_a_transaction_is_one_row_at_that_transaction() {
    // the row's (block, tx_index) is the deposit's; the pair is counted once though it stays broken to the end
    assert_eq!(report.rules_broken, 1); assert!(report.failed());
}
#[test] fn a_full_rule_broken_only_at_the_end_is_a_row_without_a_transaction()
```

- [ ] **Step 2: Run** `cargo nextest run -p risex-audit shadow`. Expected: fail (fields missing).
- [ ] **Step 3: Implement.** Turn `report_touched` on; after each transaction take the touched users (`Touched::users`
  and `Touched::spot`) and call `check_cheap` with every kind wanted; keep the set of broken pairs so a pair is a row
  only when it becomes broken; `check_all_with` once after the last block.
- [ ] **Step 4: Run** `cargo nextest run -p risex-audit`. Expected: all pass.
- [ ] **Step 5: Commit** `feat(audit): shadow checks the rules after every transaction and at the end`.

### Task 5: The full pass in the live run

**Files:**
- Modify: `crates/rise/rise-engine/src/glue.rs`, `crates/rise/rise-engine/src/sealed.rs`,
  `crates/rise/rise-engine/src/sealed/snapshots.rs`, `crates/rise/rise-engine/DESIGN.md`,
  `crates/risex/risex-rules/src/lib.rs` (a pass that takes a filter) and its callers (`bin/risex-audit/src/shadow.rs`),
  `bin/risex-indexer/src/glue.rs`,
  `bin/risex-indexer/Cargo.toml`, `bin/risex-indexer/tests/metrics.rs`, `bin/risex-indexer/tests/status.rs`,
  `deploy/prometheus/alerts.yml`, `docs/operations.md`
- Test: `bin/risex-indexer/tests/run.rs`, `bin/risex-indexer/tests/status.rs`

**Interfaces:**
- Consumes: `RULES`, `Kind`, `Rule::alarm`, `owners`.
- Produces:

```rust
// risex-rules: `check_all_with` takes a filter; `check_all` passes `|_| true`.
pub fn check_all_with(rules: &'static [Rule], wanted: fn(&Rule) -> bool, state: &State) -> Checked;
// rise-engine, on the sealed loop, on the sealed state itself. `Glue::audit` is unchanged.
trait Glue<D> {
    /// What makes the sealed state disagree with itself: a cause. Asked when a periodic snapshot is due, before the
    /// state is copied (a copy rebuilds every derived value).
    fn drift(&self, state: &D::State) -> Option<String> { None }
}
// bin/risex-indexer/src/glue.rs
pub const RULES_BROKEN: (&str, &str) = ("shred_indexer_rules_broken", "..");    // owners breaking an alarm protocol rule
pub const RULES_UNKNOWN: (&str, &str) = ("shred_indexer_rules_unknown", "..");  // verdicts the state could not give
pub const GAUGES: [(&str, &str); 6];
impl<B> RisexGlue<B> { pub fn with_rules(self, rules: &'static [Rule]) -> Self }   // default RULES
```

Engine behaviour: in `on_block`, when this block is one a periodic snapshot is due at (the condition `snapshots` tests,
in one function both use) and the run is not condemned, `drift` is asked and its answer joins the block's causes as
`Stopped { block, tx_index: u32::MAX, tx_hash: B256::ZERO, cause }`, so a transaction's cause of the same block comes
first. The existing handling then records it, stops or condemns, and no snapshot is written.

Glue behaviour: `drift` asks the `Mirror` rules and returns `"mirror rule {id} is broken for {owner:?}: {detail}"` for the
first broken one. `audit` asks the `Protocol` rules. `NEGATIVE_EQUITY` is the count of owners breaking
`account.equity_not_negative` and `UNKNOWN` that rule's unknown count, as today. `RULES_BROKEN` counts the broken pairs of
alarm rules, `RULES_UNKNOWN` sums the unknowns. One line per broken rule with its id, its count and its first five owners:
`error!` for an alarm rule, `warn!` else. `check_accounts` and `below_zero` are deleted.

- [ ] **Step 1: Write the failing tests.** In `tests/run.rs`, with test tables of one always-broken Global rule each and a
  glue made `with_rules` (extend `run_with` to take the table):

```rust
#[test] fn a_broken_mirror_rule_when_a_snapshot_is_due_stops_the_run_and_leaves_no_snapshot() {
    // snapshot_every: 1, OnError::Stop, blocks(4)
    assert!(report.stopped_on.unwrap().cause.contains("mirror rule test.mirror is broken"));
    assert!(!dir.path().join("out.snap").exists());
}
#[test] fn a_run_that_continues_past_a_broken_mirror_rule_is_condemned_and_writes_no_snapshot() // OnError::Continue
#[test] fn no_mirror_rule_is_asked_where_no_snapshot_is_due()           // snapshot_every: 0
#[test] fn a_broken_protocol_rule_does_not_stop_the_run() {
    assert_eq!(report.stopped_on, None); assert!(report.snapshots_written >= 1);
}
```

  In `tests/status.rs`, replacing the two tests of the deleted functions:

```rust
#[test] fn the_audit_counts_an_account_below_zero_and_a_broken_protocol_rule() {
    // the state of the old `an_account_below_zero_is_counted`
    assert_eq!(gauge(&audit, NEGATIVE_EQUITY.0), 1); assert_eq!(gauge(&audit, RULES_BROKEN.0), 0);  // not an alarm
    // and with a test table of one always-broken alarm Protocol rule, RULES_BROKEN is 1
}
#[test] fn the_audit_counts_what_the_old_pass_counted_on_the_replay_fixture() {
    // reference: over risex_views::sweep, balances None is unknown, a negative cross or isolated balance is negative
}
```

- [ ] **Step 2: Run** `cargo nextest run -p risex-indexer --test run --test status`. Expected: does not compile.
- [ ] **Step 3: Implement** the engine hook, then the glue.
- [ ] **Step 4: Add the metrics and the alert.** `tests/metrics.rs`: `("shred_indexer_rules_broken", "gauge")` and
  `("shred_indexer_rules_unknown", "gauge")`. `alerts.yml`, after `AccountsNegativeEquity`:

```yaml
      - alert: RulesBroken
        expr: shred_indexer_rules_broken > 0
        for: 1m
        labels:
          severity: page
        annotations:
          summary: "A protocol rule is broken in the last checked state: the log names the rule and its first owners (`a protocol rule is broken`); docs/operations.md section 2."
```

  `docs/operations.md`: the two gauges in the gauge table beside `accounts_negative_equity`, `RulesBroken` in the alert
  table, and in section 2 that a broken mirror rule ends the run with exit 2 and what to do (start again: it imports).
- [ ] **Step 5: Run** `cargo nextest run -p rise-engine -p risex-indexer`, `scripts/check-metrics.sh`,
  `scripts/check-alerts.sh`. Expected: all pass.
- [ ] **Step 6: Commit** `feat(engine): a broken mirror rule stops the run, and the audit counts broken protocol rules`.

### Task 6: The plugin

**Files:**
- Create: `crates/plugins/risex-rulewatch/{Cargo.toml,DESIGN.md}`, `src/lib.rs`, `src/extract.rs`, `src/consume.rs`
- Modify: `Cargo.toml` (workspace dependency), `bin/risex-indexer/Cargo.toml`, `bin/risex-indexer/src/plugins.rs`,
  `crates/dev/risex-gate/{Cargo.toml,DESIGN.md}`, `crates/dev/risex-gate/src/{extract.rs,lib.rs}`,
  `crates/dev/risex-gate/benches/instructions.rs`, `crates/dev/risex-gate/tests/cases.rs`
- Test: `crates/plugins/risex-rulewatch/tests/plugin.rs`

**Interfaces:**
- Consumes: `check_cheap`, `owners`, `RULES`, `Owner`, `Kind`; `rise_plugin::{Plugin, Worker, Frame, Alert, Severity}`.
- Produces:

```rust
pub struct RuleWatch;   impl RuleWatch { pub fn new(rules: &'static [Rule]) -> Self;
                                         pub fn from_options(options: Option<&str>) -> Result<Self, String> } // takes none
pub struct RuleRecord { pub rule: u16, pub owner: Owner, pub broken: bool }   // rule: its index in the table
pub struct RuleWorker;
impl<D: Dapp<State = State, Touched = Touched>> Plugin<D> for RuleWatch { const NAME: &'static str = "rules"; .. }
// bin/risex-indexer/src/plugins.rs
pub const RULEWATCH: Entry;    // TABLE ends with it; replay_only: false
```

Behaviour, on the pattern of `crates/plugins/risex-stale`:
- `note` pushes `Touched::users` and `Touched::spot`. `extract` sorts and dedups them, calls `check_cheap` wanting
  alarm rules of `Kind::Protocol`, and holds the set of broken `(rule, owner)`: `Broken` not in the set is a record `broken: true`,
  `Holds` in the set a record `broken: false`, `Unknown` nothing. Its buffers are taken and put back to keep capacity.
- `full` clears what was noted and the set, asks every account of `owners` (both account levels) and every other owner, and emits a record
  per broken pair. `route` is `Route::All`. `rolled_back` is the default.
- The worker holds the broken pairs and, per `(rule, Owner::subject)`, how many of them there are. A key going from 0
  raises `Alert { name: rule.alert, subject, active: true, severity: Severity::Page, value: 1 }`; back to 0 clears it.
  Between `Frame::Suspect` and `Frame::Settled` it changes what it holds but says nothing; at `Settled` it says each key
  whose state differs from what it last said. `Frame::Reset` and `full_output` are as `StaleWorker`'s.

- [ ] **Step 1: Write the failing tests** with a table made for the test, driven as `risex-stale/tests/plugin.rs` drives
  its plugin. The table: an Account rule that is `Broken` when the account's balance of the fixture's token is below -1,
  `Unknown` at -1; a Pool rule `Broken` when `manager_balance(token)` is `Some(0)`; one Mirror Cheap rule and one
  Protocol Full rule, both always `Broken`.

```rust
#[test] fn a_touched_account_that_breaks_a_rule_raises_one_page_and_holding_again_clears_it()
#[test] fn an_account_no_transaction_touched_is_not_asked()            // the accepted gap: no record
#[test] fn every_pool_is_asked_at_each_flush_without_being_touched()
#[test] fn unknown_after_broken_leaves_the_alert_on()
#[test] fn a_mirror_rule_a_full_rule_and_a_rule_that_is_no_alarm_are_never_asked()
#[test] fn two_pools_breaking_one_rule_share_an_alert_that_clears_with_the_last()
#[test] fn a_full_set_names_everything_broken_and_a_fresh_worker_raises_it()
#[test] fn nothing_is_said_during_a_doubt_and_the_change_is_said_when_it_ends()
#[test] fn after_a_rollback_the_alerts_are_those_of_a_fresh_worker()
#[test] fn after_every_flush_no_alert_is_on_that_the_full_pass_does_not_find() {
    // replay_fixture(100), a balance set below -1 for a user of block 10's first transaction, flush per transaction:
    // every alert on is in check_all_with(table, |_| true, state).broken or names a rule with an unknown, and every broken
    // Cheap Protocol pair whose account was noted since it broke, or that is not an account, is on
}
```

- [ ] **Step 2: Run** `cargo nextest run -p risex-rulewatch`. Expected: does not compile.
- [ ] **Step 3: Implement** the plugin and the worker.
- [ ] **Step 4: Register it.** `RULEWATCH` in `plugins.rs` (options refused as `STALE`'s are when unknown), with the test
  `rules_takes_no_option_and_refuses_anything_else_naming_it`; update the test of the table's order.
- [ ] **Step 5: Add the gate case** `rules_extract`: `pub type RulesExtract = Extract<RuleWatch, true, false>` built with
  `RULES`, noting the fixture's transaction; the `Case` in `lib.rs`, the bench line, the expectation in
  `tests/cases.rs` (0 records: nothing is broken), the row in the gate's `DESIGN.md`.
- [ ] **Step 6: Run** `cargo nextest run -p risex-rulewatch -p risex-indexer -p risex-gate`, `scripts/check-layers.sh`,
  `cargo bench --locked -p risex-gate --no-run`. Expected: all pass.
- [ ] **Step 7: Write `DESIGN.md`** and **commit** `feat(rulewatch): page on a broken protocol rule at each flush`.
- [ ] **Step 8: Run the gate** on the merge base and on the commit: `scripts/gate-local.sh origin/main base.json`,
  `scripts/gate-local.sh HEAD head.json`, `scripts/check-gate.sh base.json head.json origin/main..HEAD` (the two JSON
  files outside the tree). Expected: passes, and no case that exists at the base moves beyond its bound. Keep the
  figures of `rules_extract` for Task 7's document.

### Task 7: Proof on mainnet and the documents

**Files:**
- Create: `docs/audit/2026-12-rules.md`
- Modify: `README.md`, `docs/architecture.md` (the crate lists and the plugin paragraph), `docs/operations.md` (`--plugin
  rules` beside the other plugins; an alert named after a rule arrives as `PluginAlertPage`), the `DESIGN.md` of
  `risex-testkit`, `risex-audit` and `risex-indexer`
- Delete: `docs/superpowers/` (the plan and the spec leave the tree with the last commit, as for spot)

- [ ] **Step 1: Build** `cargo build --release --locked -p risex-audit -p risex-indexer`.
- [ ] **Step 2: Replay the windows** as section 3 of `docs/audit/2026-12-spot.md` did: an import of the block before each
  window from the archive node (`https://archive.rpc.risechain.com`), then `risex-audit shadow`. Nothing saved from
  earlier runs is assumed. The windows: the six before the upgrade listed there (perps rows; spot is off), and
  30,499,668 to 30,521,700 (spot rows). Run independent windows at the same time, as many as the machine takes without
  swapping. Expected for each: `rules_broken: 0`, `errors: 0`. Record `rules_unknown` per rule, and `rules_noted`.
- [ ] **Step 3: Judge the rows.** A row broken on mainnet is a wrong row or a finding. Report it with the block and the
  owner, remove the row from `RULES`, give the reason in `risex-rules/DESIGN.md`, and run Tasks 1 to 6's tests again.
- [ ] **Step 4: A live run** of at least 1,300 blocks (two periodic snapshots: the second checks kept derived values;
  record how long the mirror pass held the sealed loop and how long the audit took) with `--plugin rules`. Expected: exit 0, no
  alert named after a rule in `alerts.jsonl`, `shred_indexer_rules_broken 0` on the status page after the snapshot.
- [ ] **Step 5: Write `docs/audit/2026-12-rules.md`:** the table as shipped, the replays with their counts, the live run,
  the gate's figures, the rows left out and why, and the accepted gap (a price move alone is seen at the full pass).
- [ ] **Step 6: Update the documents** and run every check of `.github/workflows/ci.yml` that reads the tree: file
  length, metric names, alert rules, source lines, crate layers, declared move, `typos`, `cargo fmt --all --check`,
  clippy, each library alone, `cargo nextest run --locked --workspace`, doc tests, `cargo doc`, the benchmarks' build.
- [ ] **Step 7: Commit** `docs(rules): the proof of the rule table on mainnet and how to add a rule`.
