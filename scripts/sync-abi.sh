#!/usr/bin/env bash
# Builds crates/risex/risex-abi/abi/risex_events.json: every event declared by an artifact compiled from the contracts
# repo's src/ tree, one entry per distinct signature.
#
# usage: scripts/sync-abi.sh <path-to-risex-contracts>   (run `forge build` there first)
set -euo pipefail

contracts="${1:?usage: sync-abi.sh <path-to-risex-contracts>}"
abi_dir="$(cd "$(dirname "$0")/.." && pwd)/crates/risex/risex-abi/abi"

# Artifacts outside src/ whose events RISEx contracts emit on mainnet. Add a name here instead of widening the
# src/ filter, so test and mock events stay out.
EXTRA=()

extra_json=$(printf '%s\n' "${EXTRA[@]+"${EXTRA[@]}"}" | jq -R . | jq -sc 'map(select(. != ""))')

# `key` is the event's signature plus its indexed flags: two declarations that differ only in what is indexed
# share a topic0 but decode differently, so they must stay separate entries (and are rejected below).
jq -c --argjson extra "$extra_json" '
  (.metadata.settings.compilationTarget // {} | to_entries[0] // {key: "", value: ""}) as $t
  | select(($t.key | startswith("src/")) or ($extra | index($t.value)))
  | .abi[]? | select(.type == "event" and (.anonymous | not))
' "$contracts"/out/*/*.json | jq -s '
  def ty: if (.type | startswith("tuple"))
          then "(" + ([.components[] | ty] | join(",")) + ")" + (.type | ltrimstr("tuple"))
          else .type end;
  def sig: .name + "(" + ([.inputs[] | ty] | join(",")) + ")";
  def key: sig + "|" + ([.inputs[] | if .indexed then "i" else "-" end] | join(""));
  unique_by(key) | sort_by(key)
  | (group_by(sig) | map(select(length > 1) | .[0] | sig)) as $clash
  | if ($clash | length) > 0
    then error("same signature with different indexed flags: \($clash | join(", "))")
    else . end
' > "$abi_dir/risex_events.json"

git -C "$contracts" rev-parse HEAD > "$abi_dir/SOURCE"
echo "wrote $(jq length "$abi_dir/risex_events.json") events from $(cat "$abi_dir/SOURCE")"
