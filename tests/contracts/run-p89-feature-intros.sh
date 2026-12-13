#!/bin/sh
# Paired "PPM has new features" (ppm/89 Batch 1a) contract runner inside a private bwrap namespace.
# Reference pin: dedicated TS ref built by scripts/build-ts-ref.sh (62d8b6e2b + ported origin/main R/K/P/S commits;
# PPM_TS_REF overrides, PPM_TS_REF_REPO sets its cache dir). Each scenario starts both servers on empty homes of its own;
# no provider is ever asked anything.
#   PPM_RS_BINARY=<binary> [PPM_RS_PORT=8531] [PPM_TS_PORT=8533] tests/contracts/run-p89-feature-intros.sh
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8531}
ts_port=${PPM_TS_PORT:-8533}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web"
# Dedicated TS ref (62d8b6e2b + ported R/K/P/S commits), built read-only from $reference into $ts_ref_repo.
ts_archive_repo="$reference"
if [ -n "${PPM_TS_REF:-}" ]; then
    ts_ref="$PPM_TS_REF"
    if ! git -C "$ts_archive_repo" cat-file -e "$ts_ref^{commit}" 2>/dev/null; then
        ts_ref_repo=${PPM_TS_REF_REPO:-"${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref"}
        if [ -d "$ts_ref_repo/.git" ] && git -C "$ts_ref_repo" cat-file -e "$ts_ref^{commit}" 2>/dev/null; then
            ts_archive_repo="$ts_ref_repo"
        fi
    fi
else
    ts_ref_repo=${PPM_TS_REF_REPO:-"${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref"}
    ts_ref=$("$repo/scripts/build-ts-ref.sh" --ts "$reference" --out "$ts_ref_repo" --print-sha)
    ts_archive_repo="$ts_ref_repo"
fi
git -C "$ts_archive_repo" archive "$ts_ref" src packages package.json | tar -x -C "$scratch/source"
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
    --setenv PPM_CONTRACT p89-feature-intros \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "$rust_port" \
    --setenv PPM_TS_PORT "$ts_port" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun /contracts/p89-feature-intros.mjs
