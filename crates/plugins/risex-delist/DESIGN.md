# risex-delist: design

The delist keeper as a plugin: it wants `settleDelisted(market, users)` sent while a delisted market still has users
with a position in it. Dry-run: the host's executor writes the wish to `intents.jsonl`; nothing is signed or sent. It
follows `risex-funding`: `note` and `extract` on the pending thread, a worker that holds what it can rebuild and
raises intents.

## Boundaries

- **Depends on** `rise-plugin`, `risex-state` (`State::positions`, `MarketOracle::delisted`), `risex-abi` (the topics of
  the events) and `alloy`. Never on `rise-engine`; `scripts/check-layers.sh` enforces it.
- **`Delist: Plugin<D>`** for any `D` whose state is the RISEx `State`; not `CRITICAL`, `WANTS_TIME`. No feed ring, so its
  record needs no `Codec`. `Delist::from_options` reads `batch=<n>` (default 50; 1 or more, else the message names it).
- **`DelistWorker: Worker`** keeps each market's users and writes no rows (`Output = ()`): only intents.
- **Does not open** a file, a thread, a socket or a clock.

| File | Responsibility |
|---|---|
| `src/extract.rs` | `Delist`, `DelistRecord`, the option: the pending-thread half |
| `src/consume.rs` | `DelistWorker`, `batch_key`: the off-thread half |

## The rule

- **Who:** a delisted market is a locked one (`delisted`, which `SetMarketLock` sets with `unlocked = false` and clears
  with `true`, as the reducer does). Its users are those whose position there is not flat after the maker fills pending
  for them (`risex_state::projection::project`): the contract drains those first (`PerpsRiskManagement.sol:134`) and does
  nothing for a flat one (:137), and a settled position stays in the state flat. A `Takeover` of the manager notes the
  markets in its data too: afterwards the RLP holds a deficit user's position, which no lock or settlement log says.
- **Intent:** `to` is the perps manager (the extension runs under the manager, whose address emits `DelistedPositionSettled`, as the reducer reads it),
  `data` is `settleDelisted(uint16,uint32[])`, `deadline_block` is the block of the `Time` it is raised at plus 600.
  A batch is ascending (the contract refuses any other order, `UnsortedUserIds`), at most `n` cross users.
- **Key:** `keccak256(abi.encode(uint16 market, uint32[] users))`. It names the users, so a batch that someone else
  settled in part is a new key and goes out at once. The executor drops a key in flight until its deadline; the worker
  raises it again after it, unsettled.

## Invariants

- The worker holds only what `full` and the frames rebuild: a reset worker is a fresh one, and `full_output` raises
  everything held at the last block (the host ends a rebuild with the last `Time`), as the executor's dedup makes
  safe. Nothing is raised before the first `Time`.
- `extract` reads only `&State`. It allocates only for a noted market, which a transaction with no lock, settlement
  or takeover of the perps manager never has (`delist_extract` of the gate: 0 allocations).
- Intents come out in ascending market order, then ascending users.

## Decisions and limits

- **A record for every noted market,** delisted or not: a market that was relisted, or whose users are all settled, is
  said with no users, and the worker forgets it. Without it a relisted market would keep raising calls the contract
  reverts (`UnsupportedMarket`).
- **No index from a market to its users:** the state holds positions by `(market, user)`, so `extract` reads every
  position and the book's orders, once for each noted market per flush. That is the rare case (a lock, then a settlement transaction), and a
  position index would be a new thing for the reducer to keep exact on every fill.
- **An isolated user goes alone:** `settleDelisted` reverts the whole call for an isolated position in deficit
  (`_requireNoIsolatedDeficit`, `PerpsRiskManagement.sol:249`) and checks no cross-margin one. So the record has the two
  lists, cross users go in batches of at most `n` and each isolated user in a batch of his own: a revert costs only him,
  until the RLP takes him over. The deficit is not predicted: that would have to equal the contract's snapshot to the wei.
- The contract's address rides in each record, as funding's does: the plugin learns it from the state at the start's `full`.
- Over market 21's delisting in the recorded log (`bin/risex-indexer/tests/delist_log.rs`, ignored, needs a log), blocks
  27,529,171 to 27,529,360: the lock is in block 27,529,181 and the plugin raises its intents in that block (32 cross
  users in one batch and 3 isolated users alone; with `batch=10`: 10, 10, 10, 2 and the 3), the users equal the 35 of the
  `DelistedPositionSettled` logs of block 27,529,353, and from that block it raises none.
