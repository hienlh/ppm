# CLAUDE.md

## Project

PPM (Project & Process Manager): a web IDE and project manager with AI chat (Claude, Codex, Antigravity). This folder
holds the **Rust version**, branch `rust-rewrite`, tracking `origin/thangho98/rust-rewrite`. The React web UI in `src/web` is part of it.

The old TypeScript version is no longer checked out here. Its code stays in this repo's history: `git show main:<path>`,
`git grep <text> main`. A file missing from the tree may still exist there, such as `docs/design-guidelines.md`.

## Never touch the live PPM from a script

The live server is `ppm-rs.service`, port 3210, data in `~/.ppm-rs` (database `ppm-rs.db`, log `ppm.log`), running the
release `~/.local/share/ppm-rs-release/current`. It is **not** built from this folder's working tree.

- `PPM_RS_HOME` wins over `PPM_HOME`, and every PPM chat has `PPM_RS_HOME=~/.ppm-rs` in its environment. So
  `PPM_HOME=$(mktemp -d)` alone does **not** isolate a run: it lands in the live folder.
- For any scratch server, script or test set both: `PPM_RS_HOME=<scratch>/ppm-rs` and `HOME=<scratch>`.
- `ppm-server/src/live_home_guard.rs` refuses a second server on a held database, and real folders under `cargo test`.
  If it stops you, set the two variables. Do not set `PPM_ALLOW_PROD_DB=1` unless the live folder is the actual goal.
- Never open the live database from a chat, not even read-only: use the `ppm` CLI or the API.
- The `ppm` CLI is not refused: with a live server running, it changes the live server.

## Safety and cross-cutting traps

Short lines; the full text is in the named file under `.claude/rules/` (table at the end). Reading a file through
`rg`/`cat` may not load its rule: open the file with Read before editing, or read the matching rule file.

- **Data folder**: in server code use `storage::data_home()`, never `~/.ppm` or `~/.ppm-rs` built by hand.
- **Database migrations**: read `database.md` first. The version is `SCHEMA_VERSION` in `ppm-server/src/storage.rs`; one-time
  data migrations are recorded by name in `ppm-server/src/storage/once.rs`, never gated on a version number.
- **File watching**: a watch costs one inotify watch per folder. Ignored folders (`node_modules`, build output) are pruned
  when watches are registered, in `ppm-server/src/files/watch.rs`. Keep it so.
- **Vault**: a vault value is never written by PPM anywhere but the provider's own stream (`vault.md`).
- **Windows**: never walk or kill a process tree by parent PID alone; use `lineage_kill_targets` in
  `ppm-server/src/win_proc_tree/lineage.rs`. Code the supervisor runs spawns through `hidden_spawn` (`ppm-server/CLAUDE.md`).
- **A process that must outlive the chat** uses `env -u NOTIFY_SOCKET systemd-run --user --slice=app.slice …`
  (`system-and-memory.md`).
- **A project's `.env` must never reach a chat's environment**: the four Claude login variables are always set by
  `ppm-server/src/chat/claude_env.rs`.

## Stack and layout

| Path | What |
|---|---|
| `ppm-server/` | The server and the `ppm` CLI in one Rust binary: tokio, axum, rusqlite |
| `ppm-server/src/chat/` | Chats: WebSocket, turns, approvals |
| `ppm-server/src/codex/`, `ppm-server/src/antigravity/` | The other two providers |
| `ppm-sdk-host/`, `scripts/sdk-host/` | The Bun process that hosts the Claude Agent SDK, and its Rust side |
| `ppm-walk/` | Folder listing and search crate |
| `src/web/` | React + Vite + Tailwind + shadcn/ui |
| `src/shared/` | Types shared with the web UI |
| `packages/`, `scripts/extension-host/` | Extensions, still run by Bun |
| `tests/contracts/` | Compare the Rust server with the TypeScript one |
| `tests/unit/`, `tests/web/`, `tests/e2e/` | Web and script tests |

`rg` finds the rest. Known differences from TypeScript: `docs/deviations.md` (large: grep it). Traps: `docs/known-gotchas.md`.

## Commands

This machine is the user's desktop: cargo goes one job at a time, under a memory limit, never bare.

```bash
bun install --frozen-lockfile   # replaces the TypeScript node_modules (see below)
bun run build:web               # web UI into dist/web
bunx tsc --noEmit               # web types; compare with a clean checkout, some errors are old
bun test ./tests/unit/web/<file>.test.ts
scripts/locked-cargo.sh pkg check ppm-sdk-host
```

- `ppm-server` tests need more than `locked-cargo.sh`'s 8 GB. Use `locked-cargo-12g.sh` (not in git; copy it from
  `~/Projects/ppm-rs-p177-zerotts/scripts/`) under `flock ~/.cache/ppm-rs-12g-test.lock`, with the flags in PPM memory m-058b2fd3.
- Run a long build or gate as its own `systemd-run` unit, writing to a log file: in the chat's shell it dies with the chat.
- `bun install` here swaps in this version's packages. The TypeScript comparison then needs its own copy: next section.

## The TypeScript reference

Contract tests (`tests/contracts/`) and the drift scripts compare with the old code.

- By git ref (`git archive`, `scripts/ts-main-drift.sh`, `scripts/api-drift.py --ts`): works from this folder.
- From a TypeScript working tree or its `node_modules`: set `PPM_REFERENCE` to a separate checkout of
  `main` with its own `node_modules` (planned at `~/.cache/ppm-ts-reference`; make it if it is missing), and
  `PPM_TS_REF_DIR` where a script reads it. Some `*-trace` scripts still name `/home/thawngho/Projects/ppm` in their
  code and fail until they are changed.

## Git

- `thangho98/rust-rewrite` on `git@github.com:hienlh/ppm.git` is the user's own branch: it carries everything run live.
- A fix meant for the shared line (`hienlh/ppm`, branch `merge/ppm396-rust-rewrite`) is its own branch cut from that
  branch's tip, and its own PR. Never push our commits straight onto it.
- Every push, PR text and merge needs the user's OK, each time. Push fast-forward only, over SSH, after a gitleaks and
  host/IP scan. Never push a `v*` tag: it starts `.github/workflows/publish.yml`.
- This repo has many worktrees and shares its branches, stash and `.git/info/exclude` with them. Never use
  `git stash`, and never remove a worktree you did not create. Before removing your own, look at
  `git status --ignored` in it: new files under `specs/`, `plans/` or `secrets/` are ignored, so git deletes them unasked.
- Change branch here with `git switch --no-overwrite-ignore`: a plain switch overwrites ignored files.
- `designs/`, `specs/`, `secrets/`, `.claude/`, `.ppm/` and other local files are kept out of git by
  `.git/info/exclude`, not by `.gitignore`. Never add those to git, and never run `git clean` here.
  `plans/` is excluded too: a plan that belongs in git needs `git add -f`.

## Release and deploy

- **Live on this machine**: only through the `ppm-deploy` skill, section "ppm-rs" (staged release, switch, nudge for the
  chats it cut). Its "TS" section and `dist/ppm` are dead. Never stop or restart `ppm-rs.service` from a PPM chat.
- **npm**: only when the user says so. `latest` is stable, `next` is the newest beta. Steps and dist-tag rules:
  `docs/release-ci.md`; where `docs/agent-knowledge/rust-release/INDEX.md` says otherwise, it is out of date.
- The version is in `package.json`; bump the patch number unless the user names another. Add the change to `CHANGELOG.md`.

## The `ppm` command

`~/.bun/bin/ppm` is a small script that runs the live release's CLI with `PPM_RS_HOME=~/.ppm-rs`, unless
`PPM_RS_HOME` or `PPM_HOME` is already set.

## UI rules

Before changing UI, read `src/web/CLAUDE.md` and `git show main:docs/design-guidelines.md` (Mobile-First UI Rules). In
short: dialogs are bottom sheets below `md:`; no hover-only actions; context menus use
`@/components/ui/adaptive-context-menu` (long-press on mobile); control heights come from `src/web/lib/control-size.ts`
(no 44px minimum); primary actions in the thumb zone; test mobile and desktop. UI text is English.

A new MCP tool on any of PPM's own servers ships with its card in the same change
(`tests/unit/web/ppm-tool-card-coverage.test.ts`, `.claude/rules/session-tools.md`).

## Where the notes are

Claude Code loads a file below by itself once it reads or edits a matching path. Other agents (Codex, Antigravity) must
open it themselves before working on that topic.

| When you work on | Read `.claude/rules/` |
|---|---|
| a `ppm` CLI command, or finding the running server | `cli-and-server-discovery.md` |
| the file index, sidebar search, whole-disk file routes | `files-and-search.md` |
| the Claude provider, its CLI, tokens, approval queue, slash items | `claude-provider.md` |
| reading transcripts, history pages, turn ids or chat search | `chat-history.md` |
| the chat WebSocket, or messages PPM itself sends into a chat | `chat-websocket.md` |
| the Codex provider or its accounts | `codex-provider.md` |
| anything that decides whether a tool call may run | `approvals.md` |
| adding or changing a tool on a PPM MCP server, or agent-to-agent messaging | `session-tools.md` |
| the extension host, extension API or extension CLI | `extensions.md` |
| installing packages, or anything PPM runs through Bun | `bun-spawn-and-installs.md` |
| the web build, service worker or static file serving | `web-build-and-assets.md` |
| server middleware or the public `/s` share pages | `server-http.md` |
| web UI code (`src/web/CLAUDE.md` has the UI rules) | `web-frontend.md` |
| git routes, git services or git UI | `git.md` |
| adding a migration or changing a table | `database.md` |
| spawning or killing processes on Windows, or diagnosing stalls | `windows-and-processes.md` |
| writing tests or running e2e | `testing.md` |
| anything that sends to or reads from Telegram | `telegram.md` |
| schedules, script schedules or task reminders | `schedules.md` |
| the Assistant, its tools or manager chats | `assistant.md` |
| the org chart, org rules or org tools | `org.md` |
| speech-to-text, text-to-speech or voice features | `voice.md` |
| the vault, or any new place PPM writes chat text to (notifier, relay, log) | `vault.md` |
| the built-in web browser (Chrome over CDP) | `web-browser.md` |
| system metrics, the memory guard, or starting a unit that must outlive a chat | `system-and-memory.md` |
| tunnels or share links | `remote-access.md` |
| notifications, push, or what is said after a restart | `notifications.md` |
| PPM Tasks, the Journal, Spec mode or feature intros | `tasks-journal-specs.md` |
| the `ppm-db` tools or database approvals | `db-ai-tools.md` |

Notes that sit with the code: `git ls-files '*CLAUDE.md'`.

## Adding a note

Put a trap in the narrowest `CLAUDE.md` or rule file that covers it; only traps that cross subsystems or do severe damage
stay here. Keep this file under 200 lines and about 15 KB: it is sent with every session.
