#!/usr/bin/env bash
# A machine the main package's `os` leaves out keeps its TS install when TS 0.27's updater offers it 0.28 (ppm/95
# T12). Windows has no Rust binary until 0.28.x, so `@hienlh/ppm` lists only darwin and linux (`MAIN_OS` in
# scripts/npm-packages.ts); a TS 0.27 machine on Windows following the beta channel still sees 0.28.0-beta.N on the
# `next` tag and runs `npm install -g @hienlh/ppm@<it>` or `bun install -g --no-cache @hienlh/ppm@<it>`
# (`upgrade.service.ts` `buildUpgradeCommand`). There is no Windows here, so this host stands in for it: the main
# package laid out by the script is repacked with `os` naming every system but this one, then installed over a TS
# stand-in from a fake registry on loopback, inside a network namespace of its own. Nothing is published.
#
# npm refuses (EBADPLATFORM, exit 1), so TS's updater reports "Install failed" and restarts nothing. bun skips the
# package and leaves the TS files in place, but exits 0 (measured on bun 1.3.11): TS's updater then reports success
# and restarts into the same 0.27 install. Both leave a working TS install, which is what this checks; the bun exit
# code is printed, not asserted.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
port=${PPM_RS_PORT:-18541}
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) echo "unsupported host" >&2; exit 1 ;; esac
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$scratch/bin" "$scratch/web" "$scratch/tarballs" "$scratch/ts/bin" "$scratch/home" "$scratch/elsewhere"
printf '#!/bin/sh\necho rust\n' >"$scratch/bin/ppm"
chmod 755 "$scratch/bin/ppm"
printf '<html>web</html>' >"$scratch/web/index.html"
: >"$scratch/npmrc-empty"
packdir() { (cd "$1" && NPM_CONFIG_USERCONFIG="$scratch/npmrc-empty" npm pack --offline --ignore-scripts --pack-destination "$scratch/tarballs" >/dev/null 2>&1) || fail "npm pack $1"; }

bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --out "$scratch/out" >"$scratch/pack.log" 2>&1 \
  || { cat "$scratch/pack.log"; fail "laying out the packages"; }
main="$scratch/out/packages/ppm"
version=$(node -p 'require(process.argv[1]).version' "$main/package.json")
os=$(node -p 'JSON.stringify(require(process.argv[1]).os)' "$main/package.json")
[ "$os" = '["darwin","linux"]' ] || fail "the main package's os is $os"
# This host plays the part of a system the package leaves out.
node -e '
const f = process.argv[1], m = require(f);
m.os = ["darwin", "linux", "win32", "freebsd"].filter((o) => o !== process.platform);
require("fs").writeFileSync(f, JSON.stringify(m, null, 2));
' "$main/package.json"
packdir "$main"
packdir "$scratch/out/packages/ppm-$here"
bash "$repo/tests/packaging/fake-registry-sdk.sh" "$scratch/tarballs" || fail "packing the SDK"

# The TS install already there: 0.27.9, its `ppm` command and the entry file its autostart runs.
cat >"$scratch/ts/package.json" <<'EOF'
{"name":"@hienlh/ppm","version":"0.27.9","bin":{"ppm":"bin/ppm.js"},"files":["bin","src"]}
EOF
printf '#!/usr/bin/env node\nconsole.log("ts-0.27.9")\n' >"$scratch/ts/bin/ppm.js"
mkdir -p "$scratch/ts/src/services"
printf 'console.log("ts supervisor")\n' >"$scratch/ts/src/services/supervisor.ts"
packdir "$scratch/ts"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$(command -v bun)" /tools/bun \
    --ro-bind "$node_home" /tools/node \
    --ro-bind "$repo/tests/packaging/fake-npm-registry.mjs" /tools/registry.mjs \
    --chdir /scratch/elsewhere \
    --setenv PATH /tools:/tools/node/bin:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv NPM_CONFIG_USERCONFIG /dev/null --setenv npm_config_cache /scratch/npm-cache \
    --setenv npm_config_registry "http://127.0.0.1:$port/" \
    --setenv BUN_INSTALL /scratch/bun --setenv BUN_CONFIG_REGISTRY "http://127.0.0.1:$port/" \
    --setenv PORT "$port" --setenv VERSION "$version" \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      bun /tools/registry.mjs /scratch/tarballs "$PORT" >/scratch/registry.log 2>&1 &
      registry=$!
      trap "kill $registry 2>/dev/null || true" EXIT
      for i in $(seq 1 50); do curl -fs "http://127.0.0.1:$PORT/@hienlh%2fppm" >/dev/null && break; sleep 0.1; done

      # npm, as TS installed with it and as its updater runs it.
      npm install -g --prefix /scratch/npm --no-audit --no-fund @hienlh/ppm@0.27.9 >/scratch/npm-ts.log 2>&1 \
        || { cat /scratch/npm-ts.log; fail "installing the TS stand-in with npm"; }
      [ "$(/scratch/npm/bin/ppm)" = ts-0.27.9 ] || fail "the TS stand-in does not run"
      set +e
      npm install -g --prefix /scratch/npm --no-audit --no-fund "@hienlh/ppm@$VERSION" >/scratch/npm-up.log 2>&1
      code=$?
      set -e
      [ "$code" -ne 0 ] || { cat /scratch/npm-up.log; fail "npm installed $VERSION on a system its os leaves out"; }
      grep -q EBADPLATFORM /scratch/npm-up.log || grep -q "notsup Unsupported platform" /scratch/npm-up.log \
        || { cat /scratch/npm-up.log; fail "npm failed, but not for the platform"; }
      [ "$(/scratch/npm/bin/ppm)" = ts-0.27.9 ] || fail "npm left the TS install broken"
      grep -q "\"version\": *\"0.27.9\"" /scratch/npm/lib/node_modules/@hienlh/ppm/package.json || fail "npm replaced the TS install"
      [ -f /scratch/npm/lib/node_modules/@hienlh/ppm/src/services/supervisor.ts ] || fail "npm removed the TS entry file"
      echo "PASS npm refuses @hienlh/ppm@$VERSION here (exit $code) and keeps TS 0.27.9"

      # bun, as TS installed with it and as its updater runs it.
      bun install -g --no-cache @hienlh/ppm@0.27.9 >/scratch/bun-ts.log 2>&1 || { cat /scratch/bun-ts.log; fail "installing the TS stand-in with bun"; }
      [ "$(/scratch/bun/bin/ppm)" = ts-0.27.9 ] || fail "the TS stand-in does not run under bun"
      set +e
      bun install -g --no-cache "@hienlh/ppm@$VERSION" >/scratch/bun-up.log 2>&1
      code=$?
      set -e
      pkg=/scratch/bun/install/global/node_modules/@hienlh/ppm
      [ "$(/scratch/bun/bin/ppm)" = ts-0.27.9 ] || { cat /scratch/bun-up.log; fail "bun left the TS install broken"; }
      grep -q "\"version\": *\"0.27.9\"" "$pkg/package.json" || fail "bun replaced the TS install"
      [ "$(cat "$pkg/src/services/supervisor.ts")" = "console.log(\"ts supervisor\")" ] || fail "bun replaced the TS entry file"
      echo "PASS bun keeps TS 0.27.9 when offered @hienlh/ppm@$VERSION here (bun exit $code: 0 means TS reports a success)"
    '
echo "PASS main package os refusal ($version, offline)"
