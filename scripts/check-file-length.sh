#!/usr/bin/env bash
# Non-test source files (`src/` of every crate and binary) stay under LIMIT lines; over WARN prints a warning.
# A file that must stay longer is listed in ALLOW with its reason.
#
#   scripts/check-file-length.sh               exit 1 and name each file over the limit (CI)
#   scripts/check-file-length.sh --self-test   the script's own cases, in a throwaway repository
set -euo pipefail

readonly WARN=500
readonly LIMIT=800

# path:reason, one per line. None now.
readonly ALLOW=""

check() {
    local failed=0 files lines path
    # A git pathspec's `*` also crosses `/`, so `crates/*/src` reaches `crates/<group>/<crate>/src`.
    files=$(git ls-files 'crates/*/src/*.rs' 'bin/*/src/*.rs')
    # No file means the pathspec found nothing, not that every file is short.
    [[ -n $files ]] || { echo "check-file-length: no source files found" >&2; return 1; }
    while read -r lines path; do
        if ((lines > LIMIT)) && ! grep -q "^${path}:" <<<"$ALLOW"; then
            echo "over ${LIMIT}: ${path} (${lines})"
            failed=1
        elif ((lines > WARN)); then
            echo "warning, over ${WARN}: ${path} (${lines})"
        fi
    done < <(xargs wc -l <<<"$files" | grep -v ' total$')
    return "$failed"
}

self_test() {
    local dir script failed=0 got
    script=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    cd "$dir"
    git init -q . && git config user.email t@example.com && git config user.name t && git config commit.gpgsign false
    expect() { # <want ok|bad> <label>
        if bash "$script" >"$dir/out.txt" 2>&1; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; failed=1; fi
    }
    lines() { seq "$2" | sed 's/.*/fn f() {}/' >"$1"; }

    expect bad "no source files"
    mkdir -p crates/g/c/src bin/b/src
    lines crates/g/c/src/ok.rs 800
    lines bin/b/src/main.rs 10
    git add . && git commit -qm base
    expect ok "a file at the limit"
    lines crates/g/c/src/long.rs 801
    git add . && git commit -qm long
    expect bad "a file over the limit in a crate of a group"
    grep -q 'crates/g/c/src/long.rs (801)' "$dir/out.txt" || { echo "self-test: the file is not named" >&2; failed=1; }
    git rm -q crates/g/c/src/long.rs && git commit -qm drop
    lines bin/b/src/long.rs 801
    git add . && git commit -qm binlong
    expect bad "a file over the limit in a binary"
    git rm -q bin/b/src/long.rs && git commit -qm drop2
    # A copy of the script that lists the long file, to exercise the list the script keeps empty.
    lines crates/g/c/src/big.rs 801
    git add . && git commit -qm allowed
    expect bad "a long file nobody lists"
    sed 's|^readonly ALLOW=.*|readonly ALLOW="crates/g/c/src/big.rs: a reason"|' "$script" >"$dir/allowing.sh"
    script=$dir/allowing.sh
    expect ok "an allow-listed file"
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

if [[ ${1:-} == --self-test ]]; then
    self_test
else
    cd "$(git rev-parse --show-toplevel)"
    check
fi
