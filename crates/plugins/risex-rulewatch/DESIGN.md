# risex-rulewatch: design

The rule table (`risex-rules`) as a plugin, `--plugin rules`: a page within a flush of a cheap protocol rule breaking.
The rest of the table is asked by the full pass at each periodic snapshot.

## Boundaries

- **Depends on** `rise-plugin`, `risex-rules` (`check_cheap`, `owners`) and `risex-state`. Never on `rise-engine`.
- **`RuleWatch: Plugin<D>`** for any `D` whose state is the RISEx `State`. Not `CRITICAL`: a dead worker is reported and
  the run goes on. No option, no feed ring.
- **`RuleWorker: Worker`** raises alerts and writes no rows (`Output = ()`).

| File | Responsibility |
|---|---|
| `src/extract.rs` | `RuleWatch`, `RuleRecord`: the pending-thread half |
| `src/consume.rs` | `RuleWorker`: the off-thread half |

## What is asked

- The rules that are `Kind::Protocol`, `Cost::Cheap` and `alarm`: of either account level about each account a transaction
  touched (`Touched::users` and `Touched::spot`) and each held broken, whose rule can hold again with no transaction of its
  own; of the other levels about every owner. At every flush.
- `RuleRecord` is a change: a pair of a rule and an owner that broke, or holds again. `Unknown` is no change.
- **The accepted gap:** an account whose rule breaks with no transaction of its own (a price move) is seen by the full pass.

## The alert

`Alert { name: rule.alert, subject: Owner::subject, severity: Page, value: 1 }`, on while any owner with that subject
breaks the rule: every pool's subject is 0, so two pools share one alert, which clears with the last.

## Invariants

- **Only `Holds` clears an alert.** A market that loses its mark in an incident must not clear the page. So `full`, which a
  worker that fell behind is rebuilt from, keeps a pair that is now `Unknown`: it asks what a flush asks, about every
  account of both levels too, and emits all that is held.
- **A flush and `full` cannot disagree about an account:** both ask it the rules of both account levels, whichever venue it
  is in, through the same function. (The pass over the whole state asks a rule only of the accounts of its level.)
- **After a rollback the alerts are those of a fresh start** from the restored state: `rolled_back` forgets what was held.
- **Nothing is said in a doubt** (`Suspect` to `Settled`). Records change what is held; the alerts that differ from what was
  last said are said at a `Commit` outside a doubt. The host ends every flush and rebuild with one, after any `Suspect`.
  `Reset` keeps what was said, which is what the sink has on and what `full_output` gives: a worker rebuilt during a doubt
  raises and clears nothing until the doubt ends.
- **A flush with nothing touched and nothing broken allocates nothing**, while no cheap rule is about another level
  (`check_cheap` lists the owners of such a level). An account asked costs what its rules cost: the gate's
  `rules_extract`.

## Limits

- An owner that is no account and leaves the state while broken (a dropped book) is not asked again: its alert stays on
  until it is back and holds, or until a rollback or a restart.
- Every account held broken is asked at every flush, touched or not: a break of many accounts at once costs that much.
