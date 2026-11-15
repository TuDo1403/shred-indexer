#!/usr/bin/env bash
# Non-test source files (`src/` of every crate and binary) stay under LIMIT lines; over WARN prints a warning.
# A file that must stay longer is listed in ALLOW with its reason.
set -euo pipefail

readonly WARN=500
readonly LIMIT=800
# Warn-only until the files over the limit are split.
readonly ENFORCE=0

# path:reason, one per line.
readonly ALLOW=""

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
