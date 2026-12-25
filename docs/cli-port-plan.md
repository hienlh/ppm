# PPM CLI Port Plan (`ppm-rs`)

Baseline TS reference: commit `b22b8718` (`src/index.ts`, `src/cli/**`, `src/services/assistant/ppm-cli-routing.ts`, `src/services/assistant/ppm-cli-reference.ts`, `assets/skills/ppm/**`).
Baseline Rust `main`: commit `b8e35942`.

## 1. Transport, Discovery, and Security Model

After cutover, `ppm` must reach the running Rust server using the exact TS handshake:

1. **Pre-subcommand profile/instance parsing** (`src/cli/utils/profile-argv.ts`, `apply-cli-profile.ts`):
   - Leading `--profile <name>` (or `PPM_PROFILE`, default `null`, `"default"` aliases `null`, regex `^[A-Za-z0-9][A-Za-z0-9._-]{0,31}$` without `..`) and `--instance <pid|id>` (or `PPM_INSTANCE_ID` as preferred tie-breaker) are stripped before subcommand dispatch.
   - `PPM_RS_HOME` selects the data directory, else `PPM_HOME`, else `~/.ppm` (`storage::resolve_data_home`; since ppm/100 a `PPM_HOME` naming a live folder is no longer ignored); database file is `ppm-rs.db` (or `ppm.<profile>.db` when profiled in a `PPM_RS_HOME`, `ppm-rs.<profile>.db` in a `PPM_HOME`/`~/.ppm`). A server started by hand refuses a database a live PPM holds (ppm/271, `live_home_guard.rs`; see `ppm-server/CLAUDE.md`).
2. **Endpoint file publishing** (`src/services/server-endpoint-file.ts`, `src/server/cli-hello-listener.ts`):
   - Every running server publishes `<home>/server-endpoint.<dbFile>.<pid>.json` (`mode 0600` on Unix, atomic `.tmp` + rename) with `{ pid, baseUrl, instanceId, dbFile, version, startedAt, helloPort? }`, prunes dead-PID endpoint files for the same `dbFile`, and removes its own file on clean exit.
   - Under the supervisor (`__serve__ 0 ...`, behind the TCP edge forwarder), the server refuses `/api/cli/hello` on its main port (`403`: `"Not answered on the port the network reaches; the ppm command line asks this server's own loopback port"`), binds a dedicated loopback-only listener `127.0.0.1:0` serving `/api/cli/hello` whose HMAC signs `main_port`, and publishes `helloPort` in the endpoint file.
3. **Token-free identity proof & discovery** (`src/cli/utils/server-discovery.ts`, `src/services/cli-hello-proof.ts`):
   - Lists live endpoint files for `<dbFile>` (`pidAlive(pid)` and matching `pid` + `dbFile`).
   - Picks `--instance` (strict; refuses if absent), else prefers `PPM_INSTANCE_ID`, else refuses if `>1` reachable servers share `<dbFile>` (pruning any whose hello port refuses TCP connections first).
   - Validates `baseUrl` is plain `http://` on a loopback host (`127.x.x.x`, `localhost`, `[::1]`) with no credentials/path/query/fragment.
   - Sends token-free `GET <helloTarget>/api/cli/hello?nonce=<24-byte-base64url>` (`redirect: error`, 5s timeout); verifies `ok === true`, `instanceId`, `dbFile`, and constant-time HMAC-SHA256 `nonce|instanceId|mainPort` keyed by the DB's auth token.
   - When no live endpoint file exists, treats the DB as provably free **only if** no supervisor of this profile is alive (`status.json`) and nothing accepts TCP connections on `config.port`; otherwise refuses (never writes directly underneath an unverified server).
4. **Authenticated API calls & offline direct fallback** (`src/cli/utils/ppm-server-client.ts`, `settings-request.ts`):
   - Prints `→ PPM <profile|default> (<dbFile>) at <host:port>` once to `stderr`, sends `Authorization: Bearer <token>` (when auth enabled), `X-PPM-Request: 1`, `User-Agent: ppm-cli/<version>`, and `X-PPM-AI-Chat: 1` (when `PPM_AI_CHAT=1`).
   - Refuses writes from an AI chat when `PPM_ASSISTANT_DB` names a different database.
   - When `Discovery::None` and the command permits offline writes, prints `→ No PPM is running on <dbFile>; written directly` on `stderr` and executes in-process (in Rust, via the same Axum route handlers with `tower::ServiceExt::oneshot`, reusing every validation check without duplication).
   - Non-machine-facing commands print `  PPM v<VERSION>\n` unless `--json` is passed or the command is marked machine-facing (`ppm ext run`, extension CLI aliases).

## 2. Complete TS Command Inventory (`b22b8718`, 266 Commands across 35 Groups)

Summary: **266 leaf commands** (`227` `server`, `39` `direct-allowed` in `ppm-cli-routing.ts`), plus **9 internal daemon/worker sentinels** in `src/index.ts` (`__supervise__`, `__serve__`, `__edge__`, `__share_host__`, `__web_egress__`, `__ensure_supervisor__`, `__file_index_walk__`, `__search__`, `__memory__`) and **dynamic extension CLI aliases** (`ppm <alias> [args...]`, `src/cli/commands/extension-cli-alias-cmd.ts`).

Global options (root program): `--profile <name>` (pre-subcommand), `--instance <pid|id>` (pre-subcommand), `-V, --version`, `-h, --help`.

### Core Commands (Server & system management) (12)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm start` | `direct-allowed` | `--minimal — Minimal workspace: chat, files, editor and settings`, `-p, --port <port> — Port to listen on`, `-s, --share — (deprecated) Tunnel is now always enabled`, `--profile <name> — DB profile name (e.g. 'dev' → ppm.dev.db)` | direct (spawns supervisor/server daemon; runs init if no config) |
| `ppm stop` | `direct-allowed` | `-a, --all — Kill all PPM and cloudflared processes (including untracked)`, `--kill — Full shutdown (kills supervisor too)` | direct (signals supervisor / stops server; --all sweeps untracked) |
| `ppm down` | `direct-allowed` | — | direct (full supervisor + server + tunnel shutdown) |
| `ppm restart` | `direct-allowed` | `--force — Force resume from paused state`, `--reason <text> — Why PPM is restarted (watchdog, recycle, or free text); the PPM Assistant is told` | direct (signals supervisor + polls GET /api/health) |
| `ppm status` | `direct-allowed` | `-a, --all — Show all PPM and cloudflared processes (including untracked)`, `--json — Output as JSON` | direct (reads status.json + probes GET /api/health) |
| `ppm open` | `direct-allowed` | — | direct (opens browser to configured/live port) |
| `ppm report` | `direct-allowed` | — | direct (builds GitHub issue URL from env + ppm.log tail) |
| `ppm init` | `direct-allowed` | `-p, --port <port> — Port to listen on`, `--scan <path> — Directory to scan for git repos`, `--auth — Enable authentication`, `--no-auth — Disable authentication`, `--password <pw> — Set access password`, `--share — Pre-install cloudflared for sharing`, `-y, --yes — Non-interactive mode (use defaults + flags)` | direct (creates default config in SQLite DB) |
| `ppm device-name <name>` | `server` | — | PUT /api/settings/device-name (direct fallback) |
| `ppm upgrade` | `direct-allowed` | `--check — Only check for updates, don't install` | direct (npm registry check + install + supervisor self-replace) |
| `ppm backup` | `direct-allowed` | `--json — Output as JSON` | direct (SQLite online backup snapshot under ~/.ppm-backups) |
| `ppm restore [backup]` | `direct-allowed` | `--list — List available snapshots and exit`, `--force — Restore even while PPM is running (stop it first when you can)`, `--json — Output as JSON` | direct (lists or restores SQLite backup; write refused in AI chat) |

### ppm logs — View PPM daemon logs (7)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm logs` | `direct-allowed` | `-n, --tail <lines> — Number of lines to show [default: 50]`, `-f, --follow — Follow log output`, `-l, --level <level> — Only this level and above: debug, info, warn, error, fatal`, `--clear — Clear log file` | direct (reads/tails/clears <ppm_dir>/ppm.log) |
| `ppm logs issues` | `server` | `--dismissed — Include dismissed issues`, `--json — Print JSON` | GET /api/logs/issues, GET /api/logs/issues/summary (server-only) |
| `ppm logs issues analyze` | `server` | `--full — Sort every pattern in the window again from scratch` | POST /api/logs/issues/analyze (server-only) |
| `ppm logs issues auto <state>` | `server` | — | POST /api/logs/issues/auto (server-only) |
| `ppm logs issues dismiss <id>` | `server` | — | POST /api/logs/issues/:id/dismiss (server-only) |
| `ppm logs issues undismiss [id]` | `server` | `--all — Bring back every dismissed issue` | POST /api/logs/issues/:id/undismiss or /undismiss-all (server-only) |
| `ppm logs report draft <ids...>` | `server` | `--note <text> — What you saw, for the draft to use`, `--json — Print JSON` | GET /api/logs/issues, GET /api/logs/environment, POST /api/logs/report/draft (server-only) |

### ppm projects — Manage registered projects (11)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm projects list` | `direct-allowed` | `--json — Output as JSON` | direct (reads SQLite projects table) |
| `ppm projects add <path>` | `server` | `-n, --name <name> — Project name (defaults to folder name)` | POST /api/projects (direct fallback) |
| `ppm projects remove <name>` | `server` | — | DELETE /api/projects/:name (direct fallback) |
| `ppm projects rename <name> <newName>` | `server` | — | PATCH /api/projects/:name (direct fallback) |
| `ppm projects move <name> <path>` | `server` | — | PATCH /api/projects/:name (direct fallback) |
| `ppm projects color <name> <color>` | `server` | — | PATCH /api/projects/:name/color (direct fallback) |
| `ppm projects icon <name> [file]` | `server` | `--clear — Remove the project's icon` | POST or DELETE /api/projects/:name/image (direct fallback) |
| `ppm projects reorder <names...>` | `server` | — | PATCH /api/projects/reorder (direct fallback) |
| `ppm projects clone <url> <dir>` | `server` | `-n, --name <name> — Folder and project name (defaults to the repository's name)` | POST /api/projects/git/clone (direct fallback) |
| `ppm projects settings get <name>` | `server` | `--json — Print the JSON alone, with no banner` | GET /api/projects/:name/settings (direct fallback) |
| `ppm projects settings set <name> <key> <value>` | `server` | — | PATCH /api/projects/:name/settings (direct fallback) |

### ppm config — Get or set PPM configuration (2)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm config get <key>` | `direct-allowed` | — | direct (reads SQLite config; redacts secrets) |
| `ppm config set <key> <value>` | `server` | — | PUT /api/settings/config-key (direct fallback; refuses secrets & AI-exposure keys) |

### ppm git — Git operations for a project, through the running PPM (31)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm git status` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | GET /api/project/:project/git/changes (direct fallback) |
| `ppm git log` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `-n, --count <n> — Number of commits to show [default: 20]` | GET /api/project/:project/git/graph (direct fallback) |
| `ppm git diff [ref1] [ref2]` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | GET /api/project/:project/git/diff (direct fallback) |
| `ppm git stage <files...>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/stage (direct fallback) |
| `ppm git unstage <files...>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/unstage (direct fallback) |
| `ppm git discard <files...>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/discard (direct fallback) |
| `ppm git commit` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `-m, --message <msg> — Commit message (required unless --amend)`, `--amend — Replace the last commit`, `--signoff — Add a Signed-off-by line` | POST /api/project/:project/git/commit (direct fallback) |
| `ppm git undo discard <id>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/discard/undo (direct fallback) |
| `ppm git undo commit <hash>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/commit/undo (direct fallback) |
| `ppm git fetch` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--remote <name> — Only this remote`, `--prune — Drop remote-tracking branches the remote no longer has` | POST /api/project/:project/git/fetch (direct fallback) |
| `ppm git pull` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--rebase — Rebase instead of merging` | POST /api/project/:project/git/pull (direct fallback) |
| `ppm git push` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--remote <name> — A remote the repository has (default: the branch's own)`, `--branch <name> — The branch to push (needs --remote)` | POST /api/project/:project/git/push (direct fallback) |
| `ppm git publish` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/publish (direct fallback) |
| `ppm git branch create <name>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--from <ref> — Base ref (commit/branch/tag)` | POST /api/project/:project/git/branch/create (direct fallback) |
| `ppm git branch checkout <name>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--detach — Check out the commit itself, on no branch`, `--track — For a remote branch: create the local branch that follows it` | POST /api/project/:project/git/checkout (direct fallback) |
| `ppm git branch delete <name>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `-f, --force — Delete it even when it is not merged` | POST /api/project/:project/git/branch/delete (direct fallback) |
| `ppm git branch merge <source>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/merge (direct fallback) |
| `ppm git cherry-pick <hash>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/cherry-pick (direct fallback) |
| `ppm git revert <hash>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/revert (direct fallback) |
| `ppm git tag <name>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--at <hash> — The commit to tag (default: HEAD)` | POST /api/project/:project/git/tag (direct fallback) |
| `ppm git abort` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/operation/abort (direct fallback) |
| `ppm git continue` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/operation/continue (direct fallback) |
| `ppm git stash save` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `-m, --message <msg> — A message for the stash`, `-u, --include-untracked — Stash untracked files too` | POST /api/project/:project/git/stash (direct fallback) |
| `ppm git stash list` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | GET /api/project/:project/git/stashes (direct fallback) |
| `ppm git stash apply <index>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--expect <hash> — Act only if the stash at that index is still this one (its full hash, as 'stash list' prints)` | POST /api/project/:project/git/stash/apply (direct fallback) |
| `ppm git stash pop <index>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--expect <hash> — Act only if the stash at that index is still this one (its full hash, as 'stash list' prints)` | POST /api/project/:project/git/stash/pop (direct fallback) |
| `ppm git stash drop <index>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--expect <hash> — Act only if the stash at that index is still this one (its full hash, as 'stash list' prints)` | POST /api/project/:project/git/stash/drop (direct fallback) |
| `ppm git worktree list` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | GET /api/project/:project/git/worktrees (direct fallback) |
| `ppm git worktree add <path>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `--branch <ref> — An existing branch to check out in it`, `-b, --new-branch <name> — Create this branch for it` | POST /api/project/:project/git/worktree/add (direct fallback) |
| `ppm git worktree remove <path>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON`, `-f, --force — Remove it even with uncommitted changes` | POST /api/project/:project/git/worktree/remove (direct fallback) |
| `ppm git worktree prune` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--repo <path> — A repository inside the project, when the project folder holds several`, `--json — Print the route's answer as JSON` | POST /api/project/:project/git/worktree/prune (direct fallback) |

### ppm chat — Manage AI chat sessions (24)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm chat list` | `direct-allowed` | `-p, --project <name> — Filter by project name` | direct (lists provider transcripts/sessions) |
| `ppm chat create` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)`, `--provider <provider> — AI provider (default: PPM's default provider)`, `-t, --title <title> — The chat's title` | POST /api/project/:project/chat/sessions (direct fallback) |
| `ppm chat send <session-id> <message>` | `direct-allowed` | `-p, --project <name> — Project name or path` | direct (runs provider turn in CLI process) |
| `ppm chat resume <session-id>` | `direct-allowed` | `-p, --project <name> — Project name or path` | direct (interactive REPL in CLI process) |
| `ppm chat rename <session-id> <title>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | PATCH /api/project/:project/chat/sessions/:id (direct fallback) |
| `ppm chat pin <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | PUT /api/project/:project/chat/sessions/:id/pin (direct fallback) |
| `ppm chat unpin <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | DELETE /api/project/:project/chat/sessions/:id/pin (direct fallback) |
| `ppm chat tag <session-id> <tag>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | GET /api/project/:project/tags + PATCH /api/project/:project/chat/sessions/:id/tag (direct fallback) |
| `ppm chat untag <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | DELETE /api/project/:project/chat/sessions/:id/tag (direct fallback) |
| `ppm chat read <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | POST /api/project/:project/chat/sessions/:id/read (direct fallback) |
| `ppm chat unread <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | POST /api/project/:project/chat/sessions/:id/unread (direct fallback) |
| `ppm chat stop <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | GET /api/chat/running + WS /ws/project/:project/chat/:id cancel (server-only) |
| `ppm chat delete <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | DELETE /api/project/:project/chat/sessions/:id (direct fallback) |
| `ppm chat fork <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | POST /api/project/:project/chat/sessions/:id/fork (direct fallback) |
| `ppm chat account <session-id> <account-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | PUT /api/project/:project/chat/sessions/:id/account (direct fallback) |
| `ppm chat cleanup` | `server` | `--older-than <days> — Age in days (at least 1) (required)`, `-p, --project <name> — Project name or path (default: the current folder's project)`, `--provider <id> — Only this provider's chats (default: claude)` | DELETE /api/project/:project/chat/sessions?olderThanDays=... (direct fallback) |
| `ppm chat changes list <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--json — Print the list as JSON` | POST /api/project/:project/chat/sessions/:id/file-changes (direct fallback) |
| `ppm chat changes diff <session-id> <path>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | GET /api/project/:project/chat/sessions/:id/file-changes/diff (direct fallback) |
| `ppm chat changes keep <session-id> [paths...]` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--block <keys...> — Only these blocks of the one file named (keys from \`ppm chat changes diff\`)` | POST /api/project/:project/chat/sessions/:id/file-changes/answer (direct fallback) |
| `ppm chat changes reopen <session-id> [paths...]` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--block <keys...> — Only these blocks of the one file named (keys from \`ppm chat changes diff\`)` | POST /api/project/:project/chat/sessions/:id/file-changes/answer (direct fallback) |
| `ppm chat changes revert <session-id> <paths...>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--block <keys...> — Only these blocks of the one file named (keys from \`ppm chat changes diff\`)` | POST /api/project/:project/chat/sessions/:id/file-changes/answer (direct fallback) |
| `ppm chat changes undo <session-id> <undo-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)` | POST /api/project/:project/chat/sessions/:id/file-changes/undo (direct fallback) |
| `ppm chat turns <session-id>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--json — Print the turns as JSON`, `--limit <n> — How many of the newest turns (at most 50) [default: 20]` | GET /api/project/:project/chat/sessions/:id/file-changes/turns (direct fallback) |
| `ppm chat revert-turn <session-id> <n>` | `server` | `-p, --project <name> — The chat's project (default: the one PPM recorded for it)`, `--yes — Write the changes the preview shows` | POST /api/project/:project/chat/sessions/:id/file-changes/revert-turn (direct fallback) |

### ppm tags — Manage a project's chat tags (4)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm tags list` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)`, `--json — Print JSON` | GET /api/project/:project/tags (direct fallback) |
| `ppm tags add <name>` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)`, `--color <hex> — Colour as #rrggbb [default: #6b7280]` | POST /api/project/:project/tags (direct fallback) |
| `ppm tags rename <tag> <newName>` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)` | PATCH /api/project/:project/tags/:id (direct fallback) |
| `ppm tags remove <tag>` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)` | DELETE /api/project/:project/tags/:id (direct fallback) |

### ppm manager — Each project's manager chat: the chat PPM Assistant messages without asking (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm manager list` | `server` | `--json — Print JSON` | GET /api/assistant/managers (server-only) |
| `ppm manager assign <session>` | `server` | `-p, --project <name> — Project name or path (default: the project PPM recorded for the chat)`, `--replace — Take the role from the project's current manager chat` | PUT /api/assistant/managers/:project (server-only; refused in AI chat) |
| `ppm manager unassign` | `server` | `-p, --project <name> — Project name or path (default: the current folder's project)` | DELETE /api/assistant/managers/:project (server-only; refused in AI chat) |

### ppm theme — Show, pick, import or remove PPM's themes (6)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm theme get` | `server` | `--json — Print JSON` | GET /api/settings/theme (direct fallback) |
| `ppm theme set <theme>` | `server` | `--mode <mode> — light, dark or system (default: keep the current one)` | PUT /api/settings/theme (direct fallback) |
| `ppm theme list` | `server` | `--json — Print JSON` | GET /api/settings/themes (direct fallback) |
| `ppm theme import <fileOrUrl>` | `server` | `--name <name> — Name to show it under` | POST /api/settings/themes (direct fallback) |
| `ppm theme remove <id>` | `server` | — | DELETE /api/settings/themes/:id (direct fallback) |
| `ppm theme rename <id> <name>` | `server` | — | PATCH /api/settings/themes/:id (direct fallback) |

### ppm ai — Show or change the AI provider settings (5)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm ai get [key]` | `server` | `--json — Print JSON` | GET /api/settings/ai (direct fallback) |
| `ppm ai set <key> <value>` | `server` | — | PUT /api/settings/ai (direct fallback) |
| `ppm ai providers` | `server` | `--json — Print JSON` | GET /api/settings/ai/providers/status (direct fallback) |
| `ppm ai probe <provider>` | `server` | — | POST /api/settings/ai/providers/:id/probe (direct fallback) |
| `ppm ai models <provider>` | `server` | `--json — Print JSON` | GET /api/settings/ai/providers/:id/models (direct fallback) |

### ppm keybindings — List or change PPM's keyboard shortcuts (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm keybindings list` | `server` | `--json — Print JSON` | GET /api/settings/keybindings (direct fallback) |
| `ppm keybindings set <command> <keys>` | `server` | — | PUT /api/settings/keybindings (direct fallback) |
| `ppm keybindings reset [command]` | `server` | — | PUT /api/settings/keybindings (direct fallback) |

### ppm proxy — Show or change the API proxy that lends your accounts to other tools (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm proxy get` | `server` | `--reveal — Print the whole auth key`, `--json — Print JSON` | GET /api/settings/proxy (direct fallback) |
| `ppm proxy set <setting> <value>` | `server` | — | PUT /api/settings/proxy (direct fallback) |
| `ppm proxy key generate` | `server` | — | PUT /api/settings/proxy (direct fallback) |

### ppm settings — PPM's file filters and how long it keeps its logs (6)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm settings files get` | `server` | `--json — Print JSON` | GET /api/settings/files (direct fallback) |
| `ppm settings files set` | `server` | `--exclude <globs...> — Globs hidden from the file tree`, `--search-exclude <globs...> — Globs left out of search`, `--use-ignore-files <bool> — Honour .gitignore: true or false` | PATCH /api/settings/files (direct fallback) |
| `ppm settings query-audit get` | `server` | `--json — Print JSON` | GET /api/settings/query-audit (direct fallback) |
| `ppm settings query-audit set` | `server` | `--retention-days <n> — Days to keep a statement (at least 1)`, `--max-size-mb <n> — Size the log is cut back to (at least 10)` | PUT /api/settings/query-audit (direct fallback) |
| `ppm settings query-audit clear` | `server` | `--yes — Confirm the deletion` | DELETE /api/settings/query-audit/logs (direct fallback) |
| `ppm settings trace set` | `server` | `--retention-days <n> — Days to keep a session's trace`, `--max-size-mb <n> — Size the trace is cut back to` | PUT /api/settings/session-trace (direct fallback) |

### ppm notify — What PPM notifies you about, and through which channels (10)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm notify get` | `server` | `--json — Print JSON` | GET /api/notifications/{settings,ntfy,telegram,push} (direct fallback) |
| `ppm notify set <event> <state>` | `server` | — | PUT /api/notifications/settings (direct fallback) |
| `ppm notify delay <seconds>` | `server` | — | PUT /api/notifications/settings (direct fallback) |
| `ppm notify ntfy set` | `server` | `--server <url> — e.g. https://ntfy.sh (default: the current one)`, `--topic <topic> — 1 to 64 letters, digits, - or _ (default: the current one)`, `--token-prompt — Type an access token at the terminal` | PUT /api/notifications/ntfy (direct fallback) |
| `ppm notify ntfy remove` | `server` | — | DELETE /api/notifications/ntfy (direct fallback) |
| `ppm notify ntfy test` | `server` | — | POST /api/notifications/ntfy/test (direct fallback) |
| `ppm notify telegram chats` | `server` | `--json — Print JSON` | GET /api/notifications/telegram (direct fallback) |
| `ppm notify telegram remove <chatId>` | `server` | — | DELETE /api/notifications/telegram/chats/:chatId (direct fallback) |
| `ppm notify telegram connect` | `server` | `--cancel — Withdraw the open link` | POST/DELETE /api/notifications/telegram/connect (server-only) |
| `ppm notify push test` | `server` | `--device <id> — Only this browser (see \`ppm notify get --json\`)` | POST /api/notifications/push/test (direct fallback) |

### ppm telegram-bot — The Telegram bot notifications are sent through (4)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm telegram-bot get` | `server` | `--json — Print JSON` | GET /api/settings/telegram (direct fallback) |
| `ppm telegram-bot set` | `server` | `--token-prompt — Type the token from @BotFather at the terminal (required)` | PUT /api/settings/telegram (direct fallback) |
| `ppm telegram-bot remove` | `server` | — | PUT /api/settings/telegram (direct fallback) |
| `ppm telegram-bot test` | `server` | — | POST /api/settings/telegram/test (direct fallback) |

### ppm ppmbot — PPM Assistant on Telegram: its switch, bot and connected chats (6)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm ppmbot get` | `server` | `--json — Print JSON` | GET /api/clawbot, GET /api/clawbot/telegram (direct fallback) |
| `ppm ppmbot set <setting> <value>` | `server` | — | PUT /api/clawbot (server-only) |
| `ppm ppmbot token` | `server` | `--token-prompt — Type the token from @BotFather at the terminal`, `--remove — Remove the bot; the bridge stops` | PUT /api/clawbot/telegram (server-only) |
| `ppm ppmbot chats` | `server` | `--json — Print JSON` | GET /api/clawbot/telegram (direct fallback) |
| `ppm ppmbot revoke <chatId>` | `server` | — | DELETE /api/clawbot/paired/:chatId (server-only) |
| `ppm ppmbot connect` | `server` | `--cancel — Withdraw the open link` | POST/DELETE /api/clawbot/telegram/connect (server-only) |

### ppm mcp — The MCP servers every chat starts with (5)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm mcp list` | `server` | `--json — Print JSON (values redacted)` | GET /api/settings/mcp (direct fallback) |
| `ppm mcp add <name>` | `server` | `--command <cmd> — A local server: the program to run`, `--arg <value> — An argument for --command (repeat for each) [default: ]`, `--url <url> — A remote server's address`, `--type <type> — http or sse, for --url (default http)`, `--env <name> — Set an environment variable; its value is typed at the terminal (repeat) [default: ]`, `--header <name> — Set a header; its value is typed at the terminal (repeat) [default: ]` | POST /api/settings/mcp (direct fallback) |
| `ppm mcp edit <name>` | `server` | `--command <cmd> — A local server: the program to run`, `--arg <value> — An argument for --command (repeat for each) [default: ]`, `--url <url> — A remote server's address`, `--type <type> — http or sse, for --url (default http)`, `--env <name> — Set an environment variable; its value is typed at the terminal (repeat) [default: ]`, `--header <name> — Set a header; its value is typed at the terminal (repeat) [default: ]`, `--unset-env <name> — Remove an environment variable (repeat) [default: ]`, `--unset-header <name> — Remove a header (repeat) [default: ]` | GET/PUT /api/settings/mcp/:name (direct fallback) |
| `ppm mcp remove <name>` | `server` | — | DELETE /api/settings/mcp/:name (direct fallback) |
| `ppm mcp import [file]` | `server` | — | POST /api/settings/mcp/import or POST /api/settings/mcp (direct fallback) |

### ppm accounts — The Claude and Codex accounts chats rotate across (10)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm accounts list` | `server` | `--provider <provider> — claude or codex`, `--json — Print JSON` | GET /api/accounts, GET /api/codex-accounts (direct fallback) |
| `ppm accounts add` | `direct-allowed` | — | direct (interactive OAuth / setup-token flow into SQLite) |
| `ppm accounts pick` | `server` | `--provider <provider> — claude or codex [default: claude]` | POST /api/accounts/pick or /api/codex-accounts/pick (direct fallback) |
| `ppm accounts verify <id>` | `server` | — | POST /api/accounts/:id/verify (direct fallback) |
| `ppm accounts rename <id> <label>` | `server` | — | PATCH /api/accounts/:id (direct fallback) |
| `ppm accounts priority <id> <n>` | `server` | — | PATCH /api/accounts/:id (direct fallback) |
| `ppm accounts enable <id>` | `server` | — | PATCH /api/accounts/:id or /api/codex-accounts/:id (direct fallback) |
| `ppm accounts disable <id>` | `server` | — | PATCH /api/accounts/:id or /api/codex-accounts/:id (direct fallback) |
| `ppm accounts remove <id>` | `server` | `--yes — Confirm the removal` | DELETE /api/accounts/:id or /api/codex-accounts/:id (direct fallback) |
| `ppm accounts settings` | `server` | `--provider <provider> — claude or codex [default: claude]`, `--strategy <strategy> — round-robin, fill-first, lowest-usage`, `--max-retry <n> — Claude: how many other accounts a failed turn tries`, `--cooldown <on|off> — Claude: rest an account that hit its limit` | GET/PUT /api/accounts/settings, PUT /api/codex-accounts/strategy (direct fallback) |

### ppm autostart — Manage auto-start on boot (enable/disable/status) (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm autostart enable` | `direct-allowed` | `-p, --port <port> — Override port`, `-s, --share — (deprecated) Tunnel is now always enabled`, `--profile <name> — DB profile name`, `--minimal — Start with chat, files, editor and settings` | direct (writes systemd/launchd/Windows Task Scheduler units) |
| `ppm autostart disable` | `direct-allowed` | — | direct (removes autostart units) |
| `ppm autostart status` | `direct-allowed` | `--json — Output as JSON` | direct (inspects autostart units & autostart.json) |

### ppm cloud — PPM Cloud — device registry + tunnel URL sync (9)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm cloud login` | `direct-allowed` | `--url <url> — Cloud URL override`, `--device-code — Force device code flow (for remote terminals)` | direct (interactive OAuth login with PPM Cloud) |
| `ppm cloud logout` | `direct-allowed` | — | direct (clears PPM Cloud token) |
| `ppm cloud status` | `direct-allowed` | `--json — Output as JSON` | direct (reads local cloud state & token) |
| `ppm cloud devices` | `direct-allowed` | `--json — Output as JSON` | direct (queries PPM Cloud API for linked devices) |
| `ppm cloud link` | `server` | `--name <name> — The name PPM Cloud shows (default: this machine's device name)` | POST /api/cloud/link (direct fallback; refused in AI chat) |
| `ppm cloud unlink` | `server` | — | POST /api/cloud/unlink (direct fallback) |
| `ppm cloud alias set <slug>` | `server` | — | PATCH /api/cloud/alias (direct fallback; refused in AI chat) |
| `ppm cloud alias get` | `direct-allowed` | — | direct (reads device alias from cloud state) |
| `ppm cloud alias remove` | `server` | — | PATCH /api/cloud/alias (direct fallback) |

### ppm forward — Forward a localhost port, as the Port Forwarding panel does (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm forward list` | `server` | `--json — Print JSON` | GET /api/tunnels?detail=1&force=1 (server-only) |
| `ppm forward start <port>` | `server` | `--via <transport> — cloudflare or tailscale [default: cloudflare]` | POST /api/tunnels (server-only; refused in AI chat) |
| `ppm forward stop <pid>` | `server` | — | DELETE /api/tunnels/:pid (server-only) |

### ppm skills — Manage and inspect discovered skills & commands (4)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm skills` | `direct-allowed` | `--project <path> — Project path [default: the current directory]` | direct (discovers skills on disk) |
| `ppm skills list` | `direct-allowed` | `--json — JSON output`, `--project <path> — Project path [default: the current directory]` | direct (discovers skills on disk) |
| `ppm skills search <query>` | `direct-allowed` | `--json — JSON output`, `--project <path> — Project path [default: the current directory]` | direct (searches discovered skills on disk) |
| `ppm skills info <name>` | `direct-allowed` | `--json — JSON output`, `--project <path> — Project path [default: the current directory]` | direct (reads SKILL.md metadata on disk) |

### ppm ext — Manage PPM extensions (7)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm ext install <name>` | `server` | — | POST /api/extensions/install (direct fallback) |
| `ppm ext remove <name>` | `server` | — | DELETE /api/extensions/:name (direct fallback) |
| `ppm ext list` | `server` | `--json — Print JSON` | GET /api/extensions (direct fallback) |
| `ppm ext enable <name>` | `server` | — | PATCH /api/extensions/:name (direct fallback) |
| `ppm ext disable <name>` | `server` | — | PATCH /api/extensions/:name (direct fallback) |
| `ppm ext run [command] [args...]` | `server` | `--json — print the result as one line of JSON`, `--timeout [ms] — how long to wait for the command, in ms (1000 to 600000)` | POST /api/extensions/commands/execute (server-only) |
| `ppm ext dev <path>` | `server` | — | POST /api/extensions/dev-link (direct fallback) |

### ppm lsp — Language servers for the editor: list, install, remove (3)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm lsp list` | `server` | `--json — Print JSON` | GET /api/lsp/servers (direct fallback) |
| `ppm lsp install <id>` | `server` | `-p, --project <name> — Install for this project (its toolchain), not machine-wide` | POST /api/lsp/install or /api/project/:project/lsp/install (direct fallback) |
| `ppm lsp remove <id>` | `server` | — | POST /api/lsp/uninstall (direct fallback) |

### ppm speech — Speech to text for the chat mic (Whisper on this machine) (6)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm speech status` | `server` | `--json — Print JSON` | GET /api/speech/status (direct fallback) |
| `ppm speech install` | `server` | `--model <id> — Which model (see \`ppm speech status\`); PPM's default when left out` | POST /api/speech/install (direct fallback) |
| `ppm speech remove` | `server` | — | POST /api/speech/uninstall (direct fallback) |
| `ppm speech learned list` | `server` | `--project <name> — Which project's lists (default: the PPM Assistant, "__assistant__")`, `--json — Print JSON` | GET /api/speech/voice-settings (direct fallback) |
| `ppm speech learned remove <word>` | `server` | `--project <name> — Which project's lists (default: the PPM Assistant, "__assistant__")` | PUT /api/speech/voice-settings (direct fallback) |
| `ppm speech learned restore <word>` | `server` | `--project <name> — Which project's lists (default: the PPM Assistant, "__assistant__")` | PUT /api/speech/voice-settings (direct fallback) |

### ppm vault — The secret vault: status and lock (values are read only in PPM) (2)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm vault status` | `server` | `--json — Print JSON` | GET /api/vault/status (direct fallback) |
| `ppm vault lock` | `server` | — | POST /api/vault/lock (direct fallback) |

### ppm db — Manage database connections and execute queries (15)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm db list` | `direct-allowed` | `--json — Output as JSON` | direct (reads SQLite db_connections; hides non-AI conns when PPM_AI_CHAT=1) |
| `ppm db add` | `server` | `-n, --name <name> — Connection name (unique) (required)`, `-t, --type <type> — Database type: postgres | mysql | mariadb | sqlite (required)`, `-c, --connection-string <url> — Connection string (postgres://…, mysql://…, mariadb://…)`, `-f, --file <path> — SQLite file path`, `-g, --group <group> — Folder it is listed in`, `--color <color> — Colour (hex, e.g. #3b82f6)`, `--password-mode <mode> — save (default) | ask (PPM asks for it each time) | ask-user (asks for login and password)`, `--ai <on|off> — Available to the AI chat (default on)` | POST /api/db/connections (direct fallback) |
| `ppm db edit <name>` | `server` | `--name <name> — New name`, `-c, --connection-string <url> — New connection string (a new server or login drops the saved password)`, `-f, --file <path> — New SQLite file`, `-g, --group <group> — Folder it is listed in ("" for none)`, `--color <color> — Colour (hex; "none" clears it)`, `--password-mode <mode> — save | ask | ask-user`, `--ai <on|off> — Available to the AI chat` | GET/PUT /api/db/connections/:id (direct fallback) |
| `ppm db remove <name>` | `server` | — | DELETE /api/db/connections/:id (direct fallback) |
| `ppm db test <name>` | `server` | — | POST /api/db/connections/:id/test or POST /api/db/test (direct fallback) |
| `ppm db duplicate <name>` | `server` | — | POST /api/db/connections/:id/duplicate (direct fallback) |
| `ppm db import <file>` | `server` | — | POST /api/db/connections/import (direct fallback; refused in AI chat) |
| `ppm db tables <name>` | `direct-allowed` | `--json — Output as JSON` | direct (queries user's external DB; refused in AI chat) |
| `ppm db schema <name> <table>` | `direct-allowed` | `-s, --schema <schema> — Schema (PostgreSQL, default public) or database (MySQL, default from the connection)`, `--json — Output as JSON` | direct (queries user's external DB; refused in AI chat) |
| `ppm db data <name> <table>` | `direct-allowed` | `-p, --page <page> — Page number [default: 1]`, `-l, --limit <limit> — Rows per page [default: 50]`, `--order <column> — Order by column`, `--desc — Descending order`, `-s, --schema <schema> — Schema (PostgreSQL, default public) or database (MySQL, default from the connection)`, `--json — Output as JSON` | direct (queries user's external DB; refused in AI chat) |
| `ppm db query <name> <sql>` | `direct-allowed` | `--json — Output as JSON` | direct (queries user's external DB; refused in AI chat) |
| `ppm db driver list` | `server` | `--json — Output as JSON` | GET /api/db/drivers (direct fallback) |
| `ppm db driver install <id>` | `server` | — | POST /api/db/drivers/:id/install (direct fallback) |
| `ppm db driver remove <id>` | `server` | — | DELETE /api/db/drivers/:id (direct fallback) |
| `ppm db run <name> <file>` | `direct-allowed` | — | direct (runs SQL file on user's external DB; refused in AI chat) |

### ppm jira — Jira watcher utilities (14)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm jira config set <projectName>` | `server` | `--url <url> — Jira base URL (https://...) (required)`, `--email <email> — Jira account email (required)`, `--token-prompt — Type the API token at the terminal (required for a new config)` | PUT /api/jira/config/:projectId (direct fallback) |
| `ppm jira config show <projectName>` | `server` | — | GET /api/jira/config (direct fallback) |
| `ppm jira config remove <projectName>` | `server` | — | DELETE /api/jira/config/:projectId (direct fallback) |
| `ppm jira config test <projectName>` | `server` | — | POST /api/jira/config/:projectId/test (direct fallback) |
| `ppm jira watch add` | `server` | `--config <id> — Jira config ID (required)`, `--name <name> — Watcher name (required)`, `--jql <jql> — JQL filter query (required)`, `--interval <ms> — Poll interval in ms [default: 120000]`, `--prompt <template> — Custom prompt template`, `--mode <mode> — debug or notify [default: debug]` | POST /api/jira/watchers (direct fallback) |
| `ppm jira watch list` | `server` | `--config <id> — Filter by config ID`, `--json — Print JSON` | GET /api/jira/watchers (direct fallback) |
| `ppm jira watch enable <id>` | `server` | — | PUT /api/jira/watchers/:id (direct fallback) |
| `ppm jira watch disable <id>` | `server` | — | PUT /api/jira/watchers/:id (direct fallback) |
| `ppm jira watch remove <id>` | `server` | — | DELETE /api/jira/watchers/:id (direct fallback) |
| `ppm jira watch test <id>` | `server` | — | GET /api/jira/watchers/:id + POST /api/jira/watchers/test-jql (direct fallback) |
| `ppm jira watch pull [id]` | `server` | — | POST /api/jira/watchers/:id/pull or /pull-all (direct fallback) |
| `ppm jira results` | `server` | `--watcher <id> — Filter by watcher ID`, `--status <status> — Filter by status` | GET /api/jira/results (direct fallback) |
| `ppm jira results delete <id>` | `server` | — | DELETE /api/jira/results/:id (direct fallback) |
| `ppm jira track <issueKey>` | `server` | `--config <id> — Jira config ID (required)` | POST /api/jira/results/manual (direct fallback) |

### ppm system — This machine's processes and services, through PPM's Task Manager (7)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm system processes` | `server` | `--sort <key> — cpu or mem [default: mem]`, `-n, --limit <count> — How many rows [default: 20]`, `--filter <text> — Only processes whose pid, name or command line matches`, `--json — Print JSON` | GET /api/system/resources?processes=... or SSE /api/system/resources/stream (server-only) |
| `ppm system process <pid>` | `server` | `--json — Print JSON` | GET /api/system/resources/process/:pid (server-only) |
| `ppm system kill <pid>` | `server` | `--force — Send KILL straight away`, `--tree — End its child processes too`, `--expect-name <name> — Refuse unless the process has this name (required from an AI chat)` | POST /api/system/resources/kill or /signal (server-only) |
| `ppm system signal <pid> <signal>` | `server` | `--tree — Signal its child processes too`, `--expect-name <name> — Refuse unless the process has this name (required from an AI chat)` | POST /api/system/resources/signal (server-only) |
| `ppm system resources` | `server` | `--json — Print JSON` | GET /api/system/resources or SSE /api/system/resources/stream (server-only) |
| `ppm system services` | `server` | `--user — Only the user's own`, `--system — Only the machine's`, `--filter <text> — Only names or descriptions containing this`, `--json — Print JSON` | GET /api/system/services (server-only) |
| `ppm system service <nameOrAction> [name]` | `server` | `--user — The user's own service rather than the machine's`, `--log — Print its recent log lines too`, `--json — Print JSON` | GET/POST /api/system/services/:scope/:name[/:action] (server-only) |

### ppm design — A project's designs: list, create, rename, delete, history, restore, export (7)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm design list` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON` | GET /api/project/:project/designs (direct fallback) |
| `ppm design create <title>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON`, `--kind <kind> — page or slides [default: page]`, `--system <id> — The app it belongs to (default: the project's default app)` | POST /api/project/:project/designs (direct fallback) |
| `ppm design rename <slug> <title>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON` | PATCH /api/project/:project/designs/:slug (direct fallback) |
| `ppm design delete <slug>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON`, `-y, --yes — Delete it` | GET + DELETE /api/project/:project/designs/:slug?confirm=... (direct fallback) |
| `ppm design history <slug>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON` | GET /api/project/:project/designs/:slug/history (direct fallback) |
| `ppm design restore <slug> <snapshotId>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON` | POST /api/project/:project/designs/:slug/history/:id/restore (direct fallback) |
| `ppm design export <slug>` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print the route's answer as JSON`, `--zip — The design's folder as a zip`, `--html — One self-contained HTML file of its entry page`, `-o, --output <file> — Where to save it (required)` | GET /api/project/:project/designs/:slug/export/{html,zip} (direct fallback) |

### ppm group-chat — Group chats: AI agents talking with each other in one thread (11)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm group-chat list` | `server` | `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print JSON` | GET /api/group-chat?projectPath=... (direct fallback) |
| `ppm group-chat show <id>` | `server` | `--json — Print JSON` | GET /api/group-chat/:id (direct fallback) |
| `ppm group-chat create <name>` | `server` | `--leader <name> — The leader's name (required)`, `--member <name> — A member's name (repeat for each) [default: ]`, `--max-turns <n> — Replies one message may set off (1-50)`, `-p, --project <name> — Project name or path (default: the project the current folder is in)`, `--json — Print JSON` | POST /api/group-chat (direct fallback; refused in AI chat) |
| `ppm group-chat set <id>` | `server` | `--max-turns <n> — Replies one message may set off (1-50) (required)` | PATCH /api/group-chat/:id (direct fallback) |
| `ppm group-chat members add <id> <name>` | `server` | `--persona <text> — Who the member is, in a sentence or two`, `--model <model> — The model it runs on (default: the provider's)`, `--color <hex> — Its colour in the feed (#rrggbb)`, `--leader — Make it the leader (the current leader becomes a member)` | POST /api/group-chat/:id/members (direct fallback; refused in AI chat) |
| `ppm group-chat members edit <id> <memberId>` | `server` | `--persona <text> — Who the member is, in a sentence or two`, `--model <model> — The model it runs on (default: the provider's)`, `--color <hex> — Its colour in the feed (#rrggbb)`, `--name <name> — A new name`, `--leader — Make it the leader (the current leader becomes a member)` | PATCH /api/group-chat/:id/members/:memberId (direct fallback) |
| `ppm group-chat members remove <id> <memberId>` | `server` | — | DELETE /api/group-chat/:id/members/:memberId (direct fallback) |
| `ppm group-chat message <id> <text>` | `server` | — | POST /api/group-chat/:id/message (server-only; refused in AI chat) |
| `ppm group-chat stop <id>` | `server` | — | POST /api/group-chat/:id/stop (server-only) |
| `ppm group-chat resume <id>` | `server` | — | POST /api/group-chat/:id/resume (server-only; refused in AI chat) |
| `ppm group-chat delete <id>` | `server` | — | DELETE /api/group-chat/:id (direct fallback) |

### ppm teams — Claude agent teams: list or delete them (2)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm teams list` | `server` | `--json — Print JSON` | GET /api/teams (direct fallback) |
| `ppm teams delete <name>` | `server` | — | GET + DELETE /api/teams/:name (direct fallback) |

### ppm schedule — Scheduled Claude agents (cron) and script schedules (13)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm schedule add` | `server` | `--name <name> — Schedule name (required, except with --session: the prompt's first line by default)`, `--cron <expr> — Cron expression (local timezone, e.g. "0 7 * * *"; a script may add seconds first)`, `--project <nameOrPath> — Project name or path (required, except with --session: the chat's own)`, `--session <id> — Deliver --prompt into this existing chat, once it is idle, instead of a chat of the schedule's own`, `--tz <zone> — With --session: IANA time zone the cron is read in, e.g. Europe/London`, `--once — With --session: fire once at the next match, then delete itself`, `--prompt <text> — Prompt sent to the agent each run`, `--script <file> — JavaScript module run each tick, or kept running`, `--mode <mode> — Script mode: tick (on the cron) or always-on [default: tick]`, `--permission-mode <mode> — Permission mode [default: bypassPermissions]`, `--max-turns <n> — Max turns per run (prompt only)`, `--timeout <ms> — Timeout per run in ms (default 1800000 for a prompt, 300000 for a script tick)`, `--disabled — Create disabled` | POST /api/schedules (direct fallback; refused in AI chat) |
| `ppm schedule edit <id>` | `server` | `--name <name> — Schedule name`, `--description <text> — Description`, `--cron <expr> — Cron expression (local timezone)`, `--project <nameOrPath> — Project name or path`, `--prompt <text> — Prompt sent to the agent each run (prompt schedules)`, `--script <file> — The script to run from now on (script schedules)`, `--mode <mode> — Script mode: tick or always-on`, `--permission-mode <mode> — Permission mode`, `--max-turns <n> — Max turns per run (prompt only)`, `--timeout <ms> — Timeout per run in ms` | PATCH /api/schedules/:id (direct fallback; refused in AI chat) |
| `ppm schedule list` | `direct-allowed` | `--enabled-only — Only enabled schedules` | direct (reads SQLite schedules table) |
| `ppm schedule rm <id>` | `server` | `-y, --yes — Skip confirmation` | DELETE /api/schedules/:id (direct fallback) |
| `ppm schedule enable <id>` | `server` | — | PATCH /api/schedules/:id (direct fallback; refused in AI chat) |
| `ppm schedule disable <id>` | `server` | — | PATCH /api/schedules/:id (direct fallback) |
| `ppm schedule run-now <id>` | `server` | — | POST /api/schedules/:id/run-now (server-only) |
| `ppm schedule runs <id>` | `direct-allowed` | `--limit <n> — Max rows [default: 20]` | direct (reads SQLite schedule_runs table) |
| `ppm schedule export <id>` | `server` | `-o, --output <file> — Write to this file instead of standard output` | GET /api/schedules/:id/export (direct fallback) |
| `ppm schedule import <file>` | `server` | `--project <name> — Project it runs in (required)`, `--set <key=value> — Value of an input (repeatable) [default: ]`, `--secret <key=value|key=@file> — Value of a secret input; @file reads it from a file (repeatable) [default: ]`, `--trust — I have read this code and trust it to run on this machine` | POST /api/schedules/import (direct fallback) |
| `ppm schedule state <id>` | `server` | — | GET /api/schedules/:id/state (direct fallback) |
| `ppm schedule set-state <id> <file>` | `server` | — | PUT /api/schedules/:id/state (direct fallback) |
| `ppm schedule owners` | `server` | `--dry-run — Only list what would be linked` | GET/POST /api/schedules/owners (server-only) |

### ppm spec — Spec mode: requirements → design → tasks, approved step by step (8 TS + 1 RS-only)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm spec list` | `server` | `--project <name> — Project name (default: the one holding the current directory)` | GET /api/project/:project/specs (direct fallback) |
| `ppm spec status <slug>` | `server` | `--project <name> — Project name` | GET /api/project/:project/specs/:slug (direct fallback) |
| `ppm spec new <title>` | `server` | `--project <name> — Project name`, `--kind <kind> — feature | bugfix | quick [default: feature]`, `--checks <checks> — standard | thorough [default: standard]`, `--design-first — Write design.md before requirements.md` | POST /api/project/:project/specs (direct fallback) |
| `ppm spec approve <slug> <phase>` | `server` | `--project <name> — Project name`, `--quiet — Do not tell the spec's chat to go on` | POST /api/project/:project/specs/:slug/approve/:phase (direct fallback) |
| `ppm spec checks <slug> <level>` | `server` | `--project <name> — Project name` | PUT /api/project/:project/specs/:slug/checks (direct fallback) |
| `ppm spec run <slug>` | `server` | `--project <name> — Project name`, `--provider <id> — Provider for the task chats (default: the spec chat's)` | POST /api/project/:project/specs/:slug/run (server-only) |
| `ppm spec stop <slug>` | `server` | `--project <name> — Project name` | POST /api/project/:project/specs/:slug/stop (server-only) |
| `ppm spec reset <slug> <task-id>` *(ppm-rs only, ppm/102)* | `server` | `--project <name> — Project name` | POST /api/project/:project/specs/:slug/tasks/:id/reset (server-only) |
| `ppm spec call <tool> [json]` | `server` | — | POST $PPM_SPEC_URL (/api/specs-mcp JSON-RPC with $PPM_SPEC_TOKEN) |

### ppm export — Export PPM metadata for external tools (AI agents, editors) (1)

| Command | Routing | Flags | Route / Execution |
|---|---|---|---|
| `ppm export skill` | `direct-allowed` | `--install — Install to target dir (default scope=user → ~/.claude/skills/ppm/, ~/.agents/skills/ppm/ or ~/.gemini/config/skills/ppm/)`, `--scope <scope> — Install scope: user | project [default: user]`, `--output <dir> — Custom output directory (overrides --scope)`, `--format <fmt> — Output format: claude-code | codex | antigravity [default: claude-code]` | direct (copies bundled ppm skill + generated db-schema.md into target dir) |

## 3. What `ppm_cli_reference` and the `ppm` Skill Teach

### Assistant `ppm_cli_reference` (`src/services/assistant/ppm-cli-reference.ts`)
- **Header & routing rules:** Names the running instance's `ppmDir`, `dbFile`, `profile`, and invocation binary; instructs the Assistant not to pass `--profile`/`--instance` (the shell carries `PPM_HOME`, `PPM_PROFILE`, `PPM_INSTANCE_ID`), to verify the stderr target line `→ PPM <profile> (<dbFile>) at 127.0.0.1:<port>`, and explains `PPM_AI_CHAT` advisory refusals, secret redaction (`--token-prompt`), and Codex sandbox escalation (`require_escalated`).
- **Tools preferred over CLI (`TOOLS_INSTEAD_OF_CLI`, 7 areas):**
  1. Git (`git_status`, `git_log`, `git_diff`, `git_branches`, `git_stage`, `git_discard`, `git_undo`, `git_commit`, `git_sync`, `git_branch`, `git_stash`, `git_history`)
  2. Schedules (`schedules_list`, `schedule_get`, `schedule_save`, `schedule_delete`, `schedule_run_now`, `schedule_propose_script`)
  3. Port forwards & public link (`tunnels_status`, `port_forward_start`, `port_forward_stop`, `public_link_set`)
  4. Projects (`projects_list`, `project_add`, `project_update`, `project_remove`)
  5. Chats (`chat_stop`, `chat_organize`, `chat_delete`, `chat_changes`, `chat_changes_answer`)
  6. Database connections (`db_connection_save`, `db_connection_delete`, `db_connection_test`)
  7. User terminal commands (`terminal_type`)
- **Command catalogue (`PPM_CLI_REFERENCE`):** Generated directly from `buildProgram()` — covers all **35 groups / 266 commands** (227 `server` + 39 `direct-allowed`), queryable by group name or full index.
- **User-only steps (`USER_ONLY_STEPS`, 6 flows):** Remote desktop consent, Android pairing, device push permission, Cloudflare sign-in, Tailscale sign-in, and PPM Cloud interactive login/logout.
- **Rust status:** `ppm-server/src/assistant/cli_reference.rs` + `cli-reference.md` already serve this reference, except the Assistant/chat shell spawners do not yet export `PPM_PROFILE`, `PPM_INSTANCE_ID`, and `PPM_ASSISTANT_DB` (currently only `PPM_AI_CHAT=1` and `PPM_HOME=<home>/cli` in terminal shells).

### Bundled `ppm` Skill (`assets/skills/ppm/SKILL.md`, `references/cli-reference.md`, `references/common-tasks.md`)
- **`SKILL.md` Top Tasks (11 commands taught directly):** `status --json`, `start [--port]`, `projects list`, `projects add <path>`, `chat create -p <project>`, `chat send <id> <msg>`, `git status -p <project>`, `PPM_AI_CHAT=1 ppm db list --json`, `config get <key>`, `logs --tail/--follow/--level`, `upgrade [--check]`.
- **`references/common-tasks.md` (14 recipes):** Adds `start --profile`, `projects add --name`, `db driver install mysql`, `db add` (postgres/mysql/sqlite), `db test`, `db query [--json]`, `config set`, `logs --clear`, `autostart enable/status/disable`, `skills list [--json]`, `chat list`, `git log/diff/stage/commit`, `schedule list/add/run-now/runs`, `backup`, `restore [--list]`, `restart --force`, plus `curl` HTTP API examples (`auth/check`, `projects`, `db/connections`).
- **`references/cli-reference.md`:** Auto-generated from `buildProgram()` covering all **46 top-level commands** (206 subcommand headings) and global options (`-V`, `-h`, `--profile`, `--instance`).
- **Installed via `ppm export skill --install`** (not yet ported to Rust).

## 4. What Rust Currently Has vs Missing Pieces

### Existing `ppm-server` Subcommands (`ppm-server/src/main.rs`)
| Subcommand / Sentinel | Module | Notes |
|---|---|---|
| `__memory_status__` | `memory::status::worker` | Internal memory worker |
| `__judge_shell__` | `assistant::shell_decision::run_judge_shell_cli` | Internal shell-command readonly judge |
| `autostart <enable\|disable\|status>` | `supervisor::autostart::run_autostart_cli` | Only user-facing CLI group ported so far |
| `__ensure_supervisor__` | `supervisor::watchdog::run_ensure_supervisor_cli` | Watchdog + `--commit-json` helper |
| `check-claude <cli>` | `claude::check` | Dev diagnostic |
| `__search__` | `files::search::host::main` | Internal content search worker |
| `import-snapshot ...` | `import::run_cli` | Cutover DB snapshot importer |
| `__supervise__ ...` | `supervisor::run_supervisor` | Daemon supervisor |
| `__edge__ ...` | `supervisor::edge::run_edge` | TCP edge forwarder |
| `__serve__ ...` | `main::run` (supervised/minimal server mode) | HTTP/WS server |
| `token` | `main::run` | Prints auth token from DB (scratch/test helper) |
| *(no args)* | `main::run` | Starts server on `PPM_RS_PORT` (default `8303`) |

### Existing `ops/cli_hello.rs` and Gaps
- **Already implemented:** `GET /api/cli/hello?nonce=...` mounted before auth; validates `16..=128` `[A-Za-z0-9_-]` nonce; checks loopback peer IP (IPv4, IPv6, IPv4-mapped IPv6); refuses browser headers (`origin`, `sec-fetch-*`) and proxy headers (`forwarded`, `via`, `x-real-ip`, `true-client-ip`, `cdn-loop`, `x-forwarded-*`, `cf-*`, `tailscale-*`); sets `Access-Control-Allow-Origin: null`; computes lowercase hex HMAC-SHA256 of `nonce|instanceId|port` keyed by `s.token.get()`.
- **Missing / divergent:**
  1. **No endpoint file publishing:** Server never writes `<home>/server-endpoint.<dbFile>.<pid>.json`, never prunes dead-PID endpoint files on startup, and never unlinks its file on exit (`SIGTERM`/`SIGINT`/clean return).
  2. **No supervised `helloPort` listener or edge-port refusal:** Under `__serve__ 0 ...` (behind edge forwarder), `/api/cli/hello` on the main port is not refused with 403 and no dedicated `127.0.0.1:0` hello-only listener is spawned to sign `main_port` and advertise `helloPort`.
  3. **`dbFile` and version consistency:** `ops/cli_hello.rs` hardcodes `dbFile: "ppm-rs.db"` and a local `const VERSION = "0.26.48"` (should share `ops::upgrade::VERSION` and report the active DB basename for profile support).
  4. **No `ppm` CLI binary/entrypoint, discovery client, or profile/instance argv parser:** `ppm-server` has no user CLI dispatcher, no `server-discovery` client, no `ppm-server-client` HTTP/WS helper, and no `PPM_INSTANCE_ID` / `PPM_PROFILE` / `PPM_ASSISTANT_DB` shell propagation.

## 5. Implementation Plan — 4 Independent Slices

All user commands live under `ppm-server/src/cli/` and are dispatched by the single binary (`ppm-server` / `ppm` bin alias in `ppm-server/Cargo.toml`) while keeping every existing internal sentinel untouched. Offline direct fallback reuses the server's own Axum route handlers via `tower::ServiceExt::oneshot` whenever a command permits direct writes and discovery returns `Discovery::None`.

### Slice (a) — Endpoint Publishing + Hello Parity + CLI Skeleton & Discovery *(this branch `p15-cli`)*
- **Scope:**
  - Server endpoint publisher & cleanup (`server-endpoint.<dbFile>.<pid>.json`, `0600`, atomic rename, stale dead-PID pruning, clean-exit removal on signal/drop).
  - Supervised `helloPort` loopback listener (`127.0.0.1:0`) + edge-forwarded main-port `403` refusal in `ops/cli_hello.rs` + shared `VERSION` & dynamic `dbFile`.
  - CLI skeleton: pre-subcommand `--profile` / `--instance` parser (`profile_argv.rs`), server discovery & HMAC hello verifier (`discovery.rs`), authenticated HTTP/WS client with stderr target line + `PPM_AI_CHAT` / `PPM_ASSISTANT_DB` guards (`client.rs`), root `--version`/`--help` + banner/machine-facing suppression, plus smoke command (`status --json` / `config get`) proving full end-to-end discovery -> hello -> token call and offline direct-read/refusal paths.
  - Workspace `[[bin]]` or unified entry routing so `ppm` CLI commands run cleanly alongside existing `ppm-server` sentinels.
- **Files:**
  - `ppm-server/src/ops/endpoint_file.rs` (new)
  - `ppm-server/src/ops/cli_hello.rs` (edge-port guard, `helloPort` listener, shared `VERSION`, `dbFile`)
  - `ppm-server/src/ops/mod.rs`, `ppm-server/src/main.rs` (publish endpoint on startup, drop guard on shutdown, CLI dispatch)
  - `ppm-server/src/cli/{mod.rs,profile_argv.rs,discovery.rs,client.rs}` (new)
  - `tests/contracts/p15-cli-foundation.mjs`, `tests/contracts/run-p15-cli-foundation.sh` (paired TS `b22b8718` == Rust fixture)

### Slice (b) — Daemon Lifecycle, Core Admin, Config, Projects, Logs, Backups & Skills
- **Scope:** Complete parity for the highest-frequency user and `ppm` skill commands: `start`, `stop`, `down`, `restart`, `status`, `open`, `init`, `upgrade`, `report`, `autostart` (wired through unified CLI), `logs` (tail/follow/level/clear + `logs issues*` + `logs report draft`), `config get|set`, `projects *` (all 11 subcommands), `backup`, `restore`, `skills *`, `export skill`, plus `PPM_PROFILE`/`PPM_INSTANCE_ID`/`PPM_ASSISTANT_DB` shell propagation in `assistant`/`terminal`/`chat`.
- **Files:**
  - `ppm-server/src/cli/{daemon.rs,logs.rs,config.rs,projects.rs,backup.rs,skills.rs,direct.rs}`
  - `ppm-server/src/terminal/{mod.rs,run.rs}`, `ppm-server/src/chat/socket.rs`, `ppm-server/src/assistant/cli_reference.rs`
  - `tests/contracts/p15-cli-core.mjs`, `tests/contracts/run-p15-cli-core.sh`

### Slice (c) — Project Workflow Groups (`git`, `chat`, `tags`, `manager`, `db`, `schedule`, `spec`, `design`)
- **Scope:** All 116 commands across the 8 project/data workflow groups, including project auto-resolution from cwd (`-p` / `--project`), WS cancel for `chat stop`, direct SQL execution & `PPM_AI_CHAT=1` filtering/refusals for `db list/tables/schema/data/query/run`, multipart/raw downloads for `design export`, and `$PPM_SPEC_URL` JSON-RPC for `spec call`.
- **Files:**
  - `ppm-server/src/cli/{project_ctx.rs,git.rs,chat.rs,tags.rs,manager.rs,db.rs,schedule.rs,spec.rs,design.rs}`
  - `tests/contracts/p15-cli-workflows.mjs`, `tests/contracts/run-p15-cli-workflows.sh`

### Slice (d) — Settings, Accounts, Extensions + Aliases, Integrations, System, Group-Chat, Cloud & Forward
- **Scope:** All remaining 97 commands across `theme`, `ai`, `keybindings`, `proxy`, `device-name`, `settings`, `notify`, `telegram-bot`, `ppmbot`, `mcp`, `accounts`, `ext` (plus dynamic `ppm <alias>` extension CLI aliases), `lsp`, `speech`, `vault`, `jira`, `system` (including SSE stream first-event reads), `group-chat`, `teams`, `cloud`, and `forward`, plus secret prompt helpers (`--token-prompt` / TTY non-echo reads) and exit-code parity for `ext run`.
- **Files:**
  - `ppm-server/src/cli/{settings.rs,notify.rs,accounts.rs,ext.rs,ext_alias.rs,tools.rs,jira.rs,system.rs,group_chat.rs,cloud_forward.rs}`
  - `tests/contracts/p15-cli-ext-settings.mjs`, `tests/contracts/run-p15-cli-ext-settings.sh`

## 7. 0.28 lifecycle compatibility (ppm/98)

A user upgrading from TS 0.27 keeps the command `ppm` and its habits. What `ppm start|stop|down|restart|status|config|report|init|open|upgrade` do differs from TS 0.27 only where `docs/deviations.md` says so:

- Arguments are checked by Commander's rules before the banner (`cli/lifecycle_gate.rs`): `error: unknown option '--x'` with its "Did you mean" hint, on stderr, exit 1, no banner. `ppm config` alone is the help on stderr with exit 1 (`cli/config_cmd.rs`).
- `ppm status` reads `status.json`, then `ppm.pid`, then a live endpoint file (`cli/status_state.rs`); `--json` keeps TS's key order and omits the keys TS omits.
- `ppm start` runs the setup when nothing is configured, waits for the share URL, and registers or repairs autostart as TS does; `ppm stop --all` counts every recorded process and stops every `cloudflared` the current user runs, matched by exact process name (never in an isolated run); `ppm restart` restarts a lone server.
- `config get` prints TS's ANSI labels even when piped; a missing key lists `Available keys:`.
- `tests/contracts/p98-cli-compat.sh` runs these against a built binary in a scratch home on an odd port.

