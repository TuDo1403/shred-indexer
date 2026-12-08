# Helm chart for `shred-indexer serve`

A chart and the mainnet values for the indexer, prepared here and **not applied anywhere**: nothing was written to
the argocd repository. It follows the bridge (`apps/rise-bridge`, `helm-common-chart` v0.1.7) in how values and
`env` are written, and `apps/rise-replica` for the StatefulSet. The common chart has no StatefulSet template, so
this chart carries its own beside a copy of the common chart's `envvar_inject` helper and a ServiceMonitor modelled on
the common chart's.

What it deploys: one StatefulSet (one replica, never more: two processes on one `/data` are refused by a lock), one
volume of the class and size `storage.className` and `storage.size` give (gp3, Retain, `ReadWriteOnce`; never EFS), a
headless Service with the metrics port, the history port and the `index` container's port (`ports.metrics`, `ports.api`
and `indexSidecar.metricsPort`), a ServiceMonitor on the metrics port and the `index` container's (path and interval
from `serviceMonitor.endpoint`), and a second container, `index`, that builds the account index on the same volume
(`INDEX__ENABLED` is off by default: the in-process builder was not shown to leave the live loop alone). The `index`
container serves its own counters (`shred_indexer_index_*`, which `IndexFailing` and `IndexStalled` read) on
`indexSidecar.metricsPort`; the indexer publishes none while it is the container that builds. The port is the values
file's alone: the templates have no default for it, and with the sidecar on `helm template` fails with a message when a
values file leaves it out.
The data path is the values file's alone too: `DATA__DIR` in `env` is read by the indexer's volume mount, the `index`
container's, and its `--log` (`<DATA__DIR>/log`), so that the builder never waits for a log the indexer does not write
(`IndexStalled` pages that). The template fails with a message when `env` has no `DATA__DIR`.
The indexer's two ports and the metrics port's name are the values file's alone as well (`ports.metrics`, `ports.api`,
`ports.metricsName`): the Service, the container's ports and probes, the ServiceMonitor and the process's own
`LISTEN__METRICS` and `API__LISTEN` are rendered from them, so neither variable is written in `env`, and the template
fails with a message when one is missing.

| Probe | Path | Why |
|---|---|---|
| startup | `/livez` | the listener is bound before anything else |
| liveness | `/livez` | 200 whenever the process answers, also while importing or parked: a pod waiting for a person is not killed |
| readiness | `/healthz` | 503 while importing, parked or unhealthy: alive and not ready |

`terminationGracePeriodSeconds` must be longer than a stop takes (`docs/operations.md` section 2): SIGTERM ends the
process in every phase within that period. It, `storage.className` and `owner` are the values file's alone as well: the
templates have no default for any of them (a missing class would let the cluster's default, perhaps EFS, take the
volume), and `helm template` fails with a message when a values file leaves one out. The Service sets
`publishNotReadyAddresses` so that Prometheus scrapes the pod while it is importing or parked, which is when
`shred_indexer_parked` matters.

## What to add to argocd (for the owner to apply)

In `aws/rise-538073092968/apps/shred-indexer/`, copied from `deploy/helm/shred-indexer/`:

```
Chart.yaml
values.mainnet.yaml
templates/_helpers.tpl
templates/service.yaml
templates/servicemonitor.yaml
templates/statefulset.yaml
```

In `aws/rise-538073092968/addons/argo-cd-apps/values.mainnet.yaml`, beside `rise-bridge`:

```yaml
  # shred-indexer
  - name: shred-indexer
    namespace: risex-indexer
    releaseName: shred-indexer
    autosync: false        # a StatefulSet with a volume: sync by hand until it has run a while
    disableSelfHeal: true
    valueFiles:
      - values.mainnet.yaml
```

Also, outside argocd and for the owner: an ECR repository `risechain/shred-indexer` and a build that pushes the
image (`docker build -t ... .` from this repository's root; the tag goes in `imageVersion`, now `CHANGE-ME`); the
namespace `risex-indexer` if the ApplicationSet does not create it; and the alert rules of
`deploy/prometheus/alerts.yml` as a `PrometheusRule` (their `job="shred-indexer"` is the ServiceMonitor's job, which
is the Service's name).

## To check before the first sync

- `RPC__WS_URL` points at the same node as the bridge's HTTP URL, port 8546 (`apps/rise-ec2-nodes/values.yaml`).
  That the replica serves the `shreds` subscription is assumed, not checked: if it does not, point it at a node that
  does.
- `RPC__HTTP_URL` must serve storage at its newest block: an empty volume imports from it (about 70 s on an archive
  node, under four minutes on the public endpoint).
- `resources` are placeholders; set them from what the pod uses.
- The `feed` is off (no reader in the cluster); `feed.enabled: true` adds a memory `emptyDir` at `/feed` and
  `FEED__PATH`.
- Disk: the event log grows about 400 GB a year (`docs/operations.md` section 12). A gp3 volume can be grown in
  place.

Rendered and linted here with `helm lint` and `helm template` (helm is on this machine); not installed on a cluster.
