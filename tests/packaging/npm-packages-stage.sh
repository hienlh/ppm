#!/usr/bin/env bash
# Checks `scripts/npm-packages.ts --stage` offline, in a scratch folder, with stand-in binaries: a staged platform folder
# (a release folder as ~/.local/share/ppm-rs-release/<sha> holds one) carries the pinned Claude Agent SDK in
# node_modules/ beside app/, and its own SDK host loads it (`hello.sdk` is the pin); a folder without it fails the
# check, so a release folder missing the SDK is refused at staging, not found when the switch is turned on.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

name=$(sed -n 's/^pub const NPM_PACKAGE: &str = "\(.*\)";$/\1/p' "$repo/ppm-server/src/ops/upgrade.rs")
stem=${name#@*/}
pin=$(node -p 'require(process.argv[1]).dependencies["@anthropic-ai/claude-agent-sdk"]' "$repo/package.json")
case "$(uname -m)" in x86_64) here=linux-x64 ;; aarch64) here=linux-arm64 ;; *) fail "unsupported host" ;; esac

mkdir -p "$scratch/bin" "$scratch/web"
printf '#!/bin/sh\nexit 0\n' >"$scratch/bin/ppm"
printf '<html>web</html>' >"$scratch/web/index.html"
chmod 755 "$scratch/bin/ppm"

# --stage needs a real folder: never a dry run, whose tarballs must not carry the SDK.
if bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --dry-run --stage >"$scratch/refused" 2>&1; then
  fail "--stage with --dry-run was accepted"
fi
grep -q -- "--stage lays out release folders" "$scratch/refused" || { cat "$scratch/refused"; fail "no reason given for refusing --stage --dry-run"; }

out="$scratch/out"
bun "$repo/scripts/npm-packages.ts" --bin "$here=$scratch/bin/ppm" --web "$scratch/web" --out "$out" --stage >"$scratch/log" 2>&1 \
  || { cat "$scratch/log"; fail "staging failed"; }
grep -q "staged: @anthropic-ai/claude-agent-sdk $pin" "$scratch/log" || { cat "$scratch/log"; fail "no staging notice"; }
dir="$out/packages/$stem-$here"
[ -f "$dir/app/scripts/sdk-host/main.js" ] || fail "no SDK host in $dir"
got=$(node -p 'require(process.argv[1]).version' "$dir/node_modules/@anthropic-ai/claude-agent-sdk/package.json") \
  || fail "no SDK beside app/ in $dir"
[ "$got" = "$pin" ] || fail "staged SDK $got, pin $pin"
[ ! -e "$out/packages/$stem/node_modules" ] || fail "the main package folder was given an SDK it gets from npm"

# The staged folder, moved away from the checkout, still loads its SDK from its own node_modules.
mv "$dir" "$scratch/release"
bun "$repo/scripts/npm-packages.ts" --check-staged "$scratch/release" >"$scratch/check" 2>&1 || { cat "$scratch/check"; fail "check of a staged folder failed"; }
grep -q "its SDK host loads @anthropic-ai/claude-agent-sdk $pin" "$scratch/check" || { cat "$scratch/check"; fail "check did not name the SDK"; }

# Without it the check fails, naming what is missing.
rm -rf "$scratch/release/node_modules"
if bun "$repo/scripts/npm-packages.ts" --check-staged "$scratch/release" >"$scratch/missing" 2>&1; then
  fail "a release folder without the SDK passed the check"
fi
grep -q "claude-agent-sdk beside app/" "$scratch/missing" || { cat "$scratch/missing"; fail "the failure does not say the SDK is missing"; }

echo "PASS npm-packages --stage: SDK $pin beside app/, loaded by the staged host; a folder without it is refused"
