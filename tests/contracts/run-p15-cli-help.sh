#!/bin/sh
# Paired TS (76b70b9d1) == Rust contract runner for the CLI's help pages (root and every family), see
# p15-cli-help.mjs. No server and no port: every case is one CLI call with a 30 s timeout. The binary is mounted as
# `ppm`, the name a bare `ppm` prints the root help under (a bare `ppm-server` starts the server).
#   PPM_RS_BINARY=<binary> [PPM_HELP_STRICT=1] tests/contracts/run-p15-cli-help.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/node_modules" "$scratch/source/dist/web" "$scratch/home" "$scratch/web"
git -C "$reference" archive 76b70b9d182749e427455d8c2b9d07eeff3a5d11 src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-cli-help \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_HELP_STRICT "${PPM_HELP_STRICT:-0}" \
    /tools/bun /contracts/p15-cli-help.mjs
