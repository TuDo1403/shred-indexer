# risex-state: design

The reducer: it takes the decoded events of the RISEx perps and spot contracts (v0.1.30 to v0.1.33) and changes a `State` the way the contracts' storage changed. `State` is
three parts: `Shared` (the account registry, the collateral balances, the oracle inputs of the mark, the collateral manager's limits and the touched report) and
`Perps` (markets, positions and funding, a mirror of each market's order book with its settlement queue, the resting gaps) and `Spot` (markets, their books, the ledger, the fees).
`State::apply` is one `match`, the event table: each arm names the emitter and calls the handler of the part that owns the event, and **a part reaches shared state
only through `&mut Shared`**, whose setters report what the margin fold reads (`tests/touched.rs`; a direct write to a field is not reported). It also holds the contracts' pure formulas (`src/sol/`) and the margin arithmetic.
Pure: no I/O, clock or floats; the one input no event carries is the block timestamp, passed with `State::begin_block`. It does not read the chain or fold an account
(`risex-views`), and does not guess: what it cannot derive is `Inexact` or `None`. `R§`, `Q§`, `M§` cite `docs/research/`.

## Files

| File | Responsibility |
|---|---|
| `src/state.rs`, `reduce.rs`, `wire.rs`, `touched.rs` | `State { shared, perps, spot }`, its getters and seeding setters (each reads or delegates to the part that holds the field); `State::apply` (the event table), `apply_tx`, `end_tx`, `ReduceError`, `Inexact`; the snapshot encoding, each struct's fields in order and hash maps in key order; `Touched` |
| `src/shared.rs`, `accounts.rs`, `collateral.rs`, `limits.rs`, `oracle.rs` | `Shared`: the setters every write goes through, and the handlers of the oracle events, the registry, balances and the limit keeper's inputs; the mark |
| `src/perps.rs`, `perps/` | `Perps` and its handlers: `orders.rs` (book events, a taker level), `fills.rs` (a placement's fill, OTC, delisted), `markets.rs` (market, funding, fee-tier, leverage events); `taker.rs`, `position.rs`, `projection.rs`, `gaps.rs`, `margin.rs` keep their paths at the crate root |
| `src/spot.rs`, `spot/` | `Spot`; `reduce.rs`: its event table; `amounts.rs`: what an account holds and locks, derived from its orders as the grid is exact |
| `src/book.rs`, `book/*`, `derived.rs` | `Book`, `Level`, `Segment`: rest, take, cancel, finalize; the walk, queries, totals; `Derived`, a value built when first asked (held by `Book` and by `Perps`) |
| `src/sol/*.rs`, `fixture.rs` | A module per Solidity library, a function per Solidity function, each with an `@sol` line; a pinned state |
| `src/lib.rs`, `ids.rs`, `math.rs` | `STATE_REVISION` (bumped by hand), `CONTRACTS_TAG`, `REDUCED_TAGS`, `reducer_version()` (what a snapshot records); `ids.rs`: `Side`, `WideOrderId` and `RestingOrderId`, the order-id bit layouts; `math.rs`: the scale `WAD` and `MathError` |

## How it works

The module headers hold the mechanisms: the taker placement, the lazy book and its settlement walk, the derived values
and the limits. Across them, **derived values are not state** (not encoded, compared or cloned; each is held to a from-scratch
reference after every transaction of the replay fixture, `State::user_markets` as a superset: it never drops a market), and **the touched report** pushes, while on,
the user or market of every setter of a field the margin fold reads: it may over-report, never under-report.

## Invariants

- **An event is acted on only from the contract that owns it**; a failed `apply_fill` leaves the position unchanged.
- **Every maker chunk event is the chunk the walk predicts, at the order's fee rate** (`tests/book_*.rs`; 243 checkpoints,
  0 differing: `docs/audit/2026-11-queue-verification.md`); the lazy book equals an eager queue (`tests/book_reference.rs`).
- **A spot balance event starts from the balance held** (`SpotBalance`), and spot equals the contracts' numbers on a fork's fills (`tests/spot_fork.rs`).
- **Every write of a field the margin fold reads is reported** (`tests/touched.rs`); the encoding changes only with
  `STATE_REVISION`: the keccak of `fixture::sample()`'s bytes is pinned to it (`tests/snapshot.rs`), and bincode is not
  self-describing, so a reordered field would still decode. Every `@sol` citation holds at the pin (`risex-audit mirror`).

## Errors

An error means the model does not hold for that transaction: the state may hold part of it and is discarded. `ReduceError`: `Math`, `LeverageNotAByte`,
`UnknownMarginMode`, `UnknownMarket`, `UnknownAccount`, `UnknownTokenDecimals`, `RegistryConflict`, `DanglingTakerFill`, `Book`, `SliceFee`, `ChunkFee`,
`MarkCheckpoint`, `ManagerBalanceBelowTransfer` (a transfer takes more than the mirror holds), `SyncWithoutBucket` (`LimitsSynced` with no `ConfigUpdated` before
it), `LimitsTvl` (its TVL is not the sum the mirror holds), `DelistSettlement`, `SpotBalance` and `SpotFees`. `Book`, `SliceFee` and `ChunkFee` drop the market's book, so one error is reported
once. Not errors: an undecodable log, `Inexact`, `None` gaps or prices.

## Decisions and limits

- **Report, never guess**: `TakerFlip` (a placement ending across zero without a book), `IsolatedMakerCredit` and `RestingGap` are marked, and a run with `--layout` and `--roots` sets
  them from storage (`risex-dapp`'s `exact.rs`); a lost book is not recovered.
- **No mark from defaults**: a feed or market counts only once seeded or announced. A held market keeps its grid at
  `OpenMarket` (the book config emits nothing); one opened later takes the event's grid and is listed in
  `opened_markets` for the caller to confirm.
- **Checked arithmetic where the contract would revert, and `overflow-checks = true` in the release profile** (+0.6 to +0.8 %, `docs/audit/2026-11-free-speed.md`), so a silent wrap is a panic. The liquidation surcharge is taken from the event.
- **One rule is switched**: since v0.1.32 a voluntary partial reduce of an Isolated position settles the closed slice. The perps manager's `Upgraded` turns it on; an import takes
  it from the versions entry. A forced close releases nothing but is known only by the marker after its fills, so the release is made and taken back there (`Perps::take_back`).
- **Spot is followed or not, for a whole state**: `Spot` is `None` until an import at v0.1.32 or later sets it (`follows_spot`), and its events are then ignored.
- **The manager's limits are held for the keeper plugin**: `ConfigUpdated` does not name its bucket (a transaction's first is the global one); per-token ones are not held.
- Not reduced: `SetInterestRate`, `SetFundingDampener`, `SetFundingClamp`, spot's fee tiers, limits and builder fees, spot's growth discounts and either protocol's fee envelope (the floors a discounted taker rate is held to). `Diverges:` the per-transaction oracle pin; fractional leverage is an error where the contract truncates (`docs/audit/2026-11-contract-mirror.md`, section 2).
