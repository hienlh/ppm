#!/usr/bin/env bash
# Checks scripts/npm-packages.ts end to end with stand-in binaries, offline, in a scratch folder:
# the packages it lays out, the tarballs `npm pack` makes of them, that npm's integrity is the sha512 the updater
# checks, and that the main package's shim runs the platform package's binary with its arguments and exit code.
# Never publishes, never logs in, never talks to the registry.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

name=$(sed -n 's/^pub const NPM_PACKAGE: &str = "\(.*\)";$/\1/p' "$repo/ppm-server/src/ops/upgrade.rs")
version=$(awk '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version *=/{gsub(/.*= *"|"/,""); print; exit}' "$repo/ppm-server/Cargo.toml")
[ -n "$name" ] && [ -n "$version" ] || fail "name/version not read"
stem=${name#@*/}
# npm names a scoped package's tarball <scope>-<name>-<version>.tgz.
tgz_stem=$(printf '%s' "${name#@}" | tr / -)
[ "$name" = "@hienlh/ppm" ] || fail "the package is $name, not @hienlh/ppm"
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) fail "unsupported host" ;; esac

mkdir -p "$scratch/bin" "$scratch/web/assets"
printf '#!/bin/sh\necho "fake-ppm args:$*"\nexit 7\n' >"$scratch/bin/ppm"
printf '#!/bin/sh\necho fake-walk\n' >"$scratch/bin/ppm-walk"
printf 'MZ-fake' >"$scratch/bin/ppm.exe"
printf '<html>web</html>' >"$scratch/web/index.html"
printf 'x' >"$scratch/web/assets/a.js"
chmod 755 "$scratch/bin/ppm" "$scratch/bin/ppm-walk"

out="$scratch/out"
bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --walk "$here=$scratch/bin/ppm-walk" \
  --bin "win32-x64=$scratch/bin/ppm.exe" --web "$scratch/web" --out "$out" --dry-run >"$scratch/log" 2>&1 \
  || { cat "$scratch/log"; fail "dry run failed"; }
grep -q "Nothing was published" "$scratch/log" || fail "no publish notice"
grep -q "not built (left out of optionalDependencies):" "$scratch/log" || fail "missing platforms not listed"

tb="$out/tarballs"
main_tgz="$tb/$tgz_stem-$version.tgz"
here_tgz="$tb/$tgz_stem-$here-$version.tgz"
win_tgz="$tb/$tgz_stem-win32-x64-$version.tgz"
for f in "$main_tgz" "$here_tgz" "$win_tgz"; do [ -f "$f" ] || { ls "$tb"; fail "missing $f"; }; done

tar -tzf "$here_tgz" | sort >"$scratch/here.list"
tar -tzf "$win_tgz" | sort >"$scratch/win.list"
tar -tzf "$main_tgz" | sort >"$scratch/main.list"
for e in package/package.json package/ppm package/ppm-walk package/web/index.html package/web/assets/a.js package/LICENSE \
  package/app/scripts/extension-host/main.js package/app/src/services/extension-host-worker.js \
  package/app/scripts/converters/docx.js package/app/scripts/converters/draft.js package/app/scripts/converters/spec-view.js \
  package/app/scripts/sdk-host/main.js package/app/scripts/sdk-host/session-worker.js \
  package/app/packages/ext-git-graph/package.json package/app/packages/ext-git-graph/src/extension.ts; do
  grep -qx "$e" "$scratch/here.list" || fail "$e not in $here_tgz"
done
grep -q 'test-harness' "$scratch/here.list" && fail "the extension's test harness was packed"
grep -qx package/ppm.exe "$scratch/win.list" || fail "ppm.exe not in the win32 package"
grep -qx package/app/scripts/extension-host/main.js "$scratch/win.list" || fail "app/ not in the win32 package"
grep -qx package/app/scripts/sdk-host/main.js "$scratch/win.list" || fail "the SDK host is not in the win32 package"
# The SDK is resolved at run time from node_modules, never bundled into the host (option C, sdk-host.md §4).
tar -xzOf "$here_tgz" package/app/scripts/sdk-host/main.js | grep -q '"@anthropic-ai/claude-agent-sdk"' || fail "the host does not name the SDK it resolves"
[ "$(tar -tzf "$here_tgz" | grep -c 'claude-agent-sdk')" -eq 0 ] || fail "the SDK was packed into the platform package"
grep -q '^package/ppm-walk' "$scratch/win.list" && fail "win32 package has a ppm-walk it was not given"
grep -qx package/console-host/ui/manifest.json "$scratch/win.list" || fail "the Console Host viewer package is not in the win32 package"
grep -qx package/console-host/ui/manifest.json.minisig "$scratch/win.list" || fail "the viewer package's signature is not in the win32 package"
grep -q '^package/console-host' "$scratch/here.list" && fail "a non-Windows package carries the Console Host viewer package"
grep -qx package/bin/ppm.js "$scratch/main.list" || fail "shim not in the main package"
grep -qx package/README.md "$scratch/main.list" || fail "README not in the main package"
grep -q "npm install -g @hienlh/ppm" <(tar -xzOf "$main_tgz" package/README.md) || fail "README does not give the install command"
cmp -s "$repo/README.md" <(tar -xzOf "$main_tgz" package/README.md) || fail "the main package's README is not the repository's README.md"
grep -q "npm uninstall" <(tar -xzOf "$main_tgz" package/README.md) && fail "README still says to uninstall the package it is"
# The TS build's entry files, which TS 0.27 autostart units run under bun, are in the main package at their TS paths.
for e in package/src/services/supervisor.ts package/src/index.ts; do
  grep -qx "$e" "$scratch/main.list" || fail "$e not in the main package"
done

mkdir -p "$scratch/inst/node_modules/$name" "$scratch/inst/node_modules/$name-$here"
export REPO="$repo"
tar -xzf "$main_tgz" -C "$scratch/inst/node_modules/$name" --strip-components=1
tar -xzf "$here_tgz" -C "$scratch/inst/node_modules/$name-$here" --strip-components=1
node -e '
const [main, plat, name, here, version] = process.argv.slice(1);
const m = require(main), p = require(plat);
const want = (c, msg) => { if (!c) { console.error("FAIL: " + msg); process.exit(1); } };
want(m.name === name && m.version === version, "main name/version");
want(m.bin && m.bin.ppm === "bin/ppm.js", "main bin");
// The launcher runs under bun, as the ppm of TS 0.27 did: nothing in the package asks for node.
want(m.engines === undefined, "main engines " + JSON.stringify(m.engines));
// Windows waits for 0.28.x: npm must refuse the main package there, even with a win32 platform package built.
want(JSON.stringify(m.os) === JSON.stringify(["darwin", "linux"]), "main os " + JSON.stringify(m.os));
want(m.files.includes("src"), "main files lack src/");
want(JSON.stringify(Object.keys(m.optionalDependencies).sort()) === JSON.stringify([name + "-" + here, name + "-win32-x64"].sort()), "optionalDependencies " + JSON.stringify(m.optionalDependencies));
want(Object.values(m.optionalDependencies).every((v) => v === version), "optionalDependencies pin the version");
const sdkPin = require(process.env.REPO + "/package.json").dependencies["@anthropic-ai/claude-agent-sdk"];
want(JSON.stringify(m.dependencies) === JSON.stringify({ "@anthropic-ai/claude-agent-sdk": sdkPin }) && /^\d+\.\d+\.\d+$/.test(sdkPin), "the main package depends on the exact SDK pin " + JSON.stringify(m.dependencies));
want(p.name === name + "-" + here && p.version === version, "platform name/version");
want(JSON.stringify(p.os) === JSON.stringify(["linux"]) && JSON.stringify(p.cpu) === JSON.stringify([here.split("-")[1]]), "platform os/cpu");
' "$scratch/inst/node_modules/$name/package.json" "$scratch/inst/node_modules/$name-$here/package.json" "$name" "$here" "$version"
[ -x "$scratch/inst/node_modules/$name-$here/ppm" ] || fail "binary lost its mode in the tarball"

# The shim runs by its own shebang with bun and no node anywhere on PATH.
shim="$scratch/inst/node_modules/$name/bin/ppm.js"
[ "$(head -1 "$shim")" = "#!/usr/bin/env bun" ] || fail "shim shebang: $(head -1 "$shim")"
mkdir -p "$scratch/bun-only"
ln -s "$(readlink -f "$(command -v bun)")" "$scratch/bun-only/bun"
for d in /usr/bin /bin; do [ ! -e "$d/node" ] || fail "$d/node exists: this check needs a PATH without node"; done
set +e
got=$(env PATH="$scratch/bun-only:/usr/bin:/bin" "$shim" one "two words")
code=$?
set -e
[ "$got" = "fake-ppm args:one two words" ] || fail "shim output: $got"
[ "$code" -eq 7 ] || fail "shim exit code $code"

# Each TS entry file, run as TS 0.27's autostart runs it, starts the same binary with its arguments and exit code.
for entry in src/services/supervisor.ts src/index.ts; do
  set +e
  got=$(bun run "$scratch/inst/node_modules/$name/$entry" __supervise__ 8080 0.0.0.0 --share)
  code=$?
  set -e
  [ "$got" = "fake-ppm args:__supervise__ 8080 0.0.0.0 --share" ] || fail "$entry output: $got"
  [ "$code" -eq 7 ] || fail "$entry exit code $code"
done

# The modules TS 0.27's supervisor imports while it exits to upgrade (TS_IMPORT_STANDINS) are in the main package, import
# nothing (a missing file pulled in would hang 0.27 as the missing module did), and export what 0.27 calls.
for stub in src/services/cloud-ws.service.ts src/services/ppm-instance-locks.ts; do
  grep -qx "package/$stub" "$scratch/main.list" || fail "$stub not in the main package"
  if grep -qE '^[[:space:]]*(import|export .* from)|require\(' "$scratch/inst/node_modules/$name/$stub"; then fail "$stub imports something"; fi
done
STUBS="$scratch/inst/node_modules/$name/src/services" bun -e '
const d = process.env.STUBS;
const ws = await import(`${d}/cloud-ws.service.ts`);
const locks = await import(`${d}/ppm-instance-locks.ts`);
ws.disconnect(); ws.connect({}); ws.send({}); ws.onCommand(() => {});
if (ws.isConnected() !== false) throw new Error("isConnected");
locks.handOffSupervisorInstance();
if ((await locks.reclaimSupervisorInstance()) !== null) throw new Error("reclaimSupervisorInstance");
' || fail "the exit stubs do not export what 0.27 calls"

# The integrity npm records for a tarball is the `sha512-<base64>` of its bytes, which the updater checks
# (`verify_integrity`): the dry run prints npm's, compared here with one computed independently.
ours="sha512-$(openssl dgst -sha512 -binary "$here_tgz" | base64 -w0)"
grep -F "$(basename "$here_tgz") " "$scratch/log" | grep -qF " $ours" || { cat "$scratch/log"; fail "npm integrity is not $ours"; }

# A rerun into the same --out is refused and leaves the earlier output as it was; a fresh --out has only this
# run's files (web/old.js renamed to web/new.js between the runs must not ship both).
printf 'old' >"$scratch/web/old.js"
bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --out "$scratch/rerun" >/dev/null 2>&1 \
  || fail "first run into rerun/ failed"
mv "$scratch/web/old.js" "$scratch/web/new.js"
before=$(find "$scratch/rerun" -type f | sort | xargs sha256sum)
if bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --out "$scratch/rerun" >"$scratch/rerun.log" 2>&1; then
  fail "a second run into a used --out was not refused"
fi
grep -q "is not empty" "$scratch/rerun.log" || { cat "$scratch/rerun.log"; fail "refusal message"; }
[ "$(find "$scratch/rerun" -type f | sort | xargs sha256sum)" = "$before" ] || fail "a refused rerun changed the earlier output"
bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --out "$scratch/rerun2" >/dev/null 2>&1 \
  || fail "run into a fresh --out failed"
[ -f "$scratch/rerun2/packages/$stem-$here/web/new.js" ] || fail "new.js missing"
[ ! -e "$scratch/rerun2/packages/$stem-$here/web/old.js" ] || fail "stale old.js shipped"

# A contract-test build (it carries the name of the env that redirects its updater) is never packaged.
printf '#!/bin/sh\n# PPM_RS_TEST_NPM_PACKAGE\n' >"$scratch/bin/ppm-contract"
if bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm-contract" --web "$scratch/web" --out "$scratch/contract" >"$scratch/contract.log" 2>&1; then
  fail "a contract-test binary was packaged"
fi
grep -q "contract-test build" "$scratch/contract.log" || { cat "$scratch/contract.log"; fail "contract-test refusal message"; }
[ ! -e "$scratch/contract" ] || fail "a refused contract-test binary left output behind"

if grep -nE "npm\", \"publish|'publish'|npm publish|\"adduser\"|\"login\"" "$repo/scripts/npm-packages.ts" | grep -v '^[0-9]*: *//' ; then
  fail "the packaging script mentions a publish or login command"
fi
echo "PASS npm-packages dry run ($name@$version: $here + win32-x64)"
