#!/usr/bin/env bash
# Build a dedicated, read-only TypeScript PPM reference repository for the paired TS<->Rust suites.
#
# Starts from local/test 62d8b6e2b (main 677f457df + local/test work: Spec mode, memory tools,
# gutter changes, chat queue) and cherry-picks the minimal set of origin/main commits that ppm-rs
# already ports and the paired contract suites exercise:
#   - R (tasks & cards & git 409): f42301c59, abf544a78, 660091e6e, 1ce028310, 163abea38, fc46cd25a
#   - K (dev upgrade channel):     9bf9e26b5, 45acfb19c, 8b197dfd7, d471f5936, ab0fa5238, d1dd9ac44, ce1ac64b2
#   - P (next-message suggestions): 9c73a70ca, dace4fc16, def5c341a, ddb0bdbf3, 061d92ede
#   - S (open_for_user & language): 400dbbd78, 4d62fae81, 561ea11fb, 49f493d8c, 0105214e4, 09b5ecab4,
#                                   278756f6b, 6de2f192e, 3c3541dbc, 622c8b442, 1824e9b41
#   - L (ppm_status → remoteDesktop): f04c72f11, 60bac5a35 (their server half; the ref's Console Host web,
#                                   which lacks M, is kept where they conflict)
#
# NEVER touches ~/Projects/ppm (reads objects read-only through git alternates into a separate repo).
# Output is bit-for-bit deterministic (fixed committer metadata, core.autocrlf=false) and verified
# against EXPECTED_COMMIT and EXPECTED_TREE.
#
# Usage:
#   scripts/build-ts-ref.sh [--ts <ppm-checkout>] [--out <dir>] [--print-sha] [--check] [--force]
#
# Defaults:
#   --ts   $PPM_REFERENCE, else ../ppm beside this checkout, else $HOME/Projects/ppm
#   --out  $PPM_TS_REF_REPO, else ${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref
set -euo pipefail

unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_COMMON_DIR

BASE_COMMIT=62d8b6e2b763845bdf0d4aaa6c7f339f6fc6a124
EXPECTED_COMMIT=fe9e87adf8e5b40f5d5b86d32920df023348fb2e
EXPECTED_TREE=75147d9e8626d3a1b5c6a012cb5fbbed53ee530c

# Committer identity pinned so every rebuild produces the exact same commit SHA.
COMMITTER_NAME="ppm-rs ts-ref"
COMMITTER_EMAIL="ts-ref@ppm-rs.local"
COMMITTER_DATE="2026-12-13T00:00:00Z"

repo=$(cd "$(dirname "$0")/.." && pwd)
ts_repo="${PPM_REFERENCE:-}"
if [ -z "$ts_repo" ]; then
  if [ -e "$repo/../ppm/.git" ]; then
    ts_repo="$repo/../ppm"
  else
    ts_repo="$HOME/Projects/ppm"
  fi
fi
out_dir="${PPM_TS_REF_REPO:-${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref}"
print_sha=0
check_only=0
force=0

while [ "$#" -gt 0 ]; do
  case "$1" in
    --ts)
      [ "$#" -ge 2 ] || { echo "missing value for --ts" >&2; exit 2; }
      ts_repo=$2; shift 2 ;;
    --out)
      [ "$#" -ge 2 ] || { echo "missing value for --out" >&2; exit 2; }
      out_dir=$2; shift 2 ;;
    --print-sha) print_sha=1; shift ;;
    --check) check_only=1; shift ;;
    --force) force=1; shift ;;
    -h|--help) sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

[ -d "$ts_repo" ] || { echo "TS repo not found: $ts_repo" >&2; exit 1; }
ts_repo=$(cd "$ts_repo" && pwd)
ts_git_dir=$(git -C "$ts_repo" rev-parse --path-format=absolute --git-common-dir)

mkdir -p "$(dirname "$out_dir")"
out_dir="$(cd "$(dirname "$out_dir")" && pwd)/$(basename "$out_dir")"

# Guard: never allow --out to point inside the live TS repository.
case "$out_dir/" in
  "$ts_repo/"*) echo "refusing to write --out inside the live TS repo ($ts_repo)" >&2; exit 1 ;;
esac

is_ready() {
  [ "$EXPECTED_COMMIT" != "TBD" ] || return 1
  [ -d "$out_dir/.git" ] || return 1
  local head tree
  head=$(git -C "$out_dir" rev-parse --verify --quiet "refs/heads/ts-ref^{commit}" 2>/dev/null) || return 1
  [ "$head" = "$EXPECTED_COMMIT" ] || return 1
  tree=$(git -C "$out_dir" rev-parse --verify --quiet "$head^{tree}" 2>/dev/null) || return 1
  [ "$tree" = "$EXPECTED_TREE" ] || return 1
  git -C "$out_dir" cat-file -e "$head:src/server/index.ts" 2>/dev/null || return 1
  return 0
}

if [ "$check_only" -eq 1 ]; then
  if is_ready; then
    if [ "$print_sha" -eq 1 ]; then
      printf '%s\n' "$EXPECTED_COMMIT"
    else
      echo "OK ts-ref at $out_dir ($EXPECTED_COMMIT, tree $EXPECTED_TREE)" >&2
    fi
    exit 0
  fi
  echo "ts-ref missing or out of date at $out_dir (expected $EXPECTED_COMMIT)" >&2
  exit 1
fi

if [ "$force" -eq 0 ] && is_ready; then
  if [ "$print_sha" -eq 1 ]; then
    printf '%s\n' "$EXPECTED_COMMIT"
  else
    echo "ts-ref already up to date at $out_dir ($EXPECTED_COMMIT)" >&2
  fi
  exit 0
fi

# Serialize concurrent rebuilds of the same --out directory.
lock_file="${out_dir}.lock"
exec 9>"$lock_file"
flock 9

if [ "$force" -eq 0 ] && is_ready; then
  if [ "$print_sha" -eq 1 ]; then
    printf '%s\n' "$EXPECTED_COMMIT"
  else
    echo "ts-ref already up to date at $out_dir ($EXPECTED_COMMIT)" >&2
  fi
  exit 0
fi

# Verify base and every cherry-picked commit exists in $ts_repo (read-only).
COMMITS=(
  # R: tasks `me`, report_to_assistant strings, task-closed cards, git 409 NOT_A_GIT_REPO
  f42301c59454b3496d91bcc603dcaafc9f466940
  abf544a78a535ec8d642a83ef43a1b049ac225c7
  660091e6e23ace8a5e183d5067ce257a0b3e16d3
  1ce0283108fe05991563e60a1bebeb5841c8ac24
  163abea38f22822dfcd5301a5eca6f289c5bf96d
  fc46cd25a2e7398587cb5a5ffcf2ed4f10fc47a8
  # K: dev upgrade channel (GET /api/upgrade `devBuild`)
  9bf9e26b53ff85a301afd471cc77c08eaccec175
  45acfb19c86581a17d1bc9d556aefd30b543cf9d
  8b197dfd7d50d5914adbeae88f9c67221e744bda
  d471f59367e56611cdf854fefd9331128088be2d
  ab0fa5238806c17c1a4abad6d37f65f4543376b7
  d1dd9ac440b0e52528f8147b7d8f866ca1cc3b78
  ce1ac64b2370772ce0ddbafec16665359cb9c400
  # P: next-message suggestions (intro `next-message-suggestions-2026-12` + settings)
  9c73a70cabac3372654d9146fab77f7bf86a5129
  dace4fc16c27313238c0cf2324febcb4871cec7f
  def5c341a281f852831bafa97a730fb6fa743d8a
  ddb0bdbf3bf1057f42146ee1587cc9e09916f24b
  061d92ede25bf2d99df6682f634b4eb7182fb95f
  # S: open_for_user, card working chat, reply-language rule (`open-for-user-2026-12`, `ai.ppm_tools.open_for_user`)
  400dbbd7897eea4f4152b148049382848e51b082
  4d62fae817f420861b2f156f3c66d7fc1a5515bc
  561ea11fbe11edb630ca2bf4b156a8a107f43861
  49f493d8c0f8ac2180644b608b4c6efb3eded9db
  0105214e4d41ea40f202e61bb50570d968ec5b96
  09b5ecab45cce359250af359b9cb4fa87a134264
  278756f6b9b6aa1eb3482561a65d4aa129d4c2bb
  6de2f192e3076814850defd24b9efa38ca312ab1
  3c3541dbcf8d3eb27f8bb524f7a74cc02af0e5ac
  622c8b4426c5b11c9478ec8752dcb3fa098f6fb7
  1824e9b41ad94a8d46f566c15b47271de21a9f58
  # L: ppm_status → remoteDesktop (Console Host links)
  f04c72f11902c6a473694d7c5e70643026664629
  60bac5a35205ce1058b2a6ea0e2e2fedfbe104cc
)

git -C "$ts_repo" cat-file -e "$BASE_COMMIT^{commit}" 2>/dev/null \
  || { echo "missing base commit $BASE_COMMIT in $ts_repo" >&2; exit 1; }
for sha in "${COMMITS[@]}"; do
  git -C "$ts_repo" cat-file -e "$sha^{commit}" 2>/dev/null \
    || { echo "missing upstream commit $sha in $ts_repo (fetch origin/main into it first)" >&2; exit 1; }
done

tmp="${out_dir}.tmp.$$"
rm -rf "$tmp"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp"
git -C "$tmp" -c init.defaultBranch=ts-ref init -q
printf '%s/objects\n' "$ts_git_dir" > "$tmp/.git/objects/info/alternates"

# Run git inside $tmp with deterministic settings (preserve LF/CRLF byte-exact, standard merge markers, no GPG).
g() {
  GIT_COMMITTER_NAME="$COMMITTER_NAME" \
  GIT_COMMITTER_EMAIL="$COMMITTER_EMAIL" \
  GIT_COMMITTER_DATE="$COMMITTER_DATE" \
  git -C "$tmp" \
    -c core.autocrlf=false \
    -c core.eol=lf \
    -c commit.gpgsign=false \
    -c tag.gpgsign=false \
    -c gc.auto=0 \
    -c merge.conflictStyle=merge \
    "$@"
}

g checkout -q -B ts-ref "$BASE_COMMIT"

# Replace a single conflict block in a file merged by git cherry-pick (independent of core.abbrev).
# When `ours` is empty, the block has no newline between `<<<<<<<` and `=======`.
resolve_conflict() {
  python3 - "$tmp/$1" "$2" "$3" "$4" <<'PY'
import re, sys
from pathlib import Path

path = Path(sys.argv[1])
ours = sys.argv[2].encode("utf-8")
theirs = sys.argv[3].encode("utf-8")
repl = sys.argv[4].encode("utf-8")
raw = path.read_bytes()

ours_part = (re.escape(ours) + rb"\n") if ours else b""
theirs_part = (re.escape(theirs) + rb"\n") if theirs else b""
if repl:
    pat = re.compile(rb"^<<<<<<< [^\n]*\n" + ours_part + rb"=======\n" + theirs_part + rb">>>>>>> [^\n]*$", re.MULTILINE)
else:
    pat = re.compile(rb"^<<<<<<< [^\n]*\n" + ours_part + rb"=======\n" + theirs_part + rb">>>>>>> [^\n]*\n", re.MULTILINE)

new_raw, n = pat.subn(lambda _: repl, raw)
if n != 1:
    sys.exit(f"resolve_conflict({path}): expected 1 match, found {n}")
path.write_bytes(new_raw)
PY
}

patch_file() {
  python3 - "$tmp/$1" "$2" "$3" <<'PY'
import sys
from pathlib import Path

path = Path(sys.argv[1])
old = sys.argv[2].encode("utf-8")
new = sys.argv[3].encode("utf-8")
raw = path.read_bytes()
count = raw.count(old)
if count != 1:
    sys.exit(f"patch_file({path}): expected 1 match, found {count}")
path.write_bytes(raw.replace(old, new, 1))
PY
}

assert_no_markers() {
  python3 - "$tmp/$1" <<'PY'
import re, sys
from pathlib import Path

raw = Path(sys.argv[1]).read_bytes()
if re.search(rb"^(?:<<<<<<< |=======$|>>>>>>> )", raw, re.MULTILINE):
    sys.exit(f"conflict markers still present in {sys.argv[1]}")
PY
}

cp_clean() {
  g cherry-pick "$1" >/dev/null
}

cp_start() {
  if g cherry-pick --no-commit "$1" >/dev/null 2>&1; then
    echo "unexpected clean cherry-pick for $1" >&2
    exit 1
  fi
}

cp_finish() {
  local sha=$1
  if [ -n "$(g diff --name-only --diff-filter=U)" ]; then
    echo "unresolved conflicts remaining for $sha:" >&2
    g diff --name-only --diff-filter=U >&2
    exit 1
  fi
  g commit -q -C "$sha" --no-edit
}

# --- 1. R: tasks `me`, report_to_assistant strings, task-closed cards (all clean) ---
cp_clean f42301c59454b3496d91bcc603dcaafc9f466940
cp_clean abf544a78a535ec8d642a83ef43a1b049ac225c7
cp_clean 660091e6e23ace8a5e183d5067ce257a0b3e16d3
cp_clean 1ce0283108fe05991563e60a1bebeb5841c8ac24

# --- 2. R: git 409 NOT_A_GIT_REPO (only CLAUDE.md conflicts; 62d8b6e2b split CLAUDE.md) ---
cp_start 163abea38f22822dfcd5301a5eca6f289c5bf96d
g checkout --ours -- CLAUDE.md
g add CLAUDE.md
cp_finish 163abea38f22822dfcd5301a5eca6f289c5bf96d

cp_start fc46cd25a2e7398587cb5a5ffcf2ed4f10fc47a8
g checkout --ours -- CLAUDE.md
g add CLAUDE.md
cp_finish fc46cd25a2e7398587cb5a5ffcf2ed4f10fc47a8

# --- 3. K: dev upgrade channel (7 commits; only .gitignore conflicts in d1dd9ac44) ---
cp_clean 9bf9e26b53ff85a301afd471cc77c08eaccec175
cp_clean 45acfb19c86581a17d1bc9d556aefd30b543cf9d
cp_clean 8b197dfd7d50d5914adbeae88f9c67221e744bda
cp_clean d471f59367e56611cdf854fefd9331128088be2d
cp_clean ab0fa5238806c17c1a4abad6d37f65f4543376b7

cp_start d1dd9ac440b0e52528f8147b7d8f866ca1cc3b78
g checkout --ours -- .gitignore
printf '\n# Marker `ppm upgrade --from-local` writes for the moment it packs a dev build\n/dev-build.json\n' >> "$tmp/.gitignore"
g add .gitignore
cp_finish d1dd9ac440b0e52528f8147b7d8f866ca1cc3b78

cp_clean ce1ac64b2370772ce0ddbafec16665359cb9c400

# --- 4. P: next-message suggestions ---
cp_start 9c73a70cabac3372654d9146fab77f7bf86a5129
g checkout --ours -- CLAUDE.md tests/unit/services/feature-intros-service.test.ts

resolve_conflict src/providers/claude-agent-sdk.ts \
  $'      // After each turn the CLI guesses the next prompt, which the composer offers (Tab).\n      promptSuggestions: true,' \
  $'      // Claude\'s own next-message suggestions, opt-in. Read when the CLI starts and never again:\n      // once on, every turn of this subprocess pays for one (see `next-message-suggestions.ts`).\n      ...(claudeNativeSuggestionsOn() && { promptSuggestions: true }),' \
  $'      // Claude\'s own next-message suggestions, opt-in. Read when the CLI starts and never again:\n      // once on, every turn of this subprocess pays for one (see `next-message-suggestions.ts`).\n      ...(claudeNativeSuggestionsOn() && { promptSuggestions: true }),'

resolve_conflict src/providers/claude-agent-sdk.ts \
  $'        // A message pushed with a uuid: queued, started (read by the turn), completed, cancelled.\n        if ((msg as any).type === "command_lifecycle") {\n          const id = (msg as any).command_uuid, state = (msg as any).state;\n          if (typeof id === "string" && QUEUE_LIFECYCLE_STATES.includes(state)) {\n            if (state === "started") for (const wake of [...(this.queueStartWaiters.get(sessionId) ?? [])]) wake();\n            yield { type: "queue_lifecycle", id, state } as ChatEvent;\n          }' \
  $'        // Claude\'s own next-message suggestion (opt-in): after `result`, outside the turn.\n        if ((msg as { type?: string }).type === "prompt_suggestion") {\n          const suggestion = (msg as { suggestion?: unknown }).suggestion;\n          if (typeof suggestion === "string" && suggestion.trim()) yield { type: "prompt_suggestion", text: suggestion };' \
  $'        // A message pushed with a uuid: queued, started (read by the turn), completed, cancelled.\n        if ((msg as any).type === "command_lifecycle") {\n          const id = (msg as any).command_uuid, state = (msg as any).state;\n          if (typeof id === "string" && QUEUE_LIFECYCLE_STATES.includes(state)) {\n            if (state === "started") for (const wake of [...(this.queueStartWaiters.get(sessionId) ?? [])]) wake();\n            yield { type: "queue_lifecycle", id, state } as ChatEvent;\n          }\n          continue;\n        }\n\n        // Claude\'s own next-message suggestion (opt-in): after `result`, outside the turn.\n        if ((msg as { type?: string }).type === "prompt_suggestion") {\n          const suggestion = (msg as { suggestion?: unknown }).suggestion;\n          if (typeof suggestion === "string" && suggestion.trim()) yield { type: "prompt_suggestion", text: suggestion };'

resolve_conflict src/shared/feature-intros.ts \
  $'    id: "ppm-memory-2026-11",\n    title: "One memory for every provider",\n    body: "PPM keeps one memory for Claude, Codex and Antigravity, filled from what each already remembers. "\n      + "The AI can search, read, write and forget memories, so what one chat learns is there for the next. "\n      + "It stays off until you choose.",\n    tools: MEMORY_TOOLS,\n    since: "2026-11",\n    recommended: "off", // copies what every provider remembers into one store the AI writes without a card\n  },\n  {\n    // An editor setting, not AI tools: every open editor re-reads git\'s index every few seconds.\n    id: "editor-gutter-changes-2026-11",\n    title: "Changed lines in the editor\'s gutter",\n    body: "The editor can mark lines that differ from what git has staged, as VS Code does: green added, blue changed, "\n      + "red where lines were removed. Each open editor checks git every few seconds while it is on screen. "\n      + "Settings → Appearance has the switch. It stays off until you choose.",\n    tools: [],\n    uiPref: "gutterChanges",\n    since: "2026-11",\n    recommended: "off", // every open editor would read git\'s index every few seconds' \
  $'    id: "next-message-suggestions-2026-12",\n    title: "Suggested next message",\n    body: "After an answer to something you typed, PPM suggests what you will probably send next: grey text in the "\n      + "message box that Tab or → puts in (it never sends on its own), a chip on a phone, a button on the PPM "\n      + "Assistant\'s Telegram. Each suggestion is one short Claude Haiku call on your account, capped at $0.50 a day; "\n      + "the cap and the model are in Settings → AI Provider.",\n    tools: [],\n    setting: "next_message_suggestions",\n    since: "2026-12",\n    recommended: "off", // spends a Haiku call per answer on the user\'s account' \
  $'    id: "ppm-memory-2026-11",\n    title: "One memory for every provider",\n    body: "PPM keeps one memory for Claude, Codex and Antigravity, filled from what each already remembers. "\n      + "The AI can search, read, write and forget memories, so what one chat learns is there for the next. "\n      + "It stays off until you choose.",\n    tools: MEMORY_TOOLS,\n    since: "2026-11",\n    recommended: "off", // copies what every provider remembers into one store the AI writes without a card\n  },\n  {\n    // An editor setting, not AI tools: every open editor re-reads git\'s index every few seconds.\n    id: "editor-gutter-changes-2026-11",\n    title: "Changed lines in the editor\'s gutter",\n    body: "The editor can mark lines that differ from what git has staged, as VS Code does: green added, blue changed, "\n      + "red where lines were removed. Each open editor checks git every few seconds while it is on screen. "\n      + "Settings → Appearance has the switch. It stays off until you choose.",\n    tools: [],\n    uiPref: "gutterChanges",\n    since: "2026-11",\n    recommended: "off", // every open editor would read git\'s index every few seconds\n  },\n  {\n    id: "next-message-suggestions-2026-12",\n    title: "Suggested next message",\n    body: "After an answer to something you typed, PPM suggests what you will probably send next: grey text in the "\n      + "message box that Tab or → puts in (it never sends on its own), a chip on a phone, a button on the PPM "\n      + "Assistant\'s Telegram. Each suggestion is one short Claude Haiku call on your account, capped at $0.50 a day; "\n      + "the cap and the model are in Settings → AI Provider.",\n    tools: [],\n    setting: "next_message_suggestions",\n    since: "2026-12",\n    recommended: "off", // spends a Haiku call per answer on the user\'s account'

resolve_conflict src/web/lib/onboarding/feature-intros-client.ts \
  $'export function featureIntroSettingsLink(intro: Pick<FeatureIntro, "setting" | "uiPref">): { category: "tools" | "assistant" | "voice" | "approvals" | "web-browser" | "appearance"; label: string; assistantTab?: "changes" | "sessions" } | null {\n  if (intro.uiPref) return { category: "appearance", label: "Choose in Settings → Appearance instead" };' \
  'export function featureIntroSettingsLink(intro: Pick<FeatureIntro, "setting">): { category: "tools" | "assistant" | "voice" | "approvals" | "web-browser" | "ai-provider"; label: string; assistantTab?: "changes" | "sessions" } | null {' \
  $'export function featureIntroSettingsLink(intro: Pick<FeatureIntro, "setting" | "uiPref">): { category: "tools" | "assistant" | "voice" | "approvals" | "web-browser" | "appearance" | "ai-provider"; label: string; assistantTab?: "changes" | "sessions" } | null {\n  if (intro.uiPref) return { category: "appearance", label: "Choose in Settings → Appearance instead" };'

for f in src/providers/claude-agent-sdk.ts src/shared/feature-intros.ts src/web/lib/onboarding/feature-intros-client.ts; do
  assert_no_markers "$f"
done
g add CLAUDE.md tests/unit/services/feature-intros-service.test.ts \
  src/providers/claude-agent-sdk.ts src/shared/feature-intros.ts src/web/lib/onboarding/feature-intros-client.ts
cp_finish 9c73a70cabac3372654d9146fab77f7bf86a5129

cp_clean dace4fc16c27313238c0cf2324febcb4871cec7f

cp_start def5c341a281f852831bafa97a730fb6fa743d8a
# Web-only settings component from unpicked 3b7710c38 (not imported by the server).
g rm -f -q src/web/components/settings/next-message-suggestions-settings.tsx
cp_finish def5c341a281f852831bafa97a730fb6fa743d8a

cp_clean ddb0bdbf3bf1057f42146ee1587cc9e09916f24b

cp_start 061d92ede25bf2d99df6682f634b4eb7182fb95f
resolve_conflict src/types/api.ts \
  $'  /** Stop one of the CLI\'s background tasks (`background_tasks`) directly, with no model turn. */\n  | { type: "stop_background_task"; taskId: string }\n  /** Take a queued message out of the queue; answered to the sender with `queue_taken_back`. */\n  | { type: "queue_take_back"; id: string }\n  /** Have the AI read the queue now (Claude Code\'s Send now). */\n  | { type: "queue_send_now" }' \
  $'  /** What became of a next-message suggestion (`src/shared/next-message-suggestions.ts`). */\n  | { type: "suggestion_feedback"; id: string; action: "used" | "dismissed" }' \
  $'  /** Stop one of the CLI\'s background tasks (`background_tasks`) directly, with no model turn. */\n  | { type: "stop_background_task"; taskId: string }\n  /** Take a queued message out of the queue; answered to the sender with `queue_taken_back`. */\n  | { type: "queue_take_back"; id: string }\n  /** Have the AI read the queue now (Claude Code\'s Send now). */\n  | { type: "queue_send_now" }\n  /** What became of a next-message suggestion (`src/shared/next-message-suggestions.ts`). */\n  | { type: "suggestion_feedback"; id: string; action: "used" | "dismissed" }'
assert_no_markers src/types/api.ts
g add src/types/api.ts
cp_finish 061d92ede25bf2d99df6682f634b4eb7182fb95f

# --- 5. S: open_for_user, card working chat, reply-language rule ---
cp_start 400dbbd7897eea4f4152b148049382848e51b082
g checkout --ours -- src/web/components/assistant/cards/card-shell.tsx \
  tests/unit/services/chat-prepare-manager-session-tools.test.ts

# 400dbbd78: 62d8b6e2b already moved the `if (!opts.keepSender)` sender block above the queue check;
# place `userDevices.note/forget` inside it and drop the duplicate conflict block below.
patch_file src/server/ws/chat.ts \
  $'      // A tab that sends no id (an older bundle) must not inherit the previous sender\'s.\n      entry.lastSenderClientId = opts.sender.data.clientId;\n    } else {' \
  $'      // A tab that sends no id (an older bundle) must not inherit the previous sender\'s.\n      entry.lastSenderClientId = opts.sender.data.clientId;\n      // The user wrote from this tab: a manager\'s `open_for_user` opens there (and nowhere, for a tab\n      // that sends no id, rather than on whichever device wrote before).\n      const clientId = opts.sender.data.clientId;\n      if (clientId) userDevices.note(sessionId, { kind: "browser", clientId, at: Date.now() });\n      else userDevices.forget(sessionId);\n    } else {'

resolve_conflict src/server/ws/chat.ts \
  "" \
  $'  if (opts.sender) {\n    entry.lastSender = opts.sender;\n    // A tab that sends no id (an older bundle) must not inherit the previous sender\'s.\n    entry.lastSenderClientId = opts.sender.data.clientId;\n    // The user wrote from this tab: a manager\'s `open_for_user` opens there (and nowhere, for a tab\n    // that sends no id, rather than on whichever device wrote before).\n    const clientId = opts.sender.data.clientId;\n    if (clientId) userDevices.note(sessionId, { kind: "browser", clientId, at: Date.now() });\n    else userDevices.forget(sessionId);\n  } else {\n    // The user is not at any PPM screen for this turn (Telegram, a watch, another session\'s AI):\n    // the UI tools must answer "no device" rather than drive the screen the user last typed on,\n    // which may be in another room.\n    entry.lastSender = undefined;\n    entry.lastSenderClientId = undefined;\n  }' \
  ""

resolve_conflict src/services/session-collab/session-collab-endpoint.ts \
  $'  /** What the manager\'s spec tools act through (the live spec service by default). */\n  managerSpecs?: () => Promise<ManagerSpecActions>;' \
  $'  /** What `open_for_user` opens through (the live device registry and `/ws/global` by default). */\n  openForUser?: () => Promise<{ env: OpenForUserEnv; limiter: OpenForUserLimiter }>;' \
  $'  /** What the manager\'s spec tools act through (the live spec service by default). */\n  managerSpecs?: () => Promise<ManagerSpecActions>;\n  /** What `open_for_user` opens through (the live device registry and `/ws/global` by default). */\n  openForUser?: () => Promise<{ env: OpenForUserEnv; limiter: OpenForUserLimiter }>;'

resolve_conflict src/services/session-collab/session-collab-endpoint.ts \
  $'  // A manager\'s only: managing the project\'s specs (the user is asked once, at the first action).\n  if (isManagerSpecTool(tool)) return isReportingManager(sessionId);' \
  $'  // A project\'s manager chat only: ordinary chats have none, the Assistant has `ui_open_tab`.\n  if (tool === OPEN_FOR_USER_TOOL) return isReportingManager(sessionId) && !isAssistantSession(sessionId);' \
  $'  // A manager\'s only: managing the project\'s specs (the user is asked once, at the first action).\n  if (isManagerSpecTool(tool)) return isReportingManager(sessionId);\n  // A project\'s manager chat only: ordinary chats have none, the Assistant has `ui_open_tab`.\n  if (tool === OPEN_FOR_USER_TOOL) return isReportingManager(sessionId) && !isAssistantSession(sessionId);'

resolve_conflict src/services/session-collab/session-server-tool-list.ts \
  $' * the schedule tools, `report_to_assistant`, `report_withdraw`, the manager\'s `manager_spec_*`, the vault\'s, the task store\'s,\n * the agent org chart\'s, `session_set_mode` and `memory_wait`. Kept apart from the' \
  $' * the schedule tools, `report_to_assistant`, `report_withdraw`, `open_for_user`, the vault\'s, the task store\'s, the agent org chart\'s\n * `session_set_mode` and `memory_wait`. Kept apart from the' \
  $' * the schedule tools, `report_to_assistant`, `report_withdraw`, `open_for_user`, the manager\'s `manager_spec_*`, the vault\'s, the task store\'s,\n * the agent org chart\'s, `session_set_mode` and `memory_wait`. Kept apart from the'

resolve_conflict src/services/session-collab/session-server-tool-list.ts \
  $'import { managerSpecToolDefinitions } from "../manager-approvals/manager-spec-tools.ts";\n\nexport function sessionServerToolDefinitions() {\n  return [...sessionCollabToolDefinitions(), ...sessionScheduleToolDefinitions(), reportToolDefinition(), reportWithdrawToolDefinition(), ...managerSpecToolDefinitions(), ...VAULT_TOOL_DEFINITIONS, ...PPM_TASK_TOOL_DEFINITIONS, ...orgSessionToolDefinitions(), sessionSetModeToolDefinition(), memoryWaitToolDefinition()];' \
  $'import { openForUserToolDefinition } from "../open-for-user/open-for-user-tool.ts";\n\nexport function sessionServerToolDefinitions() {\n  return [...sessionCollabToolDefinitions(), ...sessionScheduleToolDefinitions(), reportToolDefinition(), reportWithdrawToolDefinition(), openForUserToolDefinition(), ...VAULT_TOOL_DEFINITIONS, ...PPM_TASK_TOOL_DEFINITIONS, ...orgSessionToolDefinitions(), sessionSetModeToolDefinition(), memoryWaitToolDefinition()];' \
  $'import { managerSpecToolDefinitions } from "../manager-approvals/manager-spec-tools.ts";\nimport { openForUserToolDefinition } from "../open-for-user/open-for-user-tool.ts";\n\nexport function sessionServerToolDefinitions() {\n  return [...sessionCollabToolDefinitions(), ...sessionScheduleToolDefinitions(), reportToolDefinition(), reportWithdrawToolDefinition(), openForUserToolDefinition(), ...managerSpecToolDefinitions(), ...VAULT_TOOL_DEFINITIONS, ...PPM_TASK_TOOL_DEFINITIONS, ...orgSessionToolDefinitions(), sessionSetModeToolDefinition(), memoryWaitToolDefinition()];'

for f in src/server/ws/chat.ts src/services/session-collab/session-collab-endpoint.ts src/services/session-collab/session-server-tool-list.ts; do
  assert_no_markers "$f"
done
g add src/server/ws/chat.ts src/services/session-collab/session-collab-endpoint.ts \
  src/services/session-collab/session-server-tool-list.ts \
  src/web/components/assistant/cards/card-shell.tsx \
  tests/unit/services/chat-prepare-manager-session-tools.test.ts
cp_finish 400dbbd7897eea4f4152b148049382848e51b082

cp_clean 4d62fae817f420861b2f156f3c66d7fc1a5515bc
cp_clean 561ea11fbe11edb630ca2bf4b156a8a107f43861
cp_clean 49f493d8c0f8ac2180644b608b4c6efb3eded9db
cp_clean 0105214e4d41ea40f202e61bb50570d968ec5b96

cp_start 09b5ecab45cce359250af359b9cb4fa87a134264
patch_file src/server/ws/chat.ts \
  $'      // The user wrote from this tab: a manager\'s `open_for_user` opens there (and nowhere, for a tab\n      // that sends no id, rather than on whichever device wrote before).\n      const clientId = opts.sender.data.clientId;\n      if (clientId) userDevices.note(sessionId, { kind: "browser", clientId, at: Date.now() });\n      else userDevices.forget(sessionId);' \
  $'      // The user wrote from this tab: a manager\'s `open_for_user` opens there (and nowhere, for a tab\n      // that sends no id). A script schedule\'s loopback socket is not the user and changes nothing.\n      userDevices.fromChatSocket(sessionId, opts.sender.data, Date.now());'

resolve_conflict src/server/ws/chat.ts \
  "" \
  $'  if (opts.sender) {\n    entry.lastSender = opts.sender;\n    // A tab that sends no id (an older bundle) must not inherit the previous sender\'s.\n    entry.lastSenderClientId = opts.sender.data.clientId;\n    // The user wrote from this tab: a manager\'s `open_for_user` opens there (and nowhere, for a tab\n    // that sends no id). A script schedule\'s loopback socket is not the user and changes nothing.\n    userDevices.fromChatSocket(sessionId, opts.sender.data, Date.now());\n  } else {\n    // The user is not at any PPM screen for this turn (Telegram, a watch, another session\'s AI):\n    // the UI tools must answer "no device" rather than drive the screen the user last typed on,\n    // which may be in another room.\n    entry.lastSender = undefined;\n    entry.lastSenderClientId = undefined;\n  }' \
  ""
assert_no_markers src/server/ws/chat.ts
g add src/server/ws/chat.ts
cp_finish 09b5ecab45cce359250af359b9cb4fa87a134264

cp_clean 278756f6b9b6aa1eb3482561a65d4aa129d4c2bb
cp_clean 6de2f192e3076814850defd24b9efa38ca312ab1

cp_start 3c3541dbcf8d3eb27f8bb524f7a74cc02af0e5ac
g checkout --ours -- tests/unit/services/chat-prepare-manager-session-tools.test.ts

resolve_conflict src/services/session-collab/session-collab-endpoint.ts \
  $'  // A manager\'s only: managing the project\'s specs (the user is asked once, at the first action).\n  if (isManagerSpecTool(tool)) return isReportingManager(sessionId);\n  // A project\'s manager chat only: ordinary chats have none, the Assistant has `ui_open_tab`.\n  if (tool === OPEN_FOR_USER_TOOL) return isReportingManager(sessionId) && !isAssistantSession(sessionId);' \
  $'  // A project\'s manager chat only, while the user has it on: ordinary chats have none, the\n  // Assistant has `ui_open_tab`.\n  if (tool === OPEN_FOR_USER_TOOL) {\n    return ppmToolOn(configService.get("ai"), tool) && isReportingManager(sessionId) && !isAssistantSession(sessionId);\n  }' \
  $'  // A manager\'s only: managing the project\'s specs (the user is asked once, at the first action).\n  if (isManagerSpecTool(tool)) return isReportingManager(sessionId);\n  // A project\'s manager chat only, while the user has it on: ordinary chats have none, the\n  // Assistant has `ui_open_tab`.\n  if (tool === OPEN_FOR_USER_TOOL) {\n    return ppmToolOn(configService.get("ai"), tool) && isReportingManager(sessionId) && !isAssistantSession(sessionId);\n  }'

resolve_conflict src/shared/feature-intros.ts \
  'import { MEMORY_TOOLS } from "./memory-tools.ts";' \
  'import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";' \
  $'import { MEMORY_TOOLS } from "./memory-tools.ts";\nimport { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";'

# open_for_user right before SPEC_MODE_TOOLS, matching ppm-server/src/chat/tool-names.json.
resolve_conflict src/shared/ppm-tools.ts \
  'import { SPEC_TOOLS } from "./spec-tools.ts";' \
  'import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";' \
  $'import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";\nimport { SPEC_TOOLS } from "./spec-tools.ts";'

resolve_conflict src/shared/ppm-tools.ts \
  $'/** What `/api/specs-mcp` serves: Spec mode\'s steps (submit a document, start and finish tasks, test runs). */\nexport const SPEC_MODE_TOOLS = SPEC_TOOLS;\nexport const PPM_TOOLS = [...TAB_TOOLS, ...DB_TOOLS, ...SESSION_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...CARD_TOOLS, ...CHAT_MODE_TOOLS, ...MEMORY_WAIT_TOOLS, ...SPEC_MODE_TOOLS] as const;' \
  'export const PPM_TOOLS = [...TAB_TOOLS, ...DB_TOOLS, ...SESSION_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...CARD_TOOLS, ...CHAT_MODE_TOOLS, ...MEMORY_WAIT_TOOLS, ...OPEN_FOR_USER_TOOLS] as const;' \
  $'/** What `/api/specs-mcp` serves: Spec mode\'s steps (submit a document, start and finish tasks, test runs). */\nexport const SPEC_MODE_TOOLS = SPEC_TOOLS;\nexport const PPM_TOOLS = [...TAB_TOOLS, ...DB_TOOLS, ...SESSION_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...CARD_TOOLS, ...CHAT_MODE_TOOLS, ...MEMORY_WAIT_TOOLS, ...OPEN_FOR_USER_TOOLS, ...SPEC_MODE_TOOLS] as const;'

resolve_conflict src/shared/session-collab.ts \
  'import { MANAGER_SPEC_TOOLS } from "./manager-approvals.ts";' \
  'import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";' \
  $'import { OPEN_FOR_USER_TOOLS } from "./open-for-user.ts";\nimport { MANAGER_SPEC_TOOLS } from "./manager-approvals.ts";'

resolve_conflict src/shared/session-collab.ts \
  $'  ...SESSION_COLLAB_TOOLS, ...SESSION_SCHEDULE_TOOLS, REPORT_TO_ASSISTANT_TOOL, ...CARD_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...ORG_SESSION_TOOLS, ...CHAT_MODE_TOOLS,\n  ...MANAGER_SPEC_TOOLS,' \
  '  ...SESSION_COLLAB_TOOLS, ...SESSION_SCHEDULE_TOOLS, REPORT_TO_ASSISTANT_TOOL, ...CARD_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...ORG_SESSION_TOOLS, ...CHAT_MODE_TOOLS, ...OPEN_FOR_USER_TOOLS,' \
  $'  ...SESSION_COLLAB_TOOLS, ...SESSION_SCHEDULE_TOOLS, REPORT_TO_ASSISTANT_TOOL, ...CARD_TOOLS, ...VAULT_TOOLS, ...PPM_TASK_TOOLS, ...ORG_SESSION_TOOLS, ...CHAT_MODE_TOOLS, ...OPEN_FOR_USER_TOOLS,\n  ...MANAGER_SPEC_TOOLS,'

resolve_conflict src/web/components/settings/tools-settings-section.tsx \
  '    title: "Waiting for memory",' \
  $'    title: "Opening for you",\n    intro: "Manager chats only. It opens only on the device you last answered the manager from, never on every device.",\n    tools: OPEN_FOR_USER_TOOLS,\n  },\n  {\n    title: "Memory",' \
  $'    title: "Opening for you",\n    intro: "Manager chats only. It opens only on the device you last answered the manager from, never on every device.",\n    tools: OPEN_FOR_USER_TOOLS,\n  },\n  {\n    title: "Waiting for memory",'

for f in src/services/session-collab/session-collab-endpoint.ts src/shared/feature-intros.ts \
  src/shared/ppm-tools.ts src/shared/session-collab.ts src/web/components/settings/tools-settings-section.tsx; do
  assert_no_markers "$f"
done
g add src/services/session-collab/session-collab-endpoint.ts \
  src/shared/feature-intros.ts src/shared/ppm-tools.ts src/shared/session-collab.ts \
  src/web/components/settings/tools-settings-section.tsx \
  tests/unit/services/chat-prepare-manager-session-tools.test.ts
cp_finish 3c3541dbcf8d3eb27f8bb524f7a74cc02af0e5ac

cp_clean 622c8b4426c5b11c9478ec8752dcb3fa098f6fb7
cp_clean 1824e9b41ad94a8d46f566c15b47271de21a9f58

# --- 6. L: ppm_status → remoteDesktop (server); the Console Host web of the ref is kept where it conflicts,
# since the ref lacks M (66df9ffcb, cd8225591, a6c5708be), which those web files build on. ---
cp_start f04c72f11902c6a473694d7c5e70643026664629
g checkout --ours -- src/web/components/console-host/console-host-container.tsx \
  src/web/remote-viewer/console-host/console-host-session-bar.tsx \
  src/web/remote-viewer/console-host/console-host-viewer.tsx
g add src/web/components/console-host/console-host-container.tsx \
  src/web/remote-viewer/console-host/console-host-session-bar.tsx \
  src/web/remote-viewer/console-host/console-host-viewer.tsx
cp_finish f04c72f11902c6a473694d7c5e70643026664629

cp_start 60bac5a35205ce1058b2a6ea0e2e2fedfbe104cc
g checkout --ours -- src/web/components/console-host/console-host-container.tsx \
  src/web/remote-viewer/console-host/console-host-viewer.tsx
g add src/web/components/console-host/console-host-container.tsx \
  src/web/remote-viewer/console-host/console-host-viewer.tsx
cp_finish 60bac5a35205ce1058b2a6ea0e2e2fedfbe104cc

actual_commit=$(g rev-parse HEAD)
actual_tree=$(g rev-parse HEAD^{tree})

if [ "$EXPECTED_COMMIT" != "TBD" ] && [ "$actual_commit" != "$EXPECTED_COMMIT" ]; then
  echo "ts-ref commit mismatch: got $actual_commit expected $EXPECTED_COMMIT (tree $actual_tree)" >&2
  exit 1
fi
if [ "$EXPECTED_TREE" != "TBD" ] && [ "$actual_tree" != "$EXPECTED_TREE" ]; then
  echo "ts-ref tree mismatch: got $actual_tree expected $EXPECTED_TREE" >&2
  exit 1
fi

# Atomic swap into $out_dir.
old=""
if [ -e "$out_dir" ]; then
  old="${out_dir}.old.$$"
  mv "$out_dir" "$old"
fi
mv "$tmp" "$out_dir"
trap - EXIT
if [ -n "$old" ]; then
  rm -rf "$old"
fi

if [ "$print_sha" -eq 1 ]; then
  printf '%s\n' "$actual_commit"
else
  echo "Built ts-ref at $out_dir ($actual_commit, tree $actual_tree)" >&2
fi
