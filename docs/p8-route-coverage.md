# P8 route coverage

**Paired route sweep and valid-request audit passed on `p8-valid-requests`.** All **193 HTTP method+route pairs** and the **group WebSocket** matched the pinned TypeScript reference (`b22b8718`) with **0 HTTP 501s**, **0 unexpected 405/HTML responses**, and **0 status diffs**. Every row below names both the paired sweep (`p8-route-coverage`) and the dedicated **valid-request paired contract fixture** that reaches the success path (existing IDs, valid bodies, live capability tokens) on both TS and Rust. The P8 feature gate remains tracked in [the checklist](p8-checklist.md).

- **Verified binary SHA-256**: `5592e1d069df90e20f159800857080d8c790617d8962ae3edb29239a3be11f0c` (merged `main@eee472ab`, including Digest, trace writer, Assistant permission policy, Remembered approvals, Notification producers, Schedules Group 2, Watch service, Group 3 P8 phase gate, and `work_stats`).
- **Paired sweep**: `PPM_RS_BINARY=<verified binary> tests/contracts/run-p1.sh p8-route-coverage` -> `Probed 193 HTTP method/route pairs. 0 returned 501. Status diffs: 0.` + Group WS `101`/`101`.
- **Valid-request audit additions**:
  - Fixed `POST /api/assistant/cards/:id/answer` returning HTTP 503 and serialized every approval surface (HTTP `assistant_card`, WebSocket, Telegram, extension timeout) through a 4-state atomic claim machine (`Absent` / `Open` / `Queued(token)` / `Dispatching(token)`) in `chat/approval_queue.rs` + `chat/socket.rs`:
    - Distinguished **in-flight busy** (`ClaimOutcome::Busy` -> `"busy"` -> HTTP `409 approval_in_progress` with open DB card and 0 events; Telegram keeps card/buttons open) from **delivery failure** (`"failed"` -> HTTP `502`, DB card stays `open`, 0 events; Telegram keeps card/buttons open) and **definitive stale** (`ClaimOutcome::Missing` -> `"stale"` -> closes DB card as `resolved` `"No longer waiting"`, HTTP `200 stale:true`).
    - Carried actor write acknowledgement (`ApprovalAck` oneshot) and RAII `ClaimGuard` ownership end-to-end through `Chats::answer_approval`, HTTP (`assistant/card_actions.rs`), and Telegram (`assistant/telegram/approval_cards.rs`): caller send error, ack timeout, or future cancellation atomically cancels ONLY `Queued(token) -> Open` (`cancel_queued`), so a cancelled queued command is refused by actor `begin_dispatch(id, token)` with 0 provider writes; once `begin_dispatch` enters `Dispatching(token)`, ownership stays with the actor until provider write definitively succeeds (`finish_answered_provider_card` — persisting `answer_open_request_card` + `remembered_approvals` directly if the HTTP caller timed out/disconnected) or fails (`release_dispatch` back to `Open`).
    - Persisted/announced WS card resolution only inside the actor loop after provider dispatch succeeds (never before `commands.send(v).await`), scoped `assistant/card_store.rs::{resolve_open_request_card_in_db,answer_open_request_card_in_db}` by owning session + `codex_sessions` aliases and `requestId` (`docs/deviations.md`), coordinated live session teardown on `DELETE /chat/sessions/:id` via out-of-band `deleted` watch invalidating queued commands even under saturated mailboxes, and enforced TS guards in `assistant/chat_control.rs` (`ppm_ui`, `vault.broker`, `ppm:db_execute`, incomplete `deciding_input`, `collab_approvals`, `assistant_approvals`).
  - Fixed `ppm-server/src/mcp_http.rs::bearer` to match TS `/^Bearer\s+(\S+)$/i` (multi-space/tab whitespace and rejection of trailing words).
  - Fixed project-existence lookup order in `ppm-server/src/specs/{mod.rs,submit.rs,tasks.rs,testing.rs}` so unknown projects return `404` before body/phase/task validation, matching TS `projectScopedRouter` middleware.
  - Added paired `tests/contracts/p8-valid-requests.mjs` (99 paired steps: live approval card allow/deny/stale/incomplete, conflicting HTTP vs WS deterministic + simultaneous race parity, two distinct sessions with colliding `requestId`, session deletion mid-approval, and all 7 HTTP verbs across `/api/assistant-mcp`, `/api/sessions-mcp`, `/api/specs-mcp` with live capability tokens and auth/Origin/CORS matrices).
  - Upgraded `tests/contracts/p8-memory.mjs` so `POST /api/memory/embedding/install` runs paired on both TS (offline loopback stub registry) and Rust (`memory-fixture-bun.sh`).
  - Upgraded `tests/contracts/basic-media-unavailable.mjs` to pair both `/api/project/:name/files/transcode` and `/api/fs/transcode` (501 parity) plus `/probe`.

| Pinned route | Method | Sweep status (RS / TS) | Valid-request paired fixture |
|---|---|---:|---|
| `/api/ai-resources` | DELETE | 400 / 400 | p8-resources, p8-route-coverage |
| `/api/ai-resources` | GET | 200 / 200 | p8-resources, p8-route-coverage |
| `/api/ai-resources` | POST | 400 / 400 | p8-resources, p8-route-coverage |
| `/api/ai-resources/content` | GET | 400 / 400 | p8-resources, p8-route-coverage |
| `/api/ai-resources/content` | PUT | 400 / 400 | p8-resources, p8-route-coverage |
| `/api/ai-resources/duplicate` | POST | 400 / 400 | p8-resources, p8-route-coverage |
| `/api/assistant-mcp` | DELETE | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/assistant-mcp` | GET | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/assistant-mcp` | HEAD | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/assistant-mcp` | OPTIONS | 204 / 204 | p8-valid-requests, p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | PATCH | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/assistant-mcp` | POST | 401 / 401 | p8-valid-requests, p8-spec-mcp, p8-assistant, p8-route-coverage |
| `/api/assistant-mcp` | PUT | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/assistant/cards` | GET | 200 / 200 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/answer` | POST | 404 / 404 | p8-valid-requests, p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/choose` | POST | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/dismiss` | POST | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/ok` | POST | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/reply` | POST | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/restore` | POST | 404 / 404 | p8-assistant, p8-spec-mcp, p8-route-coverage |
| `/api/assistant/cards/open` | GET | 200 / 200 | p8-assistant, p8-spec-mcp, p8-route-coverage |
| `/api/assistant/main-session` | GET | 200 / 200 | p8-assistant, p8-route-coverage |
| `/api/assistant/main-session` | PUT | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers` | GET | 200 / 200 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project` | DELETE | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project` | PATCH | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project` | PUT | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/check` | GET | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/create` | POST | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/rules` | GET | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/rules` | PUT | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/rules/decision` | POST | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/managers/:project/spec-actions` | GET | 404 / 404 | p8-assistant, p8-specs, p8-route-coverage |
| `/api/assistant/managers/:project/spec-actions/:id/undo` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/assistant/notes` | GET | 200 / 200 | p8-assistant, p8-route-coverage |
| `/api/assistant/notes` | POST | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/notes/:id` | DELETE | 404 / 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/notes/:id` | PATCH | 400 / 400 | p8-assistant, p8-route-coverage |
| `/api/assistant/settings` | GET | 200 / 200 | p8-assistant-settings, p8-assistant, p8-route-coverage |
| `/api/assistant/settings` | PUT | 200 / 200 | p8-assistant-settings, p8-assistant, p8-route-coverage |
| `/api/assistant/settings-changes` | GET | 200 / 200 | p8-assistant-settings, p8-route-coverage |
| `/api/assistant/settings-changes/:id/undo` | POST | 404 / 404 | p8-assistant-settings, p8-route-coverage |
| `/api/assistant/telegram` | GET | 200 / 200 | p8-telegram, p8-assistant, p8-route-coverage |
| `/api/assistant/telegram/bind` | POST | 400 / 400 | p8-telegram, p8-assistant, p8-route-coverage |
| `/api/assistant/telegram/legacy-memories` | GET | 200 / 200 | p8-telegram, p8-route-coverage |
| `/api/assistant/waiting` | GET | 200 / 200 | p8-assistant, p8-route-coverage |
| `/api/card-files/:id` | GET | 404 / 404 | p8-card-files, p8-spec-mcp, p8-route-coverage |
| `/api/card-files/:id/info` | GET | 404 / 404 | p8-card-files, p8-spec-mcp, p8-route-coverage |
| `/api/group-chat` | GET | 400 / 400 | p8-group, p8-route-coverage |
| `/api/group-chat` | POST | 400 / 400 | p8-group, p8-route-coverage |
| `/api/group-chat/:id` | DELETE | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id` | GET | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id` | PATCH | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/feed` | GET | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/members` | POST | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/members/:memberId` | DELETE | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/members/:memberId` | PATCH | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/message` | POST | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/resume` | POST | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/stop` | POST | 404 / 404 | p8-group, p8-route-coverage |
| `/api/group-chat/:id/transcript` | GET | 404 / 404 | p8-group, p8-route-coverage |
| `/api/journal/day/:day` | GET | 400 / 400 | p8-journal, p8-route-coverage |
| `/api/journal/day/:day` | PUT | 400 / 400 | p8-journal, p8-route-coverage |
| `/api/journal/day/:day/history` | GET | 400 / 400 | p8-journal, p8-route-coverage |
| `/api/journal/days` | GET | 404 / 404 | p8-journal, p8-route-coverage |
| `/api/journal/history/:id/undo` | POST | 404 / 404 | p8-journal, p8-route-coverage |
| `/api/journal/settings` | GET | 200 / 200 | p8-journal, p8-route-coverage |
| `/api/journal/settings` | PUT | 200 / 200 | p8-journal, p8-route-coverage |
| `/api/journal/summary` | POST | 200 / 200 | p8-journal, p8-route-coverage |
| `/api/journal/today` | GET | 200 / 200 | p8-journal, p8-route-coverage |
| `/api/memory/embedding/install` | DELETE | 200 / 200 | p8-memory, p8-route-coverage |
| `/api/memory/embedding/install` | POST | 200 / 200 | p8-memory, p8-route-coverage |
| `/api/memory/embedding/test` | POST | 400 / 400 | p8-memory, p8-route-coverage |
| `/api/memory/settings` | PUT | 200 / 200 | p8-memory, p8-route-coverage |
| `/api/memory/status` | GET | 200 / 200 | p8-memory, p8-route-coverage |
| `/api/memory/sync` | POST | 409 / 409 | p8-memory, p8-route-coverage |
| `/api/notifications/fcm` | DELETE | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/fcm` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/fcm` | PUT | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/notifications/feed` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/feed/:id/read` | POST | 404 / 404 | p8-notifications, p8-route-coverage |
| `/api/notifications/feed/:id/unread` | POST | 404 / 404 | p8-notifications, p8-route-coverage |
| `/api/notifications/feed/read-all` | POST | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/ntfy` | DELETE | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/ntfy` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/ntfy` | PUT | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/notifications/ntfy/test` | POST | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/notifications/push` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/push/subscribe` | POST | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/notifications/push/test` | POST | 502 / 502 | p8-notifications, p8-route-coverage |
| `/api/notifications/push/unsubscribe` | POST | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/notifications/settings` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/settings` | PUT | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/telegram` | GET | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/telegram/chats/:chatId` | DELETE | 404 / 404 | p8-notifications, p8-route-coverage |
| `/api/notifications/telegram/connect` | DELETE | 200 / 200 | p8-notifications, p8-route-coverage |
| `/api/notifications/telegram/connect` | POST | 400 / 400 | p8-notifications, p8-route-coverage |
| `/api/org` | GET | 200 / 200 | p8-org, p8-assistant, p8-route-coverage |
| `/api/org/agents` | POST | 400 / 400 | p8-org, p8-route-coverage |
| `/api/org/departments` | POST | 400 / 400 | p8-org, p8-route-coverage |
| `/api/org/departments/:id` | DELETE | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/departments/:id` | PATCH | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/members` | POST | 400 / 400 | p8-org, p8-assistant, p8-route-coverage |
| `/api/org/members/:sessionId` | DELETE | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/members/:sessionId` | PATCH | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/members/:sessionId/archive` | POST | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/members/:sessionId/restore` | POST | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/rules/history` | GET | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/rules/layer` | GET | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/rules/layer` | PUT | 409 / 409 | p8-org, p8-assistant, p8-route-coverage |
| `/api/org/rules/layer/decision` | POST | 409 / 409 | p8-org, p8-route-coverage |
| `/api/org/rules/merged` | GET | 409 / 409 | p8-org, p8-assistant, p8-route-coverage |
| `/api/org/settings` | PUT | 400 / 400 | p8-org, p8-assistant, p8-route-coverage |
| `/api/project/:projectName/specs` | GET | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug` | GET | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/approve/:phase` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/checks` | PUT | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/request-changes/:phase` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/run` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/session` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/stop` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/submit/:phase` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/suite/check` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/tasks/:id/:action` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/:slug/undo-manager-approval/:phase` | POST | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/project/:projectName/specs/by-session/:sessionId` | GET | 404 / 404 | p8-specs, p8-route-coverage |
| `/api/schedules` | GET | 200 / 200 | p8-schedules, p8-route-coverage |
| `/api/schedules` | POST | 400 / 400 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | DELETE | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | GET | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | PATCH | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/dismiss` | POST | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/export` | GET | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/logs` | GET | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/owner` | PATCH | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/run-now` | POST | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/runs` | GET | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/state` | GET | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/state` | PUT | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/schedules/import` | POST | 400 / 400 | p8-schedules, p8-route-coverage |
| `/api/schedules/owners` | GET | 200 / 200 | p8-schedules, p8-route-coverage |
| `/api/schedules/owners` | POST | 200 / 200 | p8-schedules, p8-route-coverage |
| `/api/sessions-collab/approvals/:requestId` | POST | 404 / 404 | p6-controls, p8-route-coverage |
| `/api/sessions-mcp` | DELETE | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/sessions-mcp` | GET | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/sessions-mcp` | HEAD | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/sessions-mcp` | OPTIONS | 204 / 204 | p8-valid-requests, p8-route-coverage |
| `/api/sessions-mcp` | PATCH | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/sessions-mcp` | POST | 401 / 401 | p8-valid-requests, p6-controls, p8-schedules, p8-assistant, p8-route-coverage |
| `/api/sessions-mcp` | PUT | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/settings/clawbot` | GET | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot` | PUT | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/paired` | GET | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/paired/:chatId` | DELETE | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/telegram` | GET | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/telegram` | PUT | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/telegram/connect` | DELETE | 200 / 200 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/clawbot/telegram/connect` | POST | 400 / 400 | p8-telegram-settings, p8-route-coverage |
| `/api/settings/telegram` | GET | 200 / 200 | p8-telegram-settings, p8-notifications, p8-route-coverage |
| `/api/settings/telegram` | PUT | 200 / 200 | p8-telegram-settings, p8-notifications, p8-route-coverage |
| `/api/settings/telegram/test` | POST | 400 / 400 | p8-telegram-settings, p8-notifications, p8-route-coverage |
| `/api/specs-mcp` | DELETE | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/specs-mcp` | GET | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/specs-mcp` | HEAD | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/specs-mcp` | OPTIONS | 204 / 204 | p8-valid-requests, p8-route-coverage |
| `/api/specs-mcp` | PATCH | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/specs-mcp` | POST | 401 / 401 | p8-valid-requests, p8-spec-mcp, p8-route-coverage |
| `/api/specs-mcp` | PUT | 401 / 401 | p8-valid-requests, p8-route-coverage |
| `/api/tasks` | GET | 200 / 200 | p8-tasks, p8-route-coverage |
| `/api/tasks` | POST | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id/reminders` | POST | 404 / 404 | p8-schedules, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}` | GET | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}` | PATCH | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/close` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/decide` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/history` | GET | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/links` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/links/:linkId` | DELETE | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/reopen` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/reorder` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/start-chat` | POST | 400 / 400 | p8-tasks, p8-route-coverage |
| `/api/tasks/history/:historyId{[0-9]+}/undo` | POST | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/tasks/link-states` | GET | 200 / 200 | p8-tasks, p8-route-coverage |
| `/api/tasks/notify-manager` | POST | 404 / 404 | p8-notify-manager, p8-route-coverage |
| `/api/tasks/projects` | GET | 200 / 200 | p8-tasks, p8-route-coverage |
| `/api/tasks/projects/:name/settings` | GET | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/tasks/projects/:name/settings` | PUT | 404 / 404 | p8-tasks, p8-route-coverage |
| `/api/teams` | GET | 200 / 200 | p8-teams, p8-route-coverage |
| `/api/teams/:name` | DELETE | 200 / 200 | p8-teams, p8-route-coverage |
| `/api/teams/:name` | GET | 404 / 404 | p8-teams, p8-route-coverage |
| `/api/teams/:name/activity` | GET | 200 / 200 | p8-teams, p8-route-coverage |
| `/api/teams/:name/members/:member/transcript` | GET | 404 / 404 | p8-teams, p8-route-coverage |
| `/ws/project/:projectName/group/:groupId` | GET (WebSocket) | 101 / 101 | p8-group, p8-route-coverage |
