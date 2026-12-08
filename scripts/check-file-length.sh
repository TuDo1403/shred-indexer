#!/usr/bin/env bash
# Non-test source files (`src/` of every crate and binary) stay under LIMIT lines; over WARN prints a warning.
# A file that must stay longer is listed in ALLOW with its reason. Every `DESIGN.md` stays within DESIGN_LIMIT lines
# and `docs/architecture.md` within ARCHITECTURE_LIMIT, with no exception: the two halves of one rule of the docs.
#
#   scripts/check-file-length.sh               exit 1 and name each file over the limit (CI)
#   scripts/check-file-length.sh --self-test   the script's own cases, in a throwaway repository
set -euo pipefail

readonly WARN=500
readonly LIMIT=800
readonly DESIGN_LIMIT=60
readonly ARCHITECTURE_LIMIT=150

# path:reason, one per line. None now.
readonly ALLOW=""

# Names each tracked file of the pathspecs `$2...` that has more than `$1` lines, and fails if there is one. A pathspec
# that matches nothing has nothing to check: the source files above are what must exist.
too_long() {
    local limit=$1 lines path failed=0
    shift
    while read -r lines path; do
        if ((lines > limit)); then
            echo "over ${limit}: ${path} (${lines})"
            failed=1
        fi
    done < <(git ls-files "$@" | xargs -r wc -l | grep -v ' total$')
    return "$failed"
}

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
    too_long "$DESIGN_LIMIT" '*DESIGN.md' || failed=1
    too_long "$ARCHITECTURE_LIMIT" docs/architecture.md || failed=1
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
    mkdir -p docs
    lines docs/architecture.md 150
    git add . && git commit -qm arch150
    expect ok "an architecture.md at its limit"
    lines docs/architecture.md 151
    git add . && git commit -qm arch151
    expect bad "an architecture.md over its limit"
    grep -q 'docs/architecture.md (151)' "$dir/out.txt" || { echo "self-test: the architecture.md is not named" >&2; failed=1; }
    lines docs/architecture.md 150
    git add . && git commit -qm archback
    lines crates/g/c/DESIGN.md 60
    git add . && git commit -qm design60
    expect ok "a DESIGN.md at its limit"
    lines crates/g/c/DESIGN.md 61
    git add . && git commit -qm design61
    expect bad "a DESIGN.md over its limit"
    grep -q 'crates/g/c/DESIGN.md (61)' "$dir/out.txt" || { echo "self-test: the DESIGN.md is not named" >&2; failed=1; }
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

if [[ ${1:-} == --self-test ]]; then
    self_test
else
    cd "$(git rev-parse --show-toplevel)"
    check
fi
