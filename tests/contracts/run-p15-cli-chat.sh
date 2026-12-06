#!/bin/sh
# Paired TS (76b70b9d1, for chat mode; the rest unchanged since b22b8718) == Rust contract runner for p15-cli Slice (c) chat family.
# Strictly isolated inside bwrap (--unshare-all): scratch homes, odd ports, zero host state.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8527] [PPM_TS_PORT=8529] tests/contracts/run-p15-cli-chat.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8527}
ts_port=${PPM_TS_PORT:-8529}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web" \
    "$scratch/work/outside" "$scratch/out"
git -C "$reference" archive "${PPM_ORACLE_REV:-76b70b9d182749e427455d8c2b9d07eeff3a5d11}" src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

sdk_host_args=
# The SDK host switch on the Rust side (docs/design/sdk-host.md §6): PPM_RS_SDK_HOST=1 runs the suite with
# `ai.claude_sdk_host` on, the host's scripts bound beside the binary (/tools/ppm-server), where it looks for them
# (never in its working directory), with the pinned SDK's node_modules above them; 0 forces it off.
if [ -n "${PPM_RS_SDK_HOST:-}" ]; then
    # /lone/ppm-server: the same binary with nothing beside it, for the "Claude is unavailable" case.
    sdk_host_args="--ro-bind $repo/scripts/sdk-host /tools/scripts/sdk-host --ro-bind $reference/node_modules /tools/node_modules --ro-bind $binary /lone/ppm-server --setenv PPM_RS_CLAUDE_SDK_HOST $PPM_RS_SDK_HOST"
fi
bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts --ro-bind "$repo/scripts/converters" /oracle/scripts/converters \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-cli-chat \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    $sdk_host_args \
    /tools/bun /contracts/p15-cli-chat.mjs
