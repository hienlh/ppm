#!/usr/bin/env bash
# Cheap self-test for scripts/build-ts-ref.sh (ppm/118):
# verifies deterministic SHA/tree under adversarial git config, --check/--print-sha fast paths,
# refusal to write inside the live TS repo, and that the live TS checkout is untouched.
set -euo pipefail

repo=$(cd "$(dirname "$0")/../.." && pwd)
builder="$repo/scripts/build-ts-ref.sh"
ts_repo="${PPM_REFERENCE:-}"
if [ -z "$ts_repo" ]; then
  if [ -e "$repo/../ppm/.git" ]; then ts_repo="$repo/../ppm"; else ts_repo="$HOME/Projects/ppm"; fi
fi
[ -d "$ts_repo" ] || { echo "SKIP: TS repo not found at $ts_repo" >&2; exit 0; }
ts_repo=$(cd "$ts_repo" && pwd)

tmp=$(mktemp -d "${TMPDIR:-/tmp}/test-build-ts-ref.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

bash -n "$builder"
head_before=$(git -C "$ts_repo" rev-parse HEAD)
branch_before=$(git -C "$ts_repo" rev-parse --abbrev-ref HEAD)

# 1. --check fails when target does not exist.
if "$builder" --ts "$ts_repo" --out "$tmp/ref1" --check >/dev/null 2>&1; then
  echo "FAIL: --check succeeded on missing dir" >&2
  exit 1
fi
echo "PASS --check refuses missing dir"

# 2. Refuses writing inside live TS repo (both exact path and child path).
for bad in "$ts_repo" "$ts_repo/sub-ts-ref"; do
  if "$builder" --ts "$ts_repo" --out "$bad" >/dev/null 2>&1; then
    echo "FAIL: allowed --out=$bad inside live TS repo" >&2
    exit 1
  fi
done
echo "PASS refuses --out inside live TS repo"

# 3. Build under default config and again under adversarial git config: identical commit + tree SHA.
sha1=$("$builder" --ts "$ts_repo" --out "$tmp/ref1" --print-sha)
tree1=$(git -C "$tmp/ref1" rev-parse "$sha1^{tree}")
sha2=$(GIT_CONFIG_COUNT=3 \
  GIT_CONFIG_KEY_0=merge.conflictStyle GIT_CONFIG_VALUE_0=zdiff3 \
  GIT_CONFIG_KEY_1=core.abbrev GIT_CONFIG_VALUE_1=12 \
  GIT_CONFIG_KEY_2=core.autocrlf GIT_CONFIG_VALUE_2=true \
  "$builder" --ts "$ts_repo" --out "$tmp/ref2" --print-sha)
tree2=$(git -C "$tmp/ref2" rev-parse "$sha2^{tree}")
[ "$sha1" = "$sha2" ] || { echo "FAIL: non-deterministic commit SHA ($sha1 != $sha2)" >&2; exit 1; }
[ "$tree1" = "$tree2" ] || { echo "FAIL: non-deterministic tree SHA ($tree1 != $tree2)" >&2; exit 1; }
echo "PASS deterministic build ($sha1, tree $tree1)"

# 4. --check succeeds on built repo and git archive exports src/packages/package.json cleanly.
sha_check=$("$builder" --ts "$ts_repo" --out "$tmp/ref1" --check --print-sha)
[ "$sha_check" = "$sha1" ] || { echo "FAIL: --check SHA mismatch" >&2; exit 1; }
mkdir -p "$tmp/export"
git -C "$tmp/ref1" archive "$sha1" src packages package.json | tar -x -C "$tmp/export"
[ -f "$tmp/export/src/server/index.ts" ] || { echo "FAIL: archive missing src/server/index.ts" >&2; exit 1; }
echo "PASS --check and git archive"

# 5. Live TS checkout HEAD and branch are completely untouched.
[ "$(git -C "$ts_repo" rev-parse HEAD)" = "$head_before" ] || { echo "FAIL: live TS HEAD changed" >&2; exit 1; }
[ "$(git -C "$ts_repo" rev-parse --abbrev-ref HEAD)" = "$branch_before" ] || { echo "FAIL: live TS branch changed" >&2; exit 1; }
echo "PASS live TS checkout untouched"
echo "ALL_TESTS_PASSED"
