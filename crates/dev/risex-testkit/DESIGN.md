# risex-testkit: design

`risex-testkit` holds the helpers that tests and benchmarks of several crates would otherwise each copy: the
replay fixture (`fixtures/replay`: the state before its first block and its 100 blocks), `multiplied` (a state
with copies of every account), `scale_mark`, the shreds of a block, the full-pass reference of the
monitor's units, and `assert_rules` (the rule table over a state). It is not part of the service: no crate of the
service uses it from its `src`; the only crate that does is `risex-gate`, a dev crate of its own (its cases are built
over the same inputs).

## Boundaries

- **Depends on** `risex-state`, `rise-store`, `rise-log`, `rise-plugin`, `rise-source`, `risex-views`, `risex-rules`,
  `risex-risk` and `alloy`.
- **Used by** the `tests/` and `benches/` targets of `risex-state`, `risex-views`, `risex-rules`, `risex-dapp`,
  `risex-risk`, `risex-indexer`, `risex-watch` and the seven plugins (`risex-drift`, `risex-funding`, `risex-stale`,
  `risex-delist`, `risex-limits`, `risex-airdrop`, `risex-rulewatch`), and by `risex-gate`.
- **Dev-dependency cycle.** The crates below it (`risex-state`, `risex-views`, `risex-rules`, `risex-risk`, the
  plugins) name it as a dev-dependency while it depends on them. Cargo allows that for integration tests and
  benchmarks, which link the one normal build of the library. It must not be used from a `#[cfg(test)]` module in
  `src`: that unit test is a second build of the crate, and the kit's `State` would be a different type from the
  test's. Types of the library that the kit hands out are the same type in `tests/` and `benches/`.

## Key functions

`replay_state`, `replay_blocks(n)`, `replay_fixture(n)`; `multiplied`, `scale_mark`; `one_market` (a one-market state
with a book, a mark of 100 and complete gaps, and the builders over it, for the views' and the risk tests); `shreds_of`
(with or without the sender), `sealed_shreds`; `reference_units` (with or without the rule that drops account-wide units
while a market has no book); `assert_rules` (panics with the first broken alarm rule and its owner; an `Unknown` answer
does not fail it); `child::Reaped` (a child process killed and waited on when dropped, for the tests that spawn one).

## Decisions

- Where copies differed they became parameters (`shreds_of(block, with_sender)`, `reference_units(state,
  bookless)`), so a test that depended on a difference still gets it.
- Helpers whose copies differ in constants (the `meta()` builders, `place`, the per-crate event builders) stay
  in their crates: a shared one would take more arguments than the copy it replaces.
