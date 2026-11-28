# Requests from c-engine (`rise-engine`, `rise-plugin`, `bin/risex-indexer`, the six plugins), round 1, first half

1. **`crates/plugins/risex-risk/src/worker.rs`, `Shard::rechecked` (doc)** (c-risk): say that the accounts it lists are
   those of the last commit that followed a frame. The host no longer sends a worker thread a commit that follows no
   frame, no time and no change of doubt (c-engine I1), and a bare `Shard::commit` only clears this list and raises
   nothing, which I checked in the code; nothing reads `rechecked` of a host-run worker (`risex-watch` reads its own
   shard), but the doc says "the last commit". Finding I1 (its request to the risk group: the answer is that a bare
   commit raises nothing, so the skip applies to risk's shards too).
   **Done** (`15bfb728`): the field's doc and `Shard::rechecked`'s say the accounts of the last commit that followed a frame, and that a commit that follows none empties the list.
2. **`bin/risex-watch/src/watch.rs:285-337` (`Lag`)** (c-risk, or whoever owns `risex-watch`): it is
   `rise_engine::latency::Histogram` again, with the same buckets, nearest rank and cap at the maximum. Reuse it, or
   move `Histogram` to a crate both can depend on. From the c-engine review's requests.
3. **`crates/dev/risex-gate/src/host.rs:17-30` and `src/lib.rs`** (c-verify): `one_worker()` and `BATCH = 32` repeat the
   binary's `plugins.rs`; keep them in step or name the shared values once. From the c-engine review's requests.
   **Done** (3cb61a4e): `rise_engine::host::BATCH` and `one_worker()`, taken by `plugins.rs` and the gate's `host.rs`.
4. **`risex-limits` / `risex-state`, hypothesis** (the reducer group): the limits keeper sums the manager's TVL at every
   flush because no `Touched` bit says a manager balance moved (`crates/plugins/risex-limits/src/extract.rs`,
   `record`). If the gate's `limits_extract` shows up against case 18 in a later round, a `Touched` flag for
   collateral-manager balance writes would let it skip. From the c-engine review's requests.

# c-verify round 1: what was done with the entries addressed to `risex-gate`

3. **Done** (3cb61a4e): `one_worker()` and `BATCH` are named once in `rise_engine::host` (request 2 of `c-verify.md`); the binary and the gate take them.

# c-reducer round 1: what was done with the entry addressed to `risex-state`

4. **Not done**: the gate's `limits_extract` is 851,068 instructions a run and 0 allocations (`c-verify-r2.json`), under a case that costs
   15 to 179 million; it does not show up against case 18, which is the entry's own condition, and a `Touched` flag with no reader in
   `risex-limits` would be dead. Revisit if the case grows.
