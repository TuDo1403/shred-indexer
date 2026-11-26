#!/usr/bin/env bash
# The speed gate's counts for one ref, taken in a Linux container so that instructions (Valgrind, Linux only)
# and allocations come from one platform: what `scripts/gate-run.sh` writes in CI, made on a Mac.
#
#   scripts/gate-local.sh <ref> <out.json>
#
# <ref> is checked out in a throwaway git worktree and mounted read-only at /work, always at the same path so
# cargo's fingerprints hold between runs. The cargo home (registry, git, `gungraun-runner`) and the Linux target
# dir are named Docker volumes, so a repeat run reuses the registry dependencies; a fresh worktree gives every file a new
# mtime, so every workspace crate is built again. The only file written in the repo's
# tree is <out.json>. Needs Docker (OrbStack) and, on the first run, the network. Compare two outputs with
# `scripts/check-gate.sh <base.json> <head.json> <base>..<head>`.
set -euo pipefail

ref=${1:?usage: $0 <ref> <out.json>}
out=${2:?usage: $0 <ref> <out.json>}
out=$(cd "$(dirname "$out")" && pwd)/$(basename "$out")
root=$(git rev-parse --show-toplevel)

tmp=$(mktemp -d)
trap 'git -C "$root" worktree remove --force "$tmp/tree" 2>/dev/null || true; rm -rf "$tmp"' EXIT
git -C "$root" worktree add -q --detach "$tmp/tree" "$(git -C "$root" rev-parse --verify "${ref}^{commit}")"
mkdir "$tmp/out"

# The toolchain and the runner are those the tree itself pins.
channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' "$tmp/tree/rust-toolchain.toml")
runner=$(sed -n '/^name = "gungraun-runner"$/{n;s/^version = "\(.*\)"/\1/p;}' "$tmp/tree/Cargo.lock")
if [[ -z $channel || -z $runner ]]; then
    echo "gate-local: no toolchain channel or gungraun-runner version found in ${ref}" >&2
    exit 1
fi

# The stock image plus what ci.yml apt-installs, libclang for RocksDB's bindgen, and the toolchain under the
# exact name rust-toolchain.toml gives it (else rustup downloads it again in every container). Docker caches
# the layers, so this is a no-op after the first run.
image=risex-gate-local:${channel}
docker build -q --platform linux/arm64 -t "$image" - >/dev/null <<EOF
FROM rust:${channel}
RUN apt-get update -q && apt-get install -y -q --no-install-recommends valgrind libclang-dev jq && rm -rf /var/lib/apt/lists/*
RUN rustup toolchain install ${channel} --profile minimal -c rustfmt -c clippy
EOF

# gungraun turns ASLR off through `setarch -R` (personality ADDR_NO_RANDOMIZE), which Docker's default seccomp
# profile refuses. With ASLR on, address-derived hash seeds change the layout and so the instruction counts by
# over 1 % from run to run. Dropping the seccomp profile is the narrowest option that permits it: adding
# SYS_ADMIN alone does not. One difference from CI remains, because this is arm64 under Valgrind 3.24: `keccak`
# picks the ARMv8 SHA3 instructions (EOR3) that Valgrind cannot decode and dies with SIGILL, so it is pinned to
# its portable backend. The counts are comparable with each other, not with CI's x86_64 ones.
docker run --rm --platform linux/arm64 --security-opt seccomp=unconfined -w /work \
    -v "$tmp/tree:/work:ro" -v "$tmp/out:/out" \
    -v risex-gate-cargo:/cargo -v risex-gate-target:/target \
    -e CARGO_HOME=/cargo -e CARGO_TARGET_DIR=/target \
    -e 'RUSTFLAGS=--cfg keccak_backend="soft"' \
    "$image" bash -c 'export PATH=/cargo/bin:$PATH
        cargo install gungraun-runner --version "$0" --locked
        scripts/gate-run.sh /out/gate.json' "$runner"

mv "$tmp/out/gate.json" "$out"
