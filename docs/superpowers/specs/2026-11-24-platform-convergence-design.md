# Platform and convergence (plan 42)

Base: `origin/main` at `566adc6`, then `bef13da` merged (plan 38's service, plan 39's contracts v0.1.31 with
delist). Integration branch: `tudo/converge-39`.

## Why

- New actions (fast liquidation, delist settlement, housekeeping, copy trading) and later other dapps plug in
  without editing the core or slowing the shred path.
- The code converges: smallest clean form, one owner per concern, no dead code, no duplicated logic, every gate
  flat or better.

## Goals

1. Engine crates generic over a `Dapp`; RISEx is the only implementation.
2. One plugin contract. The risk monitor is rebuilt as the first plugin. Four small plugins prove the contract
   fits other shapes: a funding keeper and a limit-sync keeper (intents, dry-run), a Stork staleness alert and a
   book-to-oracle drift alert.
3. Two effects a worker emits: intents, which one executor deduplicates (dry-run only), and alerts, which one
   sink raises and clears.
4. A replay mode: the same host and plugins driven from the event log over blocks `[a, b]`, and a worker's
   `finish` that writes an artifact. `risex-airdrop` uses it; every plugin proof runs in it.
5. Scale: workers on cores, replicas owning a partition of the work.
6. Every crate converges under the stop rule. `risex-state` is split into shared parts (book, oracle, accounts)
   and a perps part, so spot is one more part.
7. Docs cut to what is current and not derivable from the code.

## Non-goals

Signing or sending transactions. A storage-slot mirror. A second dapp. The spot reducer (mainnet has 0 spot
markets: built when it launches, as a part of `risex-state`, since spot shares the orders manager, fee manager,
account registry and oracle with perps). A generic index or API. Shipping state between machines.

## Anti-goals (a failure even if it works)

- Any regression of shred→verdict p50/p99, gate instructions or gate allocations.
- Any proof that passed on `main` failing, skipped or weakened.
- A plugin able to block, allocate on, or deadlock the pending thread.
- An abstraction with one implementation and no second user in this program (`Dapp` excepted: asked for).

## Constraints

- The rules of `2026-11-17-convergence-design.md` §3 hold unchanged.
- Rewrites are allowed; a rewrite proves identity as a move does (rule 2).
- No new dependency without rule 9.
- Commits unsigned (`git -c commit.gpgsign=false commit`), no AI attribution lines. Nothing pushed before the
  owner's review.
- Binary names (`shred-indexer`, `risex-audit`, `feed-watch`), CLI flags, snapshot bytes and `REVISION` stay
  unless a step says otherwise; `deploy/` keeps working.
- The gate runs locally: allocations natively, instructions in a Linux container (OrbStack), base and head on
  the same machine. Proofs read `data/` and `recordings/` of the main checkout through read-only links.

## Approaches

| Question | Picked | Rejected |
|---|---|---|
| Other dapps | The seam only | A storage-slot mirror now: no second contract to prove it on; mapping keys need preimages; sealed blocks carry no storage diffs |
| Plugin model | Extract on the pending thread, worker off it (the publisher and shard, generalized) | One change stream: every write of `risex-state` emits a delta, the lazy book state has none, each plugin re-derives margins. A shared copy: 0.4–1.3 ms a clone |
| Scale-out | Each replica follows the stream (≈0.7 µs/tx) and owns a partition | Shipping deltas between machines |

## Target

### Layers

```
crates/rise/     rise-source rise-order rise-log rise-store rise-history rise-feed rise-plugin rise-engine
crates/risex/    risex-abi risex-config risex-state risex-layout risex-import risex-dapp risex-views risex-index risex-api
crates/plugins/  risex-risk risex-funding risex-limits risex-stale risex-drift risex-delist risex-airdrop
crates/dev/      risex-testkit risex-gate
bin/             risex-indexer (shred-indexer)  risex-audit  risex-watch (feed-watch)
```

- `crates/rise` never depends on `crates/risex` or `crates/plugins`. Plugins depend on `rise-plugin` and their
  dapp, never on `rise-engine`. A script in CI checks it.
- Pure (no file, thread, socket, clock): `rise-order`, `rise-plugin`, `risex-state`, `risex-views`, every
  plugin's extract half.

| From | To |
|---|---|
| `risex-{source,order,log,store,history,feed}` | `rise-*`; store and history generic over `D::State`, feed frames generic |
| `bin/risex-indexer` drive, pending, sealed, start, signals, status, metrics; `risex-monitor` runners, queues, overflow, recovery, `Trust`, `Histogram`; `risex-reducer` capped rows | `rise-engine` |
| `risex-reducer` `Exact` and the `Dapp` impl | `risex-dapp` |
| `risex-views` publish, shard, wake, risk; `risex-monitor` consumer | `risex-risk` |
| `bin/risex-indexer` | CLI and plugin list only |

### The seam (`rise-plugin`)

```rust
/// The dapp's reducer: its state and the capped rows of what went wrong. Pure.
pub trait Dapp: Clone + Send + 'static {
    type State: Clone + PartialEq + Send + Serialize + DeserializeOwned;
    type Touched: Default + Send;
    fn reducer_version() -> String;                 // in the snapshot header, compared whole
    fn new(state: Self::State) -> Self;
    fn state(&self) -> &Self::State;
    // `words`: the shred's storage writes, when it has them; RISEx settles its inexact marks from them
    // (`Exact::at_shred_end`, on the pending thread today, stays there).
    fn apply(&mut self, block: u64, ts: u64, tx: &TxLogs, words: Option<&str>) -> Applied; // error counts
    fn begin_block(&mut self, block: u64, ts: u64);
    fn stand_in(&self) -> Self;                     // empty, same contracts: pending during a rollback
    fn copy_for(&self, old: &Self) -> Self;         // sealed copy keeping `old`'s reporting switches
    fn report_touched(&mut self, on: bool);
    fn take_touched_into(&mut self, into: &mut Self::Touched);
}
```

Sealed-side hooks, may do I/O, never on the pending thread: checks that condemn a block (RISEx: the grid),
settling marks from the node's storage (RISEx: `Exact` at the block), importing at a block (RISEx:
`risex-import`).

### Plugins

```rust
pub trait Plugin<D: Dapp>: Send {
    type Record: Send + 'static;             // with a fixed-layout codec when it goes to the feed
    fn note(&mut self, tx: TxView<'_, D>);   // after apply: events, touched, at; no state read
    fn time(&mut self, _block: u64, _ts: u64) {}
    fn extract(&mut self, s: &D::State, out: &mut Out<'_, Self::Record>); // at flush, what it noted
    fn full(&mut self, s: &D::State, out: &mut Out<'_, Self::Record>);    // start, reset, join
    fn route(r: &Self::Record) -> Route;     // To(key) | All
}
pub trait Worker: Send {
    type Record;
    fn on(&mut self, f: Frame<'_, Self::Record>, fx: &mut Effects); // Effects: intents and alerts
    fn finish(&mut self, _out: &Path) -> io::Result<()> { Ok(()) }     // end of a replay range
}
```

- The host (`rise-engine`) owns batching (≤ 32 transactions; end of burst, before a seal, a rollback or a time
  move), the control frames (`Commit`, `Suspect`, `Settled`, `Reset`, `Time { block, ts }`), one bounded queue
  per worker, overflow as `Reset` plus `full`, `Trust`, the feed write, partition ownership, and a per-plugin
  extract-time histogram.
- What a plugin reads is in `D::State`, mirrored from storage under its exactness proof. A fact the mirror lacks
  is added to the dapp's reducer (and its import), never kept as plugin memory a restart would lose. A worker
  keeps only what it can rebuild from `full` and the frames.
- Options: `--plugin <name>:<key>=<value>,...`, parsed by the plugin.
- `extract` reads only `&D::State` and has a gate case per plugin. A new plugin's extract does not allocate in
  steady state. `risex-risk` moves as it is (its `RiskRecord` holds a `Vec<Leg>`, its feed bytes stay): its
  bar is no regression, and publishing a leg instead of a record is a measured phase-2 item.
- A plugin is registered critical or not. A dead worker of a critical plugin (`risex-risk`) ends the run with
  an error, as a dead shard does today; any other is reported dead, `ok()` is false and the run goes on. An
  extract panic ends the run.
- Workers run as a direct call, as threads, or in another process through `rise-feed` (`feed-watch`).
- Registration: one line per plugin in the binary; `--plugin <name>[:opts]` enables it.

| Plugin | `note` | `extract` emits | Worker emits |
|---|---|---|---|
| `risex-risk` | touched users, markets | `RiskRecord`, `MarketRow` | verdict changes |
| `risex-funding` | `time`; `SettleFundingRate` | each market's `Funding::last_updated_at` | `settleFundingRate(market)` once an hourly interval has passed unsettled, dry-run |
| `risex-limits` | collateral deposits and withdrawals; `LimitsSynced`, `ConfigUpdated`, `PolicyUpdated` | the manager's TVL; the TVL the buckets were derived from; the policy | `CollateralLimitKeeper.sync()` when TVL moved more than a set share since the last sync, dry-run |
| `risex-stale` | `ValueUpdate` | each feed's `stork_timestamp_ns` | an alert per feed while block time − its timestamp exceeds a set age, evaluated at each `Time` |
| `risex-drift` | touched markets | `State::prices`: index, impact bid, impact ask | an alert per market while the impact mid is more than a set number of basis points from the index for a set number of blocks; cleared below a lower bound |
| `risex-airdrop` (replay) | touched users | each user's token balances in RISEx | at `finish`: per user the time-weighted average balance over `[a, b]`, an OpenZeppelin `StandardMerkleTree` (leaf `keccak256(keccak256(abi.encode(address, uint256)))`, sorted pairs), its root and one proof per user as JSON |
| `risex-delist` | `SetMarketLock`, `DelistedPositionSettled` | each delisted market's users with an open position | `settleDelisted(market, users)` in batches while any remain, dry-run |
| epoch cleaning (later) | `time` | the expiry queue | `cleanExpiredEpochs` |
| copy trade (later) | fills of followed accounts | the fill | the mirrored order |

### Effects

- `Intent { key: [u8; 32], to, data, deadline_block, priority }`. An intent whose key is in flight is dropped
  until its deadline passes. This program builds the dry-run executor (JSON lines; states new, in flight,
  expired). Signer, nonces, submission and the sealed state (confirmation from receipts) come with the first
  plugin that acts.
- `Alert { key, active, severity, fields }`. The sink writes a transition only (raise, clear) as a JSON line and
  keeps one gauge per active key on `--metrics`, so the existing Prometheus rules page on it.
- Alerts use block time, so they replay and prove like everything else. A halted chain stops block time; the
  existing liveness alerts cover that.

Proofs over the recorded mainnet range:

- `risex-funding`: every `SettleFundingRate` is preceded by the plugin's intent for that market and interval,
  and no intent names an interval already settled.
- `risex-limits` (keeper `0x736fa7302976b42ebc67d301779c31e828070fad`, live; today's bot syncs every 3,600
  blocks): the TVL the plugin computes equals the `tvl` of every `LimitsSynced` in the range, and its intents
  equal a brute-force pass of the threshold rule over every block.
- `risex-stale`, `risex-drift`: every raise and clear equals a brute-force pass over every block of the range.
- `risex-delist`: over market 21's delist (blocks 27,529,171 to 27,529,352) the users of its intents equal the 35
  users of the `DelistedPositionSettled` logs at 27,529,353; from there on it emits none.
- `risex-airdrop`: amounts equal a brute-force pass reading every user's balances at every block of the range;
  the root and proofs equal those of OpenZeppelin's `@openzeppelin/merkle-tree` for a committed input.

### Replay mode

`shred-indexer replay --log D --from a --to b --plugin <name>[:opts] --out DIR`: the state at `a − 1` from
history, then each sealed block of the log through the same host (no shreds, no rollbacks), the `Time` frames
from block timestamps, and `finish` on every worker at `b`. Intents and alerts go to `DIR` as JSON lines.

### Scaling

- Cores: workers per plugin.
- Replicas: `--partition K/N` makes a process own keys with `key % N == K` (keys are dense ids, so no hash); `note`
  drops keys it does not own, so `extract` pays only for owned keys. `Route::All` records go to every worker.
- Lanes (designed, not built): a second pending side on its own core with its own state and plugin set, fed the
  orderer's items. Built when a plugin's extract p99 exceeds its budget on lane 0.
- The serial floor stays orderer + reducer + `note`.

### State machines

One enum and one transition function each, with a model or property test: `Orderer`, `Trust`, the run
(start → catch-up → live → drain → end; exit codes 0/1/2/3 from one table), the feed reader (attached,
following, lapped, rejoining), a worker (live, behind, resetting, dead), an intent (new, in flight, expired). `--on-error` is branched on in one place.

## The loop

| Phase | What | Who |
|---|---|---|
| 0 Baseline | gate numbers, source lines per crate, test list, proof outputs of `main` in one short table | this session |
| 1 Platform | serial, one writer, in order: directory and renames (pure moves); `rise-plugin` and the `Dapp` impl; `rise-engine` out of the binary; the host from `risex-monitor` and `risex-risk` from views and monitor; generic feed frames; the effects (dry-run executor, alert sink); replay mode; `risex-funding`, `risex-stale`, `risex-drift`, `risex-delist`; the keeper in the RISEx mirror and `risex-limits`; `risex-airdrop`; `--partition`; docs cut | a review agent plans and reviews, a fix agent implements |
| 2 Per crate | parallel sessions, own worktree, own crates only: rise ingest (source, order); rise storage (log, store, history); reducer (state, abi, dapp); risk (views, risk, feed, watch); engine (engine, plugin, indexer bin); bootstrap (import, layout, config); read side (index, api); verification (audit, gate, testkit) | per session: review agent review, fix agent fixes, review agent re-review |
| 3 Cross-cutting | whole-repo review: architecture, duplication across crates, a profile of the live path | a review agent reviews, a fix agent fixes, serial |

- A session's review covers correctness, speed, duplication, dead code, API surface, comments and docs, ranked;
  fixes are one concern per commit, each with its proofs and gates. A change outside its crates is written as a
  request to the coordinator, not made.
- Speed work follows the perf book: measure first (gate, `samply`); then allocations, hashing (`foldhash`),
  bounds checks in hot loops, `#[inline]` across crates on small hot functions; fat LTO and PGO only if measured.
  No `target-cpu=native` unless the deploy host is fixed.
- **Stop rule.** Two consecutive phase-3 rounds find nothing above a nit; the gate is flat or better; source
  lines did not rise in the last round; every proof gives 0 differences; the live protocol
  (`docs/benchmarking.md`) is no worse than the baseline.
- The coordinator (this session) runs the live protocol on the public endpoints, after phase 1 and at the end,
  and merges each session's branch into `tudo/converge-39` after its review. There is no owner checkpoint
  between phases: approving this document approves the names.

## Docs

- `docs/architecture.md` ≤ 150 lines; each `DESIGN.md` ≤ 60: purpose, boundaries, invariants with the test that
  holds each, decisions with the number behind them. No narrative, no history.
- Comments say why, never what. No plan numbers or dates in code.
- `docs/superpowers/plans/` is deleted at the end (git keeps it); an audit document stays only while a current
  claim cites it.

## Left to the builder

Exact signatures, files inside a crate, the order of work inside a phase, which speed items to try, test names.

## Calls made without the owner (override any)

The crate names and directories; `risex-funding` as the second plugin, dry-run; delist as a plugin once v0.1.31
brought it; the plugins from the owner's ideas built in phase 1; the airdrop's amount as a time-weighted average of the
balances inside RISEx (not wallet balances, which no mirror holds) and OpenZeppelin's leaf format; spot designed
for and not built;
alerts on block time; a dry-run executor only; lanes designed and not built; critical and non-critical plugins; risk's records not
made allocation-free in phase 1; the eight phase-2 groups; the docs deletion rule; no checkpoint between phases.
