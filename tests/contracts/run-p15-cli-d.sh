#!/bin/sh
# Paired TS (b22b8718, or 76b70b9d1 per suite) == Rust contract runner for p15-cli-d Slice (d) families:
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8483] [PPM_TS_PORT=8485] tests/contracts/run-p15-cli-d.sh <suite>
# Example: tests/contracts/run-p15-cli-d.sh p15-cli-d-settings
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
suite=${1:-p15-cli-d-settings}
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8483}
ts_port=${PPM_TS_PORT:-8485}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
[ -f "$repo/tests/contracts/${suite}.mjs" ] || { echo "no suite: $suite" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web" "$scratch/fixtures"
# The TS the suite compares against: b22b8718, except the suites ported against 76b70b9d1 or d9655127.
# PPM_TS_REF overrides both.
case "$suite" in
    p15-cli-d-net) default_ts_ref=76b70b9d182749e427455d8c2b9d07eeff3a5d11 ;;
    # family3 reserves `console-host` from extension aliases, which TS reserves from d9655127.
    p15-cli-d-family3) default_ts_ref=d9655127f128a08c3bab5897becd02581b66dbf4 ;;
    *) default_ts_ref=b22b8718a85105537545ea20077409a2586a75a9 ;;
esac
git -C "$reference" archive "${PPM_TS_REF:-$default_ts_ref}" src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --ro-bind "$repo/scripts" /app/scripts --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages \
    --ro-bind "${PPM_RS_NODE_MODULES:-$reference/node_modules}" /app/node_modules \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT "$suite" \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun "/contracts/${suite}.mjs"
