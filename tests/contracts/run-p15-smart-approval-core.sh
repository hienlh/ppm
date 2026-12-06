#!/bin/sh
# Paired P1 Smart approvals core (Family 1) contract runner inside a private bwrap namespace.
# Reference pin: TS 76b70b9d1 (Smart approvals & project permission settings landed after b22b8718).
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8523] [PPM_TS_PORT=8525] tests/contracts/run-p15-smart-approval-core.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8523}
ts_port=${PPM_TS_PORT:-8525}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web"
git -C "$reference" archive 76b70b9d1 src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"
# The SDK host switch on the Rust side, as in run-p1.sh: PPM_RS_SDK_HOST=1 turns `ai.claude_sdk_host` on.
set --
if [ -n "${PPM_RS_SDK_HOST:-}" ]; then
    set -- --ro-bind "$repo/scripts/sdk-host" /tools/scripts/sdk-host --ro-bind "$reference/node_modules" /tools/node_modules --setenv PPM_RS_CLAUDE_SDK_HOST "$PPM_RS_SDK_HOST"
fi

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-smart-approval-core \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    "$@" \
    /tools/bun /contracts/p15-smart-approval-core.mjs
