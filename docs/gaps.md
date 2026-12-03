# Feature Gaps & Stub Audit (`ppm-rs` vs TypeScript `b22b8718`)

Audited on `main@94ebcf09`, refreshed against `main@a8910735` (after W1 `a82b5d51` landed) and branch `p15-gaps` against read-only TypeScript reference `~/Projects/ppm` at `b22b8718`.

Sources combined:
1. String-literal stub grep: `git grep -n -i "not available\|NOT_IMPLEMENTED\|unimplemented\|todo!" -- ppm-server/src` plus `"unavailable in this build"`.
2. Doc-comment gap grep: `git grep -n -i "in this build\|not ported\|not in rust\|Gap:\|Gaps against\|does not have yet" -- ppm-server/src`.

Each item was checked against live production wiring to separate **real active gaps** from **resolved items** and **stale comments** left behind before cards, vault, trace, tasks (`ppm/14`), W1, and W2 landed.

---

## 1. Active Non-Telegram Gaps

| Rust file:line | Still true? | TS counterpart (`b22b8718`) | What TS does | Rough size | `deviations.md` row? |
|---|---|---|---|---|---|
| `basic/appearance.rs:309,313,332` | **Yes** (deferred) | `src/services/theme-import/{import-service,fetch-url,unzip-vsix}.ts` (328 lines) | Imports VS Code themes from `source: "url"` and `"vsix"` via SSRF-safe HTTPS fetch + bounded zip extraction; Rust rejects both after DNS check. | Small–medium (~330 lines TS) | **Yes** (`docs/deviations.md:47`, Themes) |
| `assistant/full_mode.rs:12-14` | **Partial** (non-`git_sync` tools) | `src/services/assistant/assistant-full-mode.ts:79-105` | `git_sync { action: "push" }` IS enforced in `assistant/git_remote_tools.rs:15,106` (`PUSH_HARD_LIMIT`), and tunnels in `tunnel_tools.rs:250-254`. The remaining 4 hard-limit tool families (`db_query`, `db_connection_save`, `ui_run_command`, private-folder checks) are not yet on `/api/assistant-mcp`. | Medium–large (unported Assistant MCP tool families) | No |

### Resolved on `p15-propose-script`

| Rust file | TS counterpart (`b22b8718`) | What was closed on `p15-propose-script` |
|---|---|---|
| `schedules/proposals.rs` | `src/services/schedule-proposals/{script-proposal-file,script-proposal,script-proposal-card,script-proposal-create,schedule-toggle}.ts` | Shared script-proposal parser, `.ppm-schedule.json` template reader with confinement + SHA-256 + vault leak check, `withStoredScript` / `scriptProposalSummary` / `scheduleToggleSummary` (`reviewInPpm`), and atomic DB create + mismatch rollback. |
| `assistant/schedule_tools.rs`, `assistant/schedule-tools.json`, `assistant/approval_broker.rs`, `assistant/chat_control.rs`, `assistant/mcp.rs` | `src/services/assistant-mcp/assistant-schedule-{propose-tool,tool-definitions,write-tools}.ts` | `schedule_propose_script` on `/api/assistant-mcp`, stored-script cards (`reviewInPpm`) on script `schedule_save` / `schedule_run_now`, clean-turn pause without a card, and server-side `reviewInPpm` Allow blocking outside browser WS. |
| `collab/schedules.rs`, `collab/approvals.rs`, `collab/tools.json`, `specs/mcp.rs`, `chat/socket.rs` | `src/services/session-collab/{collab-schedules,collab-schedule-proposals,collab-schedule-claim,collab-schedule-tool-definitions,collab-schedule-created-notice,collab-schedule-notice-limit}.ts` + `src/shared/cron-in-words.ts` | All 6 `session_schedule_*` tools on `/api/sessions-mcp` (hidden from Assistant sessions), project-confined `.ppm-schedule.json` proposals, unattended-turn refusal, per-chat notification rate limit, and paired TS==Rust coverage. |

### Resolved on `p15-gaps`

| Rust file | TS counterpart (`b22b8718`) | What was closed on `p15-gaps` |
|---|---|---|
| `git/message.rs`, `codex.rs`, `accounts.rs`, `accounts/codex_accounts.rs` | `src/services/git-commit-message.service.ts:52-64` | Codex `completeOnce` for commit message drafting (one-shot Codex account selection without touching chat round-robin cursor, Claude model ID ignored on Codex, fenced output stripped). |
| `schedules/script/ctx.rs`, `claude.rs` | `src/services/schedule-script/ctx-ask.ts:36-56` | `ctx.ai.ask` routes `mock` to mock answer and all other providers (including `codex`) through Claude one-shot, forwards `--effort`, surfaces `costUsd` from `total_cost_usd`, and preserves `TimedOut` kind. |
| `schedules/run.rs`, `chat/rollout.rs` | `src/services/scheduler-runner.ts:36-75` | Runs Codex prompt schedules through Codex app-server (`thread/start`, `thread/resume`, `codex_sessions`, `permission_mode`, `turn/interrupt` on timeout, context-window tracking & >80% rotation). |
| `collab/create.rs`, `collab/send.rs`, `chat/socket.rs` | `src/services/session-collab/collab-create.ts:60-70,120-165` & `collab-deliver.ts` | `create_session { design }` validates slug/provider/folder, shows `design` on approval card, persists `session_designs`, sends `replyVia: "answer"` envelope, allows collab delivery to Design chats, and captures Design chat replies on `wait: true`. |
| `assistant/card_followup.rs` | `src/services/assistant-cards/card-reply-followup.ts` & `plain-text-preview.ts` | Stores scrubbed, 160-char plain-text Markdown preview `followUp.reply` on the card while keeping `reply: None` on outbound Telegram `CardFollowupDelivery`. |

---

## 2. Active Telegram Gaps (Assigned Separately After W1 `a8910735`)

| Rust file:line | Still true? | TS counterpart (`b22b8718`) | What TS does | Rough size | `deviations.md` row? |
|---|---|---|---|---|---|
| `assistant/telegram/commands.rs:139` | **Yes** | `src/services/assistant-telegram/assistant-telegram-team*.ts` (4 files, 554 lines) | `/team` interactive deck over org/managers with pagination and callbacks; Rust always answers `"The team view is not available here."`. | Medium (~550 lines TS) | No |
| `assistant/telegram/approval_cards.rs:16-17` | **Partial** (silent-send reminders only; `OPEN_IN_PPM` and `CardsDesk` landed in W1 `a8910735`) | `src/services/assistant-telegram/assistant-telegram-card-reminders.ts` (248 lines) | Schedules silent-send reminders when the user is at PPM; Rust omits silent-send reminders (doc comment at `:16-17` is stale regarding Open in PPM and Card Desk). | Small–medium (~200 lines) | No |
| `assistant/telegram/card_followups.rs:17` | **Partial** (`primeTelegramPathLinks` only; `threaded_in` is fixed) | `src/services/assistant-telegram/assistant-telegram-card-followups.ts` (171 lines) | Primes clickable path links (`primeTelegramPathLinks`) in follow-up messages; Rust skips path-link priming. | Small (~50–80 lines) | No |
| `assistant/telegram/card_relay.rs` | **Partial** (W1 `a8910735` added `CardsDesk` & `watch_relay.rs`; pictures/files, chat links, and reply threading are fixed) | `src/services/assistant-telegram/assistant-telegram-manager-cards.ts` (456 lines) + `-card-reminders.ts` (248 lines) + `-db-notices.ts` (325 lines) | Remaining pieces: silent-send decision reminders, threading under a replaced card, DB/waiting notices (`assistant-telegram-db-notices.ts`), and `Approve`/`Revert` buttons for rules-change cards. | Medium (~400–600 lines) | No |
| `assistant/telegram/card_replies.rs:11-12` | **Partial** (follow-up tracker is fixed) | `src/services/assistant-telegram/assistant-telegram-card-replies.ts` (225 lines) | Still missing: `Approve`/`Revert` button actions on rules-change cards and grouping a multi-photo album into a single card reply. | Small–medium (~150–200 lines) | No |
| `assistant/telegram/connect.rs:8-9` | **Yes** | `src/services/telegram-connect.service.ts` (278 lines) | Shares one `getUpdates` poller per bot token across notification links and the Assistant bridge; Rust only coordinates bridge vs `connect.rs`, so a bot shared with legacy notifications would hit Telegram 409. | Small (~80 lines) | No |
| `assistant/telegram/turn_renderer.rs:8` | **Yes** | `src/services/assistant-telegram/assistant-telegram-turn-renderer.ts` (242 lines) | Sends Assistant turn updates silently (`disable_notification`) when "quiet while at PPM" is active and the user is at PPM (`in_ppm_flag` already exists in `bridge.rs`, just not passed into `Mirror`/`TurnRenderer`). | Trivial (~20–30 lines) | No |
| `assistant/telegram/voice_live.rs:7-9` | **Resolved** (`p15-voice` 8a/8b/8c) | `src/services/voice-message/{voice-cleanup,voice-haiku,voice-auto-vocabulary*,voice-learn*,voice-hints,voice-chat-learning}.ts` + `whisper-gpu-*.ts` | Closed across `speech/{voice,voice_hints,voice_understood,voice_chat_learning,gpu}.rs`, `voice_settings.rs`, `basic/chat_misc.rs`, `tab_tools/turn_admission.rs`, `assistant/chat_control.rs`, and `assistant/telegram/voice_live.rs`: Haiku clean-up & edit learning, auto-vocabulary, Whisper GPU preference/CPU retry, web card voice receipt HMAC verification, atomic Telegram enable persistence, `<ppm-voice-hints-v1>` encode/decode/attachment/stripping, and chat self-learning from `"Hiểu là: ..."` lines (`p8-voice-parity` Scenarios A–D). | Closed | No |

---

## 3. Stale Doc Comments & Corrections (Already Wired/Fixed on `main@a8910735`)

These comments were written before vault, trace, cards, tasks (`ppm/14`), W1 (`a8910735`), or W2 landed and are now outdated:

| Rust file:line | What the comment claims is missing | Actual state on `main@a8910735` / `p15-gaps` |
|---|---|---|
| `assistant/git_remote_tools.rs:15,106` | *(Step 1 audit false alarm on `git_tools.rs:289`)* | **Already fixed:** `git_remote_tools.rs:15,106` passes `Some(PUSH_HARD_LIMIT)` (`"a push sends commits off this machine"`) for `action == "push"`, verified in `tests/contracts/p8-assistant-tools-git.mjs:239-245`. |
| `assistant/telegram/commands.rs:140` & `cards_desk.rs` | *(Listed open before W1)* | **Fixed in W1 (`a8910735`):** `/cards` and `CardsDesk` (`cards_desk.rs`) are wired into `bridge.rs`, `approval_cards.rs`, and `card_relay.rs`. |
| `assistant/telegram/approval_cards.rs:16-17` | "the Open in PPM link button, the pinned card desk and the silent-send reminder" | **Partially fixed in W1 (`a8910735`):** `OPEN_IN_PPM` (`place_link`) and `CardsDesk` are wired; only silent-send reminders remain. |
| `assistant/restart_news.rs:11-13` | "reading which chats a restart cut off (`interrupted-chats.ts`) and whose background work it stopped (`background-work-chats.ts`) ... answers nothing until the trace lands" | **Fixed:** `assistant/restart_scan.rs` is implemented and wired into `assistant/startup.rs:675-687` (`restart_scan::scan` + `restart_scan::still_cut_off`). |
| `assistant/telegram/card_followups.rs:15-16` | "`threaded_in` answers false until `AssistantTelegramManagerCards` exists" | **Fixed:** `bridge.rs` wires `threaded_in` to `Relay::threaded_in(card, chat)`. |
| `assistant/telegram/card_relay.rs:6-8` | "a card's pictures and files, the link to its chat, ... threading a card under the user's reply" | **Fixed:** `card_relay.rs` uploads files, `bridge.rs` wires `chat_link`, and answer cards thread under the user's reply. |
| `assistant/telegram/card_replies.rs:12` | "the manager's answer coming back under the card (the follow-up tracker)" | **Fixed:** `bridge.rs` attaches `CardFollowups` and starts `card_followup`. |
| `assistant/telegram/inbound.rs:10-11` | "Rust has no cards or tasks services yet: replies to cards, task words, ... and a voice message that answers a card or a task" | **Fixed:** `bridge.rs` wires `TasksBridge`, `CardsDesk`, and `CardReplies(LiveActions)`, and `inbound.rs` routes voice messages to approvals, cards, and tasks. |
| `assistant/full_mode.rs:12-13` | "public links, port forwards ... tools this build does not have yet" | **Fixed for tunnels & `git_sync` push:** `tunnel_tools.rs:250-254` and `git_remote_tools.rs:15,106` wire `always_ask`. (Still true for unported Assistant MCP tools.) |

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
