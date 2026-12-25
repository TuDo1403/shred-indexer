# The spot fixture

`fills.json`: 193 transactions sent to an anvil fork of mainnet at block 30,539,000, each with the logs of the tracked
contracts and the numbers the contracts gave after it. `crates/risex/risex-state/tests/spot_fork.rs` applies the logs
to an empty spot state and compares every number after every transaction.

Up to block 30,539,000 mainnet has charged no maker fee, paid no rebate and collected no builder fee in spot. The
fixture has all three, on orders filled in parts, in both markets, among three accounts that trade with each other.

| Field | What |
|---|---|
| `block`, `users` | the fork's block and the three accounts |
| `first` | each token's collected fees, builder fees and token manager's holding before the first transaction |
| `txs[].what` | the call, in words |
| `txs[].logs` | its logs of the tracked contracts |
| `txs[].after` | the numbers it changed: `<account> <token> <number>` or `<token> <number>` |

The numbers are the contracts' views (`stored`, `balance`, `locked`, `available`, `fees`, `builder`, `held`), and
`stored_lock` from raw storage, as the lock views give the projected lock.

## How it was made

```bash
python3 fixtures/spot/record.py https://archive.rpc.risechain.com
```

It needs Foundry, writes only to its own fork, and takes about a minute, or a few when the fork's storage is not
cached yet. The orders come from a fixed seed. The fork differs from mainnet in four ways, none of them in the rules
under test:

- Every caller has every role: the access manager's code answers yes.
- The least taker fee on record is set to 50 ppm by hand. Mainnet's is 0 and no call raises it, so the fee manager
  would refuse any rebate there.
- The clock stands still, so that the oracle prices, which nothing writes on the fork, do not go stale.
- The accounts' tokens are written into the token contracts.

Orders rest and match strictly inside the ETH market's spread and in an empty XAUT book, so none meets an order of
mainnet's. Of 200 calls some are refused (an order already filled cannot be cancelled, a post-only order would match),
and are not kept.

## When it must be made again

When a contracts release changes spot: fork a block after the upgrade, with the ETH market's spread at 20 ticks or
more. A change of the state's layout does not touch it.
