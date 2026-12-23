#!/bin/sh
# Run after building ppm-server and dist/web. Both listeners share only a private loopback.
set -eu
if [ "${1:-}" != --inside-scope ]; then
    exec systemd-run --user --scope --slice=app.slice -p CPUQuota=800% -p MemoryMax=8G -p MemorySwapMax=0 -- "$0" --inside-scope "$@"
fi
shift
repo=$(cd "$(dirname "$0")/../.." && pwd)
if [ "${1:-}" = p8-telegram-tasks ]; then
    export PPM_CONTRACT=p8-telegram-tasks PPM_PEER=telegram-bridge-peer.ts
    exec "$repo/tests/contracts/run-p8-telegram.sh" --inside-scope
fi
if [ "${1:-}" = p8-telegram-connect ]; then
    export PPM_CONTRACT=p8-telegram-connect PPM_PEER=telegram-connect-peer.ts
    exec "$repo/tests/contracts/run-p8-telegram.sh" --inside-scope
fi
if [ "${1:-}" = p15-memguard ]; then
    exec "$repo/tests/contracts/run-p15-memguard.sh" --inside-scope
fi
if [ "${1:-}" = p15-smart-approval-core ]; then
    exec "$repo/tests/contracts/run-p15-smart-approval-core.sh" --inside-scope
fi
if [ "${1:-}" = p15-smart-judge ]; then
    exec "$repo/tests/contracts/run-p15-smart-judge.sh" --inside-scope
fi
if [ "${1:-}" = p15-smart-codex ]; then
    exec "$repo/tests/contracts/run-p15-smart-codex.sh" --inside-scope
fi
if [ "${1:-}" = p15-new-install ]; then
    exec "$repo/tests/contracts/run-p15-new-install.sh" --inside-scope
fi
if [ "${1:-}" = p15-codex-mcp ]; then
    exec "$repo/tests/contracts/run-p15-codex-mcp.sh" --inside-scope
fi
case "${1:-}" in
    p15-supervisor-core|p15-supervisor-tunnels|p15-supervisor-share-host|p15-supervisor-cloud-ws|p15-supervisor-recycle|p15-autostart|p15-watchdog)
        exec "$repo/tests/contracts/run-p15-supervisor.sh" --inside-scope "$1"
        ;;
esac
reference=${PPM_REFERENCE:-"$repo/../ppm"}
binary=${PPM_RS_BINARY:-"$repo/target/debug/ppm-server"}
rust_port=${PPM_RS_PORT:-8303}
ts_port=${PPM_TS_PORT:-8305}
for port in "$rust_port" "$ts_port"; do
    if ss -Hltn "sport = :$port" | rg -q .; then echo "Port $port is occupied" >&2; exit 1; fi
done
suite=${1:-p1}
case "$suite" in p8-agent-transcript|p15-warm-cli|p2-chat-mode|sweep-fallback|p15-system-hardware|p15-net-gaps|p8-shared-context|p8-notification-producers|p8-gate-e2e|p8-trace|p10-settings|p8-assistant-persona|p8-assistant-task-restart|p8-permission-policy|p8-allowed-tools|p8-remembered-approvals|p10-remote-desktop|p10-speech|p10-android|p8-vault-redaction|p10-jira|p10-web-browser|p10-cloud|p10-tailscale|p8-tab-tools|p8-tab-browser|p10-proxy|p10-preview|p10-tunnels|p10-tunnel|p10-share-host|p10-cursor-chat|p10-cli|p10-debug|p10-upgrade|p10-system|p10-antigravity-chat|p10-vault|p10-account-switch|p10-logs-live|p10-logs-issues|p10-logs|p10-trace|p10-loopback|p8-startup|p8-digest|p8-later-background|p8-assistant-tools-*|basic-*|p1-p7-route-coverage|p8-route-coverage|p8-route-parity|p8-settings-mcp|p8-assistant-settings|p8-assistant|p8-telegram|p8-schedules|p8-schedule-providers|p8-design-screenshot|p8-org|p8-spec-mcp|p8-specs|p8-resources|p8-card-files|p8-memory|p8-group|p8-tasks|p8-tasks-alias|p8-ppm-task-tools|p8-notify-manager|p8-teams|p8-journal|p7-http|p7-ext-api|p7-lsp|p7-extensions|p1-ui-new|p1-providers-path|p1|p2-files|p3-terminal|p4-git|p5-accounts|p5-voice-settings|p5-message|p5-bookmarks|p5-chat|p5-approval|p5-mcp|p5-stop|p5-recovery|p5-missing|p6-chat|p6-controls|basic-projects|p9-guest|p9-db-file|p9-db-query|p9-preview|p9-shots|p9-comments|p9-db-mcp|p9-design-mcp|p9-design-crud|p9-db-import|p9-route-coverage|p9-impexp|p9-design-edit|p9-design-tweaks|p9-design-export|p8-tab-terminal|p8-valid-requests|p8-telegram-path-links|p8-telegram-cards|p8-telegram-cards-rest|p8-telegram-notices|p8-telegram-bonus|p8-voice-parity) ;; *) exit 2;; esac
# The TS the suite compares against: b22b8718, except the suites whose steps cover what local/test changed after it
# (the mode label "Smart"; Claude in Smart (acceptEdits) on a new install; rules changes held for approval by default; open_branch_review's wording for a branch with no changes;
# a Codex account switch setting the next account's MCP servers to ask; a command card's hard limits);
# those read 76b70b9d1. PPM_TS_REF overrides both.
case "$suite" in
    basic-big-transcripts|basic-codex-history|basic-codex-turns|p8-assistant-tools-schedules|p8-assistant-tools-hub-org|p8-tab-tools|p8-assistant|p10-antigravity-chat|p8-shared-context|p10-settings|p6-controls|p10-account-switch|p8-assistant-tools-chat-mode|p8-remembered-approvals|p8-schedules|p10-vault|p5-approval|basic-chat-ws-answers|basic-settings-config) default_ts_ref=76b70b9d182749e427455d8c2b9d07eeff3a5d11 ;;
    # Steps that cover what d9655127 changed: the settings tools' web-browser area.
    p8-settings-mcp) default_ts_ref=d9655127f128a08c3bab5897becd02581b66dbf4 ;;
    *) default_ts_ref=b22b8718a85105537545ea20077409a2586a75a9 ;;
esac
# p8-telegram-path-links reads origin/main 7b6a99815: the follow-up answer is quoted in a blockquote since TS e42bc1e86 and later, which b22b8718 predates (ppm/120).
case "$suite" in p8-telegram-path-links) default_ts_ref=7b6a998155a3209f06d26b929e75a5e5352ba5f3 ;; esac
# p5-accounts and p10-account-switch read ppm/232 (a new Codex account starts with the Daily guard off, the guard's day is the machine's
# calendar, every plan with a weekly window is paced, and a signed-out login is found before a turn whatever the guard says), which is on
# ~/Projects/ppm fix/p232-ts-daily-guard (a6dbd9485) and not yet in the pinned TS; b22b8718 and 76b70b9d1 create the account with the guard on.
case "$suite" in p5-accounts|p10-account-switch) default_ts_ref=a6dbd94859d3cc8850b3b32d4013ba41c92d5077 ;; esac
# basic-chat and basic-settings-access compare the Claude model list, which carries Opus 5.6 and Sonnet 5.6 (ppm/235) on
# ~/Projects/ppm feat/p235-ts-models (2541da621, on top of a6dbd9485) and not yet in the pinned TS.
case "$suite" in basic-chat|basic-settings-access) default_ts_ref=2541da62147da99006b9beb1762cb288768e1c5e ;; esac
# p10-settings reads 76b70b9d1 (the case at the top) and p7-http b22b8718, neither has Opus 5.6 / Sonnet 5.6, and they compare the Claude model list
# (/api/settings/ai/providers/claude/models; the extension API's ai.listModels):
# the same TS change (ppm/235) on top of 76b70b9d1, ~/Projects/ppm feat/p235-ts-models-p10.
case "$suite" in p10-settings|p7-http) default_ts_ref=5e20b64f0ff85c0f9f8c51c518dc4f7ec2fdaf6c ;; esac
# p2-chat-mode reads 246b1d2af: a new mode is taken by the running CLI (group T, docs/ts-sync.md), where 76b70b9d1 restarted it (ppm/241).
case "$suite" in p2-chat-mode) default_ts_ref=246b1d2af29892a2e24354311bc7c453248472d3 ;; esac
# The shell change tracker's suite reads d9655127, the ref G1 (docs/gaps.md) was ported from.
case "$suite" in basic-provider-shell-capture) default_ts_ref=d9655127f128a08c3bab5897becd02581b66dbf4 ;; esac
# p8-org reads ppm/8 (option A: the project layer is the manager's own rules, reaching the manager chat alone),
# which is on ~/Projects/ppm local/test only (b29023558, not pushed): archived from the local checkout, never fetched.
case "$suite" in p8-org) default_ts_ref=b29023558e65c00e8d37662b9763a580e5009de6 ;; esac
# basic-tab-drafts reads ppm/42 (a new chat tab's draft is `__new__:<tabId>`), on ~/Projects/ppm local/test only.
case "$suite" in basic-tab-drafts) default_ts_ref=ab4cd705c2bbae9a922227997e0dbf144ad7d5b2 ;; esac
# basic-usage-refresh reads ppm/51 (Settings' refresh button asks Anthropic: GET /api/accounts/usage?refresh=1), on ~/Projects/ppm only.
case "$suite" in basic-usage-refresh) default_ts_ref=b1376c2b442d8d8a2123225cbaf2ba4680a2e06a ;; esac
# Suites whose checks cover origin/main commits ported after local/test 62d8b6e2b (R tasks/cards/git-409, K devBuild,
# P next-message-suggestions, S open_for_user/reply-language, L ppm_status.remoteDesktop) read a dedicated TS reference
# built from 62d8b6e2b + those commits by scripts/build-ts-ref.sh (read-only on $reference). PPM_TS_REF overrides;
# PPM_TS_REF_REPO sets the cache dir.
ts_archive_repo="$reference"
case "$suite" in
    p1|p8-ppm-task-tools|p10-upgrade|p8-route-parity|p5-voice-settings|p8-assistant-settings|p8-assistant-tools-system-tunnels)
        if [ -z "${PPM_TS_REF:-}" ]; then
            ts_ref_repo=${PPM_TS_REF_REPO:-"${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref"}
            default_ts_ref=$("$repo/scripts/build-ts-ref.sh" --ts "$reference" --out "$ts_ref_repo" --print-sha)
            ts_archive_repo="$ts_ref_repo"
        fi
        ;;
esac
ts_ref=${PPM_TS_REF:-$default_ts_ref}
if [ -n "${PPM_TS_REF:-}" ] && ! git -C "$ts_archive_repo" cat-file -e "$ts_ref^{commit}" 2>/dev/null; then
    ts_ref_repo=${PPM_TS_REF_REPO:-"${XDG_CACHE_HOME:-$HOME/.cache}/ppm-rs-ts-ref"}
    if [ -d "$ts_ref_repo/.git" ] && git -C "$ts_ref_repo" cat-file -e "$ts_ref^{commit}" 2>/dev/null; then
        ts_archive_repo="$ts_ref_repo"
    fi
fi
dist=${PPM_WEB_DIST:-"$repo/dist/web"}
test -f "$dist/index.html"
test -x "$binary"
scratch=$(mktemp -d)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$scratch"' EXIT
mkdir -p "$scratch/source/scripts/converters" "$scratch/source/node_modules" "$scratch/source/dist/web" "$scratch/home" "$scratch/reference"
git -C "$ts_archive_repo" archive "$ts_ref" src packages package.json | tar -x -C "$scratch/source"
"$repo/tests/contracts/reference-version.sh" "$binary" "$scratch/source/package.json"
if [ "$suite" = p8-permission-policy ]; then
    git -C "$reference" archive "$ts_ref" tests/unit/services/readonly-shell | tar -x -C "$scratch/source"
fi
if [ "$suite" = p8-route-coverage ]; then
    # Hono has flattened all mounted child routers here, including routes registered in loops.
    sed -i '/^app.route("\/", staticRoutes);/a await Bun.write("/scratch/route-inventory.json", JSON.stringify(app.routes.map(({method,path}) => ({method,path}))));' "$scratch/source/src/server/index.ts"
fi
if [ "$suite" = p1-p7-route-coverage ]; then
    # The same dump, taken just before the listener opens so every later registration is in it too.
    sed -i '/^  const server = listenOrExit(/i (await import("node:fs")).writeFileSync("/scratch/route-inventory.json", JSON.stringify(app.routes.map(({method,path}) => ({method,path}))));' "$scratch/source/src/server/index.ts"
    grep -q route-inventory "$scratch/source/src/server/index.ts"
fi
set --
if [ "$suite" = basic-antigravity-accounts ] || [ "$suite" = p10-antigravity-chat ]; then
    install -m 700 "$repo/tests/contracts/fixture-agy.py" "$scratch/fixture-agy"
    install -m 700 "$repo/tests/contracts/fixture-antigravity-ls.py" "$scratch/fixture-antigravity-ls"
    set -- --setenv ANTIGRAVITY_AGY_EXE /scratch/fixture-agy --setenv ANTIGRAVITY_LS_BIN /scratch/fixture-antigravity-ls
fi
if [ "$suite" = p1-providers-path ]; then
    mkdir -p "$scratch/providers-bin" "$scratch/home/.local/bin"
    printf '#!/bin/sh\necho "codex-cli 0.0.0-fixture"\nexit 0\n' > "$scratch/providers-bin/codex"
    printf '#!/bin/sh\necho "agy 0.0.0-fixture"\nexit 0\n' > "$scratch/providers-bin/agy"
    cp "$scratch/providers-bin/agy" "$scratch/home/.local/bin/agy"
    chmod 700 "$scratch/providers-bin/codex" "$scratch/providers-bin/agy" "$scratch/home/.local/bin/agy"
    set -- "$@" --ro-bind "$scratch/providers-bin/codex" /tools/codex --ro-bind "$scratch/providers-bin/agy" /tools/agy --ro-bind "$scratch/providers-bin" /oracle/node_modules/.bin
fi
if [ "$suite" = p10-cursor-chat ]; then
    install -m 700 "$repo/tests/contracts/fixture-cursor-agent.py" "$scratch/fixture-cursor-agent"
    set -- --ro-bind "$scratch/fixture-cursor-agent" /tools/cursor-agent
fi
if [ "$suite" = p8-schedule-providers ]; then
    install -m 700 "$repo/tests/contracts/fixture-cursor-agent.py" "$scratch/fixture-cursor-agent"
    install -m 700 "$repo/tests/contracts/fixture-agy.py" "$scratch/fixture-agy"
    install -m 700 "$repo/tests/contracts/fixture-antigravity-ls.py" "$scratch/fixture-antigravity-ls"
    set -- "$@" --ro-bind "$scratch/fixture-cursor-agent" /tools/cursor-agent --setenv ANTIGRAVITY_AGY_EXE /scratch/fixture-agy --setenv ANTIGRAVITY_LS_BIN /scratch/fixture-antigravity-ls
fi
if [ "$suite" = p8-digest ] || [ "$suite" = p8-later-background ]; then
    install -m 700 "$repo/tests/contracts/digest-fixture-claude.py" "$scratch/digest-claude"
    set -- "$@" --ro-bind "$scratch/digest-claude" /tools/claude --ro-bind "$scratch/digest-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = p8-shared-context ]; then
    mkdir -p "$scratch/sc-bin" "$scratch/codex"
    install -m 700 "$repo/tests/contracts/shared-context-fixture-claude.py" "$scratch/sc-claude"
    install -m 700 "$repo/tests/contracts/shared-context-fixture-codex.py" "$scratch/sc-codex"
    install -m 700 "$repo/tests/contracts/shared-context-fixture-cursor.py" "$scratch/sc-cursor"
    install -m 700 "$repo/tests/contracts/shared-context-fixture-agy.py" "$scratch/sc-agy"
    install -m 700 "$repo/tests/contracts/fixture-antigravity-ls.py" "$scratch/fixture-antigravity-ls"
    ln -s /tools/codex "$scratch/sc-bin/codex"
    set -- "$@" --ro-bind "$scratch/sc-claude" /tools/claude --ro-bind "$scratch/sc-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/sc-codex" /tools/codex --ro-bind "$scratch/sc-bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
    set -- "$@" --ro-bind "$scratch/sc-cursor" /tools/cursor-agent
    set -- "$@" --setenv ANTIGRAVITY_AGY_EXE /scratch/sc-agy --setenv ANTIGRAVITY_LS_BIN /scratch/fixture-antigravity-ls
fi
if [ "$suite" = p15-warm-cli ] || [ "$suite" = p2-chat-mode ]; then
    install -m 700 "$repo/tests/contracts/warm-cli-fixture-claude.py" "$scratch/warm-claude"
    set -- "$@" --ro-bind "$scratch/warm-claude" /tools/claude --ro-bind "$scratch/warm-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = basic-provider-file-capture ]; then
    install -m 700 "$repo/tests/contracts/file-capture-provider.py" "$scratch/fake-write-provider"
    set -- --ro-bind "$scratch/fake-write-provider" /tools/claude --ro-bind "$scratch/fake-write-provider" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = basic-provider-codex-patch-capture ]; then
    mkdir -p "$scratch/bin" "$scratch/codex"
    install -m 700 "$repo/tests/contracts/codex-patch-capture-provider.py" "$scratch/fake-codex-patch"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$scratch/fake-codex-patch" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
fi
if [ "$suite" = basic-provider-shell-capture ]; then
    install -m 700 "$repo/tests/contracts/shell-capture-provider.py" "$scratch/fake-shell-provider"
    set -- --ro-bind "$scratch/fake-shell-provider" /tools/claude --ro-bind "$scratch/fake-shell-provider" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = basic-media-unavailable ]; then
    set -- --ro-bind /usr/bin/false /usr/bin/ffmpeg
fi
if [ "$suite" = p8-assistant-tools-git ]; then
    set -- --setenv GIT_AUTHOR_DATE 2025-01-01T00:00:00Z --setenv GIT_COMMITTER_DATE 2025-01-01T00:00:00Z
fi
if [ "$suite" = p8-spec-mcp ]; then
    # Record only the isolated SDK session's two permission settings in the scratch fixture.
    sed -i 's/^      permissionMode: p.permissionMode,$/      get permissionMode() { if (p.isolated) require("node:fs").writeFileSync("\/scratch\/assistant-sdk-mode", JSON.stringify([p.permissionMode, this.settingSources])); return p.permissionMode; },/' "$scratch/source/src/providers/claude-agent-sdk.ts"
fi
if [ "$suite" = p10-preview ]; then
    # Allow the preview ghost-cleanup interval to be shortened in the fixture without waiting 30s per tick.
    sed -i 's/setInterval(cleanupGhostTunnels, 30_000);/setInterval(cleanupGhostTunnels, Number(process.env.PPM_PREVIEW_CLEANUP_MS || 30000));/' "$scratch/source/src/server/routes/port-forwarding.ts"
fi
# A date-time with no offset is local time, so the design suite runs in a zone with daylight saving (override with PPM_CONTRACT_TZ).
if [ "$suite" = p9-design-crud ]; then : "${PPM_CONTRACT_TZ:=America/New_York}"; fi
if [ "$suite" = p10-upgrade ]; then
    printf '127.0.0.1 localhost registry.npmjs.org github.com\n' > "$scratch/upgrade-hosts"
    set -- "$@" --ro-bind "$scratch/upgrade-hosts" /etc/hosts
fi
if [ "$suite" = p10-web-browser ] || [ "$suite" = p8-tab-browser ] || [ "$suite" = p8-design-screenshot ]; then
    for real_browser in /usr/bin/google-chrome /usr/bin/google-chrome-stable /usr/bin/chromium /usr/bin/chromium-browser /usr/bin/microsoft-edge; do
        if [ -e "$real_browser" ] || [ -L "$real_browser" ]; then
            set -- "$@" --ro-bind /usr/bin/false "$real_browser"
        fi
    done
fi
if [ "$suite" = p10-android ]; then
    for real_tool in /usr/bin/adb /usr/bin/ffmpeg /usr/bin/ffprobe; do
        if [ -e "$real_tool" ] || [ -L "$real_tool" ]; then
            set -- "$@" --ro-bind /usr/bin/false "$real_tool"
        fi
    done
fi
if [ "$suite" = p10-remote-desktop ]; then
    for real_tool in /usr/bin/ffmpeg /usr/bin/ffprobe /usr/bin/mediamtx /usr/bin/xclip /usr/bin/xsel /usr/bin/wl-copy /usr/bin/wl-paste; do
        if [ -e "$real_tool" ] || [ -L "$real_tool" ]; then
            set -- "$@" --ro-bind /usr/bin/false "$real_tool"
        fi
    done
fi
if [ "$suite" = p5-accounts ] || [ "$suite" = p10-account-switch ] || [ "$suite" = p8-trace ] || [ "$suite" = p8-assistant-tools-mirror-shared-id ]; then
    mkdir -p "$scratch/account-bin"
    install -m 700 "$repo/tests/contracts/account-fixture-codex.py" "$scratch/account-bin/codex"
    install -m 700 "$repo/tests/contracts/account-fixture-stream.py" "$scratch/account-bin/chat-claude"
    set -- "$@" --ro-bind "$scratch/account-bin/chat-claude" /tools/claude --ro-bind "$scratch/account-bin/chat-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$repo/tests/contracts/account-fixture-hosts" /etc/hosts --ro-bind "$scratch/account-bin" /oracle/node_modules/.bin --ro-bind "$scratch/account-bin/codex" /tools/codex
fi
if [ "$suite" = p10-proxy ]; then
    mkdir -p "$scratch/proxy-bin" "$scratch/codex"
    install -m 700 "$repo/tests/contracts/proxy-fixture-claude.py" "$scratch/proxy-bin/claude"
    install -m 700 "$repo/tests/contracts/proxy-fixture-codex.py" "$scratch/proxy-bin/codex"
    set -- "$@" --ro-bind "$scratch/proxy-bin/claude" /tools/claude --ro-bind "$scratch/proxy-bin/claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/proxy-bin/codex" /tools/codex --ro-bind "$scratch/proxy-bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
    set -- "$@" --ro-bind "$repo/tests/contracts/account-fixture-hosts" /etc/hosts
fi
if [ "$suite" = p10-settings ]; then
    printf '127.0.0.1 localhost registry.npmjs.org\n' > "$scratch/settings-hosts"
    set -- "$@" --ro-bind "$scratch/settings-hosts" /etc/hosts
fi
if [ "$suite" = basic-settings-appearance ]; then
    printf '127.0.0.1 localhost blocked-host.example.test\n198.51.100.10 themes.example.test wrong-cert.example.test\n198.51.100.20 themes-cdn.example.test\n' > "$scratch/theme-hosts"
    printf 'passwd: files\ngroup: files\nhosts: files\n' > "$scratch/theme-nsswitch.conf"
    set -- "$@" --ro-bind "$scratch/theme-hosts" /etc/hosts --ro-bind "$scratch/theme-nsswitch.conf" /etc/nsswitch.conf
fi
if [ "$suite" = p10-speech ]; then
    mkdir -p "$scratch/speech-bin"
    printf '127.0.0.1 localhost github.com huggingface.co\n' > "$scratch/speech-hosts"
    install -m 700 "$repo/tests/contracts/speech-fixture-claude.py" "$scratch/speech-bin/claude"
    install -m 700 "$repo/tests/contracts/speech-fixture-ffmpeg.py" "$scratch/speech-bin/ffmpeg"
    set -- "$@" --ro-bind "$scratch/speech-hosts" /etc/hosts --ro-bind "$scratch/speech-bin/claude" /tools/claude --ro-bind "$scratch/speech-bin/claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/speech-bin/ffmpeg" /tools/ffmpeg
fi
if [ "$suite" = p8-voice-parity ]; then
    mkdir -p "$scratch/voice-bin"
    install -m 700 "$repo/tests/contracts/voice-parity-fixture-claude.py" "$scratch/voice-bin/claude"
    install -m 700 "$repo/tests/contracts/speech-fixture-ffmpeg.py" "$scratch/voice-bin/ffmpeg"
    set -- "$@" --ro-bind "$scratch/voice-bin/claude" /tools/claude --ro-bind "$scratch/voice-bin/claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/voice-bin/ffmpeg" /tools/ffmpeg
fi
if [ "$suite" = p10-jira ]; then
    mkdir -p "$scratch/jira-bin" "$scratch/codex"
    install -m 700 "$repo/tests/contracts/jira-fixture-claude.py" "$scratch/jira-bin/claude"
    install -m 700 "$repo/tests/contracts/jira-fixture-codex.py" "$scratch/jira-bin/codex"
    install -m 700 "$repo/tests/contracts/jira-fixture-cursor.py" "$scratch/jira-bin/cursor-agent"
    set -- "$@" --ro-bind "$scratch/jira-bin/claude" /tools/claude --ro-bind "$scratch/jira-bin/claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/jira-bin/codex" /tools/codex --ro-bind "$scratch/jira-bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
    set -- "$@" --ro-bind "$scratch/jira-bin/cursor-agent" /tools/cursor-agent
    set -- "$@" --ro-bind "$repo/tests/contracts/jira-fixture-hosts" /etc/hosts
fi
if [ -n "${PPM_CONTRACT_TZ:-}" ]; then set -- "$@" --setenv TZ "$PPM_CONTRACT_TZ"; fi
if [ "$suite" = p7-lsp ] || [ "$suite" = p7-extensions ]; then set -- "$@" --ro-bind "$(command -v node)" /tools/node; fi
if [ "$suite" = p5-recovery ] || [ "$suite" = p8-spec-mcp ]; then
    tracked="$repo/tests/e2e/fixtures/tracked-claude.sh"
    sdk="$reference/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude"
    set -- "$@" --ro-bind "$sdk" /tools/real-claude --ro-bind "$tracked" /tools/claude --ro-bind "$tracked" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = p8-assistant-task-restart ]; then
    install -m 700 "$repo/tests/contracts/task-restart-fixture-claude.py" "$scratch/task-restart-claude"
    set -- "$@" --ro-bind "$scratch/task-restart-claude" /tools/claude --ro-bind "$scratch/task-restart-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
fi
if [ "$suite" = p8-assistant-persona ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$repo/tests/e2e/fixtures/replay-codex.py" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
fi
if [ "$suite" = p8-permission-policy ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project" \
      "$scratch/inst-fx/registered-proj" \
      "$scratch/inst-fx/qualifying-install/src" "$scratch/inst-fx/qualifying-install/dist" \
      "$scratch/inst-fx/unrelated-sibling" \
      "$scratch/inst-fx/home/.ssh/ppm-install/src" "$scratch/inst-fx/home/.ssh/ppm-install/dist" "$scratch/inst-fx/home/.ppm" \
      "$scratch/inst-fx/overlap-ppm/src" "$scratch/inst-fx/overlap-ppm/dist" "$scratch/inst-fx/overlap-ppm/ppm-data"
    touch "$scratch/source/dist/ppm-server" \
      "$scratch/inst-fx/qualifying-install/dist/ppm-server" \
      "$scratch/inst-fx/home/.ssh/ppm-install/dist/ppm-server" \
      "$scratch/inst-fx/overlap-ppm/dist/ppm-server"
    install -m 700 "$repo/tests/contracts/perm-codex-fixture.py" "$scratch/perm-codex"
    install -m 700 "$repo/tests/contracts/perm-claude-wrapper.py" "$scratch/perm-claude"
    sdk="$reference/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$sdk" /tools/real-claude --ro-bind "$scratch/perm-claude" /tools/claude --ro-bind "$scratch/perm-claude" /oracle/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude
    set -- "$@" --ro-bind "$scratch/perm-codex" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
    set -- "$@" --ro-bind "$binary" /oracle/dist/ppm-server \
      --ro-bind "$binary" /scratch/inst-fx/qualifying-install/dist/ppm-server \
      --ro-bind "$binary" /scratch/inst-fx/home/.ssh/ppm-install/dist/ppm-server \
      --ro-bind "$binary" /scratch/inst-fx/overlap-ppm/dist/ppm-server
fi
if [ "$suite" = p8-remembered-approvals ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project"
    install -m 700 "$repo/tests/contracts/perm-codex-fixture.py" "$scratch/perm-codex"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$scratch/perm-codex" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
fi
if [ "$suite" = p8-design-screenshot ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project"
    install -m 700 "$repo/tests/contracts/fixture-design-shot-codex.py" "$scratch/shot-codex"
    install -m 700 "$repo/tests/contracts/fixture-headless-browser.py" "$scratch/fixture-headless-browser"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$scratch/shot-codex" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex --setenv PPM_HEADLESS_BROWSER /scratch/fixture-headless-browser
fi
if [ "$suite" = p7-http ] || [ "$suite" = p1-ui-new ] || [ "$suite" = p6-chat ] || [ "$suite" = p6-controls ] || [ "$suite" = p8-assistant ] || [ "$suite" = p8-telegram ] || [ "$suite" = p8-tab-tools ] || [ "$suite" = p8-valid-requests ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project"
    ln -s /tools/codex "$scratch/bin/codex"
    codex_binary=$(readlink -f "$(command -v codex)")
    if [ "$suite" = p6-controls ] || [ "$suite" = p8-assistant ] || [ "$suite" = p8-telegram ] || [ "$suite" = p8-tab-tools ] || [ "$suite" = p8-valid-requests ]; then codex_binary="$repo/tests/e2e/fixtures/replay-codex.py"; fi
    set -- "$@" --ro-bind "$codex_binary" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
fi
if [ "$suite" = p8-tab-browser ] || [ "$suite" = basic-sessions-parity ] || [ "$suite" = basic-big-transcripts ] || [ "$suite" = basic-codex-history ] || [ "$suite" = basic-codex-turns ]; then
    mkdir -p "$scratch/bin" "$scratch/codex" "$scratch/project"
    ln -s /tools/codex "$scratch/bin/codex"
    set -- "$@" --ro-bind "$repo/tests/e2e/fixtures/replay-codex.py" /tools/codex --ro-bind "$scratch/bin" /oracle/node_modules/.bin --setenv CODEX_HOME /scratch/codex
fi
if [ "$suite" = basic-codex-history ] && [ -n "${PPM_CODEX_REAL_ROLLOUTS:-}" ]; then
    # Copies of real rollouts (their session_meta cwd set to /scratch/codex-history/real), read where both servers look.
    mkdir -p "$scratch/home/.codex/sessions/2026/real"
    set -- "$@" --ro-bind "$PPM_CODEX_REAL_ROLLOUTS" /scratch/home/.codex/sessions/2026/real
fi
if [ "$suite" = p8-tab-tools ]; then
    # Both servers register Cursor only when `cursor-agent` is on PATH (the p10 fixture: it answers a turn and writes the chat's store.db),
    # and Antigravity when a brain dir exists.
    install -m 700 "$repo/tests/contracts/fixture-cursor-agent.py" "$scratch/fixture-cursor-agent"
    set -- "$@" --ro-bind "$scratch/fixture-cursor-agent" /tools/cursor-agent
    # Both servers run in a zone whose calendar date is not UTC's right now (UTC+14 from 10:00 UTC, else UTC-12), so a day cut made in
    # UTC instead of local time puts today's work on another day (override with PPM_CONTRACT_TZ).
    if [ "$(date -u +%-H)" -ge 10 ]; then tz=Pacific/Kiritimati; else tz=Etc/GMT+12; fi
    set -- "$@" --setenv TZ "${PPM_CONTRACT_TZ:-$tz}"
fi
if [ "$suite" = p8-assistant-tools-mirror-cards ] || [ "$suite" = p8-assistant-tools-mirror-shared-id ] || [ "$suite" = p8-telegram-cards-rest ]; then
    # Both servers mark a card overdue after 3 s instead of 3 minutes (the reference's own end-to-end override).
    set -- "$@" --setenv PPM_APPROVAL_OVERDUE_MS 3000
fi
if [ "$suite" = p1-ui-new ] || [ "$suite" = p7-extensions ]; then
    set -- "$@" --ro-bind "${PLAYWRIGHT_DIR:?}" /playwright --ro-bind "${CHROMIUM_DIR:?}" /chrome --setenv PLAYWRIGHT_MODULE /playwright/index.mjs --setenv CHROME /chrome/chrome
fi
if [ "$suite" = p7-extensions ] || [ "$suite" = p7-http ] || [ "$suite" = p7-ext-api ]; then
    set -- "$@" --ro-bind "$dist" /app/dist/web --ro-bind "$repo/src" /app/src --ro-bind "$repo/packages" /app/packages --ro-bind "$repo/scripts" /app/scripts --ro-bind "$repo/node_modules" /app/node_modules
fi
if [ "$suite" = p7-lsp ]; then
    set -- "$@" --ro-bind "$repo/ppm-server/src/lsp/servers.json" /registry.json
fi
if [ "$suite" = p15-system-hardware ]; then
    mkdir -p "$scratch/sys" "$scratch/udev" "$scratch/hwbin"
    cat > "$scratch/hwbin/eglinfo" <<'EOF'
#!/bin/sh
echo "EGL vendor string: Mesa Project"
echo "OpenGL core profile version string: 4.6 (Core Profile) Mesa 26.3.1-fixture"
exit 1
EOF
    cat > "$scratch/hwbin/vulkaninfo" <<'EOF'
#!/bin/sh
echo "GPU0:"
echo "    apiVersion = 0x00403000 (1.3.296)"
dd if=/dev/zero bs=65536 count=72 2>/dev/null | tr '\0' 'x' | fold -w 80
echo ""
echo "GPU1:"
echo "    apiVersion = 0x0040416b (1.4.363)"
exit 0
EOF
    cat > "$scratch/hwbin/nvidia-smi" <<'EOF'
#!/bin/sh
case "${1:-}" in
  --query-gpu=*)
    echo "NVIDIA GeForce RTX 4090, 42.5, 4096, 24564"
    exit 0
    ;;
  --query-compute-apps=*)
    if [ -r /scratch/nv-pid ]; then
      pid=$(cat /scratch/nv-pid)
      echo "$pid, 512.5"
    fi
    exit 0
    ;;
esac
exit 1
EOF
    chmod 700 "$scratch/hwbin/eglinfo" "$scratch/hwbin/vulkaninfo" "$scratch/hwbin/nvidia-smi"
    set -- "$@" --bind "$scratch/sys" /sys --bind "$scratch/udev" /run/udev/data \
      --ro-bind "$scratch/hwbin/eglinfo" /tools/eglinfo \
      --ro-bind "$scratch/hwbin/vulkaninfo" /tools/vulkaninfo \
      --ro-bind "$scratch/hwbin/nvidia-smi" /tools/nvidia-smi
fi
# The SDK host switch on the Rust side (docs/design/sdk-host.md §6): PPM_RS_SDK_HOST=1 runs the suite with
# `ai.claude_sdk_host` on, the host's scripts bound beside the binary (/tools/ppm-server), where it looks for them
# (never in its working directory), and /tools/node_modules a link to /oracle/node_modules, so the SDK the host loads
# resolves the same native `claude` as TS's (a suite's fixture where it replaces one: the OAuth bridges pass no CLI
# path, as TS does); 0 forces it off.
if [ -n "${PPM_RS_SDK_HOST:-}" ]; then
    set -- "$@" --ro-bind "$repo/scripts/sdk-host" /tools/scripts/sdk-host --symlink /oracle/node_modules /tools/node_modules --setenv PPM_RS_CLAUDE_SDK_HOST "$PPM_RS_SDK_HOST"
    # p8-permission-policy starts its server from /oracle/dist, so the scripts must be beside that one too.
    if [ "$suite" = p8-permission-policy ]; then
        mkdir -p "$scratch/source/dist/scripts/sdk-host"
        set -- "$@" --ro-bind "$repo/scripts/sdk-host" /oracle/dist/scripts/sdk-host
    fi
fi
  bwrap --unshare-all --die-with-parent --clearenv --ro-bind /usr /usr \
  --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
  --ro-bind /etc /etc --proc /proc --dev /dev --tmpfs /tmp \
  --bind "$scratch" /scratch --ro-bind "$scratch/source" /oracle \
  --ro-bind "$reference/node_modules" /oracle/node_modules --ro-bind "$dist" /oracle/dist/web \
  --ro-bind "$(command -v bun)" /tools/bun --ro-bind "$binary" /tools/ppm-server \
  --ro-bind "$repo/tests/e2e" /fixtures --ro-bind "$reference/node_modules/@anthropic-ai/claude-agent-sdk-linux-x64/claude" /tools/claude --ro-bind "$repo/scripts/converters" /oracle/scripts/converters --ro-bind "$repo/tests/contracts" /contracts --chdir /oracle \
  --setenv SHELL /bin/bash --setenv PPM_CONTRACT "$suite" --setenv PATH /tools:/usr/bin --setenv HOME /scratch/home \
  --setenv PPM_RS_PORT "$rust_port" --setenv PPM_REF_PORT "$ts_port" --setenv PPM_TS_PORT "$ts_port" --setenv PPM_HOME /scratch/reference --setenv PPM_RS_HOME /scratch/rust \
  "$@" /bin/sh -ec '
    if [ "$PPM_CONTRACT" = p8-tab-tools ] || [ "$PPM_CONTRACT" = basic-sessions-parity ]; then mkdir -p "$HOME/.gemini/antigravity/brain"; fi
    if [ "$PPM_CONTRACT" = p7-http ] || [ "$PPM_CONTRACT" = p6-chat ] || [ "$PPM_CONTRACT" = p1-ui-new ]; then
      python3 /contracts/p6-app-server.py --serve &
      codex_fake=$!
      trap "kill $codex_fake 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do [ -s /scratch/codex/config.toml ] && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = p8-notification-producers ] || [ "$PPM_CONTRACT" = p8-gate-e2e ] || [ "$PPM_CONTRACT" = p10-settings ] || [ "$PPM_CONTRACT" = p10-vault ] || [ "$PPM_CONTRACT" = p6-controls ] || [ "$PPM_CONTRACT" = p8-vault-redaction ] || [ "$PPM_CONTRACT" = p8-assistant-persona ] || [ "$PPM_CONTRACT" = p8-permission-policy ] || [ "$PPM_CONTRACT" = p8-allowed-tools ] || [ "$PPM_CONTRACT" = p8-remembered-approvals ] || [ "$PPM_CONTRACT" = p8-tab-tools ] || [ "$PPM_CONTRACT" = p8-tab-terminal ] || [ "$PPM_CONTRACT" = p8-valid-requests ] || [ "$PPM_CONTRACT" = p8-telegram-path-links ] || [ "$PPM_CONTRACT" = p8-telegram-bonus ] || [ "$PPM_CONTRACT" = p8-settings-mcp ] || [ "$PPM_CONTRACT" = p8-assistant ] || [ "$PPM_CONTRACT" = p8-telegram ] || [ "$PPM_CONTRACT" = p8-telegram-cards ] || [ "$PPM_CONTRACT" = p8-telegram-cards-rest ] || [ "$PPM_CONTRACT" = p8-spec-mcp ] || [ "$PPM_CONTRACT" = p8-specs ] || [ "$PPM_CONTRACT" = p8-schedules ] || [ "$PPM_CONTRACT" = p8-group ] || [ "$PPM_CONTRACT" = p8-tasks ] || [ "$PPM_CONTRACT" = p8-ppm-task-tools ] || [ "$PPM_CONTRACT" = p8-notify-manager ] || [ "$PPM_CONTRACT" = p8-journal ] || [ "$PPM_CONTRACT" = p7-http ] || [ "$PPM_CONTRACT" = p1-ui-new ] || [ "$PPM_CONTRACT" = p5-missing ] || [ "$PPM_CONTRACT" = p5-recovery ] || [ "$PPM_CONTRACT" = p5-message ] || [ "$PPM_CONTRACT" = p5-chat ] || [ "$PPM_CONTRACT" = p5-approval ] || [ "$PPM_CONTRACT" = p5-mcp ] || [ "$PPM_CONTRACT" = p5-stop ] || case "$PPM_CONTRACT" in basic-sessions|basic-sessions-parity|basic-chat*|basic-probe*|basic-mcp-auth|p8-assistant-tools-*) true;; *) false;; esac || [ "$PPM_CONTRACT" = p9-db-mcp ] || [ "$PPM_CONTRACT" = p9-design-mcp ] || [ "$PPM_CONTRACT" = p8-telegram-notices ]; then
      bun /fixtures/start-chat-fixture.ts &
      fake=$!
      trap "kill $fake 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do [ -s /scratch/fixture-url ] && break; sleep .05; done
      export ANTHROPIC_BASE_URL=$(cat /scratch/fixture-url)
      export ANTHROPIC_API_KEY=fixture-only-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
    fi
    if [ "$PPM_CONTRACT" = p8-memory ]; then
      mkdir -p /scratch/bin
      cp /contracts/memory-fixture-bun.sh /scratch/bin/bun
      chmod +x /scratch/bin/bun
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p5-stop ]; then bun /fixtures/turn-limit.ts; fi
    if [ "$PPM_CONTRACT" = p10-logs-issues ]; then
      mkdir -p /scratch/bin
      install -m 700 /contracts/account-fixture-claude.sh /scratch/bin/claude
      export PATH=/scratch/bin:$PATH
      bun /contracts/logs-fake-anthropic.mjs &
      fake=$!
      for i in $(seq 1 100); do [ -s /scratch/logs-fake-url ] && break; sleep .05; done
      export ANTHROPIC_BASE_URL=$(cat /scratch/logs-fake-url)
      export CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
    fi
    if [ "$PPM_CONTRACT" = p5-accounts ] || [ "$PPM_CONTRACT" = p10-account-switch ] || [ "$PPM_CONTRACT" = p8-trace ] || [ "$PPM_CONTRACT" = p8-assistant-tools-mirror-shared-id ]; then
      mkdir -p /scratch/bin
      install -m 700 /contracts/account-fixture-claude.sh /scratch/bin/claude
      export PATH=/scratch/bin:$PATH
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=api.anthropic.com -addext subjectAltName=DNS:api.anthropic.com -keyout /scratch/peer.key -out /scratch/peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/peer.pem NODE_EXTRA_CA_CERTS=/scratch/peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18444 https_proxy=http://127.0.0.1:18444 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/account-fixture-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://api.anthropic.com/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = basic-usage-refresh ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=api.anthropic.com -addext subjectAltName=DNS:api.anthropic.com -keyout /scratch/peer.key -out /scratch/peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/peer.pem NODE_EXTRA_CA_CERTS=/scratch/peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18444 https_proxy=http://127.0.0.1:18444 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/usage-refresh-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://api.anthropic.com/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = p10-preview ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=github.com -addext "subjectAltName=DNS:github.com,DNS:*.trycloudflare.com" -keyout /scratch/peer.key -out /scratch/peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/peer.pem NODE_EXTRA_CA_CERTS=/scratch/peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18446 https_proxy=http://127.0.0.1:18446 NO_PROXY=localhost,127.0.0.1,::1 no_proxy=localhost,127.0.0.1,::1
      export PPM_PREVIEW_CLEANUP_MS=500
      bun /contracts/preview-fixture-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://github.com/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = p10-tunnel ] || [ "$PPM_CONTRACT" = p10-share-host ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=api.cloudflare.com -addext "subjectAltName=DNS:api.cloudflare.com" -keyout /scratch/peer.key -out /scratch/peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/peer.pem NODE_EXTRA_CA_CERTS=/scratch/peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18448 https_proxy=http://127.0.0.1:18448 NO_PROXY=localhost,127.0.0.1,::1 no_proxy=localhost,127.0.0.1,::1
      bun /contracts/cloudflare-fixture-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://api.cloudflare.com/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = p10-proxy ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=api.anthropic.com -addext subjectAltName=DNS:api.anthropic.com -keyout /scratch/peer.key -out /scratch/peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/peer.pem NODE_EXTRA_CA_CERTS=/scratch/peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18446 https_proxy=http://127.0.0.1:18446 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/proxy-fixture-peer.mjs &
      fake=$!
      peer_ok=0
      for i in $(seq 1 300); do
        if curl -fs https://api.anthropic.com/health >/dev/null 2>&1; then peer_ok=1; break; fi
        sleep .05
      done
      if [ "$peer_ok" -ne 1 ]; then echo "proxy-fixture-peer failed to become ready" >&2; exit 1; fi
    fi
    if [ "$PPM_CONTRACT" = p10-jira ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=jira.example.invalid -addext "subjectAltName=DNS:jira.example.invalid,DNS:jira-alt.example.invalid" -keyout /scratch/jira.key -out /scratch/jira.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/jira.pem NODE_EXTRA_CA_CERTS=/scratch/jira.pem
      export HTTPS_PROXY=http://127.0.0.1:18448 https_proxy=http://127.0.0.1:18448 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/jira-fixture-peer.mjs &
      fake=$!
      peer_ok=0
      for i in $(seq 1 300); do
        if curl -fs https://jira.example.invalid/health >/dev/null 2>&1; then peer_ok=1; break; fi
        sleep .05
      done
      if [ "$peer_ok" -ne 1 ]; then echo "jira-fixture-peer failed to become ready" >&2; exit 1; fi
    fi
    if [ "$PPM_CONTRACT" = p7-http ]; then
      mkdir -p /scratch/bin
      cp /contracts/local-package-bun.sh /scratch/bin/bun
      chmod +x /scratch/bin/bun
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p7-lsp ]; then
      mkdir -p /scratch/bin
      cp /contracts/local-language-go.sh /scratch/bin/go
      chmod +x /scratch/bin/go
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p10-settings ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=registry.npmjs.org -addext subjectAltName=DNS:registry.npmjs.org -keyout /scratch/settings-peer.key -out /scratch/settings-peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/settings-peer.pem NODE_EXTRA_CA_CERTS=/scratch/settings-peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18474 https_proxy=http://127.0.0.1:18474 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/settings-fake-peer.mjs &
      peer_fake=$!
      for i in $(seq 1 100); do curl -fs https://registry.npmjs.org/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = basic-settings-appearance ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=themes.example.test -addext "subjectAltName=DNS:themes.example.test,DNS:themes-cdn.example.test" -keyout /scratch/theme-peer.key -out /scratch/theme-peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/theme-peer.pem NODE_EXTRA_CA_CERTS=/scratch/theme-peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18484 https_proxy=http://127.0.0.1:18484 NO_PROXY=localhost,127.0.0.1,::1 no_proxy=localhost,127.0.0.1,::1
      bun /contracts/theme-import-fake-peer.mjs &
      peer_fake=$!
      peer_ok=0
      for i in $(seq 1 100); do
        if curl -fs https://themes.example.test/health >/dev/null 2>&1; then peer_ok=1; break; fi
        sleep .05
      done
      if [ "$peer_ok" -ne 1 ]; then echo "theme-import-fake-peer failed to become ready" >&2; exit 1; fi
    fi
    if [ "$PPM_CONTRACT" = p10-speech ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=huggingface.co -addext subjectAltName=DNS:huggingface.co,DNS:github.com -keyout /scratch/speech-peer.key -out /scratch/speech-peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/speech-peer.pem NODE_EXTRA_CA_CERTS=/scratch/speech-peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18464 https_proxy=http://127.0.0.1:18464 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      bun /contracts/speech-fake-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://huggingface.co/health >/dev/null && break; sleep .05; done
    fi
    if [ "$PPM_CONTRACT" = p10-upgrade ]; then
      openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=registry.npmjs.org -addext subjectAltName=DNS:registry.npmjs.org,DNS:github.com -keyout /scratch/upgrade-peer.key -out /scratch/upgrade-peer.pem 2>/dev/null
      export CURL_CA_BUNDLE=/scratch/upgrade-peer.pem NODE_EXTRA_CA_CERTS=/scratch/upgrade-peer.pem
      export HTTPS_PROXY=http://127.0.0.1:18454 https_proxy=http://127.0.0.1:18454 NO_PROXY=localhost,127.0.0.1 no_proxy=localhost,127.0.0.1
      # ppm-rs reads @hienlh/ppm since NPM_PACKAGE_OWNED is true; naming it here keeps the suite on the fake registry
      # with the flag set back to false.
      # Only a build with --features contract-tests reads this variable.
      grep -aqF PPM_RS_TEST_NPM_PACKAGE /tools/ppm-server || { echo "p10-upgrade needs a ppm-server built with --features contract-tests" >&2; exit 1; }
      export PPM_RS_TEST_NPM_PACKAGE=@hienlh/ppm
      bun /contracts/upgrade-fake-peer.mjs &
      fake=$!
      for i in $(seq 1 100); do curl -fs https://registry.npmjs.org/health >/dev/null && break; sleep .05; done
      mkdir -p /scratch/upgrade-stage/web
      cp /tools/ppm-server /scratch/upgrade-stage/ppm-server
      chmod 755 /scratch/upgrade-stage/ppm-server
      cp -a /oracle/dist/web/. /scratch/upgrade-stage/web/  # a real UI: the server serves the web/ beside its binary
    fi
    if [ "$PPM_CONTRACT" = p10-web-browser ] || [ "$PPM_CONTRACT" = p8-tab-browser ]; then
      mkdir -p /scratch/chrome-bin
      printf "#!/bin/sh\nexec /tools/bun /contracts/web-browser-fake-chrome.mjs \"\$@\"\n" > /scratch/chrome-bin/chromium
      chmod +x /scratch/chrome-bin/chromium
      if [ "$PPM_CONTRACT" = p10-web-browser ]; then
        mkdir -p /scratch/bin
        cp /scratch/chrome-bin/chromium /scratch/bin/chromium
        export PATH=/scratch/bin:$PATH
      else
        export PATH=/scratch/chrome-bin:$PATH
      fi
    fi
    if [ "$PPM_CONTRACT" = p10-remote-desktop ]; then
      mkdir -p /scratch/bin
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-ffmpeg.mjs \"\$@\"\n" > /scratch/bin/ffmpeg
      printf "#!/bin/sh\nexit 0\n" > /scratch/bin/ffprobe
      printf "#!/bin/sh\nexec /tools/bun /contracts/remote-desktop-fake-mediamtx.mjs \"\$@\"\n" > /scratch/bin/mediamtx
      printf "#!/bin/sh\nexec /tools/bun /contracts/remote-desktop-fake-xclip.mjs \"\$@\"\n" > /scratch/bin/xclip
      chmod +x /scratch/bin/ffmpeg /scratch/bin/ffprobe /scratch/bin/mediamtx /scratch/bin/xclip
      export PATH=/scratch/bin:$PATH
      export XDG_SESSION_TYPE=x11 DISPLAY=:99
    fi
    if [ "$PPM_CONTRACT" = basic-system-info ] || [ "$PPM_CONTRACT" = p10-system ]; then
      mkdir -p /scratch/bin
      for tool in systemctl journalctl findmnt xdg-user-dir; do cp /contracts/fake-host-tools.sh "/scratch/bin/$tool"; chmod +x "/scratch/bin/$tool"; done
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p10-tunnels ] || [ "$PPM_CONTRACT" = p10-tailscale ] || [ "$PPM_CONTRACT" = p15-net-gaps ] || [ "$PPM_CONTRACT" = p8-tab-tools ] || [ "$PPM_CONTRACT" = p8-assistant-tools-system-tunnels ] || [ "$PPM_CONTRACT" = p8-telegram-path-links ] || [ "$PPM_CONTRACT" = p8-telegram-bonus ]; then
      mkdir -p /scratch/bin
      install -m 755 /contracts/fake-tailscale.sh /scratch/bin/tailscale
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p8-telegram-cards ] || [ "$PPM_CONTRACT" = p8-telegram-cards-rest ] || [ "$PPM_CONTRACT" = p8-telegram-notices ] || [ "$PPM_CONTRACT" = p8-telegram-path-links ] || [ "$PPM_CONTRACT" = p8-telegram-bonus ] || [ "$PPM_CONTRACT" = p8-voice-parity ]; then
      bun /fixtures/fixtures/telegram-bridge-peer.ts &
      peer_fake=$!
      for i in $(seq 1 100); do [ -s /scratch/peers.json ] && break; sleep .05; done
      ts_tg_port=$(python3 -c "import json; print(json.load(open(\"/scratch/peers.json\"))[\"ts\"][\"telegram\"])")
      rs_tg_port=$(python3 -c "import json; print(json.load(open(\"/scratch/peers.json\"))[\"rust\"][\"telegram\"])")
      ts_tg_env="PPM_TELEGRAM_API_BASE=http://127.0.0.1:$ts_tg_port"
      rs_tg_env="PPM_TELEGRAM_API_BASE=http://127.0.0.1:$rs_tg_port"
      if [ "$PPM_CONTRACT" = p8-telegram-notices ]; then
        ts_tg_env="$ts_tg_env PPM_TELEGRAM_QUIET_MS=2500"
        rs_tg_env="$rs_tg_env PPM_TELEGRAM_QUIET_MS=2500"
      fi
      if [ "$PPM_CONTRACT" = p8-voice-parity ]; then
        export ANTHROPIC_API_KEY=fixture-only-key CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1
      fi
    fi
    env ${ts_tg_env:-} TUNNEL_ORIGIN_CERT=/scratch/reference/origin-cert.pem FAKE_TS_STATE=/scratch/fake-ts-ts bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >/scratch/reference.log 2>&1 &
    old=$!
    if [ "$PPM_CONTRACT" = p7-http ] || [ "$PPM_CONTRACT" = p7-ext-api ]; then cd /app; fi
    if [ "$PPM_CONTRACT" = p7-extensions ]; then
      cd /app
      mkdir -p /scratch/bin
      cp /contracts/tracked-extension-host.sh /scratch/bin/bun
      chmod +x /scratch/bin/bun
      export PATH=/scratch/bin:$PATH
    fi
    if [ "$PPM_CONTRACT" = p10-upgrade ]; then
      /scratch/upgrade-stage/ppm-server >/scratch/rust.log 2>&1 &
    elif [ "$PPM_CONTRACT" = p8-permission-policy ]; then
      (cd /tmp && exec env TUNNEL_ORIGIN_CERT=/scratch/rust/origin-cert.pem FAKE_TS_STATE=/scratch/fake-ts-rs /oracle/dist/ppm-server) >/scratch/rust.log 2>&1 &
    else
env ${rs_tg_env:-} TUNNEL_ORIGIN_CERT=/scratch/rust/origin-cert.pem FAKE_TS_STATE=/scratch/fake-ts-rs ppm-server >/scratch/rust.log 2>&1 &
    fi
    new=$!
    trap "kill $old $new ${fake:-} ${peer_fake:-} ${codex_fake:-} 2>/dev/null || true" EXIT
    for i in $(seq 1 100); do
      if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
      sleep 0.1
    done
    if [ "$PPM_CONTRACT" = p1-ui-new ]; then
      PPM_UI_NEW_CHAT=1 bun /contracts/p1-ui.mjs
      exit
    fi
    if [ "$PPM_CONTRACT" = p1-p7-route-coverage ]; then
      rc=0
      # Proof of isolation, printed from inside the namespace.
      echo "ISOLATION interfaces=$(awk "NR>2{print \$1}" /proc/net/dev | tr -d : | tr "\n" " ") home-dirs=[$(ls -A /home 2>/dev/null | tr "\n" " ")] real-ppm-dirs=[$(ls -d /home/*/.ppm* /root/.ppm* 2>/dev/null | tr "\n" " ")] pids=$(ls /proc | grep -c "^[0-9]") uid=$(id -u)"
      echo "ISOLATION listeners=$(awk "NR>1 && \$4==\"0A\"{print \$2}" /proc/net/tcp | tr "\n" " ")"
      bun "/contracts/$PPM_CONTRACT.mjs" || rc=$?
      # Crash check on the Rust process itself, after the sweep and the capacity bursts.
      if kill -0 "$new" 2>/dev/null; then
        echo "RUST-PROCESS alive pid=$new threads=$(ls /proc/$new/task | wc -l) fds=$(ls /proc/$new/fd | wc -l) children=$(cat /proc/$new/task/*/children | wc -w)"
        grep -E "VmHWM|VmRSS" /proc/$new/status | tr "\n" " "; echo
      else echo "RUST-PROCESS DEAD"; rc=1; fi
      echo "RUST-PANICS $(grep -c panicked /scratch/rust.log || true)"
      echo "RUST-LOG-BYTES $(wc -c < /scratch/rust.log)"
      exit $rc
    fi
    bun "/contracts/$PPM_CONTRACT.mjs"
    if [ "$PPM_CONTRACT" = p10-logs-live ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 --minimal >>/scratch/reference.log 2>&1 &
      old=$!
      ppm-server --minimal >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new ${fake:-} ${peer_fake:-} ${codex_fake:-} 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      MINIMAL=1 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
    if [ "$PPM_CONTRACT" = p10-debug ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      PPM_DEBUG_CRASH_ROUTE=1 bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      PPM_DEBUG_CRASH_ROUTE=1 ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      DEBUG_ENABLED=1 bun "/contracts/$PPM_CONTRACT.mjs"
      ts_rc=0; wait "$old" || ts_rc=$?
      rs_rc=0; wait "$new" || rs_rc=$?
      if [ "$ts_rc" -ne 1 ] || [ "$rs_rc" -ne 1 ]; then
        echo "FAIL expected exit code 1 from both servers after /api/debug/crash (ts=$ts_rc rs=$rs_rc)" >&2
        exit 1
      fi
      echo "PASS both servers exited with status 1 after /api/debug/crash"
    fi
    if [ "$PPM_CONTRACT" = p10-android ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      mkdir -p /scratch/bin /scratch/ts-avd /scratch/rs-avd /scratch/ts-rt /scratch/rs-rt \
        /scratch/android-sdk/emulator \
        /scratch/android-sdk/platform-tools \
        /scratch/android-sdk/cmdline-tools/latest/bin \
        /scratch/android-sdk/system-images/android-35/google_apis/x86_64
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-ffmpeg.mjs \"\$@\"\n" > /scratch/bin/ffmpeg
      printf "#!/bin/sh\nexit 0\n" > /scratch/bin/ffprobe
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-sdk.mjs emulator \"\$@\"\n" > /scratch/android-sdk/emulator/emulator
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-sdk.mjs adb \"\$@\"\n" > /scratch/android-sdk/platform-tools/adb
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-sdk.mjs avdmanager \"\$@\"\n" > /scratch/android-sdk/cmdline-tools/latest/bin/avdmanager
      printf "#!/bin/sh\nexec /tools/bun /contracts/android-fake-sdk.mjs sdkmanager \"\$@\"\n" > /scratch/android-sdk/cmdline-tools/latest/bin/sdkmanager
      chmod +x /scratch/bin/ffmpeg /scratch/bin/ffprobe \
        /scratch/android-sdk/emulator/emulator \
        /scratch/android-sdk/platform-tools/adb \
        /scratch/android-sdk/cmdline-tools/latest/bin/avdmanager \
        /scratch/android-sdk/cmdline-tools/latest/bin/sdkmanager
      printf "AndroidVersion.ApiLevel=35\nSystemImage.Abi=x86_64\nSystemImage.TagId=google_apis\nSystemImage.TagDisplay=Google APIs\nPkg.Desc=Android 15 Google APIs x86_64\n" > /scratch/android-sdk/system-images/android-35/google_apis/x86_64/source.properties
      export PATH=/scratch/bin:$PATH
      ANDROID_EMULATOR_ENABLED=1 ANDROID_HOME=/scratch/android-sdk ANDROID_AVD_HOME=/scratch/ts-avd XDG_RUNTIME_DIR=/scratch/ts-rt \
        bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      ANDROID_EMULATOR_ENABLED=1 ANDROID_HOME=/scratch/android-sdk ANDROID_AVD_HOME=/scratch/rs-avd XDG_RUNTIME_DIR=/scratch/rs-rt \
        ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      ANDROID_ENABLED_PHASE=1 bun "/contracts/$PPM_CONTRACT.mjs"
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      ANDROID_DISABLE_SCRATCH_AUTH=1 bun "/contracts/$PPM_CONTRACT.mjs"
      ANDROID_EMULATOR_ENABLED=1 ANDROID_HOME=/scratch/android-sdk ANDROID_AVD_HOME=/scratch/ts-avd XDG_RUNTIME_DIR=/scratch/ts-rt \
        bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      ANDROID_EMULATOR_ENABLED=1 ANDROID_HOME=/scratch/android-sdk ANDROID_AVD_HOME=/scratch/rs-avd XDG_RUNTIME_DIR=/scratch/rs-rt \
        ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      ANDROID_NO_AUTH_PHASE=1 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
    if [ "$PPM_CONTRACT" = p10-remote-desktop ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      REMOTE_DESKTOP_ENABLED=0 bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      REMOTE_DESKTOP_ENABLED=0 ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      RD_DISABLED_PHASE=1 bun "/contracts/$PPM_CONTRACT.mjs"
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      RD_DISABLE_SCRATCH_AUTH=1 bun "/contracts/$PPM_CONTRACT.mjs"
      bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      RD_NO_AUTH_PHASE=1 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
    if [ "$PPM_CONTRACT" = p8-startup ]; then
      # Boots 2 and 3. Signals go only to the two servers this script started, by the pids it saved.
      restart_both() {
        sig=$1
        shift
        kill "-$sig" "$old" "$new"
        wait "$old" || true
        wait "$new" || true
        env "$@" bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
        old=$!
        env "$@" ppm-server >>/scratch/rust.log 2>&1 &
        new=$!
        trap "kill $old $new 2>/dev/null || true" EXIT
        for i in $(seq 1 100); do
          if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
          sleep .1
        done
      }
      restart_both TERM PPM_START_REASON=manual PPM_START_DETAIL="p8 fixture restart"
      RESTARTED=1 bun "/contracts/$PPM_CONTRACT.mjs"
      restart_both KILL
      RESTARTED=2 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
    if [ "$PPM_CONTRACT" = p8-digest ]; then
      restart_digest() {
        kill -TERM "$old" "$new"
        wait "$old" || true
        wait "$new" || true
        bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
        old=$!
        ppm-server >>/scratch/rust.log 2>&1 &
        new=$!
        trap "kill $old $new 2>/dev/null || true" EXIT
        for i in $(seq 1 100); do
          if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
          sleep .1
        done
      }
      restart_digest
      RESTARTED=1 bun "/contracts/$PPM_CONTRACT.mjs"
      restart_digest
      RESTARTED=2 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
    if [ "$PPM_CONTRACT" = p10-settings ] || [ "$PPM_CONTRACT" = basic-antigravity-accounts ] || [ "$PPM_CONTRACT" = p10-cursor-chat ] || [ "$PPM_CONTRACT" = p8-card-files ] || [ "$PPM_CONTRACT" = p8-schedules ] || [ "$PPM_CONTRACT" = p8-tasks ] || [ "$PPM_CONTRACT" = p8-journal ] || [ "$PPM_CONTRACT" = p6-chat ] || [ "$PPM_CONTRACT" = p5-chat ] || [ "$PPM_CONTRACT" = p5-missing ]; then
      kill "$old" "$new"
      wait "$old" || true
      wait "$new" || true
      if [ "$PPM_CONTRACT" = p7-lsp ]; then
      mkdir -p /scratch/bin
      cp /contracts/local-language-go.sh /scratch/bin/go
      chmod +x /scratch/bin/go
      export PATH=/scratch/bin:$PATH
    fi
    bun src/server/index.ts __serve__ "$PPM_TS_PORT" 127.0.0.1 >>/scratch/reference.log 2>&1 &
      old=$!
      ppm-server >>/scratch/rust.log 2>&1 &
      new=$!
      trap "kill $old $new ${fake:-} ${peer_fake:-} ${codex_fake:-} 2>/dev/null || true" EXIT
      for i in $(seq 1 100); do
        if curl -fs http://127.0.0.1:$PPM_TS_PORT/api/health >/dev/null && curl -fs http://127.0.0.1:$PPM_RS_PORT/api/health >/dev/null; then break; fi
        sleep .1
      done
      RESTARTED=1 bun "/contracts/$PPM_CONTRACT.mjs"
    fi
  '
