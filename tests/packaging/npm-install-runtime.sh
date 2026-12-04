#!/usr/bin/env bash
# An npm install of the Rust build, end to end, with no network: the packages scripts/npm-packages.ts lays out are
# packed, installed into a scratch npm prefix, and the installed `ppm` is started from a directory that has nothing
# to do with PPM. It must serve the web UI it shipped and activate the Git Graph extension it shipped, from beside
# its binary (ppm-server/src/app_files.rs). Never publishes, never logs in, never reaches the registry: the whole
# run is in a network namespace of its own with loopback only. It is also the check that a released (ordinary) build
# has updates off whatever its environment says: the server runs with PPM_RS_TEST_NPM_PACKAGE set and a recording
# proxy, and must ask nothing and refuse the upgrade. Give it a binary built without `--features contract-tests`.
#
#   PPM_RS_BINARY=target/debug/ppm-server PPM_WEB_DIST=dist/web bash tests/packaging/npm-install-runtime.sh
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
web=${PPM_WEB_DIST:-"$repo/dist/web"}
port=${PPM_RS_PORT:-18517}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
[ -f "$web/index.html" ] || { echo "no web UI at $web (set PPM_WEB_DIST)" >&2; exit 1; }
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) echo "unsupported host" >&2; exit 1 ;; esac
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

bun "$repo/scripts/npm-packages.ts" --bin "$here=$binary" --web "$web" --out "$scratch/out" --dry-run >"$scratch/pack.log" 2>&1 \
  || { cat "$scratch/pack.log"; echo "FAIL: packing" >&2; exit 1; }
mkdir -p "$scratch/home" "$scratch/elsewhere" "$scratch/prefix"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$(command -v bun)" /tools/bun \
    --ro-bind "$node_home" /tools/node \
    --ro-bind "$repo/tests/packaging/npm-install-runtime-check.mjs" /tools/check.mjs \
    --chdir /scratch/elsewhere \
    --setenv PATH /tools:/tools/node/bin:/scratch/prefix/bin:/usr/bin \
    --setenv HOME /scratch/home --setenv PPM_RS_HOME /scratch/home/ppm-rs \
    --setenv NPM_CONFIG_USERCONFIG /dev/null --setenv npm_config_cache /scratch/npm-cache \
    --setenv PPM_PORT "$port" \
    --setenv PPM_RS_TEST_NPM_PACKAGE ppm-rs --setenv PROXY_PORT "$((port + 1))" \
    --setenv HTTPS_PROXY "http://127.0.0.1:$((port + 1))" --setenv https_proxy "http://127.0.0.1:$((port + 1))" \
    --setenv NO_PROXY localhost,127.0.0.1 --setenv no_proxy localhost,127.0.0.1 \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      cd /scratch/out/tarballs
      plat=$(ls | grep -E -- "-(linux|darwin|win32)-(x64|arm64)-" | head -1)
      main=$(ls *.tgz | grep -v -- "$plat" | head -1)
      npm install -g --prefix /scratch/prefix --offline --ignore-scripts --no-audit --no-fund "./$plat" >/scratch/npm.log 2>&1 \
        || { cat /scratch/npm.log; fail "npm install of $plat"; }
      npm install -g --prefix /scratch/prefix --offline --ignore-scripts --no-audit --no-fund --omit=optional "./$main" >>/scratch/npm.log 2>&1 \
        || { cat /scratch/npm.log; fail "npm install of $main"; }
      cd /scratch/elsewhere
      [ -z "$(ls -A)" ] || fail "the working directory is not empty"
      command -v ppm >/dev/null || fail "npm installed no ppm command"
      mkdir -p /scratch/graph && cd /scratch/graph && git init -q && git -c user.email=t@t -c user.name=t commit -q --allow-empty -m init
      cd /scratch/elsewhere
      ppm __serve__ "$PPM_PORT" 127.0.0.1 >/scratch/server.log 2>&1 &
      server=$!
      trap "kill $server 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do curl -fs "http://127.0.0.1:$PPM_PORT/api/health" >/dev/null && break; sleep 0.1; done
      curl -fs "http://127.0.0.1:$PPM_PORT/api/health" >/dev/null || { cat /scratch/server.log; fail "server did not answer"; }
      bun /tools/check.mjs || { echo "--- server log"; tail -40 /scratch/server.log; exit 1; }
    '
echo "PASS npm install runtime ($here, started outside the package, no network)"
