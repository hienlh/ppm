#!/usr/bin/env bash
# The in-app upgrade of an npm or bun global install (ppm/95 T5), end to end, with no network. The packages
# scripts/npm-packages.ts lays out from a real (ordinary) binary are published to a fake registry on loopback as the
# current version A and a next beta B (the same binary, its package versions moved, a marker byte appended). `ppm` is
# installed globally at A, once with `npm install -g --prefix`, once with `bun install -g`, and started outside the
# package. Its update check reaches "registry.npmjs.org" through a fake HTTPS peer (npm-dist-tags-peer.mjs) whose
# `next` tag names B, and which reads a package's metadata for a version from the fake registry. Then, before B, no
# update is offered and apply installs nothing (A stays), with the reason, when `next` is on (ops/upgrade_offer.rs, the
# rule TS 0.27.4 holds too):
# - a version the registry does not have;
# - C, a release whose main package names no package for this machine (a release cut without one platform);
# - D, a release whose main package names this machine's package but that package is not published yet (the window
#   seen at 0.28.0-beta.3, when the main package was visible minutes before the platform packages);
# - with `next` on B, POST /api/upgrade/apply runs that package manager on that same install and answers success, after which the platform
#   package beside the running binary is B (marker byte included) while the old binary kept running.
# The server is `__serve__` (no supervisor), so the answer says to restart by hand.
#
#   PPM_RS_BINARY=<ordinary ppm-server> PPM_WEB_DIST=dist/web bash tests/packaging/npm-upgrade-in-app.sh
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
web=${PPM_WEB_DIST:-"$repo/dist/web"}
port=${PPM_RS_PORT:-18571}
[ -x "$binary" ] || { echo "no binary: $binary" >&2; exit 1; }
[ -f "$web/index.html" ] || { echo "no web UI at $web (set PPM_WEB_DIST)" >&2; exit 1; }
if grep -aqF PPM_RS_TEST_NPM_PACKAGE "$binary"; then echo "a contract-tests build; give an ordinary one: $binary" >&2; exit 1; fi
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) echo "unsupported host" >&2; exit 1 ;; esac
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

bun "$repo/scripts/npm-packages.ts" --bin "$here=$binary" --web "$web" --out "$scratch/a" >"$scratch/pack.log" 2>&1 \
  || { cat "$scratch/pack.log"; fail "laying out the packages"; }
a=$(node -p 'require(process.argv[1]).version' "$scratch/a/packages/ppm/package.json")
b="${a%-*}-beta.999"
cp -r "$scratch/a" "$scratch/b"
for f in "$scratch/b/packages/ppm/package.json" "$scratch/b/packages/ppm-$here/package.json"; do
  node -e '
const f = process.argv[1], v = process.argv[2], m = require(f);
m.version = v;
for (const k of Object.keys(m.optionalDependencies ?? {})) m.optionalDependencies[k] = v;
require("fs").writeFileSync(f, JSON.stringify(m, null, 2));
' "$f" "$b"
done
printf 'B' >>"$scratch/b/packages/ppm-$here/ppm"
# C: only a main package, naming a platform package for another machine and none for this one.
c="${a%-*}-beta.997"
mkdir -p "$scratch/c/packages"
cp -r "$scratch/a/packages/ppm" "$scratch/c/packages/ppm"
case "$here" in linux-x64) other=linux-arm64 ;; *) other=linux-x64 ;; esac
node -e '
const f = process.argv[1], v = process.argv[2], m = require(f);
m.version = v;
m.optionalDependencies = { [`${m.name}-${process.argv[3]}`]: v };
require("fs").writeFileSync(f, JSON.stringify(m, null, 2));
' "$scratch/c/packages/ppm/package.json" "$c" "$other"
# D: only a main package, naming this machine's platform package, which is not published.
d="${a%-*}-beta.996"
mkdir -p "$scratch/d/packages"
cp -r "$scratch/a/packages/ppm" "$scratch/d/packages/ppm"
node -e '
const f = process.argv[1], v = process.argv[2], m = require(f);
m.version = v;
m.optionalDependencies = { [`${m.name}-${process.argv[3]}`]: v };
require("fs").writeFileSync(f, JSON.stringify(m, null, 2));
' "$scratch/d/packages/ppm/package.json" "$d" "$here"
mkdir -p "$scratch/tarballs"
: >"$scratch/npmrc-empty"
for p in "$scratch"/a/packages/* "$scratch"/b/packages/* "$scratch"/c/packages/* "$scratch"/d/packages/*; do
  (cd "$p" && NPM_CONFIG_USERCONFIG="$scratch/npmrc-empty" npm pack --offline --ignore-scripts --pack-destination "$scratch/tarballs" >/dev/null 2>&1) \
    || fail "npm pack $p"
done
bash "$repo/tests/packaging/fake-registry-sdk.sh" "$scratch/tarballs" || fail "packing the SDK"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=registry.npmjs.org -addext subjectAltName=DNS:registry.npmjs.org \
  -keyout "$scratch/peer.key" -out "$scratch/peer.pem" 2>/dev/null
mkdir -p "$scratch/home" "$scratch/elsewhere"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$(command -v bun)" /tools/bun \
    --ro-bind "$node_home" /tools/node \
    --ro-bind "$repo/tests/packaging/fake-npm-registry.mjs" /tools/registry.mjs \
    --ro-bind "$repo/tests/packaging/npm-dist-tags-peer.mjs" /tools/peer.mjs \
    --chdir /scratch/elsewhere \
    --setenv PATH /tools:/tools/node/bin:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv NPM_CONFIG_USERCONFIG /dev/null --setenv npm_config_cache /scratch/npm-cache \
    --setenv npm_config_registry "http://127.0.0.1:$port/" --setenv BUN_CONFIG_REGISTRY "http://127.0.0.1:$port/" \
    --setenv HTTPS_PROXY "http://127.0.0.1:$((port + 1))" --setenv https_proxy "http://127.0.0.1:$((port + 1))" \
    --setenv NO_PROXY localhost,127.0.0.1 --setenv no_proxy localhost,127.0.0.1 \
    --setenv CURL_CA_BUNDLE /scratch/peer.pem \
    --setenv DIST_TAGS_FILE /scratch/dist-tags.json --setenv ASKED_LOG /scratch/asked.log \
    --setenv PORT "$port" --setenv A "$a" --setenv B "$b" --setenv C "$c" --setenv D "$d" --setenv HERE "$here" \
    --setenv REGISTRY "http://127.0.0.1:$port" \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      bun /tools/registry.mjs /scratch/tarballs "$PORT" >/scratch/registry.log 2>&1 &
      pids=$!
      bun /tools/peer.mjs "$((PORT + 1))" "$((PORT + 2))" /scratch/peer.pem /scratch/peer.key >/scratch/peer.log 2>&1 &
      pids="$pids $!"
      trap "kill $pids 2>/dev/null || true" EXIT
      for i in $(seq 1 50); do curl -fs "http://127.0.0.1:$PORT/@hienlh%2fppm" >/dev/null && break; sleep 0.1; done

      # One install, one server, run from the installed binary itself (the bin launcher would be its parent):
      # <how> <platform package folder> <server port>
      run() {
        local how=$1 pkg=$2 sport=$3 home=/scratch/home/$1 token base auth answer
        local log=/scratch/server-$how.log
        PPM_RS_HOME=$home "$pkg/ppm" __serve__ "$sport" 127.0.0.1 >"$log" 2>&1 &
        local server=$!
        base="http://127.0.0.1:$sport"
        for i in $(seq 1 100); do curl -fs "$base/api/health" >/dev/null && break; sleep 0.1; done
        curl -fs "$base/api/health" >/dev/null || { cat "$log"; fail "$how: the server did not answer"; }
        [ "$(readlink "/proc/$server/exe")" = "$pkg/ppm" ] || fail "$how: the server is not the installed binary: $(readlink "/proc/$server/exe")"
        token=$(bun -e "const { Database } = require(\"bun:sqlite\"); console.log(new Database(\"$home/ppm-rs.db\", { readonly: true }).query(\"SELECT token FROM auth\").get().token)")
        auth="Authorization: Bearer $token"
        curl -fs -X PUT -H "$auth" -H "Content-Type: application/json" -d "{\"channel\":\"beta\"}" "$base/api/upgrade/channel" >/dev/null \
          || fail "$how: setting the beta channel"
        answer=$(curl -fs -H "$auth" "$base/api/upgrade?refresh=1")
        echo "$answer" | grep -q "\"installMethod\":\"$how\"" || fail "$how: installMethod: $answer"

        # A version the registry does not have, a release with no package for this machine, and one whose package for
        # this machine is not published yet: none is offered, and apply installs nothing and says why.
        for pair in "${A%-*}-beta.998|is not on the registry" "$C|has no build for $HERE" "$D|@hienlh/ppm-$HERE@$D is not on the registry yet"; do
          missing=${pair%%|*} why=${pair#*|}
          printf "{\"latest\":\"0.27.9\",\"next\":\"%s\"}" "$missing" >/scratch/dist-tags.json
          answer=$(curl -fs -H "$auth" "$base/api/upgrade?refresh=1")
          echo "$answer" | grep -q "\"availableVersion\":null" || { cat /scratch/asked.log 2>/dev/null | tail -8; fail "$how: $missing was offered: $answer"; }
          answer=$(curl -s -X POST -H "$auth" "$base/api/upgrade/apply")
          echo "$answer" | grep -qF "v$missing is not offered on this machine yet" || { grep -i -e registry -e upgrade -e npm "$log" | tail -8; fail "$how: apply did not refuse $missing with the reason: $answer"; }
          echo "$answer" | grep -qF "$why" || fail "$how: the refusal of $missing does not say \"$why\": $answer"
          grep -q "\"version\": \"$A\"" "$pkg/package.json" || fail "$how: refusing $missing changed the platform package"
          kill -0 "$server" || fail "$how: the server died refusing $missing"
          echo "PASS $how: $missing is not offered and apply installs nothing, saying \"$why\"; $A stays"
        done

        printf "{\"latest\":\"0.27.9\",\"next\":\"%s\"}" "$B" >/scratch/dist-tags.json
        answer=$(curl -s -X POST -H "$auth" "$base/api/upgrade/apply")
        echo "$answer" | grep -q "\"success\":true" || { tail -5 "$log"; fail "$how: apply: $answer"; }
        echo "$answer" | grep -q "\"newVersion\":\"$B\"" || fail "$how: newVersion: $answer"
        echo "$answer" | grep -q "\"restart\":false" || fail "$how: no supervisor, yet restart: $answer"
        grep -q "\"version\": \"$B\"" "$pkg/package.json" || fail "$how: the platform package is not $B: $(cat "$pkg/package.json")"
        [ "$(tail -c 1 "$pkg/ppm")" = B ] || fail "$how: the binary beside it is not the new one"
        kill -0 "$server" || fail "$how: the server died during the upgrade"
        case "$(readlink "/proc/$server/exe")" in *"(deleted)") ;; *) fail "$how: the running binary was written over in place" ;; esac
        kill "$server"; wait "$server" 2>/dev/null || true
        echo "PASS $how: apply ran $how on its own install: $A -> $B, the old binary kept running"
      }

      npm install -g --prefix /scratch/npm --no-audit --no-fund "@hienlh/ppm@$A" >/scratch/npm-a.log 2>&1 || { cat /scratch/npm-a.log; fail "npm install A"; }
      [ -x /scratch/npm/bin/ppm ] || fail "npm installed no ppm command"
      run npm "/scratch/npm/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-$HERE" "$((PORT + 3))"

      BUN_INSTALL=/scratch/bun bun install -g --no-cache "@hienlh/ppm@$A" >/scratch/bun-a.log 2>&1 || { cat /scratch/bun-a.log; fail "bun install A"; }
      [ -L /scratch/bun/bin/ppm ] || fail "bun installed no ppm command"
      run bun "/scratch/bun/install/global/node_modules/@hienlh/ppm-$HERE" "$((PORT + 4))"

      others=$(grep -vi -e "^CONNECT registry.npmjs.org:443 " -e "^GET /-/package/@hienlh%2fppm/dist-tags$" -e "^GET /@hienlh%2fppm[^/]*/[^/]*$" /scratch/asked.log || true)
      [ -z "$others" ] || fail "the server asked the HTTPS peer for something else: $others"
    '
echo "PASS in-app upgrade of npm and bun installs ($a -> $b, offline)"
