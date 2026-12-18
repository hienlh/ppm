# ppm/374 — what the UI can do that the AI cannot

Branch `feat/ppm374-design-share-cli`, release tip `21f4baf72`. Rule from the user: **the AI can do everything the UI can.**
Part 1 (design share CLI + tools) is built; this is Part 2, report only.

## TL;DR

- 683 server routes found; the web UI calls 430 of them; the CLI reaches 207 (by literal path in `ppm-server/src/cli`).
- 296 UI-called routes had no CLI hit. Sorted by hand: **144 stay UI-only on purpose**, **78 are already reachable** (the scan could not see how the CLI builds the path), **17 have an AI tool but no CLI**, **57 are real gaps** (neither CLI nor tool).
- Top 5 gaps (by how likely an AI hits them, and the user's own example):
  1. **Design: share update / delete / changes, and design systems** (`designs/systems*`, `shares/{id}` PATCH/DELETE/`changes`). The same Share and Apps screens the user just ran into. Part 1 covers create, list, revoke only.
  2. **Approval rules** (`/api/approval-rules*`, `/api/settings/approval-rules`). Only the Assistant's settings tool reaches them; no CLI, no project-chat tool.
  3. **Database data import/export and connection export/folder** (`/api/db/impexp/*`, `connections/export|folder`, `db/search`). The CLI imports connection files only.
  4. **Spec review loop** (`request-changes`, `undo-manager-approval`, bind chat to a spec). The CLI can approve a spec phase but never ask for changes.
  5. **Jira ticket and results actions** (ticket get/update/transition, results cancel/resume/read, `pull-all`). CLI has config, watch, results list/delete, track only.
- Then, smaller: memory settings/sync/embedding, Antigravity accounts (pick, strategy, usage), speech TTS/GPU, a few Settings rows (next-message suggestions, UI prefs, design, storage), chat usage/context-usage/side-question, schedule dismiss, teams activity, journal history/undo/settings.
- CI test proposed below: a **manifest** (`route → cli | tool | exception + reason`) that fails when a UI-called route is missing from it, or an entry names a command or tool that no longer exists. Today's gaps go in as dated debt, so CI passes now and only new routes fail.

## How this was measured (and what it cannot see)

Static scan of the worktree, not a running server. Prototype scripts are next to this file (`ppm374-ui-route-scan-prototype.py`, `ppm374-ui-route-classify-prototype.py`); the full list of the 296 candidates, with bucket, suggestion and protection, is `ppm374-ui-only-routes-candidates.tsv`.

1. **Server routes**: every `.route("…")` in `ppm-server/src` (tests excluded), with its verbs.
2. **UI calls**: every string or template literal in `src/web` that looks like an API path; `${…}` becomes a wildcard, `${projectUrl(x)}/…` is read as `/api/project/{name}/…`. A route counts as "UI-called" when a literal has the same shape.
3. **CLI**: every path-like literal in `ppm-server/src/cli`.

Limits, so nobody over-trusts the numbers:
- Matching is by path shape, not verb. A route with five verbs counts once.
- A CLI command that builds its path with `format!` from pieces is missed (78 of the 296 were of this kind and were put right by hand against `cli-reference.md`). The CI test below therefore does **not** rely on CLI literals; it uses an explicit manifest.
- AI **tools** do not call HTTP routes; they call the same Rust handlers or services. So "tool-covered" is judged by hand from the tool lists (`collab/tools.json`, `assistant/*-tools.json`, `tab_tools`, `database/mcp`, `specs/mcp-tools.json`), not by the scan.
- Routes the UI reaches through a helper that composes the path from a constant elsewhere can be missed on the UI side; 253 server routes had no UI hit (CLI-only, MCP endpoints, guest pages, or missed). They are not in this audit.
- The 57 gaps were each checked against `cli-reference.md` and the tool lists. Counts are routes, not features; one feature is often 3–10 routes.

## Protection levels used below

| Level | Meaning | CLI | Tool |
|---|---|---|---|
| **direct** | Reads, or changes only PPM's own view state, reversible | runs | runs, no card |
| **ask** | Changes data or settings, spends quota, or reaches people outside | normal shell approval of the command | a card inside the tool (`approvals::ask`), like `design_share_create` |
| **user-only** | Secrets, the user's own sign-in, or the user answering the AI | none | none |

## The 57 real gaps, by area

| Area | Routes | Suggested CLI | Suggested tool | Protection |
|---|---:|---|---|---|
| **Design share and systems** | 3 (+3 share routes the scan did not flag) | `design share update <id> [--days] [--label] [--repin] [--new-code]`, `design share delete <id>`, `design share changes <id>`; `design system list/create/rename/delete/showcase` (`design create --system <id>` takes an id nobody can list) | `design_share_update`, `design_system_list` | list, changes: direct. Shorter expiry, label, delete: direct. Longer expiry, re-pin, new code: ask. System writes: ask |
| **Approval rules** | 4 | `approvals list`, `approvals remove <id>`, `approvals enable on\|off` | the Assistant has `settings_*`; project chats get nothing | list: direct. remove: ask. **hard-limits-in-bypass: user-only** (it is the check on bypass mode) |
| **Database data** | 7 | `db export <name> --table … -o file`, `db import-data <name> <file>`, `db connections export`, `db search` | `db_execute` already covers a change by card; add `db_export` | export, search: direct. import-data: ask (writes rows) |
| **Specs** | 4 | `spec request-changes <slug> <phase> --text …`, `spec bind-chat`, `spec undo-approval` | `manager_spec_review` already does request-changes for managers | ask |
| **Jira** | 13 | `jira ticket get\|update\|transition`, `jira results cancel\|resume\|read\|stats`, `jira watch pull-all` | none needed if `jira-api` skill stays the way in; otherwise `jira_ticket_*` | get, stats: direct. update, transition, cancel, resume: ask |
| **Memory** | 4 | `memory status`, `memory sync`, `memory settings`, `memory embedding install\|test` | `memory_search/read/write/forget` exist | status: direct. sync, settings, install: ask |
| **Antigravity accounts** | 4 | `accounts --provider antigravity list\|pick\|strategy\|usage` | none | list, usage: direct. pick, strategy: ask |
| **Speech** | 6 | `speech tts status\|install\|remove`, `speech gpu check\|set`, voice-reply settings | voice replies settings are in `settings_get\|set` | status: direct. install, remove, gpu: ask |
| **Settings rows** | 5 | `settings get\|set` for next-message suggestions, UI prefs, design (incl. skill install), storage | the Assistant's `settings_get\|set` should already list them: confirm | each row's own level from the catalog; skill install: ask |
| **Chat** | 5 | `chat usage <id>` (tokens, context), `chat ask-aside <id> <question>` | `chat_read_messages` exists; add usage to it | direct; ask-aside spends quota: ask |
| **Schedules, teams** | 2 | `schedule dismiss <id>`, `teams activity <name>` | `schedule_*` exist | direct |

Not counted above but worth a line each: journal history/undo/settings and PPM Tasks reminders have tools and no CLI (see next section); `ppm task` has no CLI family at all although PPM Tasks is a main screen.

## Tool exists, CLI does not (17 routes)

Journal (day edit, history, undo, settings, summary: tools read and write a day, nothing undoes), Assistant notes/settings/main session (`notebook_*`, `settings_*`), org rules and settings (`org_overview`, `agent_rules_*`), PPM Tasks reminders (`ppm_task_*`), vault items (`vault_list/read/propose`, by card). Adding a CLI is optional; the AI is not blocked. Do it only where a chat without MCP (Codex without the server, a plain terminal) needs it; `ppm task` and `ppm journal` are the two worth having.

## Stays UI-only (144 routes), with the reason each time

| Group | Routes | Why |
|---|---:|---|
| File browser (`/files/*`, `/api/fs/*`) | 44 | An AI already has Read, Write, Bash. PPM adds no second door to files. |
| Screen state: drafts, uploads, slash menu, scroll windows, icons, hardware panel, LSP status, shell run | 25 | Helpers for one screen. |
| The user answering the AI: Assistant cards, Telegram bind, rule decisions, collab approvals, DB change approvals | 26 | An AI answering its own card is no check. The AI side exists (`report_to_assistant`, card tools). |
| Live sockets (`/ws/*`) | 9 | Transport for a screen. |
| Audio from the mic or to the speaker | 6 | Not meaningful to an AI. |
| Vault passwords, unlock, tiers | 7 | Typed by the user only. |
| OAuth sign-ins (MCP servers, Antigravity) | 8 | Need the user's browser and login. |
| Push, FCM and device pairing | 4 | Bound to one device. |
| Guest review pages, tunnels, callbacks, relays, tour answers, file previews | 10 | Plumbing, or public pages. |
| PPM's own sign-in password | 1 | Only the user changes it. |
| Folder suggestions, canvas check | 3 | Helper of a dialog / of the design chat's own tool. |
| Pair-limit read side | 1 | The limits are settings (`settings_get`). |

Each of these goes into the manifest with its reason, so the exception list is reviewed in a PR, not left to the scan.

## Proposal: a CI test that fails on a new UI-only route

**Where**: `tests/contracts/ui-route-ai-parity.test.ts` (Bun; it reads Rust and TS sources, so it belongs with the other source-reading checks), plus a data file `docs/ai-parity.json`.

**Data file** (one entry per server route the UI calls, keyed `METHOD /path/{param}`; one entry may name a whole family with a trailing `/*`):

```json
{ "POST /api/project/{name}/designs/{slug}/shares": { "cli": "design share create", "tool": "design_share_create" },
  "GET /api/fs/read":                                { "exception": "The file browser. An AI works on files with its own tools." },
  "PUT /api/approval-rules/enabled":                 { "debt": "approvals enable", "since": "2026-12-18" } }
```

**The test does five things**
1. Extracts the server routes and the UI-called ones with the scan in the prototype (tightened: it should read the verb from the UI call too, `api.post(...)`, so the key is exact).
2. **Fails** when a UI-called route has no entry. The message names the route, the UI file that calls it, and the three ways out: add a CLI command, add a tool, or add an exception with a reason.
3. **Fails** when an entry's `cli` names a command that is not in the CLI tree (read from `ppm --help` output, or from the `Cmd` declarations in `slice_c/*.rs`/`slice_d/*.rs`), or its `tool` is not in any `tools.json`. This is what stops the manifest from rotting.
4. **Fails** when an exception has no reason, or a `debt` entry is older than a set date (for example 60 days), so debt gets paid or turned into a decision.
5. **Fails** when an entry names a route that no longer exists (stale rows).

**Ratchet**: the first commit seeds `docs/ai-parity.json` with today's 57 gaps as `debt` and the 144 exceptions with reasons. After that the number of `debt` rows may only go down, which is one extra assertion (`debt count <= recorded`) kept in the same file.

**Cost and risk**: it reads about 700 route registrations and the UI sources, so a few seconds at most, no server needed, no Docker. The risk is the UI scan missing routes built from constants; mitigate by also scanning for `api.<verb>(<identifier>` calls and listing those as "unresolved" so a human maps them once. Wire it into the existing `bun test tests/contracts` step; no new CI job.

**Companion rule for CLAUDE.md** (one line, next to "Every PPM tool gets a card"): *a new route the UI calls ships with its CLI command or tool, or an exception with a reason, in the same change; `tests/contracts/ui-route-ai-parity.test.ts` enforces it.*

## Unresolved questions

1. Should the AI get **approval rules** removal at all? Removing a remembered rule only makes PPM ask more, so ask-level looks safe; the hard-limits-in-bypass switch is proposed as user-only. The user should confirm.
2. **Jira**: keep the `jira-api` skill as the AI's way into tickets (then the 13 routes are an exception, with that reason), or build `jira ticket` in PPM? The skill already works; building it twice is duplicate work.
3. **Files**: is "an AI has Read/Write/Bash" an acceptable exception for the whole file browser, including `files/replace` and `files/compare`? It lets 44 routes leave the list.
4. Debt age limit (60 days is a guess) and whether `ppm task` and `ppm journal` should be built now or wait.
5. The scan has not been run against the TS-era pin to check it against `docs/api-inventory.md` (779 routes, a different server); the two should agree after the port, and a diff would show routes the Rust server dropped.
