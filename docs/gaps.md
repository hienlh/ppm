# Feature Gaps & Stub Audit (`ppm-rs` vs TypeScript `d9655127`)

Re-audited on **2026-12-06**, `main@cbe3d025`, against the read-only TypeScript reference `~/Projects/ppm` at `d9655127` (spec ref in the PM's common constraints). The previous audit (`main@103e0a4f`, TS `b22b8718`, 2026-12-03) is superseded.

Method:
1. Stub-marker grep across `ppm-server/src`: `not available`, `Not in this build` / `unavailable in this build`, `not supported`, `NOT_IMPLEMENTED`, `todo!`, `unimplemented!`, `TODO`/`FIXME`, `not ported`, `not yet`, `deferred`.
2. The 03/12 gap list, item by item, against `main` (merge check of each branch plus a code read of each site).
3. MCP `tools/list`: every tool name from TS `sessionServerToolDefinitions()` (34), `ASSISTANT_TOOL_DEFINITIONS` (76) and `TAB_TOOLS_MCP_TOOL_DEFINITIONS` (22), dumped from the TS module and looked up in `ppm-server/src`.
4. HTTP routes added to TS between `b22b8718` and `d9655127` (`console-host`, `chat/sessions/:id/permission-mode`, `assistant/cards/:id/rules-change`, `upgrade/channel`, `approval-rules/hard-limits-in-bypass`, project mode/approval settings validation).
5. Server-side TS code that changed between `76b70b9d1` (the ref most Rust ports cite) and `d9655127`: three files.
6. A behaviour check of the subsystems the route/tool inventory cannot see (file-change capture, per-platform collectors, Remote Desktop drivers), and of the open rows of `docs/deviations.md`.

---

## 1. Coverage Snapshot (`main@cbe3d025`)

- **Stub markers**: no `todo!`, `unimplemented!`, `Not in this build` or `not ported` left in `ppm-server/src`. Every `not available` / `not supported` / `NOT_IMPLEMENTED` hit is a TS-exact refusal (§5) except the two macOS sites in §3.
- **HTTP routes**: the 763 routes of `b22b8718` stay covered (previous audit); every route TS added up to `d9655127` is present (`ops/console_host.rs`, `chat/mode_change.rs`, `assistant/cards.rs`, `ops/upgrade.rs`, `smart_approval/hard_limits_in_bypass.rs`, `smart_approval/project_settings.rs`).
- **WebSocket paths**: 10/10.
- **MCP tool names**: `ppm-sessions` 34/34, `ppm-assistant` 76/76, `ppm-tabs` 22/22 static (+ dynamic browser/journal/history tools), `ppm-db` 3/3, `ppm-specs` 10/10, `ppm-design` 1/1.

---

## 2. The 03/12 List

| Item | State on `main@cbe3d025` | Where |
|---|---|---|
| Telegram `/team`, `/cards`, approval cards, card relay, card replies, connect poller, turn renderer, live voice | Done | `assistant/telegram/{team,cards_desk,approval_cards,card_relay,card_replies,connect,turn_renderer,voice_live}.rs`, wired in `bridge.rs:380-400`; `notifications/connect.rs`. The `p15-tg-cards-rest` work landed patch-equivalent (`git cherry`: 17 of 19 commits; the 2 left are superseded cutover ops commits). |
| Codex commit message 502 | Done | `git/message.rs:115-134` (Codex `completeOnce` through `codex::extension_completion_with_cli`; 502 only on a real Codex failure, as TS) |
| Prompt schedules on other providers; `ctx.ai.ask` | Done | `schedules/run.rs:246-260` (`mock`, `cursor`, `antigravity`); `schedules/script/{ctx.rs,harness.js}` |
| Create a design session | Done | `collab/create.rs:85,271` (`create_session { design }`) |
| Theme import from URL / VSIX | Done | `basic/theme_import.rs`, `basic/appearance.rs` |
| `session_schedule_propose_script` | Done | `collab/schedules.rs:33`, `schedules/proposals.rs` |
| Card follow-up preview | Done | `assistant/card_followup.rs` |
| macOS: folder ZIP download 404 | Done | `a868a3cc` (stream ZIP from the open tempfile handle) |
| macOS: `git/repos` answers `/private/var` | Done | `8e1d9635` (keep the registered project path, confine by the canonical one) |
| `ppm-sessions` `design_screenshot`, org tools, `manager_spec_*`, `ppm_task_*`; Assistant DB/UI tools; Windows Remote Desktop capture/input | Done | merged (`p15-final-gaps`, `p15-org-tools`, `p15-manager-spec-tools`, `p15-ppm-task-tools`, `p15-assistant-db`, `p15-assistant-ui`, `p15-win-rd`, `p15-win-rd-input`) |

---

## 3. Open Gaps

| # | Gap | Rust | TS (`d9655127`) | Size | Plan |
|---|---|---|---|---|---|
| G1 | **Shell commands' file changes are not captured.** A file changed by a Bash / PowerShell command (`sed -i`, `git mv`, a generator, `rm`) never enters a chat's file-change list, so it cannot be reviewed, reverted or blamed. Only `Write`/`Edit`/`MultiEdit`/`NotebookEdit` are hooked. | `basic/file_changes/capture.rs:13-30` (hooks list), `:32-36` (`observe` ignores every other tool) | `src/services/session-file-baselines/shell-change-tracker.ts` (514 L: repo snapshot by `git status --porcelain=v2 -z` before the command, pre-images under a budget, settle after, `filesystemNow` ctime clock fix from `d9655127`), called from `claude-agent-sdk.ts:1675-1676` and `noteFileToolWrite` | Large (~600–800 L Rust + paired suite) | **Done** — `0abad62c` (`basic/file_changes/shell.rs`; paired suite `basic-provider-shell-capture`, SDK host off and on) |
| G2 | **macOS full metrics tier missing.** `?processes=1` on darwin has no collector: no process table, devices, sensors, GPU, Wi-Fi, per-process I/O/net. Only the light tier (`metrics.rs` `darwin_host`: CPU, memory, uptime, brand) is ported. | `metrics_full.rs:9-13` (Windows + Linux collectors only) | `src/services/system-metrics/*-darwin.ts` (22 files, ~4,000 L: `process-collector-darwin`, `device-collector-darwin`, `smc-darwin`, `ioreport-darwin`, `gpu-darwin`, `wifi-darwin`, …) | Large, needs the Mac | Separate chat (Mac over Tailscale) |
| G3 | **macOS process Details answer "PID n is no longer running" for a live process.** `supports_process_details("darwin")` is true, but `details_of` reads `/proc`, which macOS lacks — the exact trap TS documents in `system-metrics/CLAUDE.md`. | `basic/system_procs.rs:319,738` | `src/services/system-metrics/process-details-darwin.ts` (166 L, `ps` positional parse) | Small–medium (~200 L) |  **Fixed on `p15-gaps-2026-12` (`46dccc30`).** |
| G4 | **macOS Remote Desktop capture and input.** Capabilities, displays and TCC actions are ported; capture falls into `_ => "screen capture is not supported on this platform"`, and there is no `CGEvent` input. | `remote_desktop/session.rs:308` | `remote-desktop-capture-input.ts` (`avfoundation` by device name), `remote-desktop-input-darwin.ts` (200 L) | Medium (~400 L), needs the Mac | Separate chat (Mac) — `docs/deviations.md` row "Remote Desktop on macOS" |
| G7 | **Windows Remote Desktop headless helper not ported.** Capture, input and session rows are ported (Stage 2), but `reattach` and `display-on` always answer "The headless helper is not set up for this Windows user.", and nothing installs the helper. | `remote_desktop/host.rs` `run_host_action` | `src/services/remote-desktop/win32-helper/` (17 files, 1,850 L: install plan and script, helper service, virtual display driver catalog and lease, rescue) | Large, needs the Windows VM | **Fixed on `p33-win-rd-helper`** (ppm/33): `remote_desktop/win32_helper/`, rows wired into capabilities; VM end to end in `docs/design/g7-win-helper.md`. |
| G9 | **Codex patches get no "before".** A file a Codex `fileChange` item (apply_patch) changed has no baseline record and no history states, so it shows in a chat's review only through the git fallback, without blame or turn revert; nor is the patched path noted for the session's later shell brackets (`noteFileToolWrite`). | `chat/codex_events.rs:88` (the item is only turned into tool events) | `src/providers/codex-app-server/codex-file-baselines.ts` (59 L: add = none, delete = the item's old text, update = its unified diff run backwards over the file, via `reverse-unified-diff.ts`) | Small–medium (~200 L + paired suite) | **Fixed on `p32-codex-guard-baseline`** (`basic/file_changes/codex_patch.rs`, called on every `item/completed` ahead of the child-thread filter, as TS does). Paired suite `basic-provider-codex-patch-capture`; `reverse_unified_diff` checked against TS answers on 316 recorded cases. Also: the file-changes routes now resolve a Codex chat by its thread id (Rust keeps the chat under PPM's id and the client opens it under the thread's after `session_migrated`; TS has only the thread id), without which a revert of a patch answered 404. |
| G11 | **A chat's model and effort picks are not kept, and `ready`/`resync` go unanswered.** Rust answers none of `set_model`, `set_effort`, `ready`, `resync` on a live chat: the socket hands them to the chat's actor, which drops them, and nothing is stored or sent back. Each turn takes `msg.model`/`msg.effort` or the provider's defaults, and every greeting shows the provider's (or the Assistant's) defaults, never the chat's. What a user sees on live today: a pick in the composer works for the following messages of that tab, because the web sends `model`/`effort` with every message (`use-chat.ts` `turnSettings`). A kept Claude CLI started with the old model or effort is not reused (`claude_warm::mismatch_reason`), so the change lands at the next turn as in TS. But a reconnect's greeting puts the provider default back: the effort picker reverts at once (no pending guard in the web), and the model picker once the tab drops its unconfirmed pick (`pendingModelRef`, cleared on a session switch). After a reload both show the provider default, and the next message runs on it. A mid-turn frame gap (a tunnel dropping a frame) sends `resync`; TS answers with `session_state` and replays the turn's events (`sendTurnEvents`); Rust answers nothing, so the gap stays until the turn ends and history reloads. | `chat/socket.rs` live socket loop (`match v["type"]`, default arm forwards to the actor), `enrich_initial_state` (provider/Assistant defaults only); no per-chat model/effort table | `src/server/ws/chat.ts:4145` (`ready`/`resync`: `session_state` + `sendTurnEvents`), `:4230-4241` (a message's `model`/`effort` stored), `:4280` (`set_model`: `setSessionModel`, idle abort, `session_state`), `:4316` (`set_effort`: valid levels, `setSessionEffort`, idle abort, `session_state`), `:213-222` (`resolveSessionModel`/`resolveSessionEffort`), `:2048` (turn reads `getSessionEffort`); `db.service.ts` `session_metadata.model`/`effort` | Medium (~250 L + paired suite; import of `model`/`effort`) | Not started; found in ppm/30 (2026-12-06) |
| G5 | Assistant `settings_*` "elsewhere" list lacks `web-browser` (added in TS `d9655127`). | `assistant/settings_refused.rs:100-112` | `settings-catalog-refused.ts:72` | Tiny |  **Fixed on `p15-gaps-2026-12` (`266bb849`).** |
| G6 | `console-host` is not a reserved CLI name, so an extension may contribute a `ppm console-host` alias that shadows the built-in. | `cli/slice_d/ext_alias.rs:25-31` | `src/shared/cli-builtin-commands.ts:13` (added in `d9655127`) | Tiny |  **Fixed on `p15-gaps-2026-12` (`a231beb9`).** |
| G8 | **Codex daily guard is not applied.** Pacing a weekly-only plan to one fifth per weekday: no Rust path applies it, neither the chat selector nor the one-shot pick, so an account over its daily cap is still used and the "No Codex account is left under its daily guard or with quota" refusal never appears. `dailyGuardEnabled` is stored and edited only. | `accounts/codex_accounts.rs` (`select`, `select_one_shot`), `accounts.rs` (`codex_one_shot_pick`) | `src/shared/codex-daily-guard.ts` (`dailyGuardState`), `src/services/codex-account.service.ts` (`dailyGuardBlockedIds`, `resolveCodexAccountForSession`), `src/services/extension-ai/extension-ai-account.ts` (`pickCodex`) | Small–medium | **Fixed on `p32-codex-guard-baseline`.** Applied where TS applies it: the chat selector (`session_login`, TS `resolveCodexAccountForSession`) and the one-shot/extension pick (`codex_one_shot_pick`, TS `pickCodex`). `/api/codex-accounts/pick` and the refused-turn rotation (`select`) stay unguarded, as TS `pickCodexAccount` and `selectCodexAccount` are; `select` only gained `exclude`. The per-turn check (TS `dailyGuardError`) is **fixed on `p34-codex-guard-per-turn`**: a warm chat (where TS still holds its app-server) checks its own account before every turn and refuses the turn in the guard's words instead of moving to another account (`accounts::codex_turn_guard`, paired `p5-accounts` → `dailyGuardEveryTurn`). Usage reads now go through a 30 s per-account cache shared by connect, turn check and pickers, read side by side (TS keeps 5 min behind a poller Rust lacks). |
| G13 | **The Codex model list reads the machine's own login.** `/api/project/{name}/chat/providers/codex/models` opens an app-server on the ambient `~/.codex`, even with Codex accounts set up; TS lists models on the login a new chat would get (`codexLoginForListing`: ambient only with no account on, none while every account is signed out or held by its daily guard, else an account a chat could get). | `chat/codex_catalog.rs` (`model_rows` → `Client::open`) | `src/services/codex-account.service.ts` (`codexLoginForListing`), `src/providers/codex-app-server/codex-provider.ts:1686` | Small | Open. |

---

## 4. Stale Rows in `docs/deviations.md` (reworded on this branch)

Checked against the code; these rows described gaps that are closed:

- "File changes (7 routes) … 501": all 8 routes are implemented (`basic/file_changes.rs:34-40`, `chat/change_count.rs`), blame included (`file_changes/comparison.rs`). The remaining hole is G1.
- "Chat account, slash cache … Account binding refuses": binding is implemented (`basic/chat_misc.rs:212`, `accounts::bind`); the slash cache is a no-op because nothing is cached (TS-visible answer is the same).
- "Chat list … without collapsing `kind='edit'` branch trees": collapsed (`chat/branches.rs:177`, `chat/sessions.rs:606`).
- "Chat turns … search excludes Codex; fork … no extension-binding carry, no Codex at-message fork": search indexes Codex (`basic/chat_search.rs:29,216,240`), fork carries the binding and forks Codex (`basic/chat_fork.rs:97-129`).
- "Remote Desktop on Windows … Still deferred to Stages 2–3": `win32_capture.rs`, `win32_input.rs`, `win32_session*.rs`, `win32_integrity.rs` are on main (the headless helper is not: G7).

---

## 5. Verified Parity Sites from Stub-Marker Audit

Every remaining `not available` / `not supported` / `NOT_IMPLEMENTED` hit in `ppm-server/src` matches TS behavior under the same runtime/platform/settings condition:

| Rust file:line | TS counterpart (`b22b8718`) | Reason it is parity |
|---|---|---|
| `android/h2_grpc.rs:107` | Android emulator local gRPC | Local emulator sends uncompressed gRPC frames; explicit frame-flag guard. |
| `antigravity/usage.rs:263` | `src/providers/antigravity/antigravity-usage.ts:247` | Exact runtime error when Antigravity LS is unreachable. |
| `assistant/card_actions.rs:144,352` | `src/services/assistant-cards/assistant-card-actions.ts:83` | Exact 503 guard when chat control is absent; live server installs it in `main.rs`. |
| `assistant/git_history_tools.rs:180` | `src/services/assistant-mcp/assistant-git-history-plan.ts:119` | Exact refusal for merge-commit cherry-pick/revert. |
| `assistant/open_tab_target.rs:219` & `database/assistant_proof/connections.rs:81` | `src/services/assistant-mcp/assistant-db-tools.ts:63` | Exact refusal when per-connection `ai_access == 0`. |
| `assistant/report_tools.rs:64` | `src/services/assistant-cards/manager-report-tool.ts:123` | Exact refusal when Settings → Tools → Cards withdrawal is off. |
| `assistant/system_tools.rs:1920` | `src/services/assistant-mcp/assistant-system-resources-tool.ts:127` | Exact `win32` `lowMemoryEvents` string. |
| `assistant/telegram/card_replies.rs:69,72,86` | `src/services/assistant-telegram/assistant-telegram-card-replies.ts` | Null-object `NoActions` test fallback; `bridge.rs:401` wires `LiveActions`. |
| `assistant/telegram/client.rs:46,50` | `src/services/assistant-telegram/assistant-telegram-client.ts` | Trait mock defaults; live `Curl` overrides both. |
| `assistant/telegram/commands.rs:138,142,150` | `src/services/assistant-telegram/assistant-telegram-commands.ts:129-133` | Exact fallbacks; `bridge.rs:383-385` wires `desk`, `tasks`, and `team`. |
| `assistant/telegram/photos.rs:81` | `src/services/assistant-telegram/assistant-telegram-photos.ts:68` | Exact unsupported image format refusal. |
| `assistant/telegram/team.rs:46` | `src/services/assistant-telegram/assistant-telegram-team.ts:36` | Exact message when agent org chart is off. |
| `assistant/watch.rs:37` & `watch_tools.rs:59,124,137` | `src/services/assistant-watch/assistant-watch{.service,-tools}.ts` | Exact guard when watch service is unstarted; live server starts it in `main.rs`. |
| `database/driver.rs:348,516` | PostgreSQL / MySQL drivers on Windows | Unix domain socket paths are not supported on Windows. |
| `database/mcp/mod.rs:281` | `src/services/db-ai-tools/db-ai-connections.ts:44` | Exact refusal when `ai_access == 0`. |
| `files/media.rs:146` | `src/server/helpers/media-route-handlers.ts:73` | Real transcoding runs at `:150-294`; 501 matches TS when ffmpeg/H.264 encoder is absent. |
| `notifications/http.rs:122` | Bun `fetch()` in push/ntfy/telegram | Runtime spawn error if host lacks `curl` binary. |
| `platform.rs:1820` | Node `process.kill` on Windows | POSIX-only signals are unsupported on Windows. |
| `remote_desktop/backend.rs:892,951,983,1007` & `host.rs` | `remote-desktop-x11.ts:206`, `remote-desktop-audio.ts:96` | Runtime `libX11` load guard and non-Linux audio string parity. |
| `schedules/cron.rs:20,23` | `croner` 9 in TS | Explicitly rejects `+`/`W` to match TS `croner` 9 parsing. |
| `specs/mcp.rs:313` & `tasks/mcp_tools.rs:196` | `src/services/ppm-tasks/tools/ppm-task-tool-caller.ts:98` | Exact refusal for design and extension-bound chats. |
| `basic/system_procs.rs:333,782` (Windows) | `src/server/routes/resources.ts:155` | Exact 501 when `supportsProcessDetails()` is false (Windows). macOS is **not** parity, see §3. |
| `cli/slice_c/console_host.rs:129` | `src/cli/commands/console-host-cmd.ts:17` | Exact text for a host without the Console Host service. |
| `ops/console_host.rs:239` | `src/server/routes/console-host.ts:83` | Exact 403 refusal from an AI chat. |
| `assistant/db_tools.rs:193`, `db_connection_tools.rs:218`, `database/assistant_exec.rs:209`, `cli/slice_c/db/{conn,data}.rs` | `src/services/assistant-mcp/assistant-db-tools.ts`, `src/cli/commands/db-*.ts` | Exact refusal / note for a connection with `ai_access == 0`. |
| `supervisor/autostart.rs:714,951` | `src/services/autostart-register.ts` | Fallback message when `launchctl` / `schtasks` print nothing. |
| `remote_desktop/session.rs:290` (Linux, no session) | `remote-desktop-capture-input.ts` | Same refusal with no X11/Wayland session. The `_ =>` arm at `:308` is reached on macOS: see §3. |
