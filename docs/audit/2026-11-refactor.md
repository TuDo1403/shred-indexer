# Cleanup, CI and benchmarks (plan 19)

Results of `docs/superpowers/plans/2026-11-15-risex-indexer-19-refactor.md`. Branch `tudo/refactor-54f3e8`, from `main` at `133a611`
(code of `2190085`). Nothing is pushed or merged.

## 1. Baselines (before any structural change)

Criterion, release profile (`lto = "thin"`, `codegen-units = 1`), Apple silicon laptop, other work stopped; each row is
criterion's own interval `[low estimate high]` for the whole group iteration, with the throughput it reports. Fixture:
`fixtures/replay`, 100 blocks, 13,023 stored transactions (only transactions with a log of a tracked contract are in the log, so this
is fewer than the 16,978 a `shadow` replay of the recordings applies; the end state is the same, see its README).

| Benchmark | Time per iteration | Per element |
|---|---|---|
| `replay/all` (13,023 tx, whole fixture) | 7.29 ms, **7.35 ms**, 7.41 ms | 0.56 µs per tx |
| `kind/PlaceOrder` | 2.93, **2.95**, 2.98 ms | |
| `kind/CancelOrder` | 1.61, **1.65**, 1.69 ms | |
| `kind/OrderWithClientId` | 2.95, **3.00**, 3.05 ms | |
| `kind/OnSettleMakerChunk` | 117.4, **117.9**, 118.7 µs | |
| `kind/OnTakeLevel` | 83.4, **87.9**, 92.1 µs | |
| `kind/OracleData` | 1.66, **1.67**, 1.69 ms | |
| `kind/PerpsImpactPricesUpdated` | 3.63, **3.66**, 3.68 ms | |
| `kind/PerpsPremiumEmaUpdated` | 724.9, **726.0**, 727.2 µs | |
| `kind/SnapshotPremiumIndex` | 306.4, **313.2**, 320.6 µs | |
| `kind/CollectedFees` | 154.7, **162.8**, 175.1 µs | |
| `kind/ValueUpdate` | 521.4, **522.8**, 524.8 µs | |
| `kind/SetPrice` | 46.7, **46.9**, 47.1 µs | |
| `kind/FallbackPriceUpdated` | 47.6, **48.2**, 48.9 µs | |
| `orderer/shreds_then_seal` (100 blocks) | 5.43, **5.46**, 5.49 ms | 0.42 µs per tx |
| `codec/encode` (100 records) | 551, **556**, 561 µs | |
| `codec/decode` (100 records) | 2.96, **2.98**, 2.99 ms | |
| `segment/seal` (zstd level 3, 100 blocks) | 75.4, **76.5**, 77.5 ms | |
| `segment/read` (open the log, read 100 blocks) | 6.75, **6.82**, 6.90 ms | |
| `decode/fixture_block` (existing, 294 logs) | 8.14, **8.16**, 8.19 µs | 36.0 M logs/s |
| `shred_parse` two_pass / one_pass / one_pass_no_state (existing, 200 frames) | 2.36 / 1.46 / 0.67 ms | |

A `kind/<event>` group times only the transactions that hold that event (two clock reads around each, about 40 ns, the same before and
after any change); the events occurring at least 100 times in the fixture each have one. `views` (existing) needs `RISEX_SNAPSHOT` and
measures nothing without it.
