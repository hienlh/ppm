"""Classify the routes the UI calls that the script found no CLI literal for.

bucket: cli-covered (existing CLI reaches it; the scan missed it), tool-covered (an AI tool reaches it, no CLI),
exception (stays UI-only, with a reason), gap (neither: needs a CLI command and/or tool).
"""
import json, re, sys

SP = sys.argv[1]
routes = json.load(open(SP + "/routes.json"))

# (regex on the path with /api/project/{x} shortened to /p, bucket, suggestion, protection, reason)
R = [
    # ---- covered by an existing CLI command (the scan could not see how it builds the path)
    (r"^/api/settings/(themes?|keybindings|mcp|files|query-audit|session-trace|device-name|clawbot|telegram|ai)\b", "cli-covered", "theme / keybindings / mcp / settings files / settings query-audit / settings trace / device-name / ppmbot / telegram-bot / ai", "-", ""),
    (r"^/api/notifications/(ntfy|telegram|settings|push/test)", "cli-covered", "notify get|set|ntfy|telegram|push test", "-", ""),
    (r"^/api/projects/\{[a-z]+\}/(color|image|settings)", "cli-covered", "projects color|icon|settings", "-", ""),
    (r"^/api/schedules/\{id\}/(runs|owner)", "cli-covered", "schedule runs|owners|set-state", "-", ""),
    (r"^/api/system/(services|resources)", "cli-covered", "system services|service|resources|kill|signal", "-", ""),
    (r"^/p/chat/sessions/\{id\}/(pin|tag|read|unread|fork|account|turns|messages|stop-children)", "cli-covered", "chat pin|tag|read|unread|fork|account|turns|send|stop", "-", ""),
    (r"^/p/designs/\{slug\}$", "cli-covered", "design rename|delete", "-", ""),
    (r"^/p/designs/\{slug\}/history", "cli-covered", "design history", "-", ""),
    (r"^/p/designs/\{slug\}/shares/\{id\}$", "cli-covered", "design share revoke (this branch)", "-", ""),
    (r"^/p/specs/\{slug\}/(approve|run|stop)", "cli-covered", "spec approve|run|stop", "-", ""),
    (r"^/p/specs/\{slug\}/(checks|suite)", "cli-covered", "spec checks | spec call suite_check", "-", ""),
    (r"^/p/specs/\{slug\}/submit", "cli-covered", "spec call spec_submit", "-", ""),
    (r"^/api/db/connections(/\{id\})?$|^/api/db/connections/\{id\}/(tables|query)|^/api/db/test", "cli-covered", "db list|add|edit|remove|tables|query|test", "-", ""),
    (r"^/api/db/connections/import", "cli-covered", "db import", "-", ""),
    (r"^/api/jira/(config|results$|watchers$|watchers/\{id\}$|watchers/test-jql|watchers/\{id\}/pull)", "cli-covered", "jira config|watch|results", "-", ""),
    (r"^/api/speech/(test|voice-learn)", "cli-covered", "speech status|install|remove|learned", "-", ""),
    # ---- stays UI-only
    (r"^/ws/", "exception", "-", "-", "A live socket for a screen (chat, terminal, LSP, remote desktop, browser): the AI reaches the same things through tools and CLI, not a socket."),
    (r"^/api/(fs|project/\{[a-z]+\}/files)|^/p/files/", "exception", "-", "-", "The file browser. An AI works on files with its own Read, Write and Bash; PPM adds no second path."),
    (r"^/api/assistant/(cards|waiting|telegram|managers)", "exception", "-", "-", "The surface where the user answers the AI (cards, Telegram bind, rule decisions). An AI answering its own card would be no check; the AI side is report_to_assistant and the card tools."),
    (r"^/api/assistant/(notes|settings|main-session)", "tool-covered", "notebook_add|edit|delete, settings_get|set", "direct (notes) / ask (settings)", ""),
    (r"^/api/vault/(cards|tiers|files)", "exception", "-", "-", "Vault passwords and unlock are typed by the user only; vault_list, vault_read and vault_propose are the AI side."),
    (r"^/api/vault/items", "tool-covered", "vault_list, vault_read, vault_propose (a card)", "ask", ""),
    (r"^/api/mcp-auth", "exception", "-", "-", "An MCP server's OAuth sign-in runs in the user's browser; the user must be the one to log in."),
    (r"^/api/antigravity-accounts/login", "exception", "-", "-", "OAuth sign-in in the user's browser."),
    (r"^/api/sessions-collab/(approvals|deferred)", "exception", "-", "-", "Answering a collab card: the user's decision."),
    (r"^/api/sessions-collab/pair-limits", "exception", "-", "-", "Read side of the pair-limit settings card; the limits are settings (settings_get)."),
    (r"^/api/db/(ai-approvals|ssh/agent|connections/\{id\}/login)", "exception", "-", "-", "The user's approval of an AI database change, and the user's own database login."),
    (r"^/api/(card-files|feature-intros|auth/check|loopback|design-shots|design-preview)|^/tunnel/|^/s/|^/\{code\}|^/api/relay|^/api/whep|^/api/device-login|^/api/oauth|^/api/browser-login|^/api/headless|^/api/named|^/api/download|^/api/assets|^/api/html-preview|^/api/requirements|^/api/trace|^/api/login", "exception", "-", "-", "Plumbing a screen needs (file previews, sign-in callbacks, guest review pages, tour answers, tunnels, media relays), or a user-only sign-in."),
    (r"^/api/notifications/(push|fcm)", "exception", "-", "-", "Registers this browser or phone for pushes: tied to the device."),
    (r"^/api/settings/auth/password", "exception", "-", "-", "PPM's own sign-in password: only the user changes it."),
    (r"^/api/devices", "exception", "-", "-", "Pairs and lists the user's own devices."),
    (r"^/api/projects/(last-clone-dir|suggest-dirs)", "exception", "-", "-", "Folder suggestions for the Add project dialog."),
    (r"^/p/chat/(drafts|prepare|prewarm|upload|uploads|slash-items|slash-recents|pre-compact-messages|providers)|^/p/chat/sessions/\{id\}/(debug|images|links|tasks|turn-window|design|stop-waiting)|^/p/lsp|^/p/shell|^/api/system/(app-icon|hardware|host)|^/api/system/resources/(stream|process)", "exception", "-", "-", "Screen state or helper for the chat composer, editor or system panel (drafts, uploads, slash menu, scroll windows, icons)."),
    # ---- an AI tool covers it, no CLI
    (r"^/api/journal", "tool-covered", "journal_read, journal_append, journal_write_section (history, undo and settings are missing)", "direct", "tools cover read/write; undo and settings are the gap"),
    (r"^/api/tasks", "tool-covered", "ppm_task_* tools (no ppm task CLI)", "direct / ask", ""),
    (r"^/api/org", "tool-covered", "org_overview, agent_rules_get|propose, manager_rules_propose", "direct / ask", ""),
    (r"^/api/memory/(settings|sync)", "gap", "memory status | sync | settings (memory_search|read|write|forget exist)", "direct (status) / ask (settings)", ""),
    (r"^/api/memory", "gap", "memory embedding install|test", "ask", ""),
    (r"^/p/chat/sessions/\{id\}/(context-usage|usage)|^/p/chat/(usage|search)", "gap", "chat usage <id> (context and tokens), chat search", "direct", ""),
    (r"^/p/chat/sessions/\{id\}/side-question", "gap", "chat ask-aside <id> <question>", "ask", ""),
    (r"^/p/chat/providers/", "cli-covered", "ai providers | ai models", "-", ""),
    (r"^/p/chat/sessions/\{id\}/(usage|context-usage)", "gap", "chat usage <id>", "direct", ""),
    # ---- gaps
    (r"^/p/designs/systems", "gap", "design system list|create|rename|delete|showcase (design create --system takes an id nobody can list)", "direct (list) / ask (write)", ""),
    (r"^/p/designs/\{slug\}/shares", "gap", "design share update (expiry, label, re-pin, new code) | delete | changes", "ask (re-pin, new code, longer expiry) / direct (shorter)", ""),
    (r"^/p/designs/\{slug\}/check", "exception", "-", "-", "The design chat's own canvas check (design_check)."),
    (r"^/api/settings/approval-rules|^/api/approval-rules", "gap", "approvals list | remove <id> | enable on|off | hard-limits-in-bypass (user-only)", "direct (list) / ask (remove) / user-only (hard limits)", ""),
    (r"^/api/db/impexp|^/api/db/connections/(export|folder)|^/api/db/search", "gap", "db export <name> --table … | db import-data | db connection export | db search", "ask (writes) / direct (read)", ""),
    (r"^/p/specs/(by-session|\{slug\}/(request-changes|session|undo-manager-approval))", "gap", "spec request-changes <slug> <phase> --text | spec bind-chat | spec undo-approval", "ask", ""),
    (r"^/api/jira/(ticket|metadata|results/)|^/api/jira/watchers/pull-all|^/api/jira/results", "gap", "jira ticket get|update|transition | jira results cancel|resume|read|stats | jira watch pull-all", "direct (get) / ask (update, transition)", ""),
    (r"^/api/speech/(transcribe|voice-message|voice-replies|tts/preview)", "exception", "-", "-", "Audio from the user's microphone or to their speaker."),
    (r"^/api/db/connections/\{id\}/config", "cli-covered", "db edit", "-", ""),
    (r"^/p/chat/search", "tool-covered", "search_sessions, chat_search", "direct", ""),
    (r"^/api/schedules/\{id\}/dismiss", "gap", "schedule dismiss <id> (clears a failed-run notice)", "direct", ""),
    (r"^/api/speech", "gap", "speech tts install|remove|status | speech gpu | speech replies settings (voice replies settings are in settings_get)", "ask (install) / direct (status)", ""),
    (r"^/api/antigravity-accounts", "gap", "accounts --provider antigravity: list | pick | strategy | usage", "direct (list, usage) / ask (pick, strategy)", ""),
    (r"^/api/settings/(next-message-suggestions|ui-prefs|design|storage|ai)", "gap", "settings get|set <key> for the remaining Settings rows (the Assistant's settings_get|set already lists them)", "per-setting protection level of the catalog", ""),
    (r"^/api/projects/", "gap", "projects settings (already) | image", "ask", ""),
    (r"^/api/org/", "gap", "org settings | org rules", "ask", ""),
    (r"^/api/teams", "gap", "teams activity", "direct", ""),
    (r"^/api/(system|schedules|jira|db|settings|notifications)", "gap", "(unclassified)", "?", ""),
]

out = []
for r in routes:
    if not (r["ui"] and not r["cli"]):
        continue
    p = r["path"].replace("/api/project/{name}", "/p").replace("/api/project/{project}", "/p")
    hit = None
    for rx, bucket, sugg, prot, why in R:
        if re.search(rx, p):
            hit = (bucket, sugg, prot, why)
            break
    if hit is None:
        hit = ("gap", "(unclassified)", "?", "")
    out.append({"verbs": "/".join(r["verbs"]), "path": p, "ui": r["ui"], "bucket": hit[0], "suggest": hit[1], "protection": hit[2], "reason": hit[3]})

json.dump(out, open(SP + "/classified.json", "w"), indent=1)
import collections
c = collections.Counter(x["bucket"] for x in out)
print(dict(c), len(out))
for x in out:
    if x["suggest"] == "(unclassified)":
        print("UNCLASSIFIED", x["verbs"], x["path"])
