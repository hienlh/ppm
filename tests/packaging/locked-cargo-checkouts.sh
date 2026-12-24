#!/bin/sh
# Two checkouts with the same folder name, one shared Cargo target: each must test its own sources (ppm/257).
# Runs scripts/locked-cargo.sh (or $LOCKED_CARGO_SCRIPT) on a throwaway two-crate workspace, so it takes seconds.
# Same PC requirements as locked-cargo.sh itself.
set -eu
script=${LOCKED_CARGO_SCRIPT:-$(cd "$(dirname "$0")/../.." && pwd)/scripts/locked-cargo.sh}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
git() { command git -c user.name=t -c user.email=t@invalid -c commit.gpgsign=false "$@"; }

mkdir -p "$tmp/main/scripts" "$tmp/main/ppm-server/src" "$tmp/main/ppm-walk/src"
cp "$script" "$tmp/main/scripts/locked-cargo.sh"
cd "$tmp/main"
printf '[workspace]\nmembers = ["ppm-server", "ppm-walk"]\nresolver = "2"\n' >Cargo.toml
for crate in ppm-server ppm-walk; do
    printf '[package]\nname = "%s"\nversion = "0.0.0"\nedition = "2021"\n' "$crate" >"$crate/Cargo.toml"
    : >"$crate/src/lib.rs"
done
cargo generate-lockfile --offline -q
git init -q
git add -A
git commit -qm base

# b is written first, so its sources are older than what a's build leaves behind.
for side in b a; do
    git worktree add -q --detach "$tmp/$side/wt"
    for crate in ppm-server ppm-walk; do
        printf '#[test]\nfn who() {\n    println!("built from %s");\n}\n' "$side" >"$tmp/$side/wt/$crate/src/lib.rs"
    done
done

failed=0
check() { # <side> <label> <locked-cargo args...>
    side=$1 label=$2
    shift 2
    out=$(CARGO_TARGET_DIR="$tmp/target" RUSTC_WRAPPER='' "$tmp/$side/wt/scripts/locked-cargo.sh" "$@" -- --nocapture 2>&1) || {
        printf '%s\n' "$out"
        echo "FAIL $label: cargo failed in $side/wt"
        exit 1
    }
    got=$(printf '%s\n' "$out" | grep -o 'built from [ab]' | head -1)
    if [ "$got" = "built from $side" ]; then
        echo "PASS $label: $side/wt ran its own code"
    else
        echo "FAIL $label: $side/wt ran '$got'"
        failed=1
    fi
}
check a 'test mode' test
check b 'test mode' test
check a 'pkg mode' pkg test ppm-walk
check b 'pkg mode' pkg test ppm-walk
exit "$failed"
