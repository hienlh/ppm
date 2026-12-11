#!/usr/bin/env bash
# Record a TypeScript PPM ref's web UI on the `ts-web` vendor branch, so ppm-rs can take it with an
# ordinary `git merge ts-web` (a three-way merge whose base is the TS web the branch last recorded).
#
#   scripts/ts-web-vendor.sh <ts-repo> <ts-ref> [--dry-run]
#
# `ts-web` starts at 0676ed50, the commit that copied TS b22b8718's UI byte for byte. Each run adds
# one commit on it whose vendored paths (VENDOR_PATHS below) equal <ts-ref>'s, deleted files included;
# nothing else in the tree changes. It never touches a working tree or the shared index: the commit is
# built in a private index and the branch moves with a compare-and-swap update-ref.
#
# package.json and bun.lock are NOT vendored (ppm-rs has its own version and scripts): when the TS
# side changes a dependency, the run prints that diff and you carry it over by hand.
set -euo pipefail

VENDOR_PATHS=(
  src/web
  src/shared
  src/types
  src/version.ts
  src/services/content-search/search-options.ts
  src/services/database/readonly-check.ts
  src/services/design/design-slug.ts
  src/services/named-tunnel/hostname-rules.ts
  src/services/remote-desktop/avc1-codec-string.ts
  native/ppm-console-host/protocol/console-host-protocol.ts
  vite.config.ts
  vite.share.config.ts
  scripts/copy-monaco.ts
  scripts/precompress-web.ts
  scripts/monaco-staging.ts
  scripts/vite-glide-eager-editors.ts
  scripts/vite-monaco-dev-assets.ts
)

ts_repo=${1:?usage: ts-web-vendor.sh <ts-repo> <ts-ref> [--dry-run]}
ts_ref=${2:?usage: ts-web-vendor.sh <ts-repo> <ts-ref> [--dry-run]}
dry=${3:-}
branch=ts-web

sha=$(git -C "$ts_repo" rev-parse --verify "$ts_ref^{commit}")
short=$(git -C "$ts_repo" rev-parse --short=9 "$sha")
old=$(git rev-parse --verify "refs/heads/$branch")

tmp=$(mktemp -d "${TMPDIR:-/tmp}/ts-web-vendor.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/tree"

# Export the vendored paths that exist at the ref (a single file may have been removed upstream).
present=()
for p in "${VENDOR_PATHS[@]}"; do
  if git -C "$ts_repo" cat-file -e "$sha:$p" 2>/dev/null; then present+=("$p"); fi
done
# With no path left, `git archive` would export the whole repository, and the vendor commit would replace the web
# with it. A ref with no src/web is not a TS PPM checkout, so stop there.
if [ ${#present[@]} -eq 0 ] || ! git -C "$ts_repo" cat-file -e "$sha:src/web" 2>/dev/null; then
  echo "$ts_repo at $short has no src/web: not a TS PPM ref, nothing vendored" >&2
  exit 1
fi
git -C "$ts_repo" archive "$sha" -- "${present[@]}" | tar -x -C "$tmp/tree"

export GIT_INDEX_FILE="$tmp/index"
git read-tree "$old"
git rm -r -q -f --cached --ignore-unmatch -- "${VENDOR_PATHS[@]}"
git --work-tree="$tmp/tree" add -f -- "${present[@]}"
tree=$(git write-tree)

if [ "$tree" = "$(git rev-parse "$old^{tree}")" ]; then
  echo "ts-web already holds $short's web; nothing to record"
  exit 0
fi

echo "== $branch $(git rev-parse --short "$old") -> TS $short"
git diff --stat=120 "$old" "$tree" | tail -1
git diff --name-status "$old" "$tree" | awk '{print $1}' | sort | uniq -c

base_ts=$(git log -1 --format=%B "$old" | sed -n 's/^TS-Ref: //p')
base_ts=${base_ts:-b22b8718a85105537545ea20077409a2586a75a9}
if ! git -C "$ts_repo" diff --quiet "$base_ts" "$sha" -- package.json bun.lock; then
  echo "== package.json / bun.lock differ between TS $base_ts and $short (carry over by hand):"
  git -C "$ts_repo" diff "$base_ts" "$sha" -- package.json | grep -E '^[+-] ' | grep -v '"version"' || true
fi

if [ "$dry" = --dry-run ]; then echo "(dry run: $branch not moved)"; exit 0; fi

msg=$(printf 'vendor(web): TS web UI at %s\n\n%s\n\nTS-Ref: %s\n' "$short" \
  "$(git -C "$ts_repo" log -1 --format='%s (%ad)' --date=short "$sha")" "$sha")
new=$(git commit-tree "$tree" -p "$old" -m "$msg")
git update-ref "refs/heads/$branch" "$new" "$old"
echo "$branch -> $(git rev-parse --short "$new")"
