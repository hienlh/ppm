#!/bin/sh
# Paired server-side memory guard contract runner inside a private bwrap namespace.
# Reference pin: TS 76b70b9d1 (not b22b8718). Live TS PPM already ships `memory_wait`,
# `memory-waits.ts`, warn-level pressure release, and 10m default idle CLI release, which were
# added after b22b8718; matching b22b8718 would regress cutover parity against live TS PPM.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8483] [PPM_TS_PORT=8485] tests/contracts/run-p15-memguard.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8483}
ts_port=${PPM_TS_PORT:-8485}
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

# Allow the watchdog tick interval to run fast on the scratch TS copy (defaults unchanged: 60s / 15s).
sed -i \
    -e 's/^const WATCH_INTERVAL_MS = 60_000;$/const WATCH_INTERVAL_MS = Number(process.env.PPM_MEM_WATCHDOG_INTERVAL_MS || 60_000);/' \
    -e 's/^const LOW_MEMORY_INTERVAL_MS = 15_000;$/const LOW_MEMORY_INTERVAL_MS = Number(process.env.PPM_MEM_WATCHDOG_INTERVAL_MS || 15_000);/' \
    "$scratch/source/src/services/memory-watchdog.ts"

install -m 755 "$repo/tests/contracts/fixture-claude-memguard.py" "$scratch/fake-claude"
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
    --ro-bind "$scratch/fake-claude" /tools/claude \
    --ro-bind "$scratch/fake-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-memguard \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    "$@" \
    /tools/bun /contracts/p15-memguard.mjs
