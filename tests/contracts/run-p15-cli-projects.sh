#!/bin/sh
# Paired TS (b22b8718) == Rust contract runner for p15-cli Slice (b2) `projects *` commands.
# Strictly isolated inside bwrap (--unshare-all): scratch homes, odd ports, local bare git repo.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8493] [PPM_TS_PORT=8491] tests/contracts/run-p15-cli-projects.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8493}
ts_port=${PPM_TS_PORT:-8491}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home/.ssh" "$scratch/reference" "$scratch/rust" "$scratch/web" \
    "$scratch/work/repo-a" "$scratch/work/repo-b" "$scratch/work/plain-dir" \
    "$scratch/work/moved-dir" "$scratch/work/live-dir" "$scratch/icons"
git -C "$reference" archive b22b8718a85105537545ea20077409a2586a75a9 src packages assets package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
echo '<!doctype html>' >"$scratch/web/index.html"

# Seed clean git repo-a, dirty git repo-b, and local bare repo for `projects clone` (zero network).
git -C "$scratch/work/repo-a" init -q -b main
git -C "$scratch/work/repo-a" config user.email "test@example.com"
git -C "$scratch/work/repo-a" config user.name "Test"
echo "hello" >"$scratch/work/repo-a/README.md"
git -C "$scratch/work/repo-a" add README.md
git -C "$scratch/work/repo-a" commit -q -m "init"

git -C "$scratch/work/repo-b" init -q -b dev
git -C "$scratch/work/repo-b" config user.email "test@example.com"
git -C "$scratch/work/repo-b" config user.name "Test"
echo "base" >"$scratch/work/repo-b/file.txt"
git -C "$scratch/work/repo-b" add file.txt
git -C "$scratch/work/repo-b" commit -q -m "init"
echo "untracked" >"$scratch/work/repo-b/dirty.txt"

git clone --bare -q "$scratch/work/repo-a" "$scratch/bare-origin.git"

# Valid 1x1 PNG + non-image text file for `projects icon`.
python3 -c '
import base64, sys
png = base64.b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
open(sys.argv[1], "wb").write(png)
' "$scratch/icons/tiny.png"
printf 'not an image\n' >"$scratch/icons/not-image.txt"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT p15-cli-projects \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun /contracts/p15-cli-projects.mjs
