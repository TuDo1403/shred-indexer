# One-Command Service Implementation Plan (plan 38)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Devops deploys the indexer the way they deploy the bridge: one image, one command (`shred-indexer serve`), configuration from environment variables chosen by `APP_ENV`, one volume. Every start resumes from the latest state by itself; an empty volume imports from the chain; nothing needs a human except a stop on a cause, and that is a setting.

**Architecture:** `serve` is a new subcommand that composes what exists: the start decision (`find_start` and `--import`), the live run, the index builder on a thread, the account history service when asked for, and the metrics and health listener, all configured from environment variables through clap's `env` feature (a feature of a dependency already in the tree, not a new crate). The data directory has a fixed layout under one path. A stop on a cause leaves the process alive and "parked" (health says why, metrics say stopped) instead of exiting, so Kubernetes does not restart it into the same cause; an opt-in setting re-imports from the chain instead, within a daily budget. The existing commands and flags stay as they are.

**Tech Stack:** Rust 1.96, clap 4 with the `env` feature, the existing crates; Helm values following the in-house `helm-common-chart` and the StatefulSet pattern of `apps/rise-replica` in the argocd repository.

**Spec:** this plan (the owner asked for a service like the bridge: start it, and every restart resumes from the latest; decided 2026-11-24: after a stop on a cause the default is to stay stopped, with automatic re-import as a per-environment setting). Background: `docs/operations.md`, `bin/risex-indexer/DESIGN.md`, `docs/audit/2026-11-override-reader.md` (the import: about 70 s on an archive node, under 4 minutes on the public endpoint).

## Global Constraints

- The hot path is untouched: `alloc-count` equal to `origin/main`; nothing new on the pending thread. The index builder and the history service run on their own threads of the same process; their effect on the live loop is measured (Task 6), not assumed.
- `run`, `index`, `backfill`, `api` and their flags behave exactly as today; their tests are unchanged. `serve` is additive.
- No new crate in `Cargo.lock`. Enabling clap's `env` feature is allowed (it adds no package).
- Configuration: every setting of `serve` is an environment variable with a documented default; a value that is set but invalid is an error at start naming the variable, never a silent default. `APP_ENV` selects `config/<APP_ENV>.toml`; only `mainnet` exists, and any other value is an error at start that says which files an environment needs.
- A stop on a cause never loops: in the default mode the process stays up, parked; in the re-import mode at most `RECOVERY__REIMPORTS_PER_DAY` (default 3) imports happen in any 24 hours, each counted in a metric and logged at `error`; past the budget it parks.
- Liveness and readiness are different: `/livez` is 200 whenever the process is alive (also while importing or parked); `/healthz` keeps today's meaning (503 when stopped, condemned, stuck). Kubernetes uses `/livez` for liveness and `/healthz` for readiness, so a parked or importing pod is not killed.
- The listener is bound before the start decision, so `/livez` and `/healthz` (`importing`) answer during an import.
- Each behaviour starts with a failing test. Source lines are a ratchet (`Lines-Added` trailers).
- Commits: Conventional Commits, first line at most 100 characters, unsigned, no attribution lines, new commits only, no history rewriting, never `.serena/`. No push, merge or pull request without the owner. Install nothing; Docker is present. `data/mainnet` is never written.
- **The argocd repository is not written** in this plan. Task 5 prepares the chart and values inside this repository, ready to copy; adding them to argocd is the owner's step.
- Out of scope: S3 backup of sealed segments (a later, separate step); the change-set history store; testnet or staging configuration (no contract addresses exist in the repository); a process priority control (needs a direct `libc` dependency; measure first).

## Review Focus

1. A restart that should resume but imports (or the reverse): the import must happen only on a truly empty data directory. A damaged log stays an error, as `find_start` already rules.
2. A parked process that Kubernetes kills anyway (liveness wired to `/healthz`), or a re-import that loops (the budget not persisted across restarts: it must live in the data directory).
3. An environment variable misspelt or set to an invalid value, silently replaced by a default.
4. The index builder or the history service in the same process slowing the live loop, or one of them failing and taking the run down: their failure is logged and counted, the run goes on.
5. SIGTERM during an import, during catch-up, while parked: each ends cleanly within the grace period (90 s), and the next start resumes.

---

### Task 0: Baseline

- [ ] Test name list, `alloc-count`, `scripts/check-loc.sh` from `origin/main`.

### Task 1: Configuration from the environment

**Files:** `bin/risex-indexer/Cargo.toml` (clap `env` feature), create `bin/risex-indexer/src/serve_cmd.rs` (the `ServeArgs` and their mapping onto `RunOptions`, `MonitorOptions`, `ApiConfig`, the builder's options), `bin/risex-indexer/src/main.rs` (the subcommand). Tests: `bin/risex-indexer/tests/serve_config.rs`.

Variables (names follow the bridge's `SECTION__KEY` style; defaults in brackets):

| Variable | Meaning |
|---|---|
| `APP_ENV` [mainnet] | selects `config/<APP_ENV>.toml` and the versions file |
| `RPC__HTTP_URL` (required) | sealed blocks, and the import's storage reads (an archive node) |
| `RPC__WS_URL` (required) | the shred stream |
| `DATA__DIR` [/data] | everything the run writes, in a fixed layout: `log/`, `state.snap`, `out/`, `recovery.json` |
| `LISTEN__METRICS` [0.0.0.0:9090] | `/metrics`, `/healthz`, `/livez` |
| `MONITOR__ENABLED` [true], `MONITOR__SHARDS` [1] | the monitor |
| `FEED__PATH` [unset: no feed], `FEED__SIZE_MB` [64] | the feed ring (put it on a memory volume) |
| `INDEX__ENABLED` [true] | the index builder thread |
| `API__LISTEN` [unset: no API] | the account history service, e.g. `0.0.0.0:8080` |
| `RECOVERY__REIMPORT` [false], `RECOVERY__REIMPORTS_PER_DAY` [3] | what a stop on a cause does |
| `RUST_LOG` [info] | as today |

The rest (snapshot intervals, queue sizes, monitor batch, API limits) keep today's defaults and get a variable each only where `docs/operations.md` says an operator may change them.

- [ ] Failing tests: every variable maps to the option `run` would get from the matching flag (a table test against today's `RunArgs` defaults); an unset required variable is an error naming it; an invalid value (`MONITOR__SHARDS=0`, `FEED__SIZE_MB=abc`, `APP_ENV=testnet`) is an error naming it; command-line flags override variables (clap's order).
- [ ] Commit `feat(indexer): serve, configured from the environment`.

### Task 2: Start, park, re-import

**Files:** `serve_cmd.rs`, `bin/risex-indexer/src/import.rs` (reuse `start_or_import`), create `bin/risex-indexer/src/recovery.rs` (pure decision plus `recovery.json`). Tests: `bin/risex-indexer/tests/serve_start.rs`.

```rust
pub enum Begin { Resume(Start), Import, Park { stop: Stop }, ReimportAfter { stop: Stop } }
/// The decision at start: what the data directory holds, its last recorded stop, the setting and the budget.
pub fn begin(found: Option<Start>, last_stop: Option<Stop>, reimport: bool, budget: &Budget, now: SystemTime) -> Begin;
```

- A found state whose block is below the last recorded stop (`risex_history::Coverage::load(..).stops()`) would replay into that cause: `Park` by default, `ReimportAfter` when allowed and the budget has room. A found state at or past every stop: `Resume`. Nothing found and an empty directory: `Import`.
- Parked: no run; the listener answers `/livez` 200, `/healthz` 503 `parked: <cause> at <block>`, `shred_indexer_parked` 1; the process waits for SIGTERM. The stop stays in `coverage.json` (the history keeps its ranges honest).
- Re-import: imports at the chain's tip into `state.snap` (replacing the stopped one, after moving it aside as `state.snap.stopped-<block>`), registers the anchor, records the import's time in `recovery.json`, counts `shred_indexer_reimports_total`, logs at `error`, then resumes. The log keeps its segments; the blocks between the stop and the import are a gap the backfill can fill later.
- A run that stops on a cause while serving does not exit: it goes to the same decision (park, or re-import within budget).
- [ ] Failing tests for the decision table (every row, the budget at its edge, a budget from a previous process read from `recovery.json`), then with real runs over the fixture: a run that stops on a planted cause parks and stays up; with re-import on, a second start re-imports (against a recorded chain, as `--import`'s tests do) and resumes; a restart after a clean stop resumes; an empty directory imports.
- [ ] Commit `feat(indexer): serve resumes, imports, parks or re-imports by itself`.

### Task 3: One process, one listener

**Files:** `serve_cmd.rs`, `bin/risex-indexer/src/serve.rs` (a `/livez` route; bind before the start decision; an `importing` and a `parked` state in the health verdict), `bin/risex-indexer/src/{status.rs,metrics.rs}`, `crates/risex-index` only if the builder needs a way to report its progress. Tests: `bin/risex-indexer/tests/serve_process.rs`, `tests/metrics.rs` (the name list gains the new metrics).

- [ ] The index builder runs on a named thread (`index-builder`) with `build_index` and a stop flag set at shutdown; its passes and failures are counted (`shred_indexer_index_passes_total`, `shred_indexer_index_failures_total`, `shred_indexer_index_covered_block`). A failure is logged and retried at the next pass; it never ends the run.
- [ ] The history service starts when `API__LISTEN` is set, after `<DATA__DIR>/log/index` exists (it opens the index read-only); until then its port answers `503 starting`.
- [ ] Shutdown order on SIGTERM: stop the live run (today's drain), then the builder's flag, then the API; the process exits within 90 s.
- [ ] Tests: `/livez` answers during an import and while parked; `/healthz` says `importing`, then `starting`, then `ok`; the builder thread indexes a segment sealed while serving; a builder failure is counted and the run goes on; SIGTERM in each phase ends cleanly and the next start resumes. The metric-name test and `scripts/check-metrics.sh` updated.
- [ ] Commit `feat(indexer): serve runs the builder and the history service beside the run`.

### Task 4: Image and compose

**Files:** `Dockerfile` (`ENTRYPOINT ["shred-indexer"]`, `CMD ["serve"]`, `EXPOSE 9090 8080`), `deploy/compose.yaml` (the indexer service becomes `serve` with environment variables; `restart: unless-stopped`, safe now that a stop parks; health check on `/healthz`, liveness by the process), `deploy/env/*.env` (the new names), `docs/operations.md` (a "Run it" section of five lines, the variable table, park and re-import, what to do when parked).

- [ ] `docker build`; `docker compose config`; `docker compose up` against mainnet from an empty volume: the import, catch-up, following, the builder's first pass, `/healthz` `ok`; `docker compose restart indexer`: it resumes, no import; a planted stop (a copy of a state with a corrupted market, or the existing planted-cause test harness): it parks and stays up. Record times.
- [ ] Commit `build: one command in the image and in compose`.

### Task 5: Helm values, prepared here

**Files:** create `deploy/helm/shred-indexer/` with a `Chart.yaml` and the templates it needs, following `helm-common-chart` v0.1.7 (the bridge's) where it fits and adding a StatefulSet template modelled on `apps/rise-replica/templates/replica-statefulset.yaml` (read only, in `/Users/tudo/repo/rise/argocd/aws/rise-538073092968/apps/`); `deploy/helm/shred-indexer/values.mainnet.yaml`; `deploy/helm/README.md`.

- StatefulSet, one replica, `volumeClaimTemplates` with `storageClassName: rise-standard-rwo` (gp3, Retain), `ReadWriteOnce`, size 500Gi (the log grows about 400 GB a year; state that in the values comment); never EFS.
- Pod: `terminationGracePeriodSeconds: 90`; a memory `emptyDir` for the feed when `FEED__PATH` is set; `startupProbe` on `/livez`; `livenessProbe` on `/livez`; `readinessProbe` on `/healthz` (a parked or importing pod is alive and not ready).
- Env in the bridge's style (`APP_ENV`, `RPC__HTTP_URL` pointing at the in-cluster RISE node service the bridge uses, `RPC__WS_URL`), `envFrom` an ExternalSecret only if a secret is needed (none today).
- `serviceMonitor` on port `metric` 9090, path `/metrics`, interval 10s, as the bridge.
- The ECR image name in the bridge's form, the tag left as a placeholder.
- [ ] `helm template` renders without error if `helm` is on this machine; otherwise say so and validate the YAML by parsing it in a test.
- [ ] The README lists the exact files to add to argocd (`apps/shred-indexer/...` and the entry in `addons/argo-cd-apps/values.mainnet.yaml` beside `rise-bridge`), for the owner to apply.
- [ ] Commit `build: a Helm chart and mainnet values for the service`.

### Task 6: Proof and write-up

**Files:** create `docs/audit/2026-11-one-command-service.md`.

- [ ] fmt, clippy `-D warnings`, nextest, doc tests, doc build with warnings as errors, bench build, `check-loc.sh`, `check-file-length.sh`, `check-metrics.sh`, the commit check; `alloc-count` and `risex-audit shadow` against `origin/main` unchanged.
- [ ] The live loop with the builder and the history service in the same process against `run` alone, 20 minutes each in the same hour on the public endpoint: `shred_to_applied` p50 / p99 of both. If the in-process builder costs the loop more than the noise between two control runs, record it and set `INDEX__ENABLED` default to false with a note to run the builder as a second container.
- [ ] Write-up: the variables; the start table; park and re-import with their tests; the measured import, restart and shutdown times; the loop's cost of the in-process builder; what is prepared for argocd and not applied; what was not run.
- [ ] Fresh-context whole-branch review with the Review Focus list, then its fixes.
- [ ] Commit `docs(audit): one command to run the service, and what it does on its own`.

## Expected gain

Devops sets `APP_ENV` and two URLs, gives the pod one volume, and never runs a command by hand again except to look at a parked pod. Restarts resume; an empty volume imports in about a minute on the in-cluster node; a stop on a cause is visible, safe, and (where allowed) repaired.
