#!/usr/bin/env bash
# Checks commit messages against the project's convention.
#
#   scripts/check-commits.sh <rev-range>   every commit in the range (CI)
#   scripts/check-commits.sh <file>        one message in a file (the commit-msg hook)
#   scripts/check-commits.sh --self-test   the script's own cases
#
# A message passes when its first line is `type(scope)!: subject`, at most 100 characters, with a subject
# that does not end in a full stop, or when it is a merge commit; and when no line names an AI or a tool
# as an author. A line does when it starts with `Co-Authored-By:` or the word `Generated with`, in any case, after any
# spaces, tabs or symbols (an indent, a bullet, a quote mark, an emoji): `Generated without` is not it. The same words
# inside a sentence are prose, which the script cannot tell from a name and so lets through.
set -euo pipefail

readonly TYPES='feat|fix|docs|chore|refactor|test|perf|style|build|ci|revert|bench'
readonly NAME='[a-z][a-z0-9-]*'
readonly HEADER="^(${TYPES})(\\(${NAME}(,${NAME})*\\))?!?: .*[^.]\$"
readonly MAX=100

# Prints the reason and returns 1 when the message on stdin is not acceptable. `$1` is `no` for a commit known to
# have one parent (range mode, which asks git): its first line may not pass as a merge's. Otherwise (the hook, which
# cannot know) a first line starting `Merge ` is taken for a merge's.
check() {
    local message first merge=${1:-maybe}
    message=$(cat)
    first=${message%%$'\n'*}
    if grep -qiE '^[^[:alnum:]]*(co-authored-by:|generated with([^[:alnum:]_]|$))' <<<"$message"; then
        echo "names a co-author or a generator"
        return 1
    fi
    if [[ $merge != no && $first == "Merge "* ]]; then
        return 0
    fi
    if ((${#first} > MAX)); then
        echo "first line is ${#first} characters, the limit is ${MAX}"
        return 1
    fi
    if ! [[ $first =~ $HEADER ]]; then
        echo "first line is not 'type(scope)!: subject' (types: ${TYPES//|/ }; no full stop at the end)"
        return 1
    fi
}

self_test() {
    local failed=0 want message
    while IFS='|' read -r want message; do
        message=${message//\\n/$'\n'}
        if check <<<"$message" >/dev/null; then got=ok; else got=bad; fi
        if [[ $got != "$want" ]]; then
            echo "self-test: wanted ${want}, got ${got}: ${message}" >&2
            failed=1
        fi
    done <<'CASES'
ok|feat: a subject
ok|fix(index): flush at the end of the build
ok|feat(state,store)!: a breaking change
ok|bench: a replay fixture in git
ok|Merge branch 'main' into tudo/history-design
ok|docs: plan 19\n\nA body. With full stops.
ok|docs: a subject\n\nThe table was generated with foldhash.
ok|docs: a subject\n\nA body that says co-authored-by: nobody in mid-line
ok|docs: a subject\n\nGenerated without a tool, by hand
ok|docs: a subject\n\nThe hook rejects Co-Authored-By: lines, and any line that says Generated with a tool.
bad|feat: a subject.
bad|feature: a subject
bad|feat(Index): a subject
bad|feat(a, b): a subject
bad|feat:no space
bad|feat:
bad|a subject with no type
bad|feat: 0123456789012345678901234567890123456789012345678901234567890123456789012345678901234567890123456789
bad|feat: a subject\n\nCo-Authored-By: Someone <someone@example.com>
bad|feat: a subject\n\nGenerated with a tool
bad|feat: a subject\n\nGenerated with
bad|feat: a subject\n\nGenerated with: a tool
bad|feat: a subject\n\n🤖 Generated with [a tool](https://example.com/tool)
bad|feat: a subject\n\n  Co-Authored-By: Someone <someone@example.com>
bad|feat: a subject\n\n- Generated with a tool
CASES
    # A commit with one parent that merely says `Merge ` has no exemption.
    if check no <<<"Merge the fixes" >/dev/null; then
        echo "self-test: a one-parent commit passed as a merge" >&2
        failed=1
    fi
    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

case ${1:-} in
--self-test)
    self_test
    ;;
"")
    echo "usage: $0 <rev-range> | <message-file> | --self-test" >&2
    exit 2
    ;;
*)
    if [[ -f $1 ]]; then
        # The hook: git's comment lines are not part of the message.
        if ! reason=$(sed -e '/^# -* >8 -*$/,$d' -e '/^#/d' "$1" | check); then
            echo "commit message rejected: ${reason}" >&2
            exit 1
        fi
        exit 0
    fi
    failed=0
    # A range git cannot resolve (a `before` commit that was not fetched) is an error, not an empty range.
    commits=$(git rev-list "$1") || exit 2
    for commit in $commits; do
        # A merge has more than one parent: the commit hash and each parent are the words of this line.
        merge=no
        (($(git rev-list --parents -n 1 "$commit" | wc -w) > 2)) && merge=yes
        if ! reason=$(git log -1 --format=%B "$commit" | check "$merge"); then
            echo "${commit:0:7} $(git log -1 --format=%s "$commit"): ${reason}"
            failed=1
        fi
    done
    exit "$failed"
    ;;
esac
