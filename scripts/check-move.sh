#!/usr/bin/env bash
# A change declared as a move is only a move: the multiset of source lines is the same before and after.
#
#   scripts/check-move.sh <base-ref> [<head-ref>]   exit 1 and print the lines found on one side only
#   scripts/check-move.sh --declared <base-ref> [<head-ref>]   each commit of the range whose message has the
#                                                   trailer `Move: yes` against its first parent; nothing to do
#                                                   when none has it (CI)
#   scripts/check-move.sh --self-test               the script's own cases, on throwaway commits
#
# Compared: every line of every `*.rs` under `crates/` and `bin/`, leading and trailing whitespace stripped,
# blank lines and `use` statements and `mod name;` declarations left out (whole statements, so a `use` list that `cargo fmt`
# wraps differently after a move is not a difference). A `mod name {` line is a declaration too, and one bare `}` of the
# same file is left out for each: a module moved out of an inline block to a file of its own leaves exactly those two
# lines behind. So a declared move may still rename a module (`mod o {` to `mod q {`), wrap code in a new one or unwrap it
# in the same file, or drop its `pub`, as it could with `mod name;`. Lines are counted, not ordered: a moved function
# passes, a function whose body changed by one token does not.
set -euo pipefail

# Prints "<file><TAB><normalised line>" for every compared line at <ref>.
lines_at() {
    local ref=$1 path
    while IFS= read -r path; do
        git show "${ref}:${path}" | awk -v file="$path" '
            { sub(/^[ \t]+/, ""); sub(/[ \t]+$/, "") }
            skipping { if ($0 ~ /;$/) skipping = 0; next }
            /^$/ { next }
            /^(pub(\([a-z]+\))? +)?mod [A-Za-z0-9_]+;/ { next }
            /^(pub(\([a-z]+\))? +)?mod [A-Za-z0-9_]+ \{$/ { owed++; next }
            /^\}$/ && owed { owed--; next }
            /^(pub(\([a-z]+\))? +)?use / { if ($0 !~ /;/) skipping = 1; next }
            { print file "\t" $0 }'
    done < <(git ls-tree -r --name-only "$ref" -- crates bin | grep -E '\.rs$' || true)
}

check() {
    local base=$1 head=${2:-HEAD} out ref
    # A ref that does not resolve reads as an empty tree, and two empty trees are "only a move".
    for ref in "$base" "$head"; do
        git rev-parse --verify --quiet "${ref}^{commit}" >/dev/null || {
            echo "check-move: cannot resolve ${ref}" >&2
            return 2
        }
    done
    out=$({
        lines_at "$base" | awk '{ print "B\t" $0 }'
        lines_at "$head" | awk '{ print "H\t" $0 }'
    } | awk -F'\t' '
        { text = substr($0, length($1 $2) + 3); n[text] += ($1 == "B" ? 1 : -1); where[text, $1] = where[text, $1] " " $2 }
        END {
            for (t in n) if (n[t] != 0) {
                side = n[t] > 0 ? "B" : "H"
                printf "only in %s (%d x):%s\n    %s\n", (side == "B" ? "base" : "head"), (n[t] > 0 ? n[t] : -n[t]), where[t, side], t
            }
        }')
    if [[ -n $out ]]; then
        echo "$out"
        echo "not only a move: the lines above differ between ${base} and ${head}"
        return 1
    fi
}

# Every commit of <base>..<head> that declares itself a move (`Move: yes`) is checked on its own, against its
# first parent: a pull request that holds a move among other commits is not, as a whole, a move.
declared() {
    local base=$1 head=${2:-HEAD} commit commits failed=0
    # Resolved before the loop: an unreadable range (a base that is not there) is an error, not "no commits".
    commits=$(git rev-list --reverse "${base}..${head}") || {
        echo "check-move: cannot list ${base}..${head}" >&2
        return 2
    }
    while read -r commit; do
        [[ -n $commit ]] || continue # an empty range reads as one empty line
        if git log -1 --format=%B "$commit" | grep -qiE '^Move: yes$'; then
            if ! check "${commit}^" "$commit"; then
                echo "the declared move ${commit} ($(git log -1 --format=%s "$commit")) is not only a move" >&2
                failed=1
            fi
        fi
    done <<<"$commits"
    return "$failed"
}

self_test() {
    local dir failed=0 base got
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    cd "$dir"
    git init -q . && git config user.email t@example.com && git config user.name t && git config commit.gpgsign false
    mkdir -p crates/a/src crates/b/src
    cat >crates/a/src/lib.rs <<'RS'
use std::{
    collections::HashMap, fmt,
};

/// Adds.
pub fn add(a: u64, b: u64) -> u64 {
    a + b
}

pub fn keep() {}
RS
    : >crates/b/src/lib.rs
    git add . && git commit -qm "chore: base"
    base=$(git rev-parse HEAD)
    origin=$base

    expect() { # <want ok|bad> <label>
        if check "$base" >"$dir/out.txt" 2>&1; then got=ok; else got=bad; fi
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; failed=1; fi
    }

    expect ok "no change"

    # A function moved to another file, with the `use` list of its new home wrapped differently.
    cat >crates/a/src/lib.rs <<'RS'
use std::collections::HashMap;
use std::fmt;

pub fn keep() {}
RS
    cat >crates/b/src/lib.rs <<'RS'
/// Adds.
pub fn add(a: u64, b: u64) -> u64 {
    a + b
}
RS
    git commit -qam "refactor: move add"
    expect ok "a function moved and a use list rewrapped"

    sed -i.bak 's/a + b/a - b/' crates/b/src/lib.rs && rm crates/b/src/lib.rs.bak
    git commit -qam "refactor: move add, and change it"
    expect bad "a moved function with one token changed"
    grep -q 'a + b' "$dir/out.txt" && grep -q 'a - b' "$dir/out.txt" || { echo "self-test: the output does not print the changed line" >&2; failed=1; }
    grep -q 'crates/b/src/lib.rs' "$dir/out.txt" || { echo "self-test: the output does not name the file" >&2; failed=1; }

    # An inline module's body is code, not a declaration: a change inside it is seen.
    git reset -q --hard "$base"
    printf 'mod tests {\n    fn f() {\n        let x = 1;\n    }\n}\n' >crates/a/src/inline.rs && git add . && git commit -qm "chore: inline module"
    base=$(git rev-parse HEAD)
    printf 'mod tests {\n    fn f() {\n        let x = 99;\n    }\n}\n' >crates/a/src/inline.rs && git commit -qam "refactor: changes the module"
    expect bad "a change inside an inline module"

    # A module moved out of an inline block to a file of its own: its opener and closer are the only lines left behind.
    git reset -q --hard "$origin"
    printf 'mod inner {\n    pub fn f() {\n        let x = 1;\n    }\n}\n' >crates/a/src/outer.rs && git add . && git commit -qm "chore: module"
    base=$(git rev-parse HEAD)
    mkdir crates/a/src/outer
    printf 'mod inner;\n' >crates/a/src/outer.rs
    printf 'pub fn f() {\n    let x = 1;\n}\n' >crates/a/src/outer/inner.rs && git add . && git commit -qm "refactor: module to a file"
    expect ok "a module moved to a file of its own"
    sed -i.bak 's/x = 1/x = 99/' crates/a/src/outer/inner.rs && rm crates/a/src/outer/inner.rs.bak
    git commit -qam "refactor: module to a file, and change it"
    expect bad "a module moved to a file with one token changed"
    grep -q 'x = 99' "$dir/out.txt" || { echo "self-test: the output does not print the changed line" >&2; failed=1; }

    # The forgiveness is bounded: a module that keeps its opener but loses its closing brace is a change, not a move.
    git reset -q --hard "$origin"
    printf 'mod inner {\n    pub fn f() {\n        let x = 1;\n    }\n}\n' >crates/a/src/outer.rs && git add . && git commit -qm "chore: module"
    base=$(git rev-parse HEAD)
    printf 'mod inner {\n    pub fn f() {\n        let x = 1;\n    }\n' >crates/a/src/outer.rs && git commit -qam "refactor: drops the closing brace"
    expect bad "a module that keeps its opener and loses its closing brace"
    grep -q 'only in base (1 x)' "$dir/out.txt" || { echo "self-test: the output does not name the lost brace" >&2; failed=1; }

    # A declared move among other commits: only that commit is checked, and only against its parent.
    git reset -q --hard "$origin"
    printf 'pub fn extra() {}\n' >crates/b/src/extra.rs && git add . && git commit -qm "feat: add extra"
    moved() { # <the operator of the moved function>
        printf 'use std::fmt;\n\npub fn keep() {}\n' >crates/a/src/lib.rs
        printf '/// Adds.\npub fn add(a: u64, b: u64) -> u64 {\n    a %s b\n}\n' "$1" >crates/b/src/lib.rs
        git add . && git commit -q -m "refactor: move add" -m "Move: yes"
    }
    other() { printf 'pub fn more() {}\n' >crates/b/src/more.rs && git add . && git commit -qm "feat: add more"; }
    before=$(git rev-parse HEAD)
    moved "+" && other
    declared "$origin" >"$dir/out.txt" 2>&1 && got=ok || got=bad
    [[ $got == ok ]] || { echo "self-test: a clean declared move among other commits: wanted ok, got bad" >&2; failed=1; }
    check "$origin" >/dev/null 2>&1 && { echo "self-test: the whole range was expected not to be a move" >&2; failed=1; }
    git reset -q --hard "$before"
    moved "-" && other
    declared "$origin" >"$dir/out.txt" 2>&1 && got=ok || got=bad
    [[ $got == bad ]] || { echo "self-test: a declared move with one token changed: wanted bad, got ok" >&2; failed=1; }
    grep -q 'refactor: move add' "$dir/out.txt" || { echo "self-test: the output does not name the declared commit" >&2; failed=1; }
    git reset -q --hard "$before"
    other
    declared "$origin" >"$dir/out.txt" 2>&1 && got=ok || got=bad
    [[ $got == ok ]] || { echo "self-test: no declared move: wanted ok, got bad" >&2; failed=1; }

    # A range that cannot be resolved is an error, not "nothing declared".
    declared "no-such-ref" >"$dir/out.txt" 2>&1 && got=ok || got=bad
    [[ $got == bad ]] || { echo "self-test: an unresolvable base: wanted bad, got ok" >&2; failed=1; }

    # Refs that do not exist are an error, not an empty move.
    check "no-such-ref-a" "no-such-ref-b" >"$dir/out.txt" 2>&1 && got=ok || got=bad
    [[ $got == bad ]] || { echo "self-test: two refs that do not resolve: wanted bad, got ok" >&2; failed=1; }

    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

case ${1:-} in
--self-test) self_test ;;
--declared)
    shift
    cd "$(git rev-parse --show-toplevel)"
    declared "$@"
    ;;
"")
    echo "usage: $0 <base-ref> [<head-ref>] | --declared <base-ref> [<head-ref>] | --self-test" >&2
    exit 2
    ;;
*)
    cd "$(git rev-parse --show-toplevel)"
    check "$@"
    ;;
esac
