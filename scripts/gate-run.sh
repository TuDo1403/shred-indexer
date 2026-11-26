#!/usr/bin/env bash
# Runs the gate's cases in the current tree and writes their counts as one JSON object:
#   {"<case>": {"instructions": <n or null>, "allocs": <n>, "bytes": <n>}, ...}
#
#   scripts/gate-run.sh <out.json>                      run both counters here (instructions on Linux only)
#   scripts/gate-run.sh --merge <gungraun.jsonl> <alloc.jsonl>   the object for two outputs already made
#   scripts/gate-run.sh --self-test                     the merge, on canned outputs
#
# Instructions come from `gungraun` (Valgrind), which runs only on Linux; elsewhere they are null and the
# comparison skips them. The runner's output is one JSON object per benchmark, whose `id` is the case name.
set -euo pipefail

# One object per case from the two outputs. A count that is an object (`{"Int": n}`) is read as its number.
merge() {
    jq -n --slurpfile g "$1" --slurpfile a "$2" '
        ($g | map({
            key: .id,
            value: ([.profiles[] | select(.tool == "Callgrind") | .data.total.metrics.Ir.values.new][0]
                | if type == "object" then (.Int // .Float) else . end)
        }) | from_entries) as $instructions
        | $a | map({key: .name, value: {instructions: ($instructions[.name]), allocs, bytes}}) | from_entries'
}

self_test() {
    local dir got want
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    cat >"$dir/g.jsonl" <<'JSON'
{"id":"one","profiles":[{"tool":"Callgrind","data":{"total":{"metrics":{"Ir":{"values":{"new":100}}}}}}]}
{"id":"two","profiles":[{"tool":"Dhat","data":{}},{"tool":"Callgrind","data":{"total":{"metrics":{"Ir":{"values":{"new":{"Int":200}}}}}}}]}
JSON
    cat >"$dir/a.jsonl" <<'JSON'
{"name":"one","allocs":3,"bytes":30}
{"name":"two","allocs":4,"bytes":40}
{"name":"three","allocs":5,"bytes":50}
JSON
    want='{"one":{"instructions":100,"allocs":3,"bytes":30},"two":{"instructions":200,"allocs":4,"bytes":40},"three":{"instructions":null,"allocs":5,"bytes":50}}'
    got=$(merge "$dir/g.jsonl" "$dir/a.jsonl" | jq -c .)
    if [[ $got != "$want" ]]; then
        echo "self-test: wanted ${want}, got ${got}" >&2
        exit 1
    fi
    # No instruction output at all (macOS): every count is null, the allocations stay.
    : >"$dir/none.jsonl"
    got=$(merge "$dir/none.jsonl" "$dir/a.jsonl" | jq -c '.one')
    if [[ $got != '{"instructions":null,"allocs":3,"bytes":30}' ]]; then
        echo "self-test: without instructions got ${got}" >&2
        exit 1
    fi
    # The guard of a Linux run: a case without an instruction count is an error, and all counted is not.
    if all_counted <(echo '{"one":{"instructions":1,"allocs":3,"bytes":30},"two":{"instructions":null,"allocs":4,"bytes":40}}') 2>/dev/null; then
        echo "self-test: a case with no instruction count passed the guard" >&2
        exit 1
    fi
    all_counted <(echo '{"one":{"instructions":1,"allocs":3,"bytes":30}}') || { echo "self-test: a counted case failed the guard" >&2; exit 1; }
    echo "self-test: ok"
}

run() {
    local out=$1 dir
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    : >"$dir/g.jsonl"
    # The state's hash maps are seeded at random, which moves a case's instructions by up to 0.94 % between runs
    # of one commit; the gate's thresholds are tighter. Fixed seeds make two runs of one commit equal. Appended
    # to what the caller passes (gate-local.sh sets a keccak backend), and set here for CI and local runs alike.
    export RUSTFLAGS="${RUSTFLAGS:-} --cfg gate_fixed_hash"
    if [[ $(uname) == Linux ]]; then
        cargo bench --locked -p risex-gate --bench instructions -- --output-format=json >"$dir/g.jsonl"
    fi
    cargo run --locked -q --release -p risex-gate --bin alloc-count >"$dir/a.jsonl"
    merge "$dir/g.jsonl" "$dir/a.jsonl" >"$out"
    [[ $(uname) != Linux ]] || all_counted "$out"
}

# On Linux every case has an instruction count; a null one means the output was not read, and the gate would go
# green on allocations alone.
all_counted() {
    if ! jq -e 'all(.[]; .instructions != null)' "$1" >/dev/null; then
        echo "gate-run: a case has no instruction count: the gungraun output was not read (see its JSON)" >&2
        return 1
    fi
}

case ${1:-} in
--self-test) self_test ;;
--merge) merge "${2:?gungraun output}" "${3:?alloc-count output}" ;;
"")
    echo "usage: $0 <out.json> | --merge <gungraun.jsonl> <alloc.jsonl> | --self-test" >&2
    exit 2
    ;;
*) run "$1" ;;
esac
