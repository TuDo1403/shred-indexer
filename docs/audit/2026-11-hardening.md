# Hardening for unattended operation: measurements and soak run

Plan 9 (`docs/superpowers/plans/2026-11-12-risex-indexer-09-hardening.md`). RISE mainnet, chain id 4153,
contracts v0.1.30. All runs on 2026-11-12.

## 1. Size of the mainnet state

`risex-audit stats --snapshot <file>` on a fresh import and on the end snapshot of a 600-second
`risex-indexer run` started from it. Percentiles are over all levels of all 54 books (nearest rank).

| | Import at 26,880,976 | After the run, at 26,883,107 |
|---|---|---|
| Books | 54 | 54 |
| Levels, all books | 4,224 | 4,102 |
| Levels of the largest book | 505 | 465 |
| Resting orders | 4,411 | 4,275 |
| Entries of the longest level (tombstones included) | 19 | 19 |
| Entries per level, p99 | 3 | 3 |
| Leading tombstones of the worst level | 18 | 18 |
| Leading tombstones per level, p99 | 2 | 2 |
| Pending fill segments | 0 | 0 |
| Positions held | 93,063 | 93,071 |

The run between the two: 2,131 sealed blocks, 2,022 of them caught up from receipts in 511 s, 109 sealed
from shreds, 0 rollbacks, 0 reducer errors, pending equal to sealed at the end. The import took 1,515 s
(30,732 requests).

**What this decides (plan 9, task 6).**

| Index | Trigger | Measured | Built |
|---|---|---|---|
| First live entry per level | leading tombstones max > 1,000, or entries p99 > 500 | 18, 3 | No: not needed at this size |
| Ordered set of levels with pending segments | levels of one book > 2,000 | 505 | No: not needed at this size |

The review's 229 µs per cancel-and-rest was measured with 10,000 leading tombstones. Mainnet's worst level
has 18, and both snapshots hold no pending segment at all, so neither scan is long today. The numbers are
one afternoon's: `stats` is the command to run again when volume grows.
