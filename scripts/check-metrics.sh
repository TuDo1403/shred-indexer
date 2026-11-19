#!/usr/bin/env bash
# Fails when the dashboard or the alert rules name a metric the service does not expose.
#
#   scripts/check-metrics.sh
#
# The metrics the service exposes are the table in bin/risex-indexer/tests/metrics.rs (a test keeps it equal
# to what `render` writes). Every `shred_indexer_*` name in deploy/ must be one of them, or a histogram's
# `_bucket`, `_sum` or `_count`. Metrics of Prometheus itself (`up`) are not the service's and are not checked.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

# Whitespace removed first: rustfmt may break a table row over lines.
known=$(tr -d ' \n' <bin/risex-indexer/tests/metrics.rs | grep -oE '\("shred_indexer_[a-z_]+","(counter|gauge|histogram)",?\)' | sed -E 's/^\(//; s/,?\)$//' | sort -u)
[[ -n $known ]] || { echo "check-metrics: no metric names found in the test table" >&2; exit 1; }

status=0
while IFS= read -r used; do
    base=${used%_bucket}; base=${base%_sum}; base=${base%_count}
    if grep -q "^\"$used\"," <<<"$known"; then continue; fi
    if [[ $base != "$used" ]] && grep -q "^\"$base\",\"histogram\"" <<<"$known"; then continue; fi
    echo "check-metrics: deploy/ names $used, which the service does not expose" >&2
    status=1
done < <(grep -rhoE 'shred_indexer_[a-z_]+' deploy/prometheus/alerts.yml deploy/grafana/dashboards | sort -u)
[[ $status -eq 0 ]] && echo "check-metrics: every metric named in deploy/ exists"
exit $status
