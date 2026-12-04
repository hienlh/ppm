#!/bin/sh
# Paired TS (76b70b9d1) == Rust contract runner for the CLI's front door (p15-cli-guard.mjs): an unknown
# first word, the root forms around it, extension-alias precedence and the leaf `--help` pages.
#   PPM_RS_BINARY=<binary> tests/contracts/run-p15-cli-guard.sh [suite]
# The binary is bound as /tools/ppm (so the rules of a binary named `ppm` apply) and as /tools/ppm-server.
# No server is ever meant to start; a case that falls through to the server path ends at its timeout.
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -q -- "$0" --inside-scope "$@"
fi
shift
suite=${1:-p15-cli-guard}
repo=$(cd "$(dirname "$0")/../.." && pwd)
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
ts_ref=${PPM_TS_REF:-76b70b9d182749e427455d8c2b9d07eeff3a5d11}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
[ -f "$repo/tests/contracts/${suite}.mjs" ] || { echo "no suite: $suite" >&2; exit 1; }

scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$scratch"' EXIT
mkdir -p "$scratch/source/node_modules" "$scratch/source/dist/web" \
    "$scratch/home" "$scratch/reference" "$scratch/rust" "$scratch/web"
git -C "$reference" archive "$ts_ref" src packages assets package.json | tar -x -C "$scratch/source"
# Both sides must report the binary's version (`--version`, the banner): the TS package.json takes it.
if [ -x "$repo/tests/contracts/reference-version.sh" ]; then
    "$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
else
    home=$(mktemp -d)
    version=$(PPM_HOME="$home" PPM_RS_HOME="$home" "$binary" --version)
    python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1], ignore_errors=True)" "$home"
    case "$version" in
        '' | *[!0-9A-Za-z.+-]*) echo "unexpected --version from $binary: $version" >&2; exit 1 ;;
    esac
    sed -i "0,/\"version\": \"[^\"]*\"/s//\"version\": \"$version\"/" "$scratch/source/package.json"
fi
echo '<!doctype html>' >"$scratch/web/index.html"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
    --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$scratch/web" /oracle/dist/web \
    --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server --ro-bind "$binary" /tools/ppm \
    --ro-bind "$repo/tests/contracts" /contracts \
    --chdir /oracle \
    --setenv SHELL /bin/bash \
    --setenv PPM_CONTRACT "$suite" \
    --setenv PATH /tools:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv PPM_RS_PORT "${PPM_RS_PORT:-8483}" \
    --setenv PPM_GUARD_STRICT "${PPM_GUARD_STRICT:-0}" \
    --setenv PPM_HOME /scratch/reference \
    --setenv PPM_RS_HOME /scratch/rust \
    /tools/bun "/contracts/${suite}.mjs"
