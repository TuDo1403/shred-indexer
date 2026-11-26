#!/usr/bin/env bash
# Latency and bounds of the account history service (docs/audit/2026-11-account-history.md): per request kind
# and concurrency, a cold run (a fresh process) and a warm one (the same requests again), with the most
# resident memory the process had. One JSON line each, appended to $OUT/latency.jsonl.
#
#   [LABEL=name] [KINDS="recent deep tx state"] [CONCS="1 16 64"] scripts/api-latency.sh <log dir> <out dir> [extra `shred-indexer api` flags]
set -euo pipefail
LOG=$1 OUT=$2
shift 2
BIN=target/release/shred-indexer LOAD=target/release/examples/api_load
PORT=18090 ADDR=127.0.0.1:18090

start() {
    $BIN api --log "$LOG" --listen "$ADDR" "$@" >"$OUT/server-latency.log" 2>&1 &
    SERVER=$!
    # At most two minutes: a server that died at start would otherwise be waited for forever.
    for _ in $(seq 600); do curl -fs "http://$ADDR/healthz" >/dev/null 2>&1 && break; sleep 0.2; done
    curl -fs "http://$ADDR/healthz" >/dev/null 2>&1 || { echo "api-latency: the server did not answer /healthz in 120 s" >&2; exit 1; }
}
stop() { kill "$SERVER" 2>/dev/null && wait "$SERVER" 2>/dev/null || true; }

# Runs the load and prints its JSON line with the server's peak resident megabytes added.
measure() {
    local kind=$1 conc=$2 n=$3 phase=$4 peak=0 rss
    ( while kill -0 "$SERVER" 2>/dev/null; do ps -o rss= -p "$SERVER"; sleep 0.25; done ) >"$OUT/rss.txt" &
    local sampler=$!
    local line
    line=$($LOAD "$ADDR" "$kind" "$conc" "$n" 42 "$OUT/users.json" "$OUT/hashes.json")
    kill "$sampler" 2>/dev/null || true
    peak=$(sort -n "$OUT/rss.txt" | tail -1)
    echo "$line" | python3 -c "import json,sys; d=json.load(sys.stdin); d['phase']='$phase'; d['config']='${LABEL:-default}'; d['server_rss_peak_mb']=round(${peak:-0}/1024); print(json.dumps(d))"
}

trap stop EXIT
# Requests per cell: a cold segment costs about 0.1 s, so the sequential cells are short.
for kind in ${KINDS:-recent deep tx state}; do
    for conc in ${CONCS:-1 16 64}; do
        case "$kind:$conc" in
            tx:*) n=2000 ;;
            state:1) n=100 ;;
            *:1) n=500 ;;
            *) n=1000 ;;
        esac
        start "$@"
        measure "$kind" "$conc" "$n" cold | tee -a "$OUT/latency.jsonl"
        measure "$kind" "$conc" "$n" warm | tee -a "$OUT/latency.jsonl"
        stop
    done
done
