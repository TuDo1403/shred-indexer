#!/usr/bin/env bash
# Non-test source files (`src/` of every crate and binary) stay under LIMIT lines; over WARN prints a warning.
# A file that must stay longer is listed in ALLOW with its reason.
set -euo pipefail

readonly WARN=500
readonly LIMIT=800
readonly ENFORCE=1

# path:reason, one per line.
readonly ALLOW="crates/risex-state/src/reduce.rs: the reducer's exhaustive event match and the helpers it calls: one job, kept whole
bin/risex-audit/src/replay.rs: the replay command's comparisons, 1,132 lines after plan 19 took out diff.rs and chain.rs; its split is left for a later change"

cd "$(git rev-parse --show-toplevel)"
failed=0
while read -r lines path; do
    if ((lines > LIMIT)) && ! grep -q "^${path}:" <<<"$ALLOW"; then
        echo "over ${LIMIT}: ${path} (${lines})"
        failed=1
    elif ((lines > WARN)); then
        echo "warning, over ${WARN}: ${path} (${lines})"
    fi
done < <(git ls-files 'crates/*/src/*.rs' 'bin/*/src/*.rs' | xargs wc -l | grep -v ' total$')
if ((ENFORCE)); then exit "$failed"; fi
