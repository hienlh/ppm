# ppm518 part 1 review: chat token for AI shells (adca540f1..e335a8b83)

Read-only review. Nothing built or run, no database opened. Line numbers are at e335a8b83.

## TL;DR
- The server side holds up. A chat token reaches only the 4 allowlisted routes, only for its own project. No socket accepts it, and nothing outside `protect` takes it.
- The CLI side can still be walked around with one word: `env -u PPM_CHAT_TOKEN ppm …` makes the CLI read the `auth` table and send the user's main token, and the machine guard does not catch it (H1).
- Cursor chats, Cursor schedules, and Codex/Antigravity schedules that target a folder all set `PPM_AI_CHAT=1` with no chat token. Their `ppm` still sends the main token (H2).
- Scheduled Codex runs get the chat token but no `ppm-sessions` server. Every `ppm` command they used, except `logs issues` and the file-changes commands, is now 403 with no tool to use instead (H3).
- A few instructions still send chats to commands that now 403. The most visible is the memory-guard refusal text: "raise … with `ppm config set`" (M3).
- No compile errors found by reading. The real-CLI run on HIEN-PC built dd22d07df.

## Confirmed findings

### High
**H1. Dropping `PPM_CHAT_TOKEN` alone gives the chat's `ppm` the main token again.**
- `cli/ai_chat_shell.rs:100-106` `credential_for`: with no chat token it calls `read_db_auth_and_port()` and sends the user's token, even when `PPM_AI_CHAT=1` is still set.
- `machine_guard/memory_bypass.rs:15-31` only watches `PPM_AI_CHAT`. `token_and_script_rules.rs` only watches `ppm token` / `ppm init`.
- So `env -u PPM_CHAT_TOKEN ppm projects list` (or `PPM_CHAT_TOKEN= ppm …`, `Remove-Item Env:PPM_CHAT_TOKEN`) is back to the status quo before this change: the main token plus the AI header.
- The file is advisory by design, but this is the cheapest bypass of all.
- Fix:
  - In `credential_for`, refuse to read `auth` whenever `AiShellMarks::from_env().in_ai_chat()` is true. The marks are already computed for `ppm token` / `init`.
  - Add `ppm_chat_token` to `tamper_re`, and add a rule for `ppm` run with a cleared environment (`env -i`, `sudo`, `runas`) for every subcommand, not only `config|ai`.

**H2. Providers and schedules that still get the main token in the shell's `ppm`.**
- Cursor chat, `chat/socket.rs:12423-12433`: sets `PPM_AI_CHAT=1` and strips the token, but never opens one.
- Cursor schedule, `schedules/providers.rs:186-203`: same.
- Codex schedule targeting a folder, `schedules/run.rs:332`: `project_name.map(…)` is `None`, so there is no token.
- Antigravity schedule targeting a folder, `schedules/providers.rs:439`: same.
- In all of these the CLI falls to `credential_for(ctx, None)`, reads `auth`, and sends the main token.
- Fix:
  - Open a token for Cursor in both places.
  - For a folder schedule, open a token with a project that names nothing (e.g. `__folder__`), so that only `/api/logs/issues` is reached.
  - H1's fix also makes these fail closed instead of open.

**H3. Scheduled Codex: the CLI is cut down and no tools replace it (Q3d).**
- `schedules/run.rs:394-400`: the app-server is opened with only `codex_env`. No `ppm_sessions` / tabs / db config was ever added, and none is now. The shell's `ppm` now carries the chat token.
- What a scheduled Codex prompt did through `ppm` is now 403: `chat send/create`, `notify`, `projects`, `git`, `ext run`, `config`, `schedule run-now`. It has no `send_to_session`, `ext_run` or `git_worktree` to switch to.
- Scheduled Claude (through the socket) and Antigravity (`providers.rs:463-490`) do get `ppm-sessions`.
- Fix (pick one):
  - Attach `specs::mcp::Access::new_scoped(...).sessions_config()` (header form) for project schedules, as the Antigravity driver does.
  - Or record this as an accepted loss in the changelog and the deviation notes.

### Medium
**M1. `git_worktree add`, `design_create` and `session_stop/delete` run with no prompt in every mode, Plan and Default included.**
- `chat/allowed_tools.rs` pre-approves all 7 tools.
- `git_worktree_tools.rs` runs list/add directly, and `ask_first` is skipped for them.
- Before, `ppm git worktree add` / `ppm design create` went through the Bash permission: denied in Plan, asked in Default.
- Now a Plan-mode chat can create a worktree (a new branch and folder, anywhere `resolve()` lands, absolute paths included) or design files.
- Fix: in Plan mode, refuse the write actions. Outside Bypass, consider `ask_first` for `add` and `design_create`.

**M2. `/api/cli/hello` and the allowlisted read routes are fine, but the feature-hint claim is false.**
- `collab/feature-hints.json:88` says "a chat that reaches for the command is refused with the tool's name".
- `ppm ext list` hits the generic 403 from `chat_cli_token_routes.rs:66-70` ("Use the PPM tool for it instead"), which names no tool. `cli/slice_d/ext.rs` is untouched.
- Fix: map route prefix to tool name in `admit`'s message (`/api/extensions` → `ext_list/ext_run/ext_install`, `/git/worktree` → `git_worktree`, `/designs` → `design_create`, `DELETE …/chat/sessions/{id}` → `session_delete`). Or drop the claim.

**M3. Instructions that still send a chat to a command that now 403s (Q2):**

| Where | Says | Should say |
|---|---|---|
| `machine_guard/mod.rs:219` (every chat's memory-guard refusal) | "A chat may raise ai.memory_block_free_gb with `ppm config set`" | Allowlist `PUT /api/settings/config-key` for that key only (raising only is already enforced at `basic/settings_config.rs:610`), or drop the sentence and point at memory_wait / the Assistant card |
| `assets/skills/ppm/SKILL.md:40,43` | "List projects → `ppm projects list`", "Git status → `ppm git status -p`" with no in-chat caveat | Add "(terminal only; in a chat use projects/git tools or plain `git`)" |
| `assets/skills/ppm/SKILL.md:67,79,81,88` | `ppm config set`, `ppm init`, `ppm ext list` | Mark as user-terminal only, or point at `ext_list` |
| `assets/skills/ppm/references/common-tasks.md:135-138` | `ppm chat create` + `ppm chat send` workflow, no chat caveat | Add "inside a PPM chat: create_session / send_to_session" |
| `assistant/settings_refused.rs:74` | user can change the port "with `ppm config set port`" | Fine (user's terminal); add "at their own terminal" |
| `docs/known-gotchas.md:56` | AI chat may raise the floor through `ppm config set` | Update to match M3 row 1 |
| User auto-memory `feedback_stop-test-chats-via-ppm-not-pid.md` (outside the repo) | `ppm chat stop/delete` for test chats | `session_stop` / `session_delete` (only for chats the caller opened). Chats opened some other way cannot be stopped from a chat |

No stale `ppm chat send|resume|stop|delete|token|init|ext run/install|git worktree|design create` instruction found in `collab/tools.json`, `create.rs` (fixed), the Assistant `instructions/*.md` (fixed) or `cli_reference.rs` (fixed).

**M4. Scheduled Codex in Bypass: the user's MCP tools may now be declined (Q3b, partly speculative).**
- With the guard on, Bypass schedules now run with `approvalPolicy: "untrusted"` (`codex_guard.rs:22-24`, `run.rs:365-373`). `plan_prompts` is skipped in `guard_only`.
- But `run.rs:495-503` still declines every `mcpServer/elicitation/request` that carries a Codex approval kind.
- If Codex elicits approval for a destructive-annotated MCP tool under `untrusted` (which `never` suppressed), that call is now declined where it used to run.
- The interactive chat sends such calls to the normal pipeline instead (`socket.rs:10837`, which skips `Mcp` answers).
- Fix: in `guard_only`, answer MCP approvals with `approval.response(true,false)`. Add a fake-Codex test that elicits under `untrusted`.

### Low
- **L1.** `admit` checks only the project. Any chat token reads the file-changes turns, diff and list of every chat in the same project (`chat_cli_token_routes.rs:18-22`; ownership is by project in `basic/file_changes.rs:131-134`). `/api/logs/issues` is global. These are reads the shell can mostly do itself. Note it in the module doc, or check `Caller.session` against `{id}` and its spawn chain.
- **L2.** `tab_tools/terminal.rs:636`: `run_in_terminal` from a chat with no project opens a terminal with `PPM_AI_CHAT=1` and no token, so the `ppm` typed there uses the main token. The user must press Enter, so the exposure is low. H1's fix would refuse instead.
- **L3.** Cursor still gets a narrow MCP token in its environment (`specs/mcp.rs:147-152` `PPM_SPEC_TOKEN`, used by `ppm spec call`, `shared_context/entries.rs:516`). This is by design, but it contradicts "narrow MCP tokens kept out of shells". Document it.
- **L4.** The MCP config file is on disk while a Claude CLI starts (`mcp_handoff.rs:79-87`), under `<PPM dir>/claude-cli-mcp/cli-*/mcp.json`. Any other chat's shell (same OS user) can poll that folder and catch the tokens of a CLI that is starting, the Assistant's included. On Windows the folder ACL is the PPM dir's. This is narrower than before, not closed. A pipe or `--mcp-config -` from stdin would close it if Claude supports that.
- **L5.** With auth disabled, a chat shell that sends no `Authorization` header still passes `protect` for every route (`api.rs:113-115`). This behaviour existed before, but the module doc says the chat token "reaches its few routes … whether or not authentication is switched on". That holds only when the token is sent.
- **L6.** `ext_run` in Assistant Full mode judges the text `ppm ext run {command}` without its args (`ext_tools.rs:107`). Rules keyed on args never match.

## Verified OK (Q1/Q4)
- **Protect:** `api.rs:101-115`. The chat token is tried only after the main token, tickets and stream tokens fail. A refusal returns at once, `Caller` is inserted, and the token never becomes the user.
- **Sockets:** `ws_authorized` / `ws_token_ok` (`api.rs:513-520`) compare the main token only, so no socket accepts a chat token.
- **Hello:** with `chat=` (`ops/cli_hello.rs:201-215`) the server signs with that chat's token or answers 403. It never signs with the main token. The CLI refuses an unproven server for a chat (`discovery.rs:218-222`) and never probes the config port when `config_port==0`.
- **CLI fallbacks:** `verified()` turns `Discovery::None` into a refusal for a chat (`client.rs:356-358`), and `api_download` does the same (`project_ctx.rs:624-626`). So `oneshot_api` (the direct path) is unreachable with a chat token. The CLI still opens the live DB in-process for `ppm db` reads (`cli/slice_c/db/data.rs:158`, `database/cli_access.rs:73`). This does not read `auth` and existed before.
- **Env stripping:**
  - terminals (`terminal/mod.rs` `shell_env`)
  - Runs (test at `terminal/run.rs:552`)
  - schedule scripts (`schedules/script/process.rs` `WITHHELD_ENV`: the user's credential is kept)
  - extension host (`extensions/host.rs`, `vscode_api.rs`)
  - Claude (`claude.rs:497`, `claude_env.rs:62`)
  - Codex (`codex.rs` `app_server_command`)
  - Antigravity (test at `connection.rs:834`)
- **MCP files:**
  - Written just before spawn and removed after `initialize`, or on any `?` error (guard drop): turn `socket.rs:7425/7458`, mid-turn respawn `7809/7820`, spare `claude_spare.rs:423/436`.
  - A reused or parked CLI writes nothing. The SDK host moves the file to `claude-mcp-config/` and deletes it on init (`scripts/sdk-host/queries.ts:93-107,333`).
- **Session tools:** `session_stop` / `session_delete` only work on chats below the caller in the `chat_spawns` chain (`collab/session_control_tools.rs:53-60`). The Assistant is refused (`:68`). A chat token cannot call them at all, because they sit behind the sessions MCP token.
- **Revoke on delete:** covers provider aliases (`basic/sessions.rs:555-583` expands `PROVIDER_ID_MAPS`), so Antigravity's rekeyed token is revoked too.
- **Q3a, schedule commands:**
  - Scheduled Codex/Antigravity in Bypass now refuse only what the machine guard refuses (live-DB access, native ppm-server build on this machine, `ppm token/init`, memory-guard tampering). Commands that ran before and fall under those rules are now refused on purpose.
  - Approval answers are synchronous, so no run waits for a card.
  - The heavy-job queue applies to chats only, not schedules. That is unchanged.
- **Q3 script runs:** they keep the user's credential. Both marks are withheld (`process.rs:68-83`, test at `:439`).

## Speculative (unverified)
- **S1.** Q3c: `ext_run` / `git_worktree remove|tag` in a Bypass Antigravity schedule. `ask_first` uses `permission_mode::target_mode` (`chat/permission_mode.rs:183-202`). `drive_antigravity` runs outside the socket, so `live_mode` may be unset and it falls back to the stored or default mode. If that is not Bypass, the card is refused ("a turn nobody started"), where `ppm ext run` used to run. Check with a schedule whose project default is not Bypass.
- **S2.** Whether Codex or Antigravity persist thread or session MCP config (headers) anywhere a shell can read: Codex debug logs, an Antigravity brain dir. The HIEN-PC run checked Codex rollouts only (0 "Bearer").
- **S3.** Codex under `untrusted` may send approval methods outside `is_call_approval` (e.g. network or permissions). They get `-32601`. Check how Codex treats that.

## Recommended order
1. H1 (one-line fail-closed in `credential_for` plus a guard regex), which also covers H2's providers and L2.
2. H2: open a token for Cursor and for folder schedules.
3. H3 decision: attach `ppm_sessions` to scheduled Codex, or accept and document the loss.
4. M3 text fixes (memory-guard refusal first: every chat sees it).
5. M1 Plan-mode gating; M4 schedule elicitation in `guard_only`.

## Unresolved questions
- Is cutting scheduled Codex down to 4 routes (H3) accepted?
- Should `ai.memory_block_free_gb` raising stay reachable from a chat, as the refusal text promises?
- Cursor: in scope for this part, or deferred?
