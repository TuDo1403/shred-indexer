#!/usr/bin/env bash
# The account history service beside a writer of the log and the standing index builder
# (docs/audit/2026-11-account-history.md). The writer is `proof replay`: real mainnet blocks appended to an open
# segment at the chain's pace, each append synced and timed, the segment sealed at 1,000 blocks. It stands in for
# the indexer's log writer, because a live indexer needs a state snapshot near the tip.
#
#   scripts/api-beside.sh <control|loaded|reseal|kill> <source log> <work dir>
#
#   control  writer + builder only
#   loaded   writer + builder + the service under 16 concurrent clients for the writer's whole run
#   reseal   like loaded for 150 blocks with a segment of 50: three seals under load
#   kill     the same, then the builder and the writer are killed with kill -9: the service must keep answering
set -euo pipefail
MODE=$1 SRC=$2 WORK=$3
BIN=target/release/shred-indexer PROOF=target/release/examples/proof LOAD=target/release/examples/api_load
FIRST=27064794 LAST=27065797
[ "$MODE" = kill ] && LAST=$((FIRST + 299))
SEGMENT=1000
if [ "$MODE" = reseal ]; then LAST=$((FIRST + 149)); SEGMENT=50; fi
DST=$WORK/$MODE ADDR=127.0.0.1:18095
rm -rf "$DST"
mkdir -p "$DST/segments" "$DST/anchors"
for f in "$SRC"/segments/*; do
    case "$(basename "$f")" in 27064794-*) ;; *) ln -s "$(readlink "$f")" "$DST/segments/$(basename "$f")" ;; esac
done
cp "$SRC/anchors/27032810.snap" "$SRC/anchors/27052810.snap" "$DST/anchors/"
$BIN index --log "$DST" --once >"$DST/first-build.json" 2>/dev/null

$BIN index --log "$DST" --idle 5 >"$DST/builder.json" 2>"$DST/builder.err" &
BUILDER=$!
SERVICE="" LOADERS=()
if [ "$MODE" != control ]; then
    $BIN api --log "$DST" --listen "$ADDR" >"$DST/service.log" 2>&1 &
    SERVICE=$!
    # At most two minutes: a server that died at start would otherwise be waited for forever.
    for _ in $(seq 600); do curl -fs "http://$ADDR/healthz" >/dev/null 2>&1 && break; sleep 0.2; done
    curl -fs "http://$ADDR/healthz" >/dev/null 2>&1 || { echo "api-beside: the server did not answer /healthz in 120 s" >&2; exit 1; }
fi
START=$(python3 -c 'import time; print(time.time())')
$PROOF replay "$SRC" "$DST" $FIRST $LAST 1 $SEGMENT >"$DST/writer.json" &
WRITER=$!

if [ -n "$SERVICE" ]; then
    # Eight clients of newest pages and eight of pages deep in a timeline: concurrency 16.
    $LOAD "$ADDR" recent 8 1000 1 "$WORK/users.json" "$WORK/hashes.json" $((LAST - FIRST + 5)) >"$DST/load-recent.json" &
    LOADERS+=($!)
    $LOAD "$ADDR" deep 8 1000 2 "$WORK/users.json" "$WORK/hashes.json" $((LAST - FIRST + 5)) >"$DST/load-deep.json" &
    LOADERS+=($!)
    # Where the service's head is against the writer's, every two seconds; and the service's memory.
    python3 - "$ADDR" "$START" $((FIRST - 1)) "$DST/head.jsonl" "$WRITER" "$SERVICE" <<'PY' &
import json, os, subprocess, sys, time, urllib.request
addr, start, base, out, writer, service = sys.argv[1], float(sys.argv[2]), int(sys.argv[3]), sys.argv[4], int(sys.argv[5]), int(sys.argv[6])
def alive(pid):
    try: os.kill(pid, 0); return True
    except OSError: return False
with open(out, "w") as f:
    while alive(writer):
        try:
            with urllib.request.urlopen(f"http://{addr}/v1/status", timeout=20) as r: head = json.loads(r.read())["head"]
        except Exception: head = None
        rss = subprocess.run(["ps", "-o", "rss=", "-p", str(service)], capture_output=True, text=True).stdout.strip()
        f.write(json.dumps({"t": round(time.time() - start, 1), "head": head, "expected": base + int(time.time() - start), "rss_mb": int(rss or 0) // 1024}) + "\n"); f.flush()
        time.sleep(2)
PY
    MONITOR=$!
fi

if [ "$MODE" = kill ]; then
    sleep 60
    kill -9 "$BUILDER" "$WRITER" 2>/dev/null || true
    sleep 5
    A=$(curl -s "http://$ADDR/v1/status" | python3 -c 'import json,sys; print(json.load(sys.stdin)["head"])')
    sleep 12
    B=$(curl -s "http://$ADDR/v1/status" | python3 -c 'import json,sys; print(json.load(sys.stdin)["head"])')
    CODE=$(curl -s -o /dev/null -w '%{http_code}' "http://$ADDR/v1/accounts/1109/txs?limit=5")
    echo "{\"head_after_kill\": $A, \"head_12s_later\": $B, \"timeline_status\": $CODE}" >"$DST/kill-result.json"
    kill "${LOADERS[@]}" "$MONITOR" "$SERVICE" 2>/dev/null || true
    wait 2>/dev/null || true
    cat "$DST/kill-result.json"
    exit 0
fi

wait "$WRITER"
kill "$BUILDER" 2>/dev/null || true
wait "$BUILDER" 2>/dev/null && BUILDER_EXIT=0 || BUILDER_EXIT=$?
echo "{\"builder_exit\": $BUILDER_EXIT}" >"$DST/builder-exit.json"
if [ -n "$SERVICE" ]; then
    wait "${LOADERS[@]}" "$MONITOR" 2>/dev/null || true
    kill "$SERVICE" 2>/dev/null || true
    wait "$SERVICE" 2>/dev/null && SERVICE_EXIT=0 || SERVICE_EXIT=$?
    echo "{\"service_exit\": $SERVICE_EXIT}" >"$DST/service-exit.json"
fi
cat "$DST/writer.json"
