# Feature Gaps & Stub Audit (`ppm-rs` vs TypeScript `b22b8718`)

Audited on `main@94ebcf09`, refreshed against `main@a8910735`, and re-audited completely on `main@103e0a4f` (final pre-test gap sweep, updated for `p15-tg-cards-rest`) against read-only TypeScript reference `~/Projects/ppm` at `b22b8718`.

Sources combined:
1. Full stub-marker grep across `ppm-server/src` and `ppm-walk/src`: `NOT_IMPLEMENTED`, `not available`, `not in this build` / `unavailable in this build`, `not supported`, `todo!`, `unimplemented!`, `TODO`/`FIXME`, `not ported`, `not yet`.
2. Complete route inventory diff: all 763 TS HTTP routes (`src/server/index.ts` + `src/server/routes/**`) and all 10 WebSocket paths against `ppm-server/src`.
3. Complete 7-endpoint MCP `tools/list` diff (`ppm-design`, `ppm-tabs`, `ppm-db`, `ppm-specs`, `ppm-sessions`, `ppm-assistant`, `ext-mcp`).

---

## 1. Coverage Snapshot (`main@103e0a4f`)

- **HTTP routes**: **763/763** TS routes accounted for in Rust (**0 missing**; all 6 `bootstrap/routes.json` entries are `"deferred": true` so 0 bootstrap stubs remain active).
- **WebSocket paths**: **10/10** match (**0 missing**: `/ws/health`, `/ws/global`, `/ws/extensions`, `/ws/remote-desktop`, `/ws/web-browser`, `/ws/android`, `/ws/project/{project}/{terminal,chat,group}/{id}`, `/ws/project/{name}/lsp`).
- **MCP `tools/list`**:
  - `ppm-design`: **1/1** (0 missing)
  - `ppm-tabs`: **26/26** (0 missing)
  - `ppm-db`: **3/3** (0 missing)
  - `ppm-specs`: **10/10** (0 missing)
  - `ext-mcp`: dynamic toolset proxy (0 missing)
  - `ppm-assistant`: **64/75** on `main@103e0a4f` (remaining 11 are in flight: 5 DB tools + 6 UI tools)
  - `ppm-sessions`: **15/32** (17 missing tools tracked below)

---

## 2. Active Gaps & Assigned Slices (`main@103e0a4f`)

| Gap | Rust file:line | TS counterpart (`b22b8718`) | Status / rough size | `deviations.md` row? |
|---|---|---|---|---|
| Prompt schedule runner non-Claude/Codex providers (`mock`, `cursor`, `antigravity`) | `schedules/run.rs:270` | `src/services/scheduler-runner.ts:17,24,50` | Active on `p15-final-gaps` (Small) | No |
| `ppm-sessions` MCP `design_screenshot` (1 tool; `design_shots.rs` serves stored PNGs only) | `collab/tools.json`, `specs/mcp.rs:195-305`, `design_shots.rs` | `src/services/session-collab/collab-design-shot.ts` (86L) + `src/services/design/shots/{design-shots.service,headless-browser}.ts` (527L) | Active on `p15-final-gaps` (Small–medium) | No |
| `ppm-sessions` MCP `org_rules_propose` & `org_member_update` (2 tools) | `collab/tools.json`, `specs/mcp.rs:195-305` | `src/services/session-collab/collab-org-*.ts` (380L) + `org-agent-cards.ts` (81L) + `org-rules-propose.ts` (252L) | Active on `p15-final-gaps` (Medium) | No |
| `ppm-sessions` MCP 5 `manager_spec_*` tools (`status`, `review`, `task`, `run`, `setup`) | `collab/tools.json`, `specs/mcp.rs:195-305` | `src/services/manager-approvals/*.ts` (1,008L) | Assigned separately (Medium–large) | No |
| `ppm-sessions` MCP 9 remaining `ppm_task_*` tools (`list`, `get`, `project`, `update`, `close`, `reorder`, `undo`, `project_update`, `notify_manager`) | `collab/tools.json`, `specs/mcp.rs:245,301`, `tasks/mcp_create.rs` | `src/services/ppm-tasks/tools/*.ts` (1,232L) | Assigned separately (Medium–large) | No |
| `ppm-assistant` MCP 5 DB tools (`db_list_connections`, `db_query`, `db_connection_{save,delete,test}`) + 6 UI tools (`ui_close_tab`, `ui_reveal_path`, `ui_open_file_browser`, `ui_read_tab`, `ui_list_commands`, `ui_run_command`) | `assistant/mcp.rs`, `assistant/full_mode.rs` | `src/services/assistant-mcp/assistant-{db,ui}-*.ts` | In flight (`p15-assistant-db`, `p15-assistant-ui`) | No |
| Allowed-tools | `chat/` | `src/providers/` | In flight (`p8-allowed-tools`; `p15-tg-cards-rest` closed below) | No |
| Remote Desktop live capture & input on macOS (`avfoundation`/`CGEvent`) and Windows (`gdigrab`/`SendInput`/helper) | `remote_desktop/session.rs:281-303`, `host.rs:996-1000`, `backend.rs:1948-1985` | `src/services/remote-desktop/remote-desktop-{capture-input,input-darwin,input-win32,displays-win32}.ts`, `win32-helper/` | Deferred platform-driver slice (Large) | **Yes** (`docs/deviations.md`, macOS & Windows rows) |

---

## 3. Recently Closed on `main` (Since `a8910735`)

- **Theme import (`source: "url"` & `"vsix"`)**: ported in `basic/appearance.rs` + `basic/theme_import.rs` (SSRF-safe HTTPS fetch + bounded VSIX extraction).
- **Telegram Assistant parity**: `/team` deck (`assistant/telegram/team.rs`), silent-send card reminders (`card_reminders.rs`), DB/waiting notices (`db_notices.rs`), quiet-while-at-PPM turn silencing (`bridge.rs` → `mirror.rs`/`turn_renderer.rs`), follow-up path-link priming (`card_followups.rs` + `path_links.rs`), multi-photo card-reply album grouping (`inbound.rs`), rules-change `Approve`/`Revert` actions (`card_relay.rs`, `card_replies.rs`), shared per-bot `getUpdates` connect coordinator (`notifications/connect.rs`, `assistant/telegram/connect.rs`), and `p15-tg-cards-rest` (`Relay::overdue`, `superseded_thread`, idempotent `assistant_cards.outbound_error` persistence & import, and `send_pointer` fallback on dropped threaded reply cards; paired in `p8-telegram-cards-rest`).
- **Voice pipeline (8a/8b/8c)**. Closed across `speech/{voice,voice_hints,voice_understood,voice_chat_learning,gpu}.rs`, `voice_settings.rs`, `basic/chat_misc.rs`, `tab_tools/turn_admission.rs`, `assistant/chat_control.rs`, and `assistant/telegram/voice_live.rs`: Haiku clean-up & edit learning, auto-vocabulary, Whisper GPU preference/CPU retry, web card voice receipt HMAC verification, atomic Telegram enable persistence, `<ppm-voice-hints-v1>` encode/decode/attachment/stripping, and chat self-learning from `"Hiểu là: ..."` lines (`p8-voice-parity` Scenarios A–D).
- **Assistant settings install tools**: `settings_install` & `settings_install_status` (`assistant/settings_install_tools.rs`, merged at `103e0a4f`).
- **Schedule proposals & `p15-gaps`**: `schedules/proposals.rs`, 6 `session_schedule_*` tools, Codex `completeOnce` for commit messages, `ctx.ai.ask`, Codex prompt schedules, `create_session { design }`, and `card_followup.rs` plain-text preview.
- **Stale doc comments**: `assistant/restart_news.rs:11-12` updated to match live `assistant/restart_scan.rs` wiring in `assistant/startup.rs:676-688`, and `assistant/telegram/card_relay.rs` `outbound_error` comment updated.

---

## 4. Verified Parity Sites from Stub-Marker Audit

Every remaining `not available` / `not supported` / `NOT_IMPLEMENTED` hit in `ppm-server/src` matches TS behavior under the same runtime/platform/settings condition:

| Rust file:line | TS counterpart (`b22b8718`) | Reason it is parity |
|---|---|---|
| `android/h2_grpc.rs:107` | Android emulator local gRPC | Local emulator sends uncompressed gRPC frames; explicit frame-flag guard. |
| `antigravity/usage.rs:249` | `src/providers/antigravity/antigravity-usage.ts:247` | Exact runtime error when Antigravity LS is unreachable. |
| `assistant/card_actions.rs:144,352` | `src/services/assistant-cards/assistant-card-actions.ts:83` | Exact 503 guard when chat control is absent; live server installs it in `main.rs`. |
| `assistant/git_history_tools.rs:180` | `src/services/assistant-mcp/assistant-git-history-plan.ts:119` | Exact refusal for merge-commit cherry-pick/revert. |
| `assistant/open_tab_target.rs:219` & `database/assistant_proof/connections.rs:81` | `src/services/assistant-mcp/assistant-db-tools.ts:63` | Exact refusal when per-connection `ai_access == 0`. |
| `assistant/report_tools.rs:64` | `src/services/assistant-cards/manager-report-tool.ts:123` | Exact refusal when Settings → Tools → Cards withdrawal is off. |
| `assistant/system_tools.rs:1442` | `src/services/assistant-mcp/assistant-system-resources-tool.ts:127` | Exact `win32` `lowMemoryEvents` string. |
| `assistant/telegram/card_replies.rs:68,71,85` | `src/services/assistant-telegram/assistant-telegram-card-replies.ts` | Null-object `NoActions` test fallback; `bridge.rs:401` wires `LiveActions`. |
| `assistant/telegram/client.rs:46,50` | `src/services/assistant-telegram/assistant-telegram-client.ts` | Trait mock defaults; live `Curl` overrides both. |
| `assistant/telegram/commands.rs:138,142,150` | `src/services/assistant-telegram/assistant-telegram-commands.ts:129-133` | Exact fallbacks; `bridge.rs:383-385` wires `desk`, `tasks`, and `team`. |
| `assistant/telegram/photos.rs:81` | `src/services/assistant-telegram/assistant-telegram-photos.ts:68` | Exact unsupported image format refusal. |
| `assistant/telegram/team.rs:46` | `src/services/assistant-telegram/assistant-telegram-team.ts:36` | Exact message when agent org chart is off. |
| `assistant/watch.rs:37` & `watch_tools.rs:59,124,137` | `src/services/assistant-watch/assistant-watch{.service,-tools}.ts` | Exact guard when watch service is unstarted; live server starts it in `main.rs`. |
| `database/driver.rs:348,516` | PostgreSQL / MySQL drivers on Windows | Unix domain socket paths are not supported on Windows. |
| `database/mcp/mod.rs:281` | `src/services/db-ai-tools/db-ai-connections.ts:44` | Exact refusal when `ai_access == 0`. |
| `files/media.rs:146` | `src/server/helpers/media-route-handlers.ts:73` | Real transcoding runs at `:150-294`; 501 matches TS when ffmpeg/H.264 encoder is absent. |
| `notifications/http.rs:116` | Bun `fetch()` in push/ntfy/telegram | Runtime spawn error if host lacks `curl` binary. |
| `platform.rs:1810` | Node `process.kill` on Windows | POSIX-only signals are unsupported on Windows. |
| `remote_desktop/backend.rs:831,890,922,946` & `host.rs:617` | `remote-desktop-x11.ts:206`, `remote-desktop-audio.ts:96` | Runtime `libX11` load guard and non-Linux audio string parity. |
| `schedules/cron.rs:20,23` | `croner` 9 in TS | Explicitly rejects `+`/`W` to match TS `croner` 9 parsing. |
| `specs/mcp.rs:279` & `tasks/mcp_create.rs:167` | `src/services/ppm-tasks/tools/ppm-task-tool-caller.ts:98` | Exact refusal for design and extension-bound chats. |
