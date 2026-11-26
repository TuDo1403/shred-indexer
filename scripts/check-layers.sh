#!/usr/bin/env bash
# The crate layers hold: the engine knows no dapp and no plugin, and a plugin does not know the engine.
#
#   scripts/check-layers.sh            the workspace's normal and build dependencies, exit 1 on a violation (CI)
#   scripts/check-layers.sh --self-test   the script's own cases, on canned `cargo metadata` output
#
# A package's group is its directory: `crates/rise/` (engine), `crates/risex/` (dapp), `crates/plugins/`,
# `crates/dev/`, `bin/`. Violations: a package under `crates/rise/` depending on one under `crates/risex/` or
# `crates/plugins/`; a package under `crates/plugins/` depending on `rise-engine`. Dev-dependencies are not
# checked (a testkit may depend back on the crate it tests). An edge listed in `scripts/layers-allow.txt` as
# `<from> <to>` is a violation not yet fixed, and passes; `#` starts a comment.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

# Prints "<from> -> <to>" for every violating edge of the metadata on stdin that the allow list ($1) lacks.
violations() {
    jq -r --rawfile allow "$1" '
        def group: if test("/crates/rise/") then "rise" elif test("/crates/risex/") then "risex"
                   elif test("/crates/plugins/") then "plugins" else "other" end;
        ([.packages[] | {key: .name, value: (.manifest_path | group)}] | from_entries) as $g
        | ($allow | split("\n") | map(sub("#.*"; "") | gsub("^\\s+|\\s+$"; "")) | map(select(. != ""))) as $ok
        | .packages[] | .name as $from | $g[$from] as $fg
        | .dependencies[] | select(.kind != "dev") | .name as $to | $g[$to] as $tg
        | select(($fg == "rise" and ($tg == "risex" or $tg == "plugins"))
                 or ($fg == "plugins" and $to == "rise-engine"))
        | "\($from) \($to)" | select(. as $e | $ok | index($e) | not)
        | sub(" "; " -> ")' || return 1
}

check() {
    local bad
    bad=$(cargo metadata --format-version 1 --no-deps | violations "$here/layers-allow.txt")
    if [[ -n $bad ]]; then
        echo "layer violations (fix the edge, or list it in scripts/layers-allow.txt):" >&2
        echo "$bad" >&2
        return 1
    fi
}

self_test() {
    local dir failed=0 allow meta
    dir=$(mktemp -d)
    trap 'rm -rf "$dir"' RETURN
    allow=$dir/allow.txt
    printf '# a comment\nrise-a dapp-b\n\n' >"$allow"
    # rise-a (engine) -> dapp-b (dapp) is listed; rise-a -> dapp-c is not; rise-a -> dapp-c as a dev edge is not
    # checked; a plugin -> rise-engine is a violation; a plugin -> the dapp is not one.
    meta() { # <from-path> <from-name> <to-name> <kind: null|"dev"|"build">
        cat <<JSON
{"packages":[
 {"name":"$2","manifest_path":"/r/$1/$2/Cargo.toml","dependencies":[{"name":"$3","kind":$4}]},
 {"name":"dapp-b","manifest_path":"/r/crates/risex/dapp-b/Cargo.toml","dependencies":[]},
 {"name":"dapp-c","manifest_path":"/r/crates/risex/dapp-c/Cargo.toml","dependencies":[]},
 {"name":"rise-engine","manifest_path":"/r/crates/rise/rise-engine/Cargo.toml","dependencies":[]},
 {"name":"plug-d","manifest_path":"/r/crates/plugins/plug-d/Cargo.toml","dependencies":[]}]}
JSON
    }
    expect() { # <want ok|bad> <label> <from-path> <from-name> <to-name> <kind>
        local got=ok
        [[ -z $(meta "$3" "$4" "$5" "$6" | violations "$allow") ]] || got=bad
        if [[ $got != "$1" ]]; then echo "self-test: ${2}: wanted ${1}, got ${got}" >&2; failed=1; fi
    }

    expect ok "an allowed edge" crates/rise rise-a dapp-b null
    expect bad "an unlisted edge" crates/rise rise-a dapp-c null
    expect bad "an unlisted build edge" crates/rise rise-a dapp-c '"build"'
    expect ok "a dev edge" crates/rise rise-a dapp-c '"dev"'
    expect bad "a plugin on the engine" crates/plugins plug-d rise-engine null
    expect ok "a plugin on the dapp" crates/plugins plug-d dapp-c null
    expect bad "an engine package on a plugin" crates/rise rise-a plug-d null
    expect ok "the dapp on the engine" crates/risex dapp-b rise-engine null
    expect ok "an engine package on an engine package" crates/rise rise-a rise-engine null

    if ((failed)); then exit 1; fi
    echo "self-test: ok"
}

case ${1:-} in
--self-test) self_test ;;
"")
    cd "$(git rev-parse --show-toplevel)"
    check
    ;;
*)
    echo "usage: $0 | --self-test" >&2
    exit 2
    ;;
esac
