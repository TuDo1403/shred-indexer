#!/usr/bin/env bash
# The speed gate: compares the counts of the head with those of the merge base, one row per case.
#
#   scripts/check-gate.sh [--thresholds <file>] <base.json> <head.json> <commit-range>
#   scripts/check-gate.sh --self-test
#
# <base.json> and <head.json> are the output of `scripts/gate-run.sh`. A case FAILS when
#   - its instructions rise by more than max(floor, factor x its measured spread);
#   - its allocations rise at all, when its count is stable, or by more than its slack when it is not;
#   - its bytes rise by more than the bytes limit;
#   - it is in the base and not in the head.
# It warns when the instructions rise by more than a quarter of the failing bound. A commit in the range
# with the trailer `Perf-Accepted: <case> <reason>` lifts that case, and only that case. A case only in the
# head is reported and passes; a null instruction count (no Valgrind here) is skipped.
#
# The thresholds file (`scripts/gate-thresholds.json`) holds the floor, the factor, the bytes limit and, per
# case, the spread measured by `gate-calibrate` (`docs/audit/2026-11-gates.md`): `instr_spread` as a
# fraction, `allocs_stable`, and `allocs_slack_pct` for a case that is not.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Prints the rows as a Markdown table, then one line per failure; the exit code is 1 when there is one.
compare() {
    local thresholds=$1 base=$2 head=$3 range=$4 accepted
    accepted=$(git log --format=%B "$range" | grep -E '^Perf-Accepted: [a-z_0-9]+ .+' | cut -d' ' -f2 | paste -sd' ' - || true)
    local table
    table=$(jq -rn --slurpfile th "$thresholds" --slurpfile b "$base" --slurpfile h "$head" --arg accepted "$accepted" '
        def pct(b; h): if b == 0 then (if h == 0 then 0 else 100 end) else (h - b) / b * 100 end;
        def fmt: . * 100 | round / 100 | tostring;
        $th[0] as $t | $b[0] as $b | $h[0] as $h | ($accepted | split(" ")) as $ok
        | (($b | keys) + ($h | keys)) | unique | .[]
        | . as $case
        | ($t.cases[$case] // {}) as $c
        | ([$t.instr_floor_pct, ($t.instr_factor * ($c.instr_spread // 0) * 100)] | max) as $bound
        | if ($h | has($case) | not) then
            [$case, "-", "-", "-", (if ($ok | index($case)) then "accepted" else "FAIL" end), "missing from the head"]
          elif ($b | has($case) | not) then
            [$case, "-", "-", "-", "new", "only in the head"]
          else
            ($b[$case]) as $x | ($h[$case]) as $y
            | (if $x.instructions != null and $y.instructions != null
               then pct($x.instructions; $y.instructions) else null end) as $ip
            | pct($x.allocs; $y.allocs) as $ap
            | pct($x.bytes; $y.bytes) as $bp
            | ([
                (if $ip != null and $ip > $bound then "instructions +\($ip | fmt) % over \($bound | fmt) %" else empty end),
                (if (if $c | has("allocs_stable") then $c.allocs_stable else true end) then
                   (if $y.allocs > $x.allocs then "allocations \($x.allocs) to \($y.allocs)" else empty end)
                 else
                   (if $ap > ($c.allocs_slack_pct // 0) then "allocations +\($ap | fmt) % over \($c.allocs_slack_pct // 0) %" else empty end)
                 end),
                (if $bp > $t.bytes_limit_pct then "bytes +\($bp | fmt) % over \($t.bytes_limit_pct) %" else empty end)
              ]) as $why
            | (if ($why | length) > 0 then (if ($ok | index($case)) then "accepted" else "FAIL" end)
               elif $ip != null and $ip > $bound / 4 then "warn"
               else "ok" end) as $status
            | [$case,
               (if $ip == null then "n/a" else "\($ip | fmt) %" end),
               "\($ap | fmt) %", "\($bp | fmt) %", $status,
               (if ($why | length) > 0 then ($why | join("; ")) elif $status == "warn" then "instructions +\($ip | fmt) %, over a quarter of the bound" else "" end)]
          end
        | "| \(.[0]) | \(.[1]) | \(.[2]) | \(.[3]) | \(.[4]) | \(.[5]) |"')
    local out
    out=$(printf '| case | instructions | allocations | bytes | result | why |\n|---|---|---|---|---|---|\n%s\n' "$table")
    echo "$out"
    if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then echo "$out" >>"$GITHUB_STEP_SUMMARY"; fi
    if grep -q '| FAIL |' <<<"$table"; then
        grep '| FAIL |' <<<"$table" | while IFS='|' read -r _ name _ _ _ _ why _; do
            echo "gate: ${name// /} failed:${why}" >&2
        done
        return 1
    fi
}

self_test() {
    local dir failed=0 base
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    cd "$dir"
    git init -q . && git config user.email t@example.com && git config user.name t && git config commit.gpgsign false
    git commit -q --allow-empty -m "chore: base"
    base=$(git rev-parse HEAD)
    git commit -q --allow-empty -m "chore: head"

    cat >th.json <<'JSON'
{"instr_floor_pct": 2, "instr_factor": 4, "bytes_limit_pct": 5,
 "cases": {"a": {"instr_spread": 0.01}, "b": {"allocs_stable": false, "allocs_slack_pct": 0.5}}}
JSON
    echo '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}' >base.json

    # <want ok|bad> <label> <head object> [range]
    expect() {
        echo "$3" >head.json
        if compare th.json base.json head.json "${4:-$base..HEAD}" >out.txt 2>err.txt; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; cat out.txt err.txt >&2; failed=1; fi
    }

    local same='{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect ok "equal" "$same"
    # c has no spread: the floor, 2 %, is its bound. +3 % fails and names it.
    expect bad "+3 % on c" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1030,"allocs":10,"bytes":1000}}'
    grep -q 'gate: c failed' err.txt || { echo "self-test: the failure does not name c" >&2; failed=1; }
    # a has a 1 % spread: its bound is 4 %, so +3 % passes, with a warning (over a quarter of 4 %).
    expect ok "+3 % on a, inside four spreads" '{"a":{"instructions":1030,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    grep -q '| a | 3 % | 0 % | 0 % | warn |' out.txt || { echo "self-test: +3 % on a is not a warning" >&2; failed=1; }
    # The trailer lifts c and only c.
    git commit -q --allow-empty -m $'chore: slower on purpose\n\nPerf-Accepted: c a deliberate cost'
    expect ok "+3 % on c with its trailer" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1030,"allocs":10,"bytes":1000}}'
    grep -q '| c | 3 % | 0 % | 0 % | accepted |' out.txt || { echo "self-test: c is not marked accepted" >&2; failed=1; }
    git commit -q --allow-empty -m $'chore: no reason given\n\nPerf-Accepted: a'
    expect bad "the trailer for c does not lift a, and one without a reason lifts nothing" '{"a":{"instructions":1050,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    # One more allocation in a stable case fails; in a case with slack it does not.
    expect bad "one more allocation in a" '{"a":{"instructions":1000,"allocs":11,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect ok "four more allocations in b, inside its slack" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1004,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect bad "ten more allocations in b, over its slack" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1010,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect bad "bytes +6 %" '{"a":{"instructions":1000,"allocs":10,"bytes":1060},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    # Cases missing from the head fail; a case only in the head is reported and passes; no instructions skip.
    expect bad "b missing from the head" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    git commit -q --allow-empty -m $'chore: drops a case\n\nPerf-Accepted: b the case is removed on purpose'
    expect ok "b missing and accepted" '{"a":{"instructions":1000,"allocs":10,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect bad "a missing, only b and c accepted" '{"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect ok "d only in the head" "${same%\}}"',"d":{"instructions":5,"allocs":1,"bytes":1}}'
    grep -q '| d | - | - | - | new |' out.txt || { echo "self-test: d is not reported" >&2; failed=1; }
    expect ok "no instruction counts" '{"a":{"instructions":null,"allocs":10,"bytes":1000},"b":{"instructions":1000,"allocs":1000,"bytes":1000},"c":{"instructions":1000,"allocs":10,"bytes":1000}}'
    expect ok "fewer of everything" '{"a":{"instructions":900,"allocs":9,"bytes":900},"b":{"instructions":900,"allocs":900,"bytes":900},"c":{"instructions":900,"allocs":9,"bytes":900}}'

    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

case ${1:-} in
--self-test) self_test ;;
"")
    echo "usage: $0 [--thresholds <file>] <base.json> <head.json> <commit-range> | --self-test" >&2
    exit 2
    ;;
*)
    thresholds=$here/gate-thresholds.json
    if [[ $1 == --thresholds ]]; then
        thresholds=$2
        shift 2
    fi
    compare "$thresholds" "${1:?base.json}" "${2:?head.json}" "${3:?commit range}"
    ;;
esac
