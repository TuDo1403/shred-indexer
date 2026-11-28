# Requests from c-read (`risex-index`, `risex-api`), round 1

1. **`bin/risex-audit/src/index/history.rs:128-137` (the point mapping), `:148` (`rows_at`), `:185` (`record_at`),
   `:195` (`view_of`) (c-verify), with `risex-index` (c-read): one place for the
   stored read's point and join.** `risex-api/src/stored.rs` and `index history` each map a point to `(pos, since)` with the
   same `u16::MAX` rules (a whole block is `tx = u16::MAX`; `since` is the range's anchor with `tx = u16::MAX`) and each join
   `Index::record_at` with `Index::rows_at` through `risex_views::view_of`; a change of the sentinel or of `since` must land
   in both, and the audit exists to catch a drift between the stored read and the replay, not to repeat the stored read's
   own code. Not done in this round: the audit reads `rows_at` once per point and `record_at` once per sampled account (10,000
   samples over 400 points), so a joined `Index::view_at(user, block, tx, anchor)` would read the rows again for every
   sample. Proposed, in one round with the audit's call: `risex-index` offers the keys of a point (`point_keys(block, tx,
   anchor) -> Option<(Pos, Pos)>`) and `Index::view_at` for the single-account read; the API calls `view_at`, the audit
   calls `point_keys` and keeps its once-per-point rows. Finding I12. **Done** (`2ff44b23`, `be1495ed`): `risex-index` has
   `point_keys(block, tx, anchor)`, `tx_in_block` (the transaction part, which the API's inexact marks also use) and
   `Index::view_at(user, block, tx, anchor)`; the API's stored read calls `view_at`, `index history` takes its keys from `point_keys`
   and keeps its once-per-point rows. 400 raw state bodies (50 accounts, 8 points) are byte-identical to the base's, and `index history`
   gives 8,530 compared, 0 different, as before (`p2-wave-b6-report.md`).
2. **`bin/risex-indexer/src/api.rs:279-293` (c-engine): count a timed-out request once.** `read` counts `errors.timeout` when the
   caller's `tokio::time::timeout` fires, and the blocking read, which goes on, counts it again through `Source::counted` when
   it ends in `Timeout` itself. Count where the answer is made, or have `read` count only when the read was abandoned.
   Review note of c-read round 1. **Done** (`bdd3650a`): `read` counts a request that ends in `Timeout`, once, whether it gave up or the read
   ended so itself; `Source::counted` no longer counts a `Timeout`. `errors.timeout` halves where it was doubled; the name stays.
3. **`bin/risex-indexer/src/openapi.json:35` (c-engine): say that an absent `from_block` means the log's first block** and an
   absent `to_block` its head (`from_block` with `to_block` is "answered whole or refused"). A request with only `to_block` was
   always `NotCovered` at block 0 before `ec5458c`. Finding I6. **Done** (`1ffd1330`): the two parameters' descriptions say it; description text only.
4. **`crates/rise/rise-log/src/reader.rs`, `Blocks::step` (c-storage): do not decode the records before the first block asked
   for.** `Reader::blocks(from, to)` decodes (`decode_one`) every record from the start of the segment up to `from` and
   drops it. For an open segment the records' spans are known after `scan`, so the iterator could start at the first record
   numbered `from`; for a sealed one the record lengths would have to be skipped without decoding. Measured on mainnet-r6
   (release, 1,000 blocks): `blocks(last - 1, last)` takes 75 ms and 133 ms, `blocks(first, last)` 83 ms and 135 ms; one block
   costs the segment. It is why `risex-api` does not extend the open segment's tail by the blocks written since the last
   refresh (its build is 168 and 266 ms of which decoding the blocks is half): with a cheap start, an extension would cost
   the new blocks only, and finding I2 of c-read's review would be closed. **Done** (`a9ec1759`): `Blocks::step` walks the records of a sealed segment before `from` by their fields and steps over an open one's, and `blocks(last - 1, last)` on a 1,000-block sealed segment went from 79 and 137 ms to 46 and 86 ms.
   Left: an open segment still costs `load`'s read and check-scan of the whole file (160 and 292 ms), so the API tail's extension (`bb7d55e3`) took a refresh's first newest-first page from 369 to 232 ms; reading only the bytes of the records asked for is a further request to `rise-log`. **Done** (`67da4da1`): `Blocks` reads an open file by its frames, hashing only the records it returns; with the extension, a refresh's first newest-first page went from 212 and 217 ms to 1.6 and 1.8 ms (same machine and hour, `p2-wave-b1b-report.md`).
5. **`bin/risex-audit/src/index/{check,stat}.rs` (c-verify): done in this round (`c16af7e`)**, with the kind table's deletion
   (finding I9): the `kind` comparison and the row are gone. Listed so that the audit's owner finds the change in the
   round's diff.
