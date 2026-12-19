#!/usr/bin/env bash
# scripts/install.sh against a fake npm registry on loopback, with stand-ins for `uname`, `bun`, `npm` and `ppm` first
# on PATH: it never reaches the real registry, never installs anything and never sees a real `ppm` or `bun`.
# Checks which version and which command the script picks for each machine and state it can meet.
#
#   bash tests/packaging/install-sh-dry-run.sh        (needs sh, curl, sed, grep and bun for the fake registry)
set -uo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
script="$repo/scripts/install.sh"
scratch=$(mktemp -d)
registry_pid=""
cleanup() { [ -z "$registry_pid" ] || kill "$registry_pid" 2>/dev/null; rm -rf "$scratch"; }
trap cleanup EXIT
fails=0
fail() { echo "FAIL: $*" >&2; fails=$((fails + 1)); }

# 0.28.0 is a stable Rust build without linux-arm64 (as the first stable is planned); 0.28.1-beta.1 has it.
cat >"$scratch/fixture.json" <<'EOF'
{ "tags": { "latest": "0.28.0", "next": "0.28.1-beta.1", "rust-beta": "0.28.0-beta.3" },
  "versions": {
    "0.28.0": ["linux-x64", "darwin-arm64", "darwin-x64"],
    "0.28.1-beta.1": ["linux-x64", "linux-arm64", "darwin-arm64", "darwin-x64"],
    "0.27.4": [], "0.27.2": []
  } }
EOF
bun "$repo/tests/packaging/install-fake-registry.mjs" "$scratch/fixture.json" "$scratch/port" >"$scratch/registry.log" 2>&1 &
registry_pid=$!
for _ in $(seq 1 100); do [ -s "$scratch/port" ] && break; sleep 0.1; done
[ -s "$scratch/port" ] || { cat "$scratch/registry.log"; echo "FAIL: the fake registry did not start" >&2; exit 1; }
registry="http://127.0.0.1:$(cat "$scratch/port")"

# Stand-ins first on PATH. Each records its arguments in $scratch/calls.
stubs="$scratch/stubs"; mkdir -p "$stubs"
cat >"$stubs/uname" <<'EOF'
#!/bin/sh
case "$1" in -s) echo "${FAKE_UNAME_S:-Linux}" ;; -m) echo "${FAKE_UNAME_M:-x86_64}" ;; *) echo "${FAKE_UNAME_S:-Linux}" ;; esac
EOF
cat >"$stubs/bun" <<'EOF'
#!/bin/sh
case "$1" in --version) echo "${FAKE_BUN_VERSION:-1.4.4}" ;; pm) echo /fake/bun/bin ;; *) echo "bun $*" >>"$CALLS" ;; esac
EOF
cat >"$stubs/npm" <<'EOF'
#!/bin/sh
echo "npm $*" >>"$CALLS"
EOF
chmod +x "$stubs"/*
curl_dir=$(dirname "$(command -v curl)")

# run <env assignments…> -- <script args…>: the script's output (both streams) in $out, its exit code in $code.
run() {
  local envs=()
  while [ "$#" -gt 0 ] && [ "$1" != -- ]; do envs+=("$1"); shift; done
  shift
  : >"$scratch/calls"
  out=$(env -i PATH="$stubs:/usr/bin:/bin:$curl_dir" HOME="$scratch/home" CALLS="$scratch/calls" ${SYSTEMROOT:+SYSTEMROOT="$SYSTEMROOT"} \
        PPM_NPM_REGISTRY="$registry" "${envs[@]}" sh "$script" "$@" 2>&1)
  code=$?
  calls=$(cat "$scratch/calls")
}
expect() { # expect <name> <exit code> <text the output must hold> [<text it must not hold>]
  local name=$1 want=$2 has=$3 hasnt=${4:-}
  [ "$code" = "$want" ] || { fail "$name: exit $code, wanted $want. Output: $out"; return; }
  case "$out" in *"$has"*) ;; *) fail "$name: output lacks '$has'. Output: $out"; return ;; esac
  if [ -n "$hasnt" ]; then case "$out" in *"$hasnt"*) fail "$name: output holds '$hasnt'. Output: $out" ;; esac; fi
  echo "ok: $name"
}
ran() { # ran <name> <exact call recorded, or "" for none>
  [ "$calls" = "$2" ] && echo "ok: $1" || fail "$1: recorded '$calls', wanted '$2'"
}
# A `ppm` of this version "installed": its --version prints it.
with_ppm() { printf '#!/bin/sh\necho %s\n' "$1" >"$stubs/ppm"; chmod +x "$stubs/ppm"; }
no_ppm() { rm -f "$stubs/ppm"; }

# --- the machines the Rust build covers
for m in "Darwin arm64 darwin-arm64" "Darwin x86_64 darwin-x64" "Linux x86_64 linux-x64" "Linux amd64 linux-x64"; do
  set -- $m
  run FAKE_UNAME_S="$1" FAKE_UNAME_M="$2" PPM_DRY_RUN=1 --
  expect "stable on $3 picks 0.28.0" 0 "Would run: bun add -g @hienlh/ppm@0.28.0"
  ran "dry run on $3 runs nothing" ""
done
run FAKE_UNAME_S=Linux FAKE_UNAME_M=x86_64 --
expect "a real run installs with bun" 0 "Installed, but ppm is not on PATH yet" "has no build"
ran "a real run calls bun add -g once" "bun add -g @hienlh/ppm@0.28.0 --registry $registry"
run FAKE_UNAME_S=Linux FAKE_UNAME_M=x86_64 PPM_INSTALLER=npm --
ran "PPM_INSTALLER=npm uses npm" "npm install -g @hienlh/ppm@0.28.0 --registry $registry"

# --- Linux arm64 has no 0.28.0 build: it keeps the fallback, until a version carries one
run FAKE_UNAME_S=Linux FAKE_UNAME_M=aarch64 PPM_DRY_RUN=1 --
expect "linux arm64 on stable gets 0.27.4" 0 "Would run: bun add -g @hienlh/ppm@0.27.4" "ppm@0.28.0"
case "$out" in *"has no build for linux-arm64"*) echo "ok: it says why" ;; *) fail "it does not say why. $out" ;; esac
run FAKE_UNAME_S=Linux FAKE_UNAME_M=arm64 PPM_FALLBACK_VERSION=0.27.2 PPM_DRY_RUN=1 --
expect "the fallback is switchable" 0 "ppm@0.27.2"
run FAKE_UNAME_S=Linux FAKE_UNAME_M=aarch64 PPM_CHANNEL=beta PPM_DRY_RUN=1 --
expect "linux arm64 on beta gets the build that has it" 0 "ppm@0.28.1-beta.1" "has no build"
run FAKE_UNAME_S=Linux FAKE_UNAME_M=aarch64 PPM_VERSION=0.27.4 PPM_DRY_RUN=1 --
expect "a TS version installs anywhere Bun runs" 0 "ppm@0.27.4" "has no build"

# --- channels and exact versions
run FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64 PPM_CHANNEL=beta PPM_DRY_RUN=1 --
expect "beta follows next" 0 "ppm@0.28.1-beta.1"
run FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64 PPM_VERSION=0.28.0-beta.3 PPM_DRY_RUN=1 --
expect "an exact version that the registry lacks fails" 1 "the registry has no @hienlh/ppm@0.28.0-beta.3"
ran "and installs nothing" ""
run FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64 PPM_CHANNEL=nightly PPM_DRY_RUN=1 --
expect "an unknown channel is refused" 1 "PPM_CHANNEL is stable or beta"
run FAKE_UNAME_S=Darwin FAKE_UNAME_M=arm64 -- --dry-run
expect "--dry-run is the same as PPM_DRY_RUN" 0 "Dry run, nothing installed"

# --- what the machine already has
run FAKE_UNAME_S=Linux FAKE_BUN_VERSION=1.3.10 PPM_DRY_RUN=1 --
expect "Bun older than 1.3.11 is refused for a Rust build" 1 "Bun 1.3.10 is too old"
run FAKE_UNAME_S=Linux FAKE_BUN_VERSION=1.3.11 PPM_DRY_RUN=1 --
expect "Bun 1.3.11 is enough" 0 "ppm@0.28.0"
run FAKE_UNAME_S=Linux FAKE_UNAME_M=aarch64 FAKE_BUN_VERSION=1.2.0 PPM_DRY_RUN=1 --
expect "the Bun floor is for the Rust build only" 0 "ppm@0.27.4"
mv "$stubs/bun" "$stubs/bun.off"
run FAKE_UNAME_S=Linux PPM_DRY_RUN=1 --
expect "no Bun: says how to install it" 1 "Bun is not installed"
mv "$stubs/bun.off" "$stubs/bun"
run FAKE_UNAME_S=MINGW64_NT-10.0 PPM_DRY_RUN=1 --
expect "Windows is pointed at install.ps1" 1 "install.ps1"

with_ppm 0.28.0
run FAKE_UNAME_S=Linux --
expect "the same version is left alone" 0 "Already installed: ppm 0.28.0"
ran "and nothing runs" ""
with_ppm 0.27.4
run FAKE_UNAME_S=Linux PPM_DRY_RUN=1 --
expect "0.27.4 upgrades straight to 0.28.0" 0 "Upgrading: ppm 0.27.4 -> 0.28.0" "Go to"
with_ppm 0.27.3
run FAKE_UNAME_S=Linux PPM_DRY_RUN=1 --
expect "0.27.3 upgrades straight too" 0 "Upgrading: ppm 0.27.3 -> 0.28.0"
with_ppm 0.27.2
run FAKE_UNAME_S=Linux PPM_DRY_RUN=1 --
expect "0.27.2 goes through 0.27.4 first" 1 "Go to 0.27.4 first" "Would run"
ran "and installs nothing" ""
run FAKE_UNAME_S=Linux PPM_VERSION=0.27.4 PPM_DRY_RUN=1 --
expect "0.27.2 can install 0.27.4" 0 "Upgrading: ppm 0.27.2 -> 0.27.4"
with_ppm 0.28.0-beta.3
run FAKE_UNAME_S=Linux PPM_DRY_RUN=1 --
expect "a Rust beta upgrades to stable" 0 "Upgrading: ppm 0.28.0-beta.3 -> 0.28.0"
no_ppm

# --- the registry
run FAKE_UNAME_S=Linux PPM_NPM_REGISTRY=http://127.0.0.1:9 PPM_DRY_RUN=1 --
expect "an unreachable registry fails" 1 "could not read the registry's dist-tags"
ran "without installing" ""

if [ "$fails" -gt 0 ]; then echo "$fails check(s) failed" >&2; exit 1; fi
echo "all checks passed"
