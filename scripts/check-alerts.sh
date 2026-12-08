#!/usr/bin/env bash
# Fails when the alert rules or the config that loads them do not parse, or the rules' unit tests do not pass.
#
#   scripts/check-alerts.sh               check and test deploy/prometheus/alerts.yml, and check its prometheus.yml
#   scripts/check-alerts.sh --self-test   the script's own cases, on a throwaway tree
#
# Runs `promtool check rules` on the rules, `promtool check config` on compose's prometheus.yml and `promtool test rules`
# on deploy/prometheus/alerts.test.yml, with the promtool of the Prometheus image compose runs (read from
# deploy/compose.yaml, so the rules are checked by the version that loads them), offline: `docker run --network none`.
# The image is pulled when the machine has not got it (CI does).
# The config check is what refuses a `rule_files` entry that names no file: Prometheus starts without a word and loads no
# rule then. The directory is mounted as compose mounts it, and the config names the rules relative to itself.
# check-metrics.sh reads the metric names in the rules; this reads their PromQL and their timings. The scenarios pin the
# window edges of that version: another can differ by one sample at an edge (from 3.0 a range selector leaves out the
# sample at its start), and the cluster's Prometheus that loads the rules under helm is not pinned by this repository.
#
# `promtool test rules` compares an alert's annotations exactly, so the tests run on a copy of the rules with the
# annotations removed: the tests pin each rule's expression, window and `for:`, not the words of its summary.
set -euo pipefail

# The throwaway directories this run made, removed at any exit (a failed copy under `set -e` included).
scratch=()
cleanup() { [[ ${#scratch[@]} -eq 0 ]] || rm -rf "${scratch[@]}"; }
trap cleanup EXIT
# Makes a throwaway directory and says it in $REPLY (not by output: a subshell would lose the record).
new_scratch() {
    REPLY=$(mktemp -d)
    scratch+=("$REPLY")
}

# The image compose pins.
image() {
    local found
    found=$(grep -oE 'prom/prometheus:v[0-9][0-9.]*' "$1/deploy/compose.yaml" | head -n 1) || true
    [[ -n $found ]] || { echo "check-alerts: no prom/prometheus image in $1/deploy/compose.yaml" >&2; return 1; }
    echo "$found"
}

# `annotations:` and what is indented under it, removed from the rules on stdin.
strip_annotations() {
    awk '
        skipping { match($0, /^ */); if (RLENGTH > indent && $0 !~ /^ *$/) next; skipping = 0 }
        /^ *annotations:[ ]*$/ { match($0, /^ */); indent = RLENGTH; skipping = 1; next }
        { print }
    '
}

# Checks the tree at $1: all three promtool runs always happen, so one failure does not hide another.
check() {
    local root=$1 dir tmp status=0 pinned
    dir=$root/deploy/prometheus
    command -v docker >/dev/null || { echo "check-alerts: docker is needed to run the pinned promtool" >&2; return 1; }
    pinned=$(image "$root") || return 1
    [[ -f $dir/alerts.yml && -f $dir/alerts.test.yml && -f $dir/prometheus.yml ]] || {
        echo "check-alerts: $dir/alerts.yml, alerts.test.yml or prometheus.yml is missing" >&2
        return 1
    }
    promtool() { # <directory mounted at /w> <promtool arguments>
        local mounted=$1
        shift
        docker run --rm --network none -v "$mounted:/w:ro" --entrypoint promtool "$pinned" "$@"
    }

    promtool "$dir" check rules /w/alerts.yml || { echo "check-alerts: promtool check rules failed" >&2; status=1; }
    promtool "$dir" check config /w/prometheus.yml || { echo "check-alerts: promtool check config failed" >&2; status=1; }

    new_scratch
    tmp=$REPLY
    strip_annotations <"$dir/alerts.yml" >"$tmp/alerts.yml"
    cp "$dir/alerts.test.yml" "$tmp/alerts.test.yml"
    # The container's user is not this one.
    chmod -R a+rX "$tmp"
    promtool "$tmp" test rules /w/alerts.test.yml || { echo "check-alerts: promtool test rules failed" >&2; status=1; }

    [[ $status -eq 0 ]] && echo "check-alerts: the rules and their config parse and every scenario passes ($pinned)"
    return "$status"
}

self_test() {
    local dir failed=0 got here
    here=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
    new_scratch
    dir=$REPLY
    mkdir -p "$dir/deploy/prometheus"
    cp "$here/deploy/compose.yaml" "$dir/deploy/compose.yaml"
    cp "$here/deploy/prometheus/prometheus.yml" "$dir/deploy/prometheus/prometheus.yml"
    local rules=$dir/deploy/prometheus/alerts.yml tests=$dir/deploy/prometheus/alerts.test.yml
    write_rules() { # <expr>
        printf 'groups:\n  - name: t\n    rules:\n      - alert: Up\n        expr: %s\n        for: 2m\n        annotations:\n          summary: "words"\n' "$1" >"$rules"
    }
    write_tests() { # <the alert at 5m: a list item, or []>
        printf 'rule_files:\n  - alerts.yml\nevaluation_interval: 1m\ntests:\n  - interval: 1m\n    input_series:\n      - series: '"'"'x{job="j"}'"'"'\n        values: '"'"'1x10'"'"'\n    alert_rule_test:\n      - eval_time: 5m\n        alertname: Up\n        exp_alerts: %s\n' "$1" >"$tests"
    }
    expect() { # <want ok|bad> <label>
        if check "$dir" >"$dir/out.txt" 2>&1; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then
            echo "self-test: ${2}: wanted ${1}, got ${got}" >&2
            cat "$dir/out.txt" >&2
            failed=1
        fi
    }
    write_rules 'x > 0'
    write_tests '[{exp_labels: {job: j}}]'
    expect ok "a rule that fires as the test says, with annotations the test does not list"
    write_rules 'x > 0 and (x < 2'
    expect bad "an expression that does not parse"
    write_rules 'x > 5'
    expect bad "a scenario that expects an alert the rule does not raise"
    write_rules 'x > 0'
    write_tests '[]'
    expect bad "a scenario that expects no alert from a rule that raises one"
    write_tests '[{exp_labels: {job: j}}]'
    printf 'rule_files:\n  - missing.yml\n' >"$dir/deploy/prometheus/prometheus.yml"
    expect bad "a config that names a rule file that is not there"
    cp "$here/deploy/prometheus/prometheus.yml" "$dir/deploy/prometheus/prometheus.yml"
    rm "$tests"
    expect bad "no test file"
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

if [[ ${1:-} == --self-test ]]; then
    self_test
else
    check "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fi
