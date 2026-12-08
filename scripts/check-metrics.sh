#!/usr/bin/env bash
# Fails when the dashboard or the alert rules name a metric the service does not expose.
#
#   scripts/check-metrics.sh               check the repository
#   scripts/check-metrics.sh --self-test   the script's own cases, on a throwaway tree
#
# The metrics the service exposes are the table in bin/risex-indexer/tests/metrics.rs (a test keeps it equal
# to what `render` writes, the dapp's four gauges by the names the glue lists). Every `shred_indexer_*` name in
# deploy/prometheus/alerts.yml and in deploy/grafana/dashboards must be one of them, or a histogram's `_bucket`, `_sum`
# or `_count`. Every other file that names a metric is not read, whichever it is (alerts.test.yml, deploy/helm/README.md,
# docs/operations.md and docs/architecture.md among them). Metrics of Prometheus itself (`up`) are not the service's and
# are not checked. No name found in those two is an error too: the files moved, or the check reads nothing.
set -euo pipefail

# Checks the tree at $1.
check() {
    local root=$1 known used status=0
    # Whitespace removed first: rustfmt may break a table row over lines.
    known=$(tr -d ' \n' <"$root/bin/risex-indexer/tests/metrics.rs" | grep -oE '\("shred_indexer_[a-z_]+","(counter|gauge|histogram)",?\)' | sed -E 's/^\(//; s/,?\)$//' | sort -u) || true
    [[ -n $known ]] || { echo "check-metrics: no metric names found in the test table" >&2; return 1; }

    # Both inputs: grep still prints the names of the one it can read when the other is gone.
    [[ -f $root/deploy/prometheus/alerts.yml && -d $root/deploy/grafana/dashboards ]] || { echo "check-metrics: deploy/prometheus/alerts.yml or deploy/grafana/dashboards is missing" >&2; return 1; }
    used=$(grep -rhoE 'shred_indexer_[a-z_]+' "$root/deploy/prometheus/alerts.yml" "$root/deploy/grafana/dashboards" | sort -u) || true
    [[ -n $used ]] || { echo "check-metrics: the alert rules and the dashboards name no shred_indexer_ metric: they moved" >&2; return 1; }

    while IFS= read -r name; do
        local base=${name%_bucket}
        base=${base%_sum}
        base=${base%_count}
        if grep -q "^\"$name\"," <<<"$known"; then continue; fi
        if [[ $base != "$name" ]] && grep -q "^\"$base\",\"histogram\"" <<<"$known"; then continue; fi
        echo "check-metrics: the alert rules or the dashboards name $name, which the service does not expose" >&2
        status=1
    done <<<"$used"
    [[ $status -eq 0 ]] && echo "check-metrics: every metric the alert rules and the dashboards name exists"
    return "$status"
}

self_test() {
    local dir failed=0 got
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    mkdir -p "$dir/bin/risex-indexer/tests" "$dir/deploy/prometheus" "$dir/deploy/grafana/dashboards"
    printf '("shred_indexer_a", "counter"),\n("shred_indexer_lag", "histogram"),\n' >"$dir/bin/risex-indexer/tests/metrics.rs"
    expect() { # <want ok|bad> <label>
        if check "$dir" >"$dir/out.txt" 2>&1; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; failed=1; fi
    }
    expect bad "no deploy files"
    echo 'expr: rate(shred_indexer_a[1m]) + shred_indexer_lag_bucket' >"$dir/deploy/prometheus/alerts.yml"
    echo '{}' >"$dir/deploy/grafana/dashboards/d.json"
    expect ok "known names and a histogram's bucket"
    echo 'expr: shred_indexer_gone' >>"$dir/deploy/prometheus/alerts.yml"
    expect bad "a name the service does not expose"
    echo 'expr: up' >"$dir/deploy/prometheus/alerts.yml"
    expect bad "no shred_indexer_ name at all"
    echo 'expr: shred_indexer_a' >"$dir/deploy/prometheus/alerts.yml"
    expect ok "restored"
    mv "$dir/deploy/prometheus/alerts.yml" "$dir/alerts.bak"
    echo '{"expr": "shred_indexer_a"}' >"$dir/deploy/grafana/dashboards/d.json"
    expect bad "the alert rules gone, the dashboards present"
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

if [[ ${1:-} == --self-test ]]; then
    self_test
else
    check "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
