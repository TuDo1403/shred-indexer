#!/usr/bin/env bash
# Source lines are a ratchet: the total may not rise against the merge base without a stated reason.
#
#   scripts/check-loc.sh <base-ref>    per-package lines at the base and at HEAD, exit 1 if the total rose (CI)
#   scripts/check-loc.sh --self-test   the script's own cases, on throwaway commits
#
# Counted: `*.rs` under `crates/*/*/src` (a crate in a group), `crates/*/src` (the layout before the groups: the
# base of a branch that moved the crates still has it) and `bin/*/src`, read from the git objects (no checkout).
# A rise is allowed up to the sum of the `Lines-Added: <n> <reason>` trailers in the commits of <base-ref>..HEAD.
set -euo pipefail

# Prints "<package> <lines>" for every package that has source at <ref>.
lines_at() {
    local ref=$1 path
    while IFS= read -r path; do
        echo "${path%%/src/*} $(git show "${ref}:${path}" | wc -l)"
    done < <(git ls-tree -r --name-only "$ref" -- crates bin | grep -E '^(crates/[^/]+(/[^/]+)?|bin/[^/]+)/src/.*\.rs$' || true) |
        awk '{ n[$1] += $2 } END { for (p in n) print p, n[p] }'
}

# Sums the `Lines-Added: <n> <reason>` trailers of the range.
stated() {
    local sum=0 n
    while read -r _ n _; do
        sum=$((sum + n))
    done < <(git log --format=%B "$1..HEAD" | grep -E '^Lines-Added: [0-9]+ .+' || true)
    echo "$sum"
}

check() {
    local base=$1 allowed rise
    # One row per package: the base lines, the head lines, the difference; the last row is the total.
    rows=$(join -a1 -a2 -e0 -o 0,1.2,2.2 <(lines_at "$base" | sort) <(lines_at HEAD | sort) |
        awk 'BEGIN { printf "%-28s %8s %8s %8s\n", "package", "base", "head", "change" }
             { printf "%-28s %8d %8d %+8d\n", $1, $2, $3, $3 - $2; b += $2; h += $3 }
             END { printf "%-28s %8d %8d %+8d\n", "total", b, h, h - b }')
    echo "$rows"
    rise=$(echo "$rows" | awk '$1 == "total" { print $4 + 0 }')
    allowed=$(stated "$base")
    if ((rise > allowed)); then
        echo "source lines rose by ${rise}; the commits state ${allowed} (Lines-Added: <n> <reason>)"
        return 1
    fi
}

self_test() {
    local dir failed=0 base
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    cd "$dir"
    git init -q . && git config user.email t@example.com && git config user.name t && git config commit.gpgsign false
    mkdir -p crates/g/a/src crates/g/b/src
    seq 1 20 >crates/g/a/src/lib.rs
    seq 1 20 >crates/g/b/src/lib.rs
    git add . && git commit -qm "chore: base"
    base=$(git rev-parse HEAD)

    expect() { # <want ok|bad> <label>
        if check "$base" >/dev/null 2>&1; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; failed=1; fi
    }

    expect ok "equal totals"
    seq 1 10 >>crates/g/a/src/lib.rs
    git commit -qam "chore: ten lines"
    expect bad "+10 with no trailer"
    git commit -q --allow-empty -m $'chore: stated\n\nLines-Added: 10 a check'
    expect ok "+10 with Lines-Added: 10"
    seq 1 1 >>crates/g/a/src/lib.rs
    git commit -qam "chore: one more"
    expect bad "+11 with Lines-Added: 10"

    git reset -q --hard "$base"
    git mv crates/g/a/src/lib.rs crates/g/b/src/other.rs
    git commit -qm "refactor: move a file between packages"
    local rows
    rows=$(check "$base" 2>&1) || { echo "self-test: a move between packages failed the total" >&2; failed=1; }
    grep -qE '^crates/g/a +20 +0 +-20$' <<<"$rows" || { echo "self-test: a's row does not show the move" >&2; failed=1; }
    grep -qE '^crates/g/b +20 +40 +\+20$' <<<"$rows" || { echo "self-test: b's row does not show the move" >&2; failed=1; }
    grep -qE '^total +40 +40 +\+0$' <<<"$rows" || { echo "self-test: the move changed the total" >&2; failed=1; }

    # Crates moved into a group between the base and HEAD: the packages differ, the total does not.
    git reset -q --hard "$base"
    mkdir -p crates/flat/src
    seq 1 7 >crates/flat/src/lib.rs
    git add . && git commit -qm "chore: a crate outside a group"
    base=$(git rev-parse HEAD)
    mkdir -p crates/g/flat
    git mv crates/flat/src crates/g/flat/src
    git commit -qm "refactor: group the crate"
    rows=$(check "$base" 2>&1) || { echo "self-test: grouping a crate failed the total" >&2; failed=1; }
    grep -qE '^total +[0-9]+ +[0-9]+ +\+0$' <<<"$rows" || { echo "self-test: grouping a crate changed the total" >&2; failed=1; }
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

case ${1:-} in
--self-test) self_test ;;
"")
    echo "usage: $0 <base-ref> | --self-test" >&2
    exit 2
    ;;
*)
    cd "$(git rev-parse --show-toplevel)"
    check "$1"
    ;;
esac
