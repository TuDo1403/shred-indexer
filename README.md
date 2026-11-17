# risex-shred-indexer

An event-sourced indexer for the RISEx perps contracts on RISE, fed by the shred stream. How it is built:
[docs/architecture.md](docs/architecture.md). Libraries are under `crates/`, the two
binaries (`risex-indexer`, `risex-audit`) under `bin/`, plans and results under `docs/`.

## Build and test

```bash
cargo build --release --workspace
cargo nextest run --workspace        # or: cargo test --workspace
cargo test --workspace --doc
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
cargo bench --workspace --no-run     # the benchmarks compile; drop --no-run to run them
```

## Checks

`.github/workflows/ci.yml` runs the commands above on every push to `main` and every pull request, and also
`cargo deny check` (`deny.toml`), `cargo machete`, `typos` (`typos.toml`), `scripts/check-commits.sh` and
`scripts/check-file-length.sh`.

Commit messages follow Conventional Commits (`type(scope): subject`, at most 100 characters, no full stop at
the end). Check them before they are made:

```bash
git config core.hooksPath .githooks
```
