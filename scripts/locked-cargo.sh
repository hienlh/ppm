#!/bin/sh
# Every cargo invocation on the shared PC goes through here.
#   scripts/locked-cargo.sh build <dest-dir>   build ppm-server from THIS checkout, copy that exact binary to <dest-dir>
#                                              (a suite binary: built with --features contract-tests, never a release)
#   scripts/locked-cargo.sh test [cargo test args]
#   scripts/locked-cargo.sh pkg <test|build|check|clippy> <package> [args]   one small crate (ppm-sdk-host) on its own
#   scripts/locked-cargo.sh fetch             resolve Cargo.lock after a Cargo.toml edit (the only mode without --locked)
# LOCKED_CARGO_JOBS sets build's -j (default 8). LOCKED_CARGO_TARGET=<triple> cross-builds (build mode only, e.g.
# x86_64-pc-windows-gnu); give it a CARGO_TARGET_DIR of its own so it never rebuilds over the Linux units. LOCKED_CARGO_ORDINARY=1 makes build an ordinary build (no
# contract-tests feature, recorded as features=none), the binary scripts/npm-packages.ts and
# tests/packaging/npm-install-runtime.sh take; the suites and the gate refuse it.
# A worktree uses a dedicated target and keeps its verified suite binary separately.
# It takes the one build/copy lock shared by main, h1 and h2 BEFORE the capacity checks and holds it through the
# copy, so no other checkout can rebuild the shared target (and its debug/ppm-server) between our build and our
# copy. The lock is released when this script exits; test only the copy, never the shared target.
set -eu
repo=$(cd "$(dirname "$0")/.." && pwd)
target=${CARGO_TARGET_DIR:-$HOME/.cache/ppm-rs-target}
lockdir=$HOME/.cache/ppm-rs-target   # the one lock shared by main, h1 and h2 lives here, whatever the target
mode=${1:?build <dest-dir> | test [args] | fetch}
shift
mkdir -p "$target" "$lockdir"
exec 9>"$lockdir/.ppm-build-copy.lock"
flock 9

kib() { df --output=avail -k "$1" | tail -1 | tr -d ' '; }
[ "$(kib /home)" -ge $((20 * 1024 * 1024)) ] || { echo "/home has less than 20 GiB free" >&2; exit 1; }
[ "$(kib /tmp)" -ge $((4 * 1024 * 1024)) ] || { echo "/tmp has less than 4 GiB free" >&2; exit 1; }
unallocated=$(btrfs filesystem usage -b /home | awk '/Device unallocated:/ {print $3}')
case "$unallocated" in ''|*[!0-9]*) echo "cannot read btrfs unallocated bytes: '$unallocated'" >&2; exit 1 ;; esac
[ "$unallocated" -ge 10737418240 ] || { echo "btrfs unallocated on /home is $unallocated bytes, below 10737418240" >&2; exit 1; }
grep -q '^netconsole ' /proc/modules || { echo "netconsole is not loaded" >&2; exit 1; }
systemctl --user is-active --quiet freeze-watch || { echo "freeze-watch is not active" >&2; exit 1; }

# Cargo hashes a workspace member without its checkout path, so every checkout shares one unit and one fingerprint:
# whoever built last made the others "fresh", and their copy would be that checkout's binary (observed: h2 copied
# an h1 build that lacked h2's code). A per-checkout -C metadata gives each checkout units of its own. It is taken
# from the whole path: many worktrees share a folder name such as "wt".
checkout=$(basename "$repo")-$(printf %s "$repo" | sha256sum | cut -c1-16)
scope() {
    systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- \
        env CARGO_TARGET_DIR="$target" RUSTFLAGS="${RUSTFLAGS:-} -C metadata=$checkout" "$@"
}
cd "$repo"
case "$mode" in
test) scope cargo test --locked -j 2 -p ppm-server "$@" ;;
# A small workspace crate on its own (ppm-sdk-host), whose tests fit the 8G scope that ppm-server's no longer do.
pkg)
    sub=${1:?pkg <test|build|check|clippy> <package> [args]}
    pkg=${2:?package}
    shift 2
    case "$sub" in test|build|check|clippy) ;; *) echo "pkg: $sub is not test, build, check or clippy" >&2; exit 2 ;; esac
    case "$pkg" in ppm-server) echo "pkg: use the test or build mode for ppm-server" >&2; exit 2 ;; esac
    scope cargo "$sub" --locked -j 2 -p "$pkg" "$@" ;;
fetch) scope cargo fetch ;;
build)
    dest=${1:?destination directory}
    mkdir -p "$dest"
    log=$(mktemp)
    trap 'rm -f "$log"' EXIT
    # The paired suites need the contract-test build (p10-upgrade and p15-cli-lifecycle point the updater at their
    # fake registry); every other suite runs the same. A release is built without it (ops/upgrade.rs).
    features="--features contract-tests"
    record=contract-tests
    if [ "${LOCKED_CARGO_ORDINARY:-}" = 1 ]; then features=; record=none; fi
    cross=
    if [ -n "${LOCKED_CARGO_TARGET:-}" ]; then cross="--target $LOCKED_CARGO_TARGET"; fi
    # shellcheck disable=SC2086 # $features and $cross are empty or one flag and its value
    scope cargo build --locked -j "${LOCKED_CARGO_JOBS:-8}" -p ppm-server $features $cross --message-format=json-render-diagnostics >"$log"
    exe=$(python3 - "$log" "$repo" <<'PY'
import json, sys
log, repo = sys.argv[1:]
found = []
for line in open(log):
    try: m = json.loads(line)
    except ValueError: continue
    if m.get("reason") == "compiler-artifact" and m["target"]["name"] == "ppm-server" and "bin" in m["target"]["kind"] and m.get("executable") and m["manifest_path"].startswith(repo + "/"):
        found.append(m["executable"])
if len(found) != 1: sys.exit("expected one ppm-server artifact from this checkout, got %r" % found)
print(found[0])
PY
)
    # Proof of origin, from the bytes: a debug build records its compilation directory, which is this checkout's
    # root, and must not record any sibling checkout's. Only ever copy while still holding the lock.
    others=$(git worktree list --porcelain | sed -n 's/^worktree //p' | grep -vxF "$repo" || true)
    printf '%s\n' "$others" | python3 -c '
import sys
exe, repo = sys.argv[1:]
data = open(exe, "rb").read()
def has(root): return b"\0" + root.encode() + b"\0" in data
if not has(repo): sys.exit("the binary does not record " + repo + " as its build directory")
for other in filter(None, (l.strip() for l in sys.stdin)):
    if has(other): sys.exit("the binary records another checkout: " + other)
' "$exe" "$repo"
    name=ppm-server
    case "$exe" in *.exe) name=ppm-server.exe ;; esac
    cp "$exe" "$dest/$name.new"
    [ "$(sha256sum <"$exe")" = "$(sha256sum <"$dest/$name.new")" ] || { echo "copy differs from the artifact" >&2; exit 1; }
    mv "$dest/$name.new" "$dest/$name"
    {
        echo "binary_sha256=$(sha256sum <"$dest/$name" | cut -d' ' -f1)"
        echo "artifact=$exe"
        echo "features=$record"
        if [ -n "${LOCKED_CARGO_TARGET:-}" ]; then echo "target=$LOCKED_CARGO_TARGET"; fi
        echo "head=$(git rev-parse HEAD)"
        echo "tree_sha256=$(git ls-files -co --exclude-standard -z ppm-server Cargo.toml Cargo.lock ppm-walk ppm-sdk-host | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -d' ' -f1)"
        echo "built_at=$(date -u +%FT%TZ)"
    } >"$dest/$name.build"
    cat "$dest/$name.build"
    ;;
*) echo "unknown mode $mode" >&2; exit 2 ;;
esac
