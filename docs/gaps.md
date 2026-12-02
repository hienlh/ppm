# Feature Gaps & Stub Audit (`ppm-rs` vs TypeScript `b22b8718`)

Audited on `main@94ebcf09` against read-only TypeScript reference `~/Projects/ppm` at `b22b8718`.

Sources combined:
1. String-literal stub grep: `git grep -n -i "not available\|NOT_IMPLEMENTED\|unimplemented\|todo!" -- ppm-server/src` plus `"unavailable in this build"`.
2. Doc-comment gap grep: `git grep -n -i "in this build\|not ported\|not in rust\|Gap:\|Gaps against\|does not have yet" -- ppm-server/src`.

Each item was checked against live production wiring on `main@94ebcf09` to separate **real active gaps** from **stale comments** left behind before cards, vault, trace, tasks (`ppm/14`), and W2 landed.

---

## 1. Active Non-Telegram Gaps

| Rust file:line | Still true? | TS counterpart (`b22b8718`) | What TS does | Rough size | `deviations.md` row? |
|---|---|---|---|---|---|
| `git/message.rs:56` | **Yes** (Step 2 #1) | `src/services/git-commit-message.service.ts:52-64` | Drafts staged-diff commit messages with Codex `completeOnce` when `default_provider == "codex"`; Rust unconditionally returns 502 `"Codex is not available right now"`. | Small (~100–150 lines) | No |
| `schedules/script/ctx.rs:186,191` | **Yes** (Step 2 #2) | `src/services/schedule-script/ctx-ask.ts:36-56` | Maps every non-`mock` schedule to `"claude"` so Codex script schedules still run `ctx.ai.ask` via Claude, passes `effort`, and returns `costUsd`; Rust rejects `provider != "claude"`, drops `effort`, and returns `costUsd: 0`. | Trivial–small (~50–100 lines) | No |
| `schedules/run.rs:173` | **Yes** (Step 2 #3) | `src/services/scheduler-runner.ts:36-75` | Runs prompt schedules through any configured provider (Claude, Codex, etc.); Rust rejects `provider_id != "claude"` (`"Provider {} is unavailable for schedules in this build"`). | Small–medium (~150–200 lines) | No |
| `collab/create.rs:304` | **Yes** (Step 2 #4) | `src/services/session-collab/collab-create.ts:60-70,120-165` | Supports `create_session { design: "<slug>" }`: validates slug exists in `designs/`, rejects `design` with `role`/`manager`, binds `session_designs`, and starts a Design chat; Rust returns `"Design session creation is unavailable in this build."`. | Small (~80–120 lines) | No |
| `basic/appearance.rs:309,313,332` | **Yes** (deferred) | `src/services/theme-import/{import-service,fetch-url,unzip-vsix}.ts` (328 lines) | Imports VS Code themes from `source: "url"` and `"vsix"` via SSRF-safe HTTPS fetch + bounded zip extraction; Rust rejects both after DNS check. | Small–medium (~330 lines TS) | **Yes** (`docs/deviations.md:47`, Themes) |
| `assistant/full_mode.rs:12-14` & `assistant/git_tools.rs:289` | **Yes (security gap for `git_sync` push)** | `src/services/assistant/assistant-full-mode.ts:79-105` | `hardLimitReason` forces an approval card even in Full mode for `git_sync { action: "push" }` (`"a push sends commits off this machine"`), plus DB writes, DB writable-connection edits, private folders, and `ext:` UI commands. On `main`, `tunnel_tools.rs` and `hub_tools.rs` pass `always_ask`, **but `git_tools.rs:289` passes `always_ask: None` for `git_sync`**, letting Full mode auto-approve pushes. The other 4 hard-limit tools (`db_query`, `db_connection_save`, `ui_run_command`, private-folder checks) are not yet on `/api/assistant-mcp`. | Trivial for `git_sync` push (~15 lines + test); larger for missing Assistant MCP tool families | No |
| `assistant/schedule_tools.rs:10-12,56,653,724,781` | **Yes** | `src/services/schedule-proposals/*.ts` (5 files, 585 lines) + `assistant-schedule-write-tools.ts` (221 lines) | Supports `schedule_propose_script`, editing/running script schedules with stored script shown on the approval card, and pausing without a card in clean (trusted) turns; Rust omits `schedule_propose_script`, restricts script schedules to pause/rename only, and always asks on pause. | Medium (~600–800 lines TS) | No (noted in `docs/p8-assistant-families.md`) |
| `assistant/card_followup.rs:12,51` | **Partial** (`CardFollowUp.reply` only; vault scrubber is fixed) | `src/services/assistant-cards/card-reply-followup.ts` (145 lines) | Stores a plain-text preview of the user's own reply (`followUp.reply`) on the card for folded display; Rust clears `reply: None` before storing. | Trivial (~20 lines) | No |

---

## 2. Active Telegram Gaps (Deferred Until After W1 Lands)

| Rust file:line | Still true? | TS counterpart (`b22b8718`) | What TS does | Rough size | `deviations.md` row? |
|---|---|---|---|---|---|
| `assistant/telegram/commands.rs:127` | **Yes** | `src/services/assistant-telegram/assistant-telegram-team*.ts` (4 files, 554 lines) | `/team` interactive deck over org/managers with pagination and callbacks; Rust always answers `"The team view is not available here."`. | Medium (~550 lines TS) | No |
| `assistant/telegram/commands.rs:128` | **Yes** | `src/services/assistant-telegram/assistant-telegram-cards-desk*.ts` (4 files, 942 lines) | `/cards` pinned Card Desk showing open waiting cards with quick-jump/reply actions; Rust always answers `"The card list is not available here."`. | Medium–large (~940 lines TS + bridge hooks) | No |
| `assistant/telegram/approval_cards.rs:16-17` | **Yes** | `src/services/assistant-telegram/assistant-telegram-cards.ts` (662 lines) + `-card-reminders.ts` (248 lines) | Adds "Open in PPM" link button, updates pinned Card Desk, and schedules silent-send reminders when user is at PPM; Rust omits all three on approval/question cards. | Medium (~300–400 lines) | No |
| `assistant/telegram/card_followups.rs:17` | **Partial** (`primeTelegramPathLinks` only; `threaded_in` is fixed) | `src/services/assistant-telegram/assistant-telegram-card-followups.ts` (171 lines) | Primes clickable path links (`primeTelegramPathLinks`) in follow-up messages; Rust skips path-link priming. | Small (~50–80 lines) | No |
| `assistant/telegram/card_relay.rs:6-9,183-184,209,244,425` | **Partial** (pictures/files, chat links, and reply threading are fixed) | `src/services/assistant-telegram/assistant-telegram-manager-cards.ts` (456 lines) + `-card-reminders.ts` (248 lines) + `-db-notices.ts` (325 lines) | Still missing in `card_relay.rs`: relaying `approval`/`question` cards through live `ApprovalCards`, pinned Card Desk sync, silent-send decision reminders, threading under a replaced card, DB/waiting notices (`assistant-telegram-db-notices.ts`), and `Approve`/`Revert` buttons for rules-change cards (`:209` skips `Op::Approve \| Op::Revert`). | Large (~700–1,000 lines total across pieces) | No |
| `assistant/telegram/card_replies.rs:11-12` | **Partial** (follow-up tracker is fixed) | `src/services/assistant-telegram/assistant-telegram-card-replies.ts` (225 lines) | Still missing: `Approve`/`Revert` button actions on rules-change cards and grouping a multi-photo album into a single card reply. | Small–medium (~150–200 lines) | No |
| `assistant/telegram/connect.rs:8-9` | **Yes** | `src/services/telegram-connect.service.ts` (278 lines) | Shares one `getUpdates` poller per bot token across notification links and the Assistant bridge; Rust only coordinates bridge vs `connect.rs`, so a bot shared with legacy notifications would hit Telegram 409. | Small (~80 lines) | No |
| `assistant/telegram/turn_renderer.rs:8` | **Yes** | `src/services/assistant-telegram/assistant-telegram-turn-renderer.ts` (242 lines) | Sends Assistant turn updates silently (`disable_notification`) when "quiet while at PPM" is active and the user is at PPM (`in_ppm_flag` already exists in `bridge.rs:239`, just not passed into `Mirror`/`TurnRenderer`). | Trivial (~20–30 lines) | No |
| `assistant/telegram/voice_live.rs:7-9` | **Yes** | `src/services/voice-message/{voice-cleanup,voice-haiku,voice-auto-vocabulary*,voice-learn*,voice-chat-learning}.ts` (~1,150 lines) + `whisper-gpu-*.ts` (316 lines) | Haiku transcript clean-up (Rust downgrades `"haiku"` to hints with `cleanup_skipped`), project auto-vocabulary extraction, self-learning from user edits (`learn` is no-op), and Whisper GPU preference / CPU retry. | Large (~1,000–1,400 lines TS) | No |

---

## 3. Stale Doc Comments (Already Wired/Fixed on `main@94ebcf09`)

These comments were written before vault, trace, cards, tasks (`ppm/14`), or W2 landed and are now outdated:

| Rust file:line | What the comment claims is missing | Actual state on `main@94ebcf09` |
|---|---|---|
| `assistant/card_followup.rs:11` | "the vault scrubber (`scrub` is the identity until the vault exists)" | **Fixed:** `LiveCards::scrub` (`card_followup.rs:166-168`) calls `self.0.vault.scrubber.scrub(text, None)`. (Only `CardFollowUp.reply` preview at `:12` remains.) |
| `assistant/restart_news.rs:11-13` | "reading which chats a restart cut off (`interrupted-chats.ts`) and whose background work it stopped (`background-work-chats.ts`) ... answers nothing until the trace lands" | **Fixed:** `assistant/restart_scan.rs` is implemented and wired into `assistant/startup.rs:675-687` (`restart_scan::scan` + `restart_scan::still_cut_off`). |
| `assistant/telegram/card_followups.rs:15-16` | "`threaded_in` answers false until `AssistantTelegramManagerCards` exists" | **Fixed:** `bridge.rs:331-333` wires `threaded_in` to `Relay::threaded_in(card, chat)`. |
| `assistant/telegram/card_relay.rs:6-8` | "a card's pictures and files, the link to its chat, ... threading a card under the user's reply" | **Fixed:** `card_relay.rs:349` uploads files, `bridge.rs:263` wires `chat_link`, and `bridge.rs:278` + `card_relay.rs:165-181` thread answer cards under the user's reply. |
| `assistant/telegram/card_replies.rs:12` | "the manager's answer coming back under the card (the follow-up tracker)" | **Fixed:** `bridge.rs:335-336` attaches `CardFollowups` and starts `card_followup`. |
| `assistant/telegram/inbound.rs:10-11` | "Rust has no cards or tasks services yet: replies to cards, task words, ... and a voice message that answers a card or a task" | **Fixed:** `bridge.rs:158-191` wires `TasksBridge` and `CardReplies(LiveActions)`, and `inbound.rs:296-340` routes voice messages to approvals, cards, and tasks. (Only Card Desk remains.) |
| `assistant/full_mode.rs:12-13` | "public links, port forwards ... tools this build does not have yet" | **Fixed for tunnels:** `tunnel_tools.rs:250-254` wires `always_ask` for `public_link_set(true)` and non-Tailscale `port_forward_start`. (Still true for `git_sync` push and unported Assistant MCP tools.) |

---

## 4. Verified Parity Sites from String-Literal Audit (`(a) parity`)

Every remaining hit from `git grep -n -i "not available\|NOT_IMPLEMENTED\|unimplemented\|todo!" -- ppm-server/src` matches TS behavior under the same runtime/settings condition:

| Rust file:line | TS counterpart (`b22b8718`) | Reason it is `(a) parity` |
|---|---|---|
| `antigravity/usage.rs:249` | `src/providers/antigravity/antigravity-usage.ts:247` | Exact runtime error when Antigravity LS is unreachable. |
| `assistant/card_actions.rs:351` (`:144` doc) | `src/services/assistant-cards/assistant-card-actions.ts:83` | Exact 503 guard when chat control is absent; live server installs it at `main.rs:314`. |
| `assistant/open_tab_target.rs:219` (test) & `database/assistant_proof/connections.rs:81` | `src/services/assistant-mcp/assistant-db-tools.ts:63` | Exact refusal when per-connection `ai_access == 0`. |
| `assistant/report_tools.rs:64` | `src/services/assistant-cards/manager-report-tool.ts:123` | Exact refusal when Settings → Tools → Cards withdrawal is off. |
| `assistant/system_tools.rs:1442` | `src/services/assistant-mcp/assistant-system-resources-tool.ts:127` | Exact `win32` `lowMemoryEvents` string. |
| `assistant/telegram/card_replies.rs:76` | `src/services/assistant-telegram/assistant-telegram-card-replies.ts` | Null-object `NoActions` fallback for tests; `bridge.rs:189` wires `LiveActions`. |
| `assistant/telegram/client.rs:46,50` | `src/services/assistant-telegram/assistant-telegram-client.ts` | Trait defaults for test mocks; live `Curl` overrides both at `:73,:77`. |
| `assistant/telegram/commands.rs:124` | `src/services/assistant-telegram/assistant-telegram-commands.ts:129` | Exact fallback; `bridge.rs:173` / `inbound.rs:722` wire `ctx.tasks` (`ppm/14`). |
| `assistant/watch.rs:30` & `assistant/watch_tools.rs:59,124,137` | `src/services/assistant-watch/assistant-watch.service.ts:87` & `assistant-watch-tools.ts:71` | Exact guard when watch service is unstarted; `main.rs:330` starts it. |
| `database/mcp/mod.rs:281` | `src/services/db-ai-tools/db-ai-connections.ts:44` | Exact refusal when `ai_access == 0`. |
| `files/media.rs:146` | `src/server/helpers/media-route-handlers.ts:73` & `transcode-stream.ts:45,99` | Real transcoding runs at `:150-294`; 501 matches TS verbatim when ffmpeg/H.264 encoder is absent. |
| `notifications/http.rs:116` | Bun `fetch()` in push/ntfy/telegram | Runtime spawn error if host lacks `curl` binary (transport detail, not an unimplemented feature). |
| `remote_desktop/backend.rs:831,890,922,946` | `src/services/remote-desktop/remote-desktop-x11.ts:206` | Runtime `dlopen("libX11.so.6")` failure guard on Linux hosts without X11. |
| `specs/mcp.rs:275` & `tasks/mcp_create.rs:167` | `src/services/ppm-tasks/tools/ppm-task-tool-caller.ts:98` | Exact refusal for design and extension-bound chats. |
