#!/usr/bin/env bash
# The live comparison of two builds of the indexer by a fixed protocol (docs/benchmarking.md).
#
#   scripts/live-compare.sh --base <binary> --head <binary> --config <toml> --roots <toml> --layout <json> \
#       --ws <url> --rpc <url> --archive <url> --seconds 1200 --rounds 3 --out <dir> [--force] [--audit <binary>] [--base-audit <binary>] \
#       [-- <extra flags for `shred-indexer run`>]
#   scripts/live-compare.sh --summarise <dir>   the table and the verdict of the rounds already in <dir>
#   scripts/live-compare.sh --self-test         the summary and validity logic, on canned reports
#
# Per round: one fresh `risex-audit bootstrap` (the --audit binary, default the head's), then four processes at
# once from that snapshot (base, base, head, head; the launch order rotated from round to round), each in
# <dir>/round-N/<label>/ with its report
# (`report.json`) and exit code (`exit`). Base against base and head against head are the control pairs: how
# far two runs of one binary differ in this hour on this link.
# --base-audit: the audit binary of the base build, default the --audit binary. When it is another one (the
# base was built before a state-revision bump and cannot read the head's snapshot) the round bootstraps again
# with it at the same block, and the base runs start from that snapshot (<dir>/round-N/snapshots.txt says which).
# Before rounds 2.. the script waits up to 30 minutes for the load its own four processes left to fall.
set -euo pipefail

readonly METRICS='shred_to_applied shred_to_detected shred_to_verdict publish check'

# The four runs of a round as one JSON array: label, exit code and report (null when it did not parse).
round_json() {
    local run label code
    for run in "$1"/*/; do
        [[ -f ${run}report.json || -f ${run}exit ]] || continue
        label=$(basename "$run")
        code=$(cat "${run}exit" 2>/dev/null || echo 1)
        # An empty or broken report is a run with no report, not a run that is left out.
        jq -nc --arg label "$label" --arg exit "$code" \
            '(try input catch null) as $r | {label: $label, exit: ($exit | tonumber), report: $r}' \
            "${run}report.json" 2>/dev/null || jq -nc --arg label "$label" --arg exit "$code" '{label: $label, exit: ($exit | tonumber), report: null}'
    done | jq -s .
}

# One round's lines, from its runs: the table, why it is invalid if it is, and the verdict per metric and
# percentile as `verdict <metric> <percentile> <lower|higher|none>`. A difference needs the head to differ
# from the base by more than twice the larger control-pair difference and by at least one histogram bucket
# (the histogram has 8 sub-buckets per power of two: from 8 us a bucket is 2^(floor(log2 v) - 3)).
summarise_round() {
    jq -r --arg metrics "$METRICS" '
        def report: .report // {};
        def stat($m): if $m == "shred_to_applied" then report.latency[$m] else report.monitor[$m] end // {};
        def bucket($v): if $v < 8 then 1 else pow(2; ($v | log2 | floor) - 3) end;
        def of($label): map(select(.label | startswith($label)));
        . as $runs
        | if ($runs | length) == 0 then "INVALID: no runs (a round left by an aborted bootstrap)" else
          ([$runs[] | select(.exit != 0) | "\(.label) exited \(.exit)"]
           + [$runs[] | select(report.states_equal != true) | "\(.label) states_equal is not true"]
           + [$runs[] | . as $r | [report.monitor.queue_overflows, report.monitor.shard_overflows, report.reducer_errors,
                                   report.pending_errors, report.fetch_errors, report.snapshot_failures]
                | map(. // 0) | select(any(. > 0)) | "\($r.label) has an overflow or error counter above 0"]
           # A metric a build does not report would read as 0 us and look like a gain: the round is not one.
           + [$runs[] | select(.report != null) | . as $r | $metrics | split(" ")[] | . as $m
              | select(($r | (stat($m).count // 0)) == 0) | "\($r.label) reports no \($m)"]
           + ([$runs[] | stat("shred_to_verdict").count // stat("shred_to_applied").count // 0] as $n
              | if ($n | min) == 0 or (($n | max) - ($n | min)) / ($n | min) > 0.05
                then ["sample counts differ by more than 5 %: \($n)"] else [] end)) as $why
        | (if ($why | length) == 0 then "valid" else "INVALID: " + ($why | join("; ")) end),
          ($metrics | split(" ")[] | . as $m
           | "\($m)  " + ([("p50_us", "p90_us", "p99_us") as $p
               | "\($p | rtrimstr("_us")) " + ([$runs[] | stat($m)[$p] // 0 | tostring] | join(" "))] | join("  |  "))
             + "  (count " + ([$runs[] | stat($m).count // 0 | tostring] | join(" ")) + ")"),
          "flushes " + ([$runs[] | report.monitor.flushes // 0 | tostring] | join(" ")),
          ($metrics | split(" ")[] | . as $m | ("p50_us", "p90_us", "p99_us") as $p
           | ([$runs | of("base")[] | stat($m)[$p] // 0]) as $b | ([$runs | of("head")[] | stat($m)[$p] // 0]) as $h
           | (([($b[0] - $b[1]) | fabs, ($h[0] - $h[1]) | fabs] | max)) as $control
           | ((($h | add) / ($h | length)) - (($b | add) / ($b | length))) as $delta
           | (($b | add) / ($b | length)) as $mean
           | "verdict \($m) \($p | rtrimstr("_us")) " + (if ($delta | fabs) > 2 * $control and ($delta | fabs) >= bucket($mean)
                                                     then (if $delta < 0 then "lower" else "higher" end) else "none" end))
        end
    '
}

# Every round in <dir>: its table, and per metric and percentile what the valid rounds agree on.
summarise() {
    local dir=$1 round lines verdicts="" valid=0
    for round in "$dir"/round-*/; do
        [[ -d $round ]] || continue
        lines=$(round_json "$round" | summarise_round)
        echo "== $(basename "$round"): launch order $(cat "${round}order" 2>/dev/null || echo unknown)"
        grep -v '^verdict ' <<<"$lines"
        if [[ $(head -n 1 <<<"$lines") == valid ]]; then
            valid=$((valid + 1))
            verdicts+=$(grep '^verdict ' <<<"$lines")$'\n'
        fi
    done
    echo "== verdict over ${valid} valid round(s)"
    if ((valid == 0)); then
        echo "no valid round: nothing can be said"
        return 0
    fi
    local metric p
    for metric in $METRICS; do
        for p in p50 p90 p99; do
            # One direction in every valid round, or no difference shown.
            local seen
            seen=$(grep "^verdict ${metric} ${p} " <<<"$verdicts" | cut -d' ' -f4 | sort | uniq -c | paste -sd' ' -)
            if [[ $(grep -c "^verdict ${metric} ${p} " <<<"$verdicts") == "$valid" ]] &&
                (($(grep "^verdict ${metric} ${p} " <<<"$verdicts" | cut -d' ' -f4 | sort -u | wc -l) == 1)) &&
                ! grep -q "^verdict ${metric} ${p} none" <<<"$verdicts"; then
                echo "${metric} ${p}: head is $(grep "^verdict ${metric} ${p} " <<<"$verdicts" | cut -d' ' -f4 | head -n 1) in every valid round"
            else
                echo "${metric} ${p}: no difference shown (${seen})"
            fi
        done
    done
}

self_test() {
    local dir failed=0
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN

    # <round dir> <label> <exit> <states_equal> <p50> <p90> <p99> <samples>: one canned run.
    mk() {
        mkdir -p "$1/$2"
        echo "$3" >"$1/$2/exit"
        jq -n --argjson eq "$4" --argjson p50 "$5" --argjson p90 "$6" --argjson p99 "$7" --argjson n "$8" '
            {states_equal: $eq, reducer_errors: 0, pending_errors: 0, fetch_errors: 0, snapshot_failures: 0,
             latency: {shred_to_applied: {count: $n, p50_us: $p50, p90_us: $p90, p99_us: $p99}},
             monitor: {queue_overflows: 0, shard_overflows: 0, flushes: $n,
                       shred_to_detected: {count: $n, p50_us: $p50, p90_us: $p90, p99_us: $p99},
                       publish: {count: $n, p50_us: $p50, p90_us: $p90, p99_us: $p99},
                       check: {count: $n, p50_us: $p50, p90_us: $p90, p99_us: $p99},
                       shred_to_verdict: {count: $n, p50_us: $p50, p90_us: $p90, p99_us: $p99}}}' >"$1/$2/report.json"
    }
    # <dir> <expectation>: grep the summary.
    expect() {
        local text
        text=$(summarise "$1")
        if ! grep -q -- "$2" <<<"$text"; then
            echo "self-test: $3: no line matching '$2' in:" >&2
            echo "$text" >&2
            failed=1
        fi
    }

    # Equal pairs: nothing shown.
    mk "$dir/equal/round-1" base1 0 true 100 200 400 1000
    mk "$dir/equal/round-1" base2 0 true 100 200 400 1000
    mk "$dir/equal/round-1" head1 0 true 100 200 400 1000
    mk "$dir/equal/round-1" head2 0 true 100 200 400 1000
    expect "$dir/equal" '^shred_to_verdict p50: no difference shown' "equal pairs"

    # A head 20 us lower at the median than a control pair that agrees: a difference, at p50 only.
    mk "$dir/lower/round-1" base1 0 true 100 200 400 1000
    mk "$dir/lower/round-1" base2 0 true 100 200 400 1000
    mk "$dir/lower/round-1" head1 0 true 80 200 400 1000
    mk "$dir/lower/round-1" head2 0 true 80 200 400 1000
    expect "$dir/lower" '^shred_to_verdict p50: head is lower in every valid round' "a head 20 us lower"
    expect "$dir/lower" '^shred_to_verdict p90: no difference shown' "p90 is level"

    # The same 20 us under a control pair that itself differs by 15: not more than twice, nothing shown.
    mk "$dir/noisy/round-1" base1 0 true 100 200 400 1000
    mk "$dir/noisy/round-1" base2 0 true 115 200 400 1000
    mk "$dir/noisy/round-1" head1 0 true 88 200 400 1000
    mk "$dir/noisy/round-1" head2 0 true 88 200 400 1000
    expect "$dir/noisy" '^shred_to_verdict p50: no difference shown' "a head inside the control spread"

    # One run with unequal states, or a run that exited non-zero, or counts 10 % apart: the round is invalid.
    mk "$dir/bad/round-1" base1 0 true 100 200 400 1000
    mk "$dir/bad/round-1" base2 0 true 100 200 400 1000
    mk "$dir/bad/round-1" head1 0 false 80 200 400 1000
    mk "$dir/bad/round-1" head2 0 true 80 200 400 1000
    expect "$dir/bad" 'INVALID: head1 states_equal is not true' "states_equal false"
    expect "$dir/bad" 'no valid round' "no valid round to decide on"
    mk "$dir/exit/round-1" base1 0 true 100 200 400 1000
    mk "$dir/exit/round-1" base2 1 true 100 200 400 1000
    mk "$dir/exit/round-1" head1 0 true 100 200 400 1000
    mk "$dir/exit/round-1" head2 0 true 100 200 400 1000
    expect "$dir/exit" 'INVALID: base2 exited 1' "a non-zero exit"
    mk "$dir/count/round-1" base1 0 true 100 200 400 1000
    mk "$dir/count/round-1" base2 0 true 100 200 400 1000
    mk "$dir/count/round-1" head1 0 true 100 200 400 1100
    mk "$dir/count/round-1" head2 0 true 100 200 400 1000
    expect "$dir/count" 'INVALID: sample counts differ by more than 5 %' "counts 10 % apart"

    # A crashed binary that wrote no report: the round is invalid, not a crash of the summary.
    mk "$dir/empty/round-1" base1 0 true 100 200 400 1000
    mk "$dir/empty/round-1" base2 0 true 100 200 400 1000
    mk "$dir/empty/round-1" head1 0 true 100 200 400 1000
    mk "$dir/empty/round-1" head2 1 true 100 200 400 1000
    : >"$dir/empty/round-1/head2/report.json"
    expect "$dir/empty" 'INVALID: head2 exited 1' "an empty report"

    # A build whose report lacks a metric reads 0 us at every percentile: the round is invalid, not a gain.
    for label in base1 base2 head1 head2; do mk "$dir/missing/round-1" $label 0 true 100 200 400 1000; done
    jq 'del(.monitor.publish)' "$dir/missing/round-1/head1/report.json" >"$dir/missing/x" && mv "$dir/missing/x" "$dir/missing/round-1/head1/report.json"
    jq 'del(.monitor.publish)' "$dir/missing/round-1/head2/report.json" >"$dir/missing/x" && mv "$dir/missing/x" "$dir/missing/round-1/head2/report.json"
    expect "$dir/missing" 'INVALID: head1 reports no publish' "a metric missing from the head's report"
    expect "$dir/missing" 'no valid round' "the missing metric is not a verdict"

    # A round with no runs (an aborted bootstrap) is invalid and does not hide the other rounds.
    mkdir -p "$dir/norun/round-1"
    for label in base1 base2 head1 head2; do mk "$dir/norun/round-2" $label 0 true 100 200 400 1000; done
    expect "$dir/norun" '^INVALID: no runs' "a round with no runs"
    expect "$dir/norun" 'verdict over 1 valid round' "the other round is still summarised"

    # A difference in two valid rounds and none in a third is not shown.
    cp -r "$dir/lower/round-1" "$dir/lower/round-2"
    mk "$dir/lower/round-3" base1 0 true 100 200 400 1000
    mk "$dir/lower/round-3" base2 0 true 100 200 400 1000
    mk "$dir/lower/round-3" head1 0 true 100 200 400 1000
    mk "$dir/lower/round-3" head2 0 true 100 200 400 1000
    expect "$dir/lower" '^shred_to_verdict p50: no difference shown' "a difference in two rounds of three"

    # The wait between rounds: quiet at once, quiet after two polls, and never quiet within the limit.
    polls=0
    check_after_two() { polls=$((polls + 1)); ((polls > 2)); }
    check_never() { return 1; }
    check_now() { return 0; }
    settle check_now 0 0 >/dev/null || { echo "self-test: settle: a quiet machine must pass at once" >&2; failed=1; }
    settle check_never 0 0 >/dev/null && { echo "self-test: settle: limit 0 must refuse at once" >&2; failed=1; }
    settle check_after_two 10 0 >/dev/null || { echo "self-test: settle: quiet after two polls must pass" >&2; failed=1; }
    ((polls == 3)) || { echo "self-test: settle: expected 3 checks, got ${polls}" >&2; failed=1; }
    settle check_never 2 1 >/dev/null && { echo "self-test: settle: never quiet must give up" >&2; failed=1; }

    # One bootstrap per side: with one audit binary there is one snapshot, with two the base has its own at the
    # same block. The fake audit binaries write their name and the block they were given into the snapshot.
    printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do case $1 in --out) o=$2;; --block) b=$2;; esac; shift; done\necho "head $b" >"$o"\n' >"$dir/audit-head"
    printf '#!/bin/sh\nwhile [ $# -gt 0 ]; do case $1 in --out) o=$2;; --block) b=$2;; esac; shift; done\necho "base $b" >"$o"\n' >"$dir/audit-base"
    chmod +x "$dir/audit-head" "$dir/audit-base"
    config=c roots=r layout=l archive=a
    mkdir -p "$dir/same" "$dir/split"
    bootstrap_sides "$dir/same" 77 "$dir/audit-head" "$dir/audit-head"
    [[ $(cat "$dir/same/start.snap") == "head 77" && ! -e "$dir/same/base.snap" && $(snapshot_of "$dir/same" base1) == start.snap ]] ||
        { echo "self-test: bootstrap_sides: one audit binary must give one snapshot" >&2; failed=1; }
    bootstrap_sides "$dir/split" 77 "$dir/audit-head" "$dir/audit-base"
    [[ $(cat "$dir/split/start.snap") == "head 77" && $(cat "$dir/split/base.snap") == "base 77" &&
        $(snapshot_of "$dir/split" base2) == base.snap && $(snapshot_of "$dir/split" head1) == start.snap ]] ||
        { echo "self-test: bootstrap_sides: two audit binaries must give a base snapshot at the same block" >&2; failed=1; }
    grep -q 'block 77' "$dir/split/snapshots.txt" || { echo "self-test: snapshots.txt must name the block" >&2; failed=1; }

    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

# One check of the machine and the link: the load of the last minute and the time of one `eth_blockNumber`.
# Returns 1 when either is over its limit.
quiet_check() {
    local load took
    load=$(uptime | grep -oE 'load averages?: [0-9.,]+' | grep -oE '[0-9.]+' | head -n 1)
    took=$(curl -s -o /dev/null -w '%{time_total}' -X POST -H 'content-type: application/json' \
        --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' "$rpc")
    echo "load ${load}, eth_blockNumber ${took} s"
    ! awk "BEGIN { exit !(${load} > 3 || ${took} > 0.3) }"
}

# <check> <limit s> <interval s>: runs the check until it passes, for at most <limit> seconds, logging each wait.
# Returns 1 when it never passed. A limit of 0 is one check and no wait.
settle() {
    local check=$1 limit=$2 interval=$3 waited=0
    until "$check"; do
        if ((waited >= limit)); then return 1; fi
        echo "waiting for a quiet machine: ${waited} s of ${limit} s"
        sleep "$interval"
        waited=$((waited + interval))
    done
    ((waited == 0)) || echo "quiet after ${waited} s"
}

# <round dir> <block> <head audit> <base audit>: the head's snapshot at <block>, and when the base's audit
# binary is another one (a base built before a state revision cannot read the head's snapshot), the base's own
# snapshot at that same block. Which snapshot each run uses is written to <round dir>/snapshots.txt.
bootstrap_sides() {
    local dir=$1 block=$2 head_audit=$3 base_audit=$4
    "$head_audit" bootstrap --config "$config" --roots "$roots" --layout "$layout" --rpc "$archive" \
        --block "$block" --out "$dir/start.snap" >"$dir/bootstrap.json"
    echo "block ${block}: head runs start from start.snap (${head_audit})" >"$dir/snapshots.txt"
    if [[ $base_audit == "$head_audit" ]]; then
        echo "block ${block}: base runs start from start.snap (${base_audit})" >>"$dir/snapshots.txt"
    else
        "$base_audit" bootstrap --config "$config" --roots "$roots" --layout "$layout" --rpc "$archive" \
            --block "$block" --out "$dir/base.snap" >"$dir/bootstrap-base.json"
        echo "block ${block}: base runs start from base.snap (${base_audit})" >>"$dir/snapshots.txt"
    fi
}

# <round dir> <label>: the snapshot file name of that run.
snapshot_of() {
    if [[ $2 == base* && -f $1/base.snap ]]; then echo base.snap; else echo start.snap; fi
}

run_rounds() {
    local rounds=$1 seconds=$2 round i label run dir block bin
    for ((round = 1; round <= rounds; round++)); do
        dir=$out/round-$round
        mkdir -p "$dir"
        # The first round refuses at once; after one, the script's own four processes keep the load up for a
        # while, so the later rounds wait for it to fall, for up to 30 minutes.
        local limit=0
        ((round > 1)) && limit=1800
        # A pipe, not a process substitution: the script may exit 3 below, and the log must be complete by then.
        if ! settle quiet_check "$limit" 30 | tee -a "$dir/wait.txt"; then
            if [[ $force == 1 ]]; then
                echo "FORCED: round ${round} not quiet after ${limit} s; last check: $(grep '^load' "$dir/wait.txt" | tail -n 1)" >>"$out/forced.txt"
            else
                echo "refusing to start: the machine or the link is not quiet (use --force to run anyway; it is recorded)" >&2
                exit 3
            fi
        fi
        block=$(($(curl -s -X POST -H 'content-type: application/json' \
            --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}' "$rpc" | jq -r .result) - 30))
        bootstrap_sides "$dir" "$block" "$audit" "$base_audit"
        cat "$dir/snapshots.txt"
        # The launch order rotates by one each round, so that no binary always starts first.
        local order=(base1 base2 head1 head2)
        for ((i = 0; i < 4; i++)); do echo -n "${order[$(((i + round - 1) % 4))]} "; done >"$dir/order"
        for ((i = 0; i < 4; i++)); do
            label=${order[$(((i + round - 1) % 4))]}
            run=$dir/$label
            mkdir -p "$run"
            bin=$base
            [[ $label == head* ]] && bin=$head
            (
                set +e
                "$bin" run --config "$config" --snapshot "$dir/$(snapshot_of "$dir" "$label")" --ws "$ws" --rpc "$rpc" \
                    --seconds "$seconds" --out-snapshot "$run/end.snap" --out "$run" --monitor --shards 2 \
                    ${extra[@]+"${extra[@]}"} >"$run/report.json" 2>"$run/stderr.log"
                echo $? >"$run/exit"
            ) &
        done
        wait
        echo "round ${round} done: load $(uptime | grep -oE 'load averages?: [0-9.,]+')"
    done
    summarise "$out" | tee "$out/summary.txt"
}

case ${1:-} in
--self-test) self_test ;;
--summarise) summarise "${2:?directory}" ;;
"")
    echo "usage: $0 --base <bin> --head <bin> --config <toml> --roots <toml> --layout <json> --ws <url> --rpc <url> --archive <url> [--seconds 1200] [--rounds 3] --out <dir> [--force] [--audit <bin>] [--base-audit <bin>] [-- <run flags>] | --summarise <dir> | --self-test" >&2
    exit 2
    ;;
*)
    seconds=1200 rounds=3 force=0 extra=()
    while (($#)); do
        case $1 in
        --base) base=$2; shift 2 ;;
        --head) head=$2; shift 2 ;;
        --config) config=$2; shift 2 ;;
        --roots) roots=$2; shift 2 ;;
        --layout) layout=$2; shift 2 ;;
        --ws) ws=$2; shift 2 ;;
        --rpc) rpc=$2; shift 2 ;;
        --archive) archive=$2; shift 2 ;;
        --seconds) seconds=$2; shift 2 ;;
        --rounds) rounds=$2; shift 2 ;;
        --out) out=$2; shift 2 ;;
        --audit) audit=$2; shift 2 ;;
        --base-audit) base_audit=$2; shift 2 ;;
        --force) force=1; shift ;;
        --) shift; extra=("$@"); break ;;
        *) echo "unknown argument $1" >&2; exit 2 ;;
        esac
    done
    : "${base:?--base}" "${head:?--head}" "${config:?--config}" "${roots:?--roots}" "${layout:?--layout}"
    : "${ws:?--ws}" "${rpc:?--rpc}" "${archive:?--archive}" "${out:?--out}"
    audit=${audit:-$(dirname "$head")/risex-audit}
    base_audit=${base_audit:-$audit}
    mkdir -p "$out"
    run_rounds "$rounds" "$seconds"
    ;;
esac
