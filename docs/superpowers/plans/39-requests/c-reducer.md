# Requests from c-reducer (`risex-state`, `risex-abi`, `risex-dapp`), round 1

1. **`crates/plugins/risex-risk/src/risk.rs` (`record_with`) and `crates/risex/risex-views/src/account.rs` (`account_record`) (c-risk): walk
   `State::user_markets(user)` instead of every market.** The list is ascending and a superset (a market stays when its position
   closes or its order is gone), so keep the check of `state.position(id, user).size != 0 || book.has_orders(user)` over the few
   markets it names; `account_record`'s `is_none_or` (a market with no book counts) keeps its own test. Finding I3 of c-risk;
   c-risk request 1.
2. **`crates/risex/risex-views` and `crates/plugins/risex-risk` (c-risk): take `risex_state::{HashMap, HashSet}`.** They are
   re-exports of `risex_abi::{HashMap, HashSet}`, which own the hasher and the `gate_fixed_hash` switch; `risex-views` drops its
   own `Seed`, aliases and the `foldhash` dependency (`Cargo.toml`). Finding I8 of c-risk; c-risk request 2.
3. **`crates/risex/risex-api/src/source.rs:89-90` (c-read): `Set::load` calls `risex_dapp::history::open_with(&shared.dir, reader)`**
   with the `Reader` it opened on the line before, so the log is listed once per refresh and not twice. Finding I8 of c-storage;
   c-storage request 2.
4. **`bin/risex-audit/src/statediff.rs:441-451` (c-verify): compare `State::isolated_unknowns()` between the two states, and the oracle
   up to the largest of `Oracle::market_ids()`**, not up to the highest perps market. Finding M6 of c-verify; c-verify request 4.
   **Done** (2314126b): `diff_states` compares the oracle up to the largest market either side holds and the unknown Isolated pairs of both sides (`isolatedUnknown`, area `position`).
5. **`scripts/check-file-length.sh` (c-verify): drop `reduce.rs` from `ALLOW`, after the split.**
   **Done** by `b48881f8`: `reduce.rs` is 423 lines, and `ALLOW` is empty.
6. **`crates/plugins/risex-risk` (c-risk): a dropped book now reports the owners of its orders as touched** (`State::drop_book`). A
   publisher that re-sends a market's holders only when a book appears gets the old leg of an order-only account replaced by a
   fresh record. Nothing to change in the plugin, which reads the report; the finding is in `p2-debug-monitor-shards.md`.

## Round 2

- Request 1 is **done** for `risex-risk` (`record_with` walks `State::user_markets`, b0ff742); `risex-views::account_record` still
  walks every market: it is c-risk's. `user_markets` is a superset, not exact, so the plugin keeps its own check of the position
  and the book's orders.
- Request 2 is **done** for `risex-views` (89ef0d9: it re-exports `risex_state::{HashMap, HashSet}`). `risex-risk` already
  imported them from `risex-views` and needed no change.
- Requests 3 (c-read, `risex-api`) and 4 (c-verify, `risex-audit`) stay open: `history::open_with`, `State::isolated_unknowns` and
  `Oracle::market_ids` have no caller outside their crates until they are taken; delete each whose request is not taken in this phase.

## c-read round 1

- Request 3 is **done** (`01ddbca`): `Set::load` takes a listing of the log with `Reader::refresh` (it opens none of the sealed files the previous
  set listed) and builds the `History` from a second one with `risex_dapp::history::open_with`, which takes the `Reader` by value, so a refresh
  reads the directory's names and the open file twice and no sealed segment's head. `history::open_with` has its caller. Request 4 (c-verify) is still open.
