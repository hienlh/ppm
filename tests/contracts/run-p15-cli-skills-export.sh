#!/bin/sh
# Paired TS (b22b8718) == Rust contract runner for p15-cli Slice (b5):
# `export skill`, `skills *`, and live `PPM_PROFILE`/`PPM_INSTANCE_ID` shell propagation.
# Strictly isolated inside bwrap (--unshare-all): scratch homes, odd ports, never touches real ~/.claude or ~/.agents.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8497] [PPM_TS_PORT=8495] tests/contracts/run-p15-cli-skills-export.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8497}
ts_port=${PPM_TS_PORT:-8495}
rust_dev_port=${PPM_RS_DEV_PORT:-8507}
ts_dev_port=${PPM_TS_DEV_PORT:-8505}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port" "$rust_dev_port" "$ts_dev_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web"
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-cli-skills-export \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_RS_DEV_PORT "$rust_dev_port" \
    --setenv PPM_TS_DEV_PORT "$ts_dev_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun /contracts/p15-cli-skills-export.mjs
