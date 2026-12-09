#!/usr/bin/env bash
# Packs what `npm install -g @hienlh/ppm` and `bun install -g @hienlh/ppm` fetch besides PPM's own packages into a
# folder fake-npm-registry.mjs serves: the pinned Claude Agent SDK, packed from the checkout's node_modules, and empty
# stand-ins for its peer dependencies at versions their ranges accept (bun installs peers whatever it is told; nothing
# in the packaging tests loads them). Offline, with an empty npm user config.
#
#   bash tests/packaging/fake-registry-sdk.sh <tarball dir>
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
dest=$(cd "${1:?tarball dir}" && pwd)
sdk_dir=$(readlink -f "$repo/node_modules/@anthropic-ai/claude-agent-sdk")
[ -f "$sdk_dir/package.json" ] || { echo "no SDK in the checkout's node_modules (bun install)" >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
: >"$work/npmrc-empty"
pack() { (cd "$1" && NPM_CONFIG_USERCONFIG="$work/npmrc-empty" npm pack --offline --ignore-scripts --pack-destination "$dest" >/dev/null 2>&1); }
pack "$sdk_dir" || { echo "packing the SDK failed" >&2; exit 1; }
for peer in "@anthropic-ai/sdk 0.93.0" "@modelcontextprotocol/sdk 1.29.0" "zod 4.0.0"; do
  read -r name version <<<"$peer"
  mkdir -p "$work/$name"
  printf '{"name":"%s","version":"%s"}\n' "$name" "$version" >"$work/$name/package.json"
  pack "$work/$name" || { echo "packing a stand-in for $name failed" >&2; exit 1; }
done
