# P8 route coverage

**Route sweep passed at `0bce40b`.** All 193 HTTP method and route pairs have a named fixture. None returned 501, 405 or an unexpected HTML response. The group WebSocket upgraded. The paired suites matched 124 Assistant steps, 85 settings steps and 17 notify-manager steps per server. The P8 feature gate remains open in [the checklist](p8-checklist.md).

The fixture reads the flattened Hono router from TypeScript pin `b22b8718` after registration, expands the three MCP mounts across seven HTTP methods, and probes the isolated Rust listener on port 8303. The server binary SHA-256 was `799de1bb4fde7b936ae5a0fb1beda369b53926c1338dfb25514fabbabbea767c`. Each row names the fixture that issued that request. Ordinary API probes use fixture authentication, synthetic path parameters and empty JSON objects for writes. Rejections such as 400, 401 and 404 record reachability only. Family contract fixtures remain responsible for successful operations and state changes.

Run `PPM_RS_BINARY=<verified fixture binary> tests/contracts/run-p1.sh p8-route-coverage`. It exits nonzero on a 501, unexpected method rejection or HTML fallback, or a failed WebSocket upgrade.

| Pinned route | Method | Rust status | Fixture |
|---|---|---:|---|
| `/api/ai-resources` | DELETE | 400 | p8-route-coverage |
| `/api/ai-resources` | GET | 200 | p8-route-coverage |
| `/api/ai-resources` | POST | 400 | p8-route-coverage |
| `/api/ai-resources/content` | GET | 400 | p8-route-coverage |
| `/api/ai-resources/content` | PUT | 400 | p8-route-coverage |
| `/api/ai-resources/duplicate` | POST | 400 | p8-route-coverage |
| `/api/assistant-mcp` | DELETE | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | GET | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | HEAD | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | OPTIONS | 204 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | PATCH | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | POST | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant-mcp` | PUT | 401 | p8-spec-mcp, p8-route-coverage |
| `/api/assistant/cards` | GET | 200 | p8-route-coverage |
| `/api/assistant/cards/:id/answer` | POST | 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/choose` | POST | 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/dismiss` | POST | 404 | p8-route-coverage |
| `/api/assistant/cards/:id/ok` | POST | 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/reply` | POST | 404 | p8-assistant, p8-route-coverage |
| `/api/assistant/cards/:id/restore` | POST | 404 | p8-route-coverage |
| `/api/assistant/cards/open` | GET | 200 | p8-route-coverage |
| `/api/assistant/main-session` | GET | 200 | p8-route-coverage |
| `/api/assistant/main-session` | PUT | 400 | p8-route-coverage |
| `/api/assistant/managers` | GET | 200 | p8-route-coverage |
| `/api/assistant/managers/:project` | DELETE | 404 | p8-route-coverage |
| `/api/assistant/managers/:project` | PATCH | 404 | p8-route-coverage |
| `/api/assistant/managers/:project` | PUT | 400 | p8-route-coverage |
| `/api/assistant/managers/:project/check` | GET | 400 | p8-route-coverage |
| `/api/assistant/managers/:project/create` | POST | 404 | p8-route-coverage |
| `/api/assistant/managers/:project/rules` | GET | 404 | p8-route-coverage |
| `/api/assistant/managers/:project/rules` | PUT | 400 | p8-route-coverage |
| `/api/assistant/managers/:project/rules/decision` | POST | 400 | p8-route-coverage |
| `/api/assistant/managers/:project/spec-actions` | GET | 404 | p8-route-coverage |
| `/api/assistant/managers/:project/spec-actions/:id/undo` | POST | 404 | p8-route-coverage |
| `/api/assistant/notes` | GET | 200 | p8-route-coverage |
| `/api/assistant/notes` | POST | 400 | p8-route-coverage |
| `/api/assistant/notes/:id` | DELETE | 404 | p8-route-coverage |
| `/api/assistant/notes/:id` | PATCH | 400 | p8-route-coverage |
| `/api/assistant/settings` | GET | 200 | p8-route-coverage |
| `/api/assistant/settings` | PUT | 400 with an empty body (200 with a valid one) | p8-assistant-settings |
| `/api/assistant/settings-changes` | GET | 200 | p8-assistant-settings |
| `/api/assistant/settings-changes/:id/undo` | POST | 404 for an unknown id (409 blocked, 200 undone) | p8-assistant-settings |
| `/api/assistant/telegram` | GET | 200 | p8-route-coverage |
| `/api/assistant/telegram/bind` | POST | 400 | p8-route-coverage |
| `/api/assistant/telegram/legacy-memories` | GET | 200 | p8-route-coverage |
| `/api/assistant/waiting` | GET | 200 | p8-route-coverage |
| `/api/card-files/:id` | GET | 404 | p8-route-coverage |
| `/api/card-files/:id/info` | GET | 404 | p8-route-coverage |
| `/api/group-chat` | GET | 400 | p8-route-coverage |
| `/api/group-chat` | POST | 400 | p8-route-coverage |
| `/api/group-chat/:id` | DELETE | 404 | p8-route-coverage |
| `/api/group-chat/:id` | GET | 404 | p8-route-coverage |
| `/api/group-chat/:id` | PATCH | 404 | p8-route-coverage |
| `/api/group-chat/:id/feed` | GET | 404 | p8-route-coverage |
| `/api/group-chat/:id/members` | POST | 404 | p8-route-coverage |
| `/api/group-chat/:id/members/:memberId` | DELETE | 404 | p8-route-coverage |
| `/api/group-chat/:id/members/:memberId` | PATCH | 404 | p8-route-coverage |
| `/api/group-chat/:id/message` | POST | 404 | p8-route-coverage |
| `/api/group-chat/:id/resume` | POST | 404 | p8-route-coverage |
| `/api/group-chat/:id/stop` | POST | 404 | p8-route-coverage |
| `/api/group-chat/:id/transcript` | GET | 404 | p8-route-coverage |
| `/api/journal/day/:day` | GET | 400 | p8-route-coverage |
| `/api/journal/day/:day` | PUT | 400 | p8-route-coverage |
| `/api/journal/day/:day/history` | GET | 400 | p8-route-coverage |
| `/api/journal/days` | GET | 404 | p8-route-coverage |
| `/api/journal/history/:id/undo` | POST | 404 | p8-route-coverage |
| `/api/journal/settings` | GET | 200 | p8-route-coverage |
| `/api/journal/settings` | PUT | 200 | p8-route-coverage |
| `/api/journal/summary` | POST | 200 | p8-route-coverage |
| `/api/journal/today` | GET | 200 | p8-route-coverage |
| `/api/memory/embedding/install` | DELETE | 200 | p8-route-coverage |
| `/api/memory/embedding/install` | POST | 200 | p8-route-coverage |
| `/api/memory/embedding/test` | POST | 400 | p8-route-coverage |
| `/api/memory/settings` | PUT | 200 | p8-route-coverage |
| `/api/memory/status` | GET | 200 | p8-route-coverage |
| `/api/memory/sync` | POST | 409 | p8-route-coverage |
| `/api/notifications/fcm` | DELETE | 200 | p8-route-coverage |
| `/api/notifications/fcm` | GET | 200 | p8-route-coverage |
| `/api/notifications/fcm` | PUT | 400 | p8-route-coverage |
| `/api/notifications/feed` | GET | 200 | p8-route-coverage |
| `/api/notifications/feed/:id/read` | POST | 404 | p8-route-coverage |
| `/api/notifications/feed/:id/unread` | POST | 404 | p8-route-coverage |
| `/api/notifications/feed/read-all` | POST | 200 | p8-route-coverage |
| `/api/notifications/ntfy` | DELETE | 200 | p8-route-coverage |
| `/api/notifications/ntfy` | GET | 200 | p8-route-coverage |
| `/api/notifications/ntfy` | PUT | 400 | p8-route-coverage |
| `/api/notifications/ntfy/test` | POST | 400 | p8-route-coverage |
| `/api/notifications/push` | GET | 200 | p8-route-coverage |
| `/api/notifications/push/subscribe` | POST | 400 | p8-route-coverage |
| `/api/notifications/push/test` | POST | 502 | p8-route-coverage |
| `/api/notifications/push/unsubscribe` | POST | 400 | p8-route-coverage |
| `/api/notifications/settings` | GET | 200 | p8-route-coverage |
| `/api/notifications/settings` | PUT | 200 | p8-route-coverage |
| `/api/notifications/telegram` | GET | 200 | p8-route-coverage |
| `/api/notifications/telegram/chats/:chatId` | DELETE | 404 | p8-route-coverage |
| `/api/notifications/telegram/connect` | DELETE | 200 | p8-route-coverage |
| `/api/notifications/telegram/connect` | POST | 400 | p8-route-coverage |
| `/api/org` | GET | 200 | p8-route-coverage |
| `/api/org/agents` | POST | 400 | p8-route-coverage |
| `/api/org/departments` | POST | 400 | p8-route-coverage |
| `/api/org/departments/:id` | DELETE | 409 | p8-route-coverage |
| `/api/org/departments/:id` | PATCH | 409 | p8-route-coverage |
| `/api/org/members` | POST | 400 | p8-route-coverage |
| `/api/org/members/:sessionId` | DELETE | 409 | p8-route-coverage |
| `/api/org/members/:sessionId` | PATCH | 409 | p8-route-coverage |
| `/api/org/members/:sessionId/archive` | POST | 409 | p8-route-coverage |
| `/api/org/members/:sessionId/restore` | POST | 409 | p8-route-coverage |
| `/api/org/rules/history` | GET | 409 | p8-route-coverage |
| `/api/org/rules/layer` | GET | 409 | p8-route-coverage |
| `/api/org/rules/layer` | PUT | 409 | p8-route-coverage |
| `/api/org/rules/layer/decision` | POST | 409 | p8-route-coverage |
| `/api/org/rules/merged` | GET | 409 | p8-route-coverage |
| `/api/org/settings` | PUT | 400 | p8-route-coverage |
| `/api/project/:projectName/specs` | GET | 404 | p8-route-coverage |
| `/api/project/:projectName/specs` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug` | GET | 404 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/approve/:phase` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/checks` | PUT | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/request-changes/:phase` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/run` | POST | 404 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/session` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/stop` | POST | 404 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/submit/:phase` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/suite/check` | POST | 404 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/tasks/:id/:action` | POST | 404 | p8-route-coverage |
| `/api/project/:projectName/specs/:slug/undo-manager-approval/:phase` | POST | 400 | p8-route-coverage |
| `/api/project/:projectName/specs/by-session/:sessionId` | GET | 404 | p8-route-coverage |
| `/api/schedules` | GET | 200 | p8-route-coverage |
| `/api/schedules` | POST | 400 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | DELETE | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | GET | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}` | PATCH | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/dismiss` | POST | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/export` | GET | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/logs` | GET | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/owner` | PATCH | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/run-now` | POST | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/runs` | GET | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/state` | GET | 404 | p8-route-coverage |
| `/api/schedules/:id{[0-9]+}/state` | PUT | 404 | p8-route-coverage |
| `/api/schedules/import` | POST | 400 | p8-route-coverage |
| `/api/schedules/owners` | GET | 200 | p8-route-coverage |
| `/api/schedules/owners` | POST | 200 | p8-route-coverage |
| `/api/sessions-collab/approvals/:requestId` | POST | 404 | p8-route-coverage |
| `/api/sessions-mcp` | DELETE | 401 | p8-route-coverage |
| `/api/sessions-mcp` | GET | 401 | p8-route-coverage |
| `/api/sessions-mcp` | HEAD | 401 | p8-route-coverage |
| `/api/sessions-mcp` | OPTIONS | 401 | p8-route-coverage |
| `/api/sessions-mcp` | PATCH | 401 | p8-route-coverage |
| `/api/sessions-mcp` | POST | 401 | p8-route-coverage |
| `/api/sessions-mcp` | PUT | 401 | p8-route-coverage |
| `/api/settings/clawbot` | GET | 200 | p8-route-coverage |
| `/api/settings/clawbot` | PUT | 200 | p8-route-coverage |
| `/api/settings/clawbot/paired` | GET | 200 | p8-route-coverage |
| `/api/settings/clawbot/paired/:chatId` | DELETE | 200 | p8-route-coverage |
| `/api/settings/clawbot/telegram` | GET | 200 | p8-route-coverage |
| `/api/settings/clawbot/telegram` | PUT | 200 | p8-route-coverage |
| `/api/settings/clawbot/telegram/connect` | DELETE | 200 | p8-route-coverage |
| `/api/settings/clawbot/telegram/connect` | POST | 400 | p8-route-coverage |
| `/api/settings/telegram` | GET | 200 | p8-route-coverage |
| `/api/settings/telegram` | PUT | 200 | p8-route-coverage |
| `/api/settings/telegram/test` | POST | 400 | p8-route-coverage |
| `/api/specs-mcp` | DELETE | 401 | p8-route-coverage |
| `/api/specs-mcp` | GET | 401 | p8-route-coverage |
| `/api/specs-mcp` | HEAD | 401 | p8-route-coverage |
| `/api/specs-mcp` | OPTIONS | 401 | p8-route-coverage |
| `/api/specs-mcp` | PATCH | 401 | p8-route-coverage |
| `/api/specs-mcp` | POST | 401 | p8-route-coverage |
| `/api/specs-mcp` | PUT | 401 | p8-route-coverage |
| `/api/tasks` | GET | 200 | p8-route-coverage |
| `/api/tasks` | POST | 404 | p8-route-coverage |
| `/api/tasks/:id/reminders` | POST | 404 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}` | GET | 404 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}` | PATCH | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/close` | POST | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/decide` | POST | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/history` | GET | 404 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/links` | POST | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/links/:linkId` | DELETE | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/reopen` | POST | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/reorder` | POST | 400 | p8-route-coverage |
| `/api/tasks/:id{[0-9a-fA-F-]+}/start-chat` | POST | 400 | p8-route-coverage |
| `/api/tasks/history/:historyId{[0-9]+}/undo` | POST | 404 | p8-route-coverage |
| `/api/tasks/link-states` | GET | 200 | p8-route-coverage |
| `/api/tasks/notify-manager` | POST | 404 `project_not_found` for an empty body (200 with a project) | p8-notify-manager |
| `/api/tasks/projects` | GET | 200 | p8-route-coverage |
| `/api/tasks/projects/:name/settings` | GET | 404 | p8-route-coverage |
| `/api/tasks/projects/:name/settings` | PUT | 404 | p8-route-coverage |
| `/api/teams` | GET | 200 | p8-route-coverage |
| `/api/teams/:name` | DELETE | 200 | p8-route-coverage |
| `/api/teams/:name` | GET | 404 | p8-route-coverage |
| `/api/teams/:name/activity` | GET | 200 | p8-route-coverage |
| `/api/teams/:name/members/:member/transcript` | GET | 404 | p8-route-coverage |
| `/ws/project/:projectName/group/:groupId` | GET (WebSocket) | 101 | p8-route-coverage |
