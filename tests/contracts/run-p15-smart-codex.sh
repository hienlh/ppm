#!/bin/sh
# Paired P1 Smart approvals on Codex (Family 3d) contract runner inside a private bwrap namespace.
# Reference pin: TS 76b70b9d1 (Smart approvals landed after b22b8718). Both servers drive the scripted
# Codex app-server `perm-codex-fixture.py`; no model is asked (the judge has no Claude CLI to reach).
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8527] [PPM_TS_PORT=8529] tests/contracts/run-p15-smart-codex.sh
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
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web" "$scratch/bin" "$scratch/codex"
git -C "$reference" archive 76b70b9d1 src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"
install -m 700 "$repo/tests/contracts/perm-codex-fixture.py" "$scratch/perm-codex"
ln -s /tools/codex "$scratch/bin/codex"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$scratch/bin" /oracle/node_modules/.bin \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$scratch/perm-codex" /tools/codex \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-smart-codex \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv CODEX_HOME /scratch/codex \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun /contracts/p15-smart-codex.mjs
