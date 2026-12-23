#!/usr/bin/env bash
# scripts/npm-publish.sh against a writable fake registry on loopback (ppm/95 T9), in a network namespace of its own:
# nothing reaches npmjs.org. Stand-in binaries for two platforms are laid out and packed by scripts/npm-packages.ts
# --pack, as the publish workflow does, then:
# - `--dry-run` uploads nothing;
# - NPM_DIST_TAG puts a prerelease on another dist-tag, and `latest` is refused for one;
# - a beta goes to `next`, every platform package before the main package, and `npm install -g` of the main package
#   from that registry then installs this machine's platform package;
# - a re-run (after a partial publish) skips what is there and publishes the rest;
# - a stable version goes to `latest`;
# - a main package naming a platform package that is not in the folder is refused before anything is published.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
port=${PPM_RS_PORT:-18561}
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) echo "unsupported host" >&2; exit 1 ;; esac
other=darwin-arm64
node_home=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

mkdir -p "$scratch/bin" "$scratch/web" "$scratch/sdk"
printf '#!/bin/sh\necho stand-in-ppm\n' >"$scratch/bin/ppm"
printf 'not this machine\n' >"$scratch/bin/ppm-other"
chmod 755 "$scratch/bin/ppm"
printf '<html>web</html>' >"$scratch/web/index.html"
bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --bin "$other=$scratch/bin/ppm-other" --web "$scratch/web" \
    --out "$scratch/beta" --pack --partial >"$scratch/pack.log" 2>&1 || { cat "$scratch/pack.log"; fail "packing"; }
beta=$(node -p 'require(process.argv[1]).version' "$scratch/beta/packages/ppm/package.json")
case "$beta" in *-*) ;; *) fail "the checkout's version $beta is not a prerelease; this test expects one" ;; esac
for f in repository publishConfig; do
    node -e 'const m = require(process.argv[1]); if (!m[process.argv[2]]) process.exit(1)' "$scratch/beta/packages/ppm/package.json" "$f" \
        || fail "the main package has no $f"
done
[ "$(node -p 'require(process.argv[1]).repository.url' "$scratch/beta/packages/ppm-$here/package.json")" = git+https://github.com/hienlh/ppm.git ] \
    || fail "the platform package's repository is not hienlh/ppm (provenance would be refused)"

# The stable version: the same packages under 0.28.0-style version, repacked.
stable=${beta%%-*}
cp -r "$scratch/beta/packages" "$scratch/stable-packages"
for d in "$scratch"/stable-packages/*; do
    node -e '
const f = process.argv[1], v = process.argv[2], m = require(f);
m.version = v;
for (const k of Object.keys(m.optionalDependencies ?? {})) m.optionalDependencies[k] = v;
require("fs").writeFileSync(f, JSON.stringify(m, null, 2));
' "$d/package.json" "$stable"
done
mkdir -p "$scratch/stable"
: >"$scratch/npmrc-empty"
for d in "$scratch"/stable-packages/*; do
    (cd "$d" && NPM_CONFIG_USERCONFIG="$scratch/npmrc-empty" npm pack --offline --ignore-scripts --pack-destination "$scratch/stable" >/dev/null 2>&1) \
        || fail "packing $d"
done
# A folder missing one platform package the main package names.
mkdir -p "$scratch/partial"
cp "$scratch/beta/tarballs"/*.tgz "$scratch/partial/"
rm "$scratch/partial/"*"-$other-"*.tgz
# The same beta built again: the other platform's binary differs by one byte.
mkdir -p "$scratch/rebuilt"
cp "$scratch/beta/tarballs"/*.tgz "$scratch/rebuilt/"
rm "$scratch/rebuilt/"*"-$other-"*.tgz
cp -r "$scratch/beta/packages/ppm-$other" "$scratch/rebuilt-other"
printf 'x' >>"$scratch/rebuilt-other/ppm"
(cd "$scratch/rebuilt-other" && NPM_CONFIG_USERCONFIG=/dev/null npm pack --offline --ignore-scripts --pack-destination "$scratch/rebuilt" >/dev/null 2>&1) \
    || fail "packing the rebuilt platform package"
# The SDK and its peers, which `npm install -g` of the main package fetches.
bash "$repo/tests/packaging/fake-registry-sdk.sh" "$scratch/sdk" || fail "packing the SDK"
mkdir -p "$scratch/home" "$scratch/prefix"
printf '//127.0.0.1:%s/:_authToken=fake-token-for-loopback\nregistry=http://127.0.0.1:%s/\n' "$port" "$port" >"$scratch/npmrc"

bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
    --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
    --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
    --bind "$scratch" /scratch --ro-bind "$(command -v bun)" /tools/bun \
    --ro-bind "$node_home" /tools/node \
    --ro-bind "$repo/tests/packaging/fake-npm-registry.mjs" /tools/registry.mjs \
    --ro-bind "$repo/scripts/npm-publish.sh" /tools/npm-publish.sh \
    --chdir /scratch \
    --setenv PATH /tools:/tools/node/bin:/usr/bin \
    --setenv HOME /scratch/home \
    --setenv NPM_CONFIG_USERCONFIG /scratch/npmrc --setenv npm_config_cache /scratch/npm-cache \
    --setenv PORT "$port" --setenv BETA "$beta" --setenv STABLE "$stable" --setenv HERE "$here" --setenv OTHER "$other" \
    /bin/bash -c '
      set -euo pipefail
      fail() { echo "FAIL: $*" >&2; exit 1; }
      bun /tools/registry.mjs /scratch/sdk "$PORT" --writable >/scratch/registry.log 2>&1 &
      registry=$!
      trap "kill $registry 2>/dev/null || true" EXIT
      for i in $(seq 1 50); do curl -fs "http://127.0.0.1:$PORT/zod" >/dev/null && break; sleep 0.1; done
      published() { grep "^published " /scratch/registry.log || true; }

      bash /tools/npm-publish.sh /scratch/beta/tarballs --dry-run >/scratch/dry.log 2>&1 || { cat /scratch/dry.log; fail "dry run"; }
      [ -z "$(published)" ] || fail "the dry run published: $(published)"
      curl -fs "http://127.0.0.1:$PORT/@hienlh%2fppm" >/dev/null && fail "the dry run left @hienlh/ppm on the registry"
      echo "PASS --dry-run uploads nothing"

      NPM_DIST_TAG=rust-beta bash /tools/npm-publish.sh /scratch/beta/tarballs --dry-run >/scratch/dry-tag.log 2>&1 || { cat /scratch/dry-tag.log; fail "dry run to rust-beta"; }
      grep -q "to dist-tag rust-beta (dry run)" /scratch/dry-tag.log || { cat /scratch/dry-tag.log; fail "NPM_DIST_TAG did not choose the dist-tag"; }
      NPM_DIST_TAG=latest bash /tools/npm-publish.sh /scratch/beta/tarballs --dry-run >/scratch/dry-latest.log 2>&1 && { cat /scratch/dry-latest.log; fail "a prerelease went to latest"; }
      grep -q "never goes to latest" /scratch/dry-latest.log || { cat /scratch/dry-latest.log; fail "refused, but not for latest"; }
      [ -z "$(published)" ] || fail "the dist-tag dry runs published: $(published)"
      echo "PASS NPM_DIST_TAG puts a prerelease on its dist-tag, never on latest"

      bash /tools/npm-publish.sh /scratch/partial >/scratch/partial.log 2>&1 && { cat /scratch/partial.log; fail "published a main package naming a missing platform package"; }
      grep -q "the main package names" /scratch/partial.log || { cat /scratch/partial.log; fail "refused, but not for the missing platform package"; }
      [ -z "$(published)" ] || fail "a refused folder published: $(published)"
      echo "PASS a main package naming a platform package that is not there is refused before any publish"

      # A partial publish: one platform package is already there.
      npm publish /scratch/beta/tarballs/hienlh-ppm-$HERE-$BETA.tgz --access public --tag next >/scratch/first.log 2>&1 || { cat /scratch/first.log; fail "the first platform package"; }
      bash /tools/npm-publish.sh /scratch/beta/tarballs >/scratch/beta.log 2>&1 || { cat /scratch/beta.log; fail "publishing the beta"; }
      grep -q "@hienlh/ppm-$HERE@$BETA is already published: skipped" /scratch/beta.log || { cat /scratch/beta.log; fail "the published platform package was not skipped"; }
      want="published @hienlh/ppm-$HERE@$BETA next
published @hienlh/ppm-$OTHER@$BETA next
published @hienlh/ppm@$BETA next"
      [ "$(published)" = "$want" ] || fail "publish order/tags: $(published)"
      tags=$(curl -fs "http://127.0.0.1:$PORT/@hienlh%2fppm" | node -e "process.stdout.write(JSON.stringify(JSON.parse(require(\"fs\").readFileSync(0,\"utf8\"))[\"dist-tags\"]))")
      [ "$tags" = "{\"next\":\"$BETA\",\"latest\":\"$BETA\"}" ] || fail "dist-tags after a first beta: $tags"
      echo "PASS a beta goes to next, platform packages first, finishing a partial publish"

      bash /tools/npm-publish.sh /scratch/beta/tarballs >/scratch/again.log 2>&1 || { cat /scratch/again.log; fail "a re-run"; }
      [ "$(grep -c "already published: skipped" /scratch/again.log)" = 3 ] || { cat /scratch/again.log; fail "a re-run did not skip all three"; }
      [ "$(published | wc -l)" = 3 ] || fail "a re-run published again"
      echo "PASS a re-run skips what is published"

      bash /tools/npm-publish.sh /scratch/rebuilt >/scratch/rebuilt.log 2>&1 && { cat /scratch/rebuilt.log; fail "another build of a published version went on"; }
      grep -q "@hienlh/ppm-$OTHER@$BETA is already published from another build" /scratch/rebuilt.log || { cat /scratch/rebuilt.log; fail "the other build was not named"; }
      [ "$(published | wc -l)" = 3 ] || fail "another build published something"
      echo "PASS another build of a published version stops the run"

      npm install -g --prefix /scratch/prefix --legacy-peer-deps --no-audit --no-fund "@hienlh/ppm@$BETA" >/scratch/install.log 2>&1 || { cat /scratch/install.log; fail "installing the published beta"; }
      [ "$(/scratch/prefix/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-$HERE/ppm)" = stand-in-ppm ] || fail "the installed platform binary"
      [ ! -e "/scratch/prefix/lib/node_modules/@hienlh/ppm/node_modules/@hienlh/ppm-$OTHER" ] || fail "npm installed the other platform"
      echo "PASS npm install -g of the published beta installs this machine'"'"'s platform package"

      bash /tools/npm-publish.sh /scratch/stable >/scratch/stable.log 2>&1 || { cat /scratch/stable.log; fail "publishing the stable"; }
      [ "$(published | tail -3 | cut -d" " -f3 | sort -u)" = latest ] || fail "the stable was not published to latest: $(published)"
      tags=$(curl -fs "http://127.0.0.1:$PORT/@hienlh%2fppm" | node -e "process.stdout.write(JSON.stringify(JSON.parse(require(\"fs\").readFileSync(0,\"utf8\"))[\"dist-tags\"]))")
      [ "$tags" = "{\"next\":\"$BETA\",\"latest\":\"$STABLE\"}" ] || fail "dist-tags after the stable: $tags"
      echo "PASS a stable goes to latest and leaves next"
    '
echo "PASS npm publish order ($beta, $stable; offline)"
