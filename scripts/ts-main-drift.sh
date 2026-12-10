#!/usr/bin/env bash
# What hienlh/ppm `main` has gained since ppm-rs last synced with it, grouped the way a port is planned.
#
#   scripts/ts-main-drift.sh [--ts ~/Projects/ppm] [--no-fetch] [--prs] [--out FILE]
#
# Reads the synced SHAs from docs/ts-sync.md (`main_synced:` and `local_test_synced:` lines), fetches
# origin in the TS repository (read-only for everything else), and lists every first-parent commit of
# origin/main after `main_synced`: one row per merge or direct commit, with its non-merge commits counted
# and flagged. Commits are compared by patch-id (`git cherry`), so a commit main merged again under a new
# SHA (our own PRs) shows as "already in local/test", not as new work.
#
# Flags per group:  srv = server/providers/cli lines, web = src/web, sh = src/shared + src/types,
#   MIG  CURRENT_SCHEMA_VERSION or a *-schema.ts changed   ROUTE  a route registration was added
#   WS   src/server/ws changed                              TOOLS  an MCP tool list changed (needs a card)
#   CH   Console Host (group G: ported last, never skipped)
# Then runs scripts/api-drift.py for routes and WS types main added since `main_synced`.
# --prs also lists thangho98's open PRs and how many of their commits main already has.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
ts=$HOME/Projects/ppm fetch=1 prs=0 out=
while [ $# -gt 0 ]; do
  case $1 in
    --ts) ts=$2; shift 2 ;;
    --no-fetch) fetch=0; shift ;;
    --prs) prs=1; shift ;;
    --out) out=$2; shift 2 ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done

field() { sed -n "s/^- *\`\?$1\`\?: *\`\?\([0-9a-f]\{7,40\}\)\`\?.*/\1/p" "$here/docs/ts-sync.md" | head -1; }
synced=$(field main_synced)
lt=$(field local_test_synced)
[ -n "$synced" ] || { echo "no main_synced line in docs/ts-sync.md" >&2; exit 1; }

g() { git -C "$ts" "$@"; }
[ "$fetch" = 1 ] && g fetch -q origin
main=$(g rev-parse origin/main)

report() {
  echo "# TS main drift: $(g rev-parse --short=9 "$synced")..$(g rev-parse --short=9 "$main") ($(date +%F))"
  echo
  if [ "$synced" = "$main" ] || g merge-base --is-ancestor "$main" "$synced"; then
    echo "Nothing new on origin/main since main_synced."
    return
  fi
  total=$(g rev-list --count --no-merges "$synced..$main")
  echo "origin/main has $total new non-merge commits since main_synced."
  echo
  echo "| Commit | Date | Subject | n | in local/test | srv | web | sh | Flags |"
  echo "|---|---|---|---:|---:|---:|---:|---:|---|"
  for c in $(g rev-list --reverse --first-parent "$synced..$main"); do
    if [ "$(g rev-list --no-walk --count --merges "$c")" = 1 ]; then range="$c^1..$c"; base="$c^1"; else range="$c^..$c"; base="$c^"; fi
    n=$(g rev-list --count --no-merges "$range")
    have=0
    if [ -n "$lt" ]; then have=$(g cherry "$lt" "$c" "$base" | grep -c '^-' || true); fi
    lines() { g diff --numstat "$base" "$c" -- "$@" | awk '{s+=$1+$2} END{print s+0}'; }
    srv=$(lines src/server src/services src/providers src/cli src/index.ts)
    web=$(lines src/web)
    sh=$(lines src/shared src/types)
    flags=
    if g diff "$base" "$c" -- src/services/db.service.ts | grep -q '^[-+].*CURRENT_SCHEMA_VERSION' \
      || g diff --name-only "$base" "$c" -- src/services | grep -q -- '-schema\.ts$'; then flags="$flags MIG"; fi
    g diff "$base" "$c" -- src/server | grep -qE '^\+.*\.(get|post|put|patch|delete|all)\(\s*"/' && flags="$flags ROUTE"
    g diff --quiet "$base" "$c" -- src/server/ws || flags="$flags WS"
    g diff --name-only "$base" "$c" | grep -qE 'tool-list\.ts$|tool-definitions?\.ts$|-tool-names\.ts$|DESIGN_MCP_TOOL|db-ai-tools-tool\.ts$' && flags="$flags TOOLS"
    g diff --name-only "$base" "$c" | grep -qE 'console-host|remote-viewer' && flags="$flags CH"
    subj=$(g log -1 --format=%s "$c" | sed 's/|/\\|/g' | cut -c1-110)
    echo "| $(g rev-parse --short=9 "$c") | $(g log -1 --format=%ad --date=short "$c") | $subj | $n | $have | $srv | $web | $sh |$flags |"
  done
  echo
  python3 -I "$here/scripts/api-drift.py" --ts "$ts" --ref "$synced" --target "$main" | sed 's/^# /## /; s/^## HTTP/### HTTP/; s/^## WebSocket/### WebSocket/'
  if [ "$prs" = 1 ] && command -v gh > /dev/null; then
    echo
    echo "## thangho98's open PRs on hienlh/ppm"
    echo
    echo "| PR | Commits | On main (patch-id) | Title |"
    echo "|---|---:|---:|---|"
    gh pr list -R hienlh/ppm --author thangho98 --state open --limit 50 --json number,title \
      -q '.[] | "\(.number)\t\(.title)"' | while IFS=$'\t' read -r num title; do
        g fetch -q origin "pull/$num/head" 2> /dev/null || continue
        head=$(g rev-parse FETCH_HEAD)
        pbase=$(g merge-base "$head" "$main")
        all=$(g cherry "$main" "$head" "$pbase" | wc -l)
        on=$(g cherry "$main" "$head" "$pbase" | grep -c '^-' || true)
        echo "| #$num | $all | $on | $(echo "$title" | sed 's/|/\\|/g') |"
      done
  fi
}

if [ -n "$out" ]; then report > "$out"; echo "wrote $out"; else report; fi
