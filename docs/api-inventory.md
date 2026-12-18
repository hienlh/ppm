# API inventory

Reference: local/test at b22b8718a85105537545ea20077409a2586a75a9. HTTP counts are unique verb + mounted pattern. ALL counts once. Includes non-browser endpoints (CLI, provider MCP, proxy clients, conditional debug) so these do not disappear at port time. The UI column locates literal or templated paths; a dash includes composed URLs, shared constants and server-only callers. A path match demonstrates the URL, not every verb at that URL. Handler locations are relative to src/server/routes unless marked index (src/server/index.ts).

**779 HTTP registrations across 70 path families.**

| Family | HTTP |
|---|---:|
| * | 1 |
| accounts | 23 |
| ai-resources | 6 |
| android | 19 |
| antigravity-accounts | 10 |
| approval-rules | 3 |
| assistant | 33 |
| assistant-mcp | 1 |
| auth | 1 |
| card-files | 2 |
| chat | 3 |
| cli | 1 |
| cloud | 8 |
| codex-accounts | 17 |
| db | 55 |
| db-tools-mcp | 1 |
| debug | 1 |
| design-mcp | 1 |
| design-preview | 2 |
| design-shares | 1 |
| design-shots | 1 |
| ext-mcp | 1 |
| extensions | 8 |
| feature-intros | 4 |
| fs | 21 |
| group-chat | 13 |
| health | 1 |
| html-preview | 2 |
| info | 1 |
| jira | 32 |
| journal | 9 |
| logs | 14 |
| loopback | 1 |
| lsp | 3 |
| mcp-auth | 7 |
| memory | 6 |
| notifications | 21 |
| org | 16 |
| preview | 3 |
| project/chat | 63 |
| project/designs | 35 |
| project/files | 25 |
| project/git | 52 |
| project/lsp | 2 |
| project/shell | 1 |
| project/specs | 14 |
| project/tags | 6 |
| project/workspace | 2 |
| projects | 14 |
| proxy | 10 |
| remote-desktop | 12 |
| s | 12 |
| schedules | 16 |
| sessions-collab | 1 |
| sessions-mcp | 1 |
| settings | 52 |
| share-host | 5 |
| specs-mcp | 1 |
| speech | 11 |
| system | 14 |
| tab-tools-mcp | 1 |
| tailscale | 4 |
| tasks | 19 |
| teams | 5 |
| trace | 2 |
| tunnel | 11 |
| tunnels | 5 |
| upgrade | 2 |
| vault | 18 |
| web-browser | 10 |

## *

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/*` | static:132 | — |

## accounts

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/accounts` | accounts:37 | lib/api-settings.ts |
| POST | `/api/accounts` | accounts:112 | lib/api-settings.ts |
| DELETE | `/api/accounts/:id` | accounts:430 | lib/api-settings.ts |
| PATCH | `/api/accounts/:id` | accounts:437 | lib/api-settings.ts |
| POST | `/api/accounts/:id/limit-reset` | accounts:257 | components/settings/accounts/claude-limit-resets-button.tsx |
| POST | `/api/accounts/:id/test-token` | accounts:371 | lib/api-settings.ts |
| GET | `/api/accounts/:id/usage` | accounts:240 | — |
| GET | `/api/accounts/:id/usage-history` | accounts:246 | lib/api-settings.ts |
| POST | `/api/accounts/:id/verify` | accounts:268 | lib/api-settings.ts |
| GET | `/api/accounts/active` | accounts:49 | lib/api-settings.ts |
| POST | `/api/accounts/export` | accounts:202 | components/settings/accounts/account-export-dialog.tsx |
| POST | `/api/accounts/import` | accounts:221 | lib/api-settings.ts |
| GET | `/api/accounts/oauth/callback` | accounts:165 | — |
| POST | `/api/accounts/oauth/exchange` | accounts:151 | lib/api-settings.ts |
| POST | `/api/accounts/oauth/refresh/:id` | accounts:185 | — |
| GET | `/api/accounts/oauth/start` | accounts:130 | — |
| GET | `/api/accounts/oauth/url` | accounts:145 | lib/api-settings.ts |
| POST | `/api/accounts/pick` | accounts:69 | lib/api-settings.ts |
| GET | `/api/accounts/settings` | accounts:72 | lib/api-settings.ts |
| PUT | `/api/accounts/settings` | accounts:82 | lib/api-settings.ts |
| POST | `/api/accounts/test-export` | accounts:285 | lib/api-settings.ts |
| POST | `/api/accounts/test-raw-token` | accounts:344 | lib/api-settings.ts |
| GET | `/api/accounts/usage` | accounts:235 | lib/api-settings.ts |

## ai-resources

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| DELETE | `/api/ai-resources` | ai-resources:93 | lib/api-ai-resources.ts |
| GET | `/api/ai-resources` | ai-resources:24 | lib/api-ai-resources.ts |
| POST | `/api/ai-resources` | ai-resources:55 | lib/api-ai-resources.ts |
| GET | `/api/ai-resources/content` | ai-resources:32 | — |
| PUT | `/api/ai-resources/content` | ai-resources:42 | — |
| POST | `/api/ai-resources/duplicate` | ai-resources:73 | — |

## android

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/android/avds` | android:527 | components/android/android-avd-create-dialog.tsx |
| DELETE | `/api/android/avds/:avdId` | android:599 | components/android/android-avd-destroy-dialog.tsx |
| POST | `/api/android/avds/:avdId/start` | android:124 | components/android/android-device-list.tsx |
| POST | `/api/android/avds/:avdId/wipe` | android:586 | components/android/android-avd-destroy-dialog.tsx |
| GET | `/api/android/capabilities` | android:88 | components/android/android-device-list.tsx |
| GET | `/api/android/device-profiles` | android:517 | components/android/android-avd-create-dialog.tsx |
| GET | `/api/android/devices` | android:104 | components/android/android-device-list.tsx |
| POST | `/api/android/devices/:deviceId/apk` | android:417 | components/android/android-apk-upload.ts |
| POST | `/api/android/devices/:deviceId/apk/project` | android:454 | components/android/android-install-panel.tsx |
| GET | `/api/android/devices/:deviceId/clipboard` | android:294 | components/android/android-clipboard-panel.tsx |
| POST | `/api/android/devices/:deviceId/clipboard` | android:302 | components/android/android-clipboard-panel.tsx |
| GET | `/api/android/devices/:deviceId/log` | android:196 | — |
| GET | `/api/android/devices/:deviceId/screenshot` | android:271 | components/android/android-screenshot-download.ts |
| POST | `/api/android/devices/:deviceId/sessions` | android:210 | components/android/use-android-session.ts |
| POST | `/api/android/devices/:deviceId/stop` | android:171 | components/android/android-device-list.tsx |
| GET | `/api/android/operations/:id` | android:159 | components/android/android-device-list.tsx |
| POST | `/api/android/operations/:id/cancel` | android:319 | components/android/android-install-panel.tsx |
| GET | `/api/android/projects/:project/apks` | android:482 | components/android/android-install-panel.tsx |
| GET | `/api/android/system-images` | android:504 | components/android/android-avd-create-dialog.tsx |

## antigravity-accounts

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/antigravity-accounts` | antigravity-accounts:26 | components/chat/antigravity-usage-panel.tsx |
| DELETE | `/api/antigravity-accounts/:id` | antigravity-accounts:72 | components/chat/antigravity-usage-panel.tsx |
| PATCH | `/api/antigravity-accounts/:id` | antigravity-accounts:60 | components/chat/antigravity-usage-panel.tsx |
| POST | `/api/antigravity-accounts/login` | antigravity-accounts:77 | components/settings/accounts/antigravity-accounts-section.tsx |
| DELETE | `/api/antigravity-accounts/login/:id` | antigravity-accounts:127 | components/settings/accounts/antigravity-accounts-section.tsx |
| POST | `/api/antigravity-accounts/login/:id/callback` | antigravity-accounts:98 | components/settings/accounts/antigravity-accounts-section.tsx |
| GET | `/api/antigravity-accounts/login/:id/status` | antigravity-accounts:122 | components/settings/accounts/antigravity-accounts-section.tsx |
| POST | `/api/antigravity-accounts/pick` | antigravity-accounts:42 | lib/api-settings.ts |
| PUT | `/api/antigravity-accounts/strategy` | antigravity-accounts:48 | components/settings/accounts/antigravity-accounts-section.tsx |
| GET | `/api/antigravity-accounts/usage` | antigravity-accounts:37 | components/chat/antigravity-usage-panel.tsx |

## approval-rules

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/approval-rules` | approval-rules:19 | components/settings/remembered-approvals-section.tsx |
| DELETE | `/api/approval-rules/:id` | approval-rules:33 | components/settings/remembered-approvals-section.tsx |
| PUT | `/api/approval-rules/enabled` | approval-rules:24 | components/settings/remembered-approvals-section.tsx |

## assistant

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/assistant/cards` | assistant-cards:28 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/answer` | assistant-cards:67 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/choose` | assistant-cards:109 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/dismiss` | assistant-cards:133 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/ok` | assistant-cards:109 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/reply` | assistant-cards:109 | lib/assistant-cards-api.ts |
| POST | `/api/assistant/cards/:id/restore` | assistant-cards:144 | lib/assistant-cards-api.ts |
| GET | `/api/assistant/cards/open` | assistant-cards:49 | lib/assistant-cards-api.ts |
| GET | `/api/assistant/main-session` | assistant-managers:28 | hooks/use-assistant-main-session.ts |
| PUT | `/api/assistant/main-session` | assistant-managers:30 | hooks/use-assistant-main-session.ts |
| GET | `/api/assistant/managers` | assistant-managers:44 | hooks/use-manager-chats.ts |
| DELETE | `/api/assistant/managers/:project` | assistant-managers:87 | components/chat/set-manager-chat-dialog.tsx |
| PATCH | `/api/assistant/managers/:project` | assistant-managers:99 | components/chat/set-manager-chat-dialog.tsx |
| PUT | `/api/assistant/managers/:project` | assistant-managers:73 | components/chat/set-manager-chat-dialog.tsx |
| GET | `/api/assistant/managers/:project/check` | assistant-managers:53 | — |
| POST | `/api/assistant/managers/:project/create` | assistant-manager-rules:72 | — |
| GET | `/api/assistant/managers/:project/rules` | assistant-manager-rules:29 | — |
| PUT | `/api/assistant/managers/:project/rules` | assistant-manager-rules:38 | — |
| POST | `/api/assistant/managers/:project/rules/decision` | assistant-manager-rules:53 | lib/assistant-cards-api.ts |
| GET | `/api/assistant/managers/:project/spec-actions` | assistant-managers:135 | — |
| POST | `/api/assistant/managers/:project/spec-actions/:id/undo` | assistant-managers:148 | — |
| GET | `/api/assistant/notes` | assistant-notes:39 | lib/assistant-settings-client.ts |
| POST | `/api/assistant/notes` | assistant-notes:47 | lib/assistant-settings-client.ts |
| DELETE | `/api/assistant/notes/:id` | assistant-notes:73 | lib/assistant-settings-client.ts |
| PATCH | `/api/assistant/notes/:id` | assistant-notes:57 | lib/assistant-settings-client.ts |
| GET | `/api/assistant/settings` | assistant-settings:56 | lib/assistant-settings-api.ts |
| PUT | `/api/assistant/settings` | assistant-settings:64 | lib/assistant-settings-api.ts |
| GET | `/api/assistant/settings-changes` | assistant-settings-changes:16 | — |
| POST | `/api/assistant/settings-changes/:id/undo` | assistant-settings-changes:24 | — |
| GET | `/api/assistant/telegram` | assistant-telegram:19 | hooks/use-assistant-telegram-binding.ts |
| POST | `/api/assistant/telegram/bind` | assistant-telegram:69 | hooks/use-assistant-telegram-binding.ts |
| GET | `/api/assistant/telegram/legacy-memories` | assistant-telegram:56 | components/settings/assistant-legacy-memories.tsx |
| GET | `/api/assistant/waiting` | assistant-cards:59 | lib/assistant-cards-api.ts |

## assistant-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/assistant-mcp` | index:265 | — |

## auth

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/auth/check` | index:291 | app.tsx |

## card-files

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/card-files/:id` | card-files:42 | — |
| GET | `/api/card-files/:id/info` | card-files:27 | — |

## chat

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/chat/sessions/read` | chat-global:58 | stores/notification-store.ts |
| GET | `/api/chat/sessions/running` | chat-global:26 | lib/sync-running-sessions.ts |
| GET | `/api/chat/sessions/status` | chat-global:41 | — |

## cli

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/cli/hello` | cli-hello:30 | — |

## cloud

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/cloud/alias` | cloud:106 | components/layout/cloud-alias-row.tsx |
| PATCH | `/api/cloud/alias` | cloud:119 | components/layout/cloud-alias-row.tsx |
| POST | `/api/cloud/link` | cloud:73 | components/layout/cloud-share-popover.tsx |
| POST | `/api/cloud/login` | cloud:42 | components/layout/cloud-share-popover.tsx |
| GET | `/api/cloud/login-url` | cloud:138 | components/layout/cloud-share-popover.tsx |
| POST | `/api/cloud/logout` | cloud:67 | components/layout/cloud-share-popover.tsx |
| GET | `/api/cloud/status` | cloud:24 | components/layout/cloud-share-popover.tsx |
| POST | `/api/cloud/unlink` | cloud:96 | components/layout/cloud-share-popover.tsx |

## codex-accounts

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/codex-accounts` | codex-accounts:19 | components/settings/accounts/use-codex-accounts.ts |
| DELETE | `/api/codex-accounts/:id` | codex-accounts:173 | components/settings/accounts/use-codex-accounts.ts |
| PATCH | `/api/codex-accounts/:id` | codex-accounts:49 | components/settings/accounts/use-codex-accounts.ts |
| POST | `/api/codex-accounts/:id/reset-credit` | codex-accounts:68 | components/settings/accounts/codex-reset-credit-button.tsx |
| POST | `/api/codex-accounts/api-key` | codex-accounts:89 | components/settings/accounts/use-codex-accounts.ts |
| POST | `/api/codex-accounts/browser-login` | codex-accounts:116 | — |
| DELETE | `/api/codex-accounts/browser-login/:id` | codex-accounts:140 | — |
| POST | `/api/codex-accounts/browser-login/:id/callback` | codex-accounts:125 | components/settings/accounts/use-codex-accounts.ts |
| GET | `/api/codex-accounts/browser-login/:id/status` | codex-accounts:135 | — |
| POST | `/api/codex-accounts/device-login` | codex-accounts:98 | — |
| DELETE | `/api/codex-accounts/device-login/:id` | codex-accounts:110 | — |
| GET | `/api/codex-accounts/device-login/:id/status` | codex-accounts:107 | — |
| POST | `/api/codex-accounts/export` | codex-accounts:150 | components/settings/accounts/use-codex-accounts.ts |
| POST | `/api/codex-accounts/import` | codex-accounts:165 | components/settings/accounts/use-codex-accounts.ts |
| POST | `/api/codex-accounts/pick` | codex-accounts:39 | lib/api-settings.ts |
| PUT | `/api/codex-accounts/strategy` | codex-accounts:80 | components/settings/accounts/use-codex-accounts.ts |
| GET | `/api/codex-accounts/usage` | codex-accounts:25 | components/settings/accounts/use-codex-accounts.ts |

## db

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/db/ai-approvals/:requestId` | database:87 | components/chat/db-execute-approval-card.tsx |
| GET | `/api/db/connections` | database:240 | components/database/connection-form/use-connection-form.ts |
| POST | `/api/db/connections` | database:390 | components/database/connection-form/use-connection-form.ts |
| DELETE | `/api/db/connections/:id` | database:488 | components/database/connection-form/use-connection-form.ts |
| GET | `/api/db/connections/:id` | database:372 | components/database/connection-form/use-connection-form.ts |
| PUT | `/api/db/connections/:id` | database:427 | components/database/connection-form/use-connection-form.ts |
| PUT | `/api/db/connections/:id/cell` | database:752 | — |
| POST | `/api/db/connections/:id/changeset/apply` | database-changeset:132 | — |
| POST | `/api/db/connections/:id/changeset/preview` | database-changeset:119 | — |
| GET | `/api/db/connections/:id/columns` | database-structure:67 | — |
| GET | `/api/db/connections/:id/config` | database:379 | components/database/connection-form/use-connection-form.ts |
| GET | `/api/db/connections/:id/data` | database:638 | — |
| GET | `/api/db/connections/:id/databases` | database-structure:43 | — |
| POST | `/api/db/connections/:id/disconnect` | database:576 | — |
| POST | `/api/db/connections/:id/duplicate` | database:359 | — |
| GET | `/api/db/connections/:id/export` | database:853 | — |
| POST | `/api/db/connections/:id/grid` | database-grid:85 | — |
| POST | `/api/db/connections/:id/grid/cell` | database-grid:307 | — |
| POST | `/api/db/connections/:id/grid/count` | database-grid:159 | — |
| POST | `/api/db/connections/:id/grid/export` | database-grid:239 | — |
| POST | `/api/db/connections/:id/grid/values` | database-grid:181 | — |
| GET | `/api/db/connections/:id/history` | database-query:182 | — |
| POST | `/api/db/connections/:id/impexp/export` | database-impexp:90 | — |
| POST | `/api/db/connections/:id/impexp/import` | database-impexp:169 | — |
| POST | `/api/db/connections/:id/login` | database:550 | components/database/connection-form/use-connection-form.ts |
| GET | `/api/db/connections/:id/object-sql` | database-structure:104 | — |
| GET | `/api/db/connections/:id/objects` | database-structure:55 | — |
| POST | `/api/db/connections/:id/query` | database:661 | components/database/object-tree/object-menus.ts |
| POST | `/api/db/connections/:id/query/cancel` | database-query:151 | — |
| POST | `/api/db/connections/:id/query/script` | database-query:57 | — |
| DELETE | `/api/db/connections/:id/row` | database:776 | — |
| POST | `/api/db/connections/:id/row` | database:828 | — |
| POST | `/api/db/connections/:id/rows/delete` | database:804 | — |
| GET | `/api/db/connections/:id/schema` | database:620 | components/editor/code-editor.tsx |
| GET | `/api/db/connections/:id/structure` | database-structure:79 | — |
| POST | `/api/db/connections/:id/structure/apply` | database-structure:228 | — |
| POST | `/api/db/connections/:id/structure/preview` | database-structure:208 | — |
| GET | `/api/db/connections/:id/tables` | database:603 | components/database/use-connections.ts |
| POST | `/api/db/connections/:id/test` | database:589 | — |
| POST | `/api/db/connections/export` | database:254 | components/database/explorer/db-explorer-store.ts |
| POST | `/api/db/connections/folder` | database:331 | components/database/explorer/db-explorer-store.ts |
| POST | `/api/db/connections/import` | database:271 | components/database/explorer/db-explorer-store.ts |
| GET | `/api/db/drivers` | database-drivers:13 | lib/db-drivers.ts |
| DELETE | `/api/db/drivers/:id` | database-drivers:27 | lib/db-drivers.ts |
| POST | `/api/db/drivers/:id/install` | database-drivers:16 | lib/db-drivers.ts |
| GET | `/api/db/grid-export/:ticket` | database-grid-export:197 | — |
| GET | `/api/db/impexp/jobs/:id` | database-impexp:288 | — |
| POST | `/api/db/impexp/jobs/:id/download` | database-impexp:303 | — |
| POST | `/api/db/impexp/jobs/:id/stop` | database-impexp:295 | — |
| PUT | `/api/db/impexp/uploads` | database-impexp:242 | components/database/impexp/impexp-upload.ts |
| DELETE | `/api/db/impexp/uploads/:id` | database-impexp:282 | components/database/impexp/impexp-upload.ts |
| POST | `/api/db/impexp/uploads/:id/preview` | database-impexp:259 | components/database/impexp/impexp-columns-dialog.tsx |
| GET | `/api/db/search` | database:895 | components/layout/command-palette.tsx |
| GET | `/api/db/ssh/agent` | database:77 | components/database/connection-form/connection-ssh-pane.tsx |
| POST | `/api/db/test` | database:511 | components/database/connection-form/use-connection-form.ts |

## db-tools-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/db-tools-mcp` | index | — |

## debug

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/debug/crash` | debug-crash:24 | — |

## design-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/design-mcp` | index:259 | — |

## design-preview

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/design-preview` | design-preview:65 | lib/design/api-designs.ts |
| GET | `/api/design-preview/content/:token/*` | design-preview:111 | — |

## design-shares

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/design-shares/address` | design-share-address:13 | lib/design/api-design-shares.ts |

## design-shots

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/design-shots/:file` | design-shots:12 | — |

## ext-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/ext-mcp` | index | — |

## extensions

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/extensions` | extensions:18 | components/settings/extension-manager-section.tsx |
| DELETE | `/api/extensions/:id{.+}` | extensions:65 | components/settings/extension-manager-section.tsx |
| GET | `/api/extensions/:id{.+}` | extensions:29 | components/settings/extension-manager-section.tsx |
| PATCH | `/api/extensions/:id{.+}` | extensions:77 | components/settings/extension-manager-section.tsx |
| POST | `/api/extensions/commands/execute` | extensions:13 | — |
| GET | `/api/extensions/contributions` | extensions:24 | lib/extensions-live-refresh.ts |
| POST | `/api/extensions/dev-link` | extensions:51 | components/settings/extension-manager-section.tsx |
| POST | `/api/extensions/install` | extensions:37 | components/settings/extension-manager-section.tsx |

## feature-intros

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/feature-intros` | feature-intros:32 | lib/onboarding/feature-intros-client.ts |
| POST | `/api/feature-intros/:id/answer` | feature-intros:40 | — |
| POST | `/api/feature-intros/:id/seen-in-settings` | feature-intros:50 | — |
| POST | `/api/feature-intros/:id/skip` | feature-intros:48 | — |

## fs

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/fs/browse` | fs-browse:41 | components/database/query/use-query-file-save.tsx |
| POST | `/api/fs/copy` | fs-ops:44 | lib/fs-api.ts |
| DELETE | `/api/fs/delete` | fs-ops:115 | components/os-explorer/actions/explorer-actions-upload.ts |
| GET | `/api/fs/docx-html` | fs-browse:190 | components/editor/docx-preview.tsx |
| POST | `/api/fs/download/token` | fs-browse:86 | lib/file-download.ts |
| GET | `/api/fs/list` | fs-browse:57 | components/layout/command-palette.tsx |
| POST | `/api/fs/locate` | fs-locate:21 | lib/file-browser-locate.ts |
| POST | `/api/fs/mkdir` | fs-browse:229 | components/ui/file-browser-picker.tsx |
| POST | `/api/fs/move` | fs-ops:57 | lib/fs-api.ts |
| GET | `/api/fs/probe` | fs-browse:165 | — |
| GET | `/api/fs/raw` | fs-browse:102 | components/chat/message-media.tsx |
| GET | `/api/fs/read` | fs-browse:70 | components/chat/background-output-panel.tsx |
| POST | `/api/fs/rename` | fs-ops:70 | lib/fs-api.ts |
| DELETE | `/api/fs/rmdir` | fs-ops:118 | components/ui/file-browser-picker.tsx |
| GET | `/api/fs/stat` | fs-ops:33 | components/os-explorer/mobile/mobile-more-sheet.tsx |
| POST | `/api/fs/touch` | fs-ops:83 | lib/fs-api.ts |
| DELETE | `/api/fs/transcode` | fs-browse:187 | — |
| GET | `/api/fs/transcode` | fs-browse:176 | — |
| PUT | `/api/fs/upload` | fs-upload:21 | lib/fs-api.ts |
| PUT | `/api/fs/write` | fs-browse:245 | components/database/query/use-query-file-save.tsx |
| GET | `/api/fs/xlsx-sheet` | fs-browse:210 | components/editor/xlsx-preview.tsx |

## group-chat

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/group-chat` | group-chat:40 | lib/api-group-chat.ts |
| POST | `/api/group-chat` | group-chat:47 | lib/api-group-chat.ts |
| DELETE | `/api/group-chat/:id` | group-chat:260 | — |
| GET | `/api/group-chat/:id` | group-chat:81 | — |
| PATCH | `/api/group-chat/:id` | group-chat:90 | — |
| GET | `/api/group-chat/:id/feed` | group-chat:185 | — |
| POST | `/api/group-chat/:id/members` | group-chat:107 | — |
| DELETE | `/api/group-chat/:id/members/:memberId` | group-chat:167 | — |
| PATCH | `/api/group-chat/:id/members/:memberId` | group-chat:131 | — |
| POST | `/api/group-chat/:id/message` | group-chat:220 | — |
| POST | `/api/group-chat/:id/resume` | group-chat:247 | — |
| POST | `/api/group-chat/:id/stop` | group-chat:239 | — |
| GET | `/api/group-chat/:id/transcript` | group-chat:200 | — |

## health

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/health` | index:201 | components/layout/upgrade-button.tsx |

## html-preview

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/html-preview` | html-preview:47 | components/editor/html-preview.tsx |
| GET | `/api/html-preview/content/:token/*` | html-preview:82 | — |

## info

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/info` | index:204 | stores/settings-store.ts |

## jira

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/jira/config` | jira-config-routes:18 | stores/jira-store.ts |
| DELETE | `/api/jira/config/:projectId` | jira-config-routes:68 | stores/jira-store.ts |
| GET | `/api/jira/config/:projectId` | jira-config-routes:23 | stores/jira-store.ts |
| PUT | `/api/jira/config/:projectId` | jira-config-routes:46 | stores/jira-store.ts |
| POST | `/api/jira/config/:projectId/test` | jira-config-routes:77 | stores/jira-store.ts |
| GET | `/api/jira/config/projects` | jira-config-routes:13 | stores/jira-store.ts |
| GET | `/api/jira/metadata/:configId/:field` | jira-watcher-routes:319 | — |
| GET | `/api/jira/metadata/:configId/assignees` | jira-watcher-routes:312 | components/jira/jira-filter-builder.tsx |
| GET | `/api/jira/metadata/:configId/projects` | jira-watcher-routes:305 | components/jira/jira-filter-builder.tsx |
| GET | `/api/jira/results` | jira-watcher-routes:181 | stores/jira-store.ts |
| DELETE | `/api/jira/results/:id` | jira-watcher-routes:203 | stores/jira-store.ts |
| GET | `/api/jira/results/:id` | jira-watcher-routes:197 | stores/jira-store.ts |
| POST | `/api/jira/results/:id/cancel` | jira-watcher-routes:162 | stores/jira-store.ts |
| POST | `/api/jira/results/:id/debug` | jira-watcher-routes:131 | stores/jira-store.ts |
| PATCH | `/api/jira/results/:id/read` | jira-watcher-routes:169 | stores/jira-store.ts |
| POST | `/api/jira/results/:id/resume` | jira-watcher-routes:147 | stores/jira-store.ts |
| POST | `/api/jira/results/manual` | jira-watcher-routes:212 | — |
| GET | `/api/jira/results/stats` | jira-watcher-routes:193 | — |
| GET | `/api/jira/results/unread-count` | jira-watcher-routes:175 | stores/jira-store.ts |
| GET | `/api/jira/search/:configId` | jira-watcher-routes:232 | — |
| GET | `/api/jira/ticket/:configId/:issueKey` | jira-watcher-routes:248 | components/jira/jira-ticket-detail.tsx |
| PUT | `/api/jira/ticket/:configId/:issueKey` | jira-watcher-routes:261 | components/jira/jira-ticket-detail.tsx |
| POST | `/api/jira/ticket/:configId/:issueKey/transition` | jira-watcher-routes:288 | components/jira/jira-ticket-detail.tsx |
| GET | `/api/jira/ticket/:configId/:issueKey/transitions` | jira-watcher-routes:275 | components/jira/jira-ticket-detail.tsx |
| GET | `/api/jira/watchers` | jira-watcher-routes:28 | stores/jira-store.ts |
| POST | `/api/jira/watchers` | jira-watcher-routes:40 | stores/jira-store.ts |
| DELETE | `/api/jira/watchers/:id` | jira-watcher-routes:83 | stores/jira-store.ts |
| PUT | `/api/jira/watchers/:id` | jira-watcher-routes:62 | stores/jira-store.ts |
| POST | `/api/jira/watchers/:id/pull` | jira-watcher-routes:103 | stores/jira-store.ts |
| GET | `/api/jira/watchers/:id{[0-9]+}` | jira-watcher-routes:34 | stores/jira-store.ts |
| POST | `/api/jira/watchers/pull-all` | jira-watcher-routes:113 | — |
| POST | `/api/jira/watchers/test-jql` | jira-watcher-routes:90 | stores/jira-store.ts |

## journal

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/journal/day/:day` | journal:78 | lib/journal/journal-client.ts |
| PUT | `/api/journal/day/:day` | journal:91 | lib/journal/journal-client.ts |
| GET | `/api/journal/day/:day/history` | journal:111 | lib/journal/journal-client.ts |
| GET | `/api/journal/days` | journal:58 | lib/journal/journal-client.ts |
| POST | `/api/journal/history/:id/undo` | journal:119 | lib/journal/journal-client.ts |
| GET | `/api/journal/settings` | journal:134 | lib/journal/journal-client.ts |
| PUT | `/api/journal/settings` | journal:140 | lib/journal/journal-client.ts |
| POST | `/api/journal/summary` | journal:164 | lib/journal/journal-client.ts |
| GET | `/api/journal/today` | journal:76 | lib/journal/journal-client.ts |

## logs

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/logs` | logs:52 | components/logs/logs-client.ts |
| GET | `/api/logs/around` | logs:62 | components/logs/logs-client.ts |
| GET | `/api/logs/environment` | logs:148 | components/logs/logs-client.ts |
| GET | `/api/logs/github/duplicates` | logs:152 | components/logs/logs-client.ts |
| GET | `/api/logs/github/labels` | logs:150 | components/logs/logs-client.ts |
| GET | `/api/logs/issues` | logs:72 | components/logs/logs-client.ts |
| POST | `/api/logs/issues/:id/dismiss` | logs:107 | — |
| POST | `/api/logs/issues/:id/undismiss` | logs:112 | — |
| POST | `/api/logs/issues/analyze` | logs:89 | components/logs/logs-client.ts |
| POST | `/api/logs/issues/auto` | logs:95 | components/logs/logs-client.ts |
| GET | `/api/logs/issues/summary` | logs:80 | components/logs/logs-client.ts |
| POST | `/api/logs/issues/undismiss-all` | logs:102 | components/logs/logs-client.ts |
| GET | `/api/logs/recent` | index:221 | — |
| POST | `/api/logs/report/draft` | logs:138 | components/logs/logs-client.ts |

## loopback

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/loopback/callback` | oauth-loopback:38 | components/terminal/terminal-finish-login.tsx |

## lsp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/lsp/install` | lsp:94 | components/settings/language-servers-section.tsx |
| GET | `/api/lsp/servers` | lsp:82 | components/settings/language-servers-section.tsx |
| POST | `/api/lsp/uninstall` | lsp:104 | components/settings/language-servers-section.tsx |

## mcp-auth

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/mcp-auth/callback` | index:252 | — |
| DELETE | `/api/mcp-auth/flows/:id` | mcp-auth:73 | lib/api-mcp-auth.ts |
| GET | `/api/mcp-auth/flows/:id` | mcp-auth:56 | lib/api-mcp-auth.ts |
| POST | `/api/mcp-auth/flows/:id/callback` | mcp-auth:62 | lib/api-mcp-auth.ts |
| POST | `/api/mcp-auth/flows/:id/confirm` | mcp-auth:71 | lib/api-mcp-auth.ts |
| POST | `/api/mcp-auth/start` | mcp-auth:43 | lib/api-mcp-auth.ts |
| GET | `/api/mcp-auth/status` | mcp-auth:31 | — |

## memory

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| DELETE | `/api/memory/embedding/install` | memory:265 | components/settings/memory-embedding-source.tsx |
| POST | `/api/memory/embedding/install` | memory:260 | components/settings/memory-embedding-source.tsx |
| POST | `/api/memory/embedding/test` | memory:270 | components/settings/memory-embedding-source.tsx |
| PUT | `/api/memory/settings` | memory:232 | components/settings/memory-embedding-source.tsx |
| GET | `/api/memory/status` | memory:176 | — |
| POST | `/api/memory/sync` | memory:223 | lib/api-memory.ts |

## notifications

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| DELETE | `/api/notifications/fcm` | notifications:135 | components/settings/firebase-push-card.tsx |
| GET | `/api/notifications/fcm` | notifications:123 | components/settings/firebase-push-card.tsx |
| PUT | `/api/notifications/fcm` | notifications:126 | components/settings/firebase-push-card.tsx |
| GET | `/api/notifications/feed` | notifications:228 | — |
| POST | `/api/notifications/feed/:id/read` | notifications:255 | — |
| POST | `/api/notifications/feed/:id/unread` | notifications:268 | — |
| POST | `/api/notifications/feed/read-all` | notifications:250 | — |
| DELETE | `/api/notifications/ntfy` | notifications:213 | components/settings/notifications-settings-section.tsx |
| GET | `/api/notifications/ntfy` | notifications:183 | components/settings/notifications-settings-section.tsx |
| PUT | `/api/notifications/ntfy` | notifications:190 | components/settings/notifications-settings-section.tsx |
| POST | `/api/notifications/ntfy/test` | notifications:218 | components/settings/notifications-settings-section.tsx |
| GET | `/api/notifications/push` | notifications:59 | components/settings/notifications-settings-section.tsx |
| POST | `/api/notifications/push/subscribe` | notifications:64 | lib/web-push-client.ts |
| POST | `/api/notifications/push/test` | notifications:93 | components/settings/notifications-settings-section.tsx |
| POST | `/api/notifications/push/unsubscribe` | notifications:84 | components/settings/notifications-settings-section.tsx |
| GET | `/api/notifications/settings` | notifications:47 | components/settings/notifications-settings-section.tsx |
| PUT | `/api/notifications/settings` | notifications:51 | components/settings/notifications-settings-section.tsx |
| GET | `/api/notifications/telegram` | notifications:140 | components/settings/notifications-settings-section.tsx |
| DELETE | `/api/notifications/telegram/chats/:chatId` | notifications:171 | components/settings/notifications-settings-section.tsx |
| DELETE | `/api/notifications/telegram/connect` | notifications:165 | components/settings/notifications-settings-section.tsx |
| POST | `/api/notifications/telegram/connect` | notifications:156 | components/settings/notifications-settings-section.tsx |

## org

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/org` | org:37 | components/org-chart/org-chart-app.tsx |
| POST | `/api/org/agents` | org:93 | — |
| POST | `/api/org/departments` | org:178 | — |
| DELETE | `/api/org/departments/:id` | org:210 | — |
| PATCH | `/api/org/departments/:id` | org:193 | — |
| POST | `/api/org/members` | org:56 | — |
| DELETE | `/api/org/members/:sessionId` | org:166 | — |
| PATCH | `/api/org/members/:sessionId` | org:120 | — |
| POST | `/api/org/members/:sessionId/archive` | org:143 | — |
| POST | `/api/org/members/:sessionId/restore` | org:154 | — |
| GET | `/api/org/rules/history` | org-rules:75 | — |
| GET | `/api/org/rules/layer` | org-rules:39 | components/org-rules/org-rules-api.ts |
| PUT | `/api/org/rules/layer` | org-rules:49 | components/org-rules/org-rules-api.ts |
| POST | `/api/org/rules/layer/decision` | org-rules:62 | components/org-rules/org-rules-api.ts |
| GET | `/api/org/rules/merged` | org-rules:29 | components/org-rules/org-rules-api.ts |
| PUT | `/api/org/settings` | org:48 | components/org-chart/org-chart-app.tsx |

## preview

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/preview/tunnel` | port-forwarding:37 | — |
| DELETE | `/api/preview/tunnel/:port{[0-9]+}` | port-forwarding:61 | — |
| GET | `/api/preview/tunnels` | port-forwarding:75 | — |

## project/chat

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| DELETE | `/api/project/:projectName/chat/drafts/:sessionId` | chat:1199 | hooks/use-draft.ts |
| GET | `/api/project/:projectName/chat/drafts/:sessionId` | chat:1169 | hooks/use-draft.ts |
| PUT | `/api/project/:projectName/chat/drafts/:sessionId` | chat:1181 | hooks/use-draft.ts |
| GET | `/api/project/:projectName/chat/pre-compact-messages` | chat:1041 | hooks/use-chat.ts |
| POST | `/api/project/:projectName/chat/prepare` | chat-prepare:14 | lib/new-chat-prepare-client.ts |
| POST | `/api/project/:projectName/chat/prewarm` | chat:286 | hooks/use-chat-prewarm.ts |
| GET | `/api/project/:projectName/chat/providers` | chat:186 | lib/chat-preparation-cache.ts |
| GET | `/api/project/:projectName/chat/providers/:providerId/effort-status` | chat:215 | — |
| GET | `/api/project/:projectName/chat/providers/:providerId/models` | chat:197 | components/chat/model-selector.tsx |
| GET | `/api/project/:projectName/chat/search` | chat:244 | hooks/use-chat-search.ts |
| DELETE | `/api/project/:projectName/chat/sessions` | chat:364 | components/chat/chat-history-panel.tsx |
| GET | `/api/project/:projectName/chat/sessions` | chat:227 | components/chat/chat-history-panel.tsx |
| POST | `/api/project/:projectName/chat/sessions` | chat:307 | components/chat/chat-history-panel.tsx |
| DELETE | `/api/project/:projectName/chat/sessions/:id` | chat-session-delete:57 | components/chat/chat-history-panel.tsx |
| PATCH | `/api/project/:projectName/chat/sessions/:id` | chat:450 | components/chat/chat-history-panel.tsx |
| PUT | `/api/project/:projectName/chat/sessions/:id/account` | chat:475 | components/chat/chat-tab.tsx |
| PUT | `/api/project/:projectName/chat/sessions/:id/archive` | chat:529 | — |
| GET | `/api/project/:projectName/chat/sessions/:id/bookmarks` | chat-session-bookmarks:11 | — |
| DELETE | `/api/project/:projectName/chat/sessions/:id/bookmarks/:turnId` | chat-session-bookmarks:24 | — |
| PUT | `/api/project/:projectName/chat/sessions/:id/bookmarks/:turnId` | chat-session-bookmarks:14 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/cancel` | chat-headless:80 | — |
| GET | `/api/project/:projectName/chat/sessions/:id/context-usage` | chat:875 | components/chat/context-meter.tsx |
| GET | `/api/project/:projectName/chat/sessions/:id/debug` | chat:802 | components/chat/session-debug-dialog.tsx |
| GET | `/api/project/:projectName/chat/sessions/:id/design` | chat:259 | hooks/use-design-session-redirect.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/export.md` | chat-session-turns:86 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/file-changes` | chat-file-changes:67 | lib/session-file-changes-client.ts |
| POST | `/api/project/:projectName/chat/sessions/:id/file-changes/answer` | chat-file-changes:153 | — |
| GET | `/api/project/:projectName/chat/sessions/:id/file-changes/count` | chat-file-changes:89 | — |
| GET | `/api/project/:projectName/chat/sessions/:id/file-changes/diff` | chat-file-changes:238 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/file-changes/revert-turn` | chat-file-changes:199 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/file-changes/reviewed` | chat-file-changes:102 | — |
| GET | `/api/project/:projectName/chat/sessions/:id/file-changes/turns` | chat-file-changes:224 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/file-changes/undo` | chat-file-changes:169 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/fork` | chat:646 | components/chat/chat-tab.tsx |
| GET | `/api/project/:projectName/chat/sessions/:id/images` | chat:940 | components/chat/session-debug-dialog.tsx |
| POST | `/api/project/:projectName/chat/sessions/:id/images/strip` | chat:963 | components/chat/session-debug-dialog.tsx |
| GET | `/api/project/:projectName/chat/sessions/:id/links` | session-collab:67 | lib/session-collab-client.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/messages` | chat:265 | hooks/use-chat.ts |
| POST | `/api/project/:projectName/chat/sessions/:id/messages` | chat-headless:50 | hooks/use-chat.ts |
| DELETE | `/api/project/:projectName/chat/sessions/:id/pin` | chat:515 | components/chat/chat-history-panel.tsx |
| PUT | `/api/project/:projectName/chat/sessions/:id/pin` | chat:504 | components/chat/chat-history-panel.tsx |
| POST | `/api/project/:projectName/chat/sessions/:id/read` | chat:569 | stores/notification-store.ts |
| POST | `/api/project/:projectName/chat/sessions/:id/side-question` | chat:894 | components/chat/side-question-panel.tsx |
| POST | `/api/project/:projectName/chat/sessions/:id/stop-children` | session-collab:95 | lib/session-collab-client.ts |
| POST | `/api/project/:projectName/chat/sessions/:id/stop-waiting` | session-collab:84 | lib/session-collab-client.ts |
| DELETE | `/api/project/:projectName/chat/sessions/:id/tag` | chat:620 | components/chat/chat-history-panel.tsx |
| PATCH | `/api/project/:projectName/chat/sessions/:id/tag` | chat:604 | components/chat/chat-history-panel.tsx |
| GET | `/api/project/:projectName/chat/sessions/:id/tasks` | chat:1006 | hooks/use-tasks.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/turn-window` | chat-turn-window:167 | hooks/use-history-window.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/turns` | chat-session-turns:50 | lib/resolve-turn-id.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/turns/:turnId` | chat-session-turns:66 | — |
| POST | `/api/project/:projectName/chat/sessions/:id/unread` | chat:587 | stores/notification-store.ts |
| GET | `/api/project/:projectName/chat/sessions/:id/usage` | chat:845 | components/chat/session-debug-dialog.tsx |
| PATCH | `/api/project/:projectName/chat/sessions/bulk-tag` | chat:432 | — |
| GET | `/api/project/:projectName/chat/sessions/running` | chat:559 | — |
| GET | `/api/project/:projectName/chat/sessions/unread` | chat:543 | stores/notification-store.ts |
| GET | `/api/project/:projectName/chat/slash-items` | chat:98 | lib/slash-items-cache.ts |
| DELETE | `/api/project/:projectName/chat/slash-items/cache` | chat:119 | components/chat/slash-command-picker.tsx |
| POST | `/api/project/:projectName/chat/slash-recents` | chat:133 | components/chat/chat-tab.tsx |
| POST | `/api/project/:projectName/chat/upload` | chat:1075 | lib/chat-upload-client.ts |
| DELETE | `/api/project/:projectName/chat/uploads/:filename` | chat:1112 | lib/chat-upload-client.ts |
| GET | `/api/project/:projectName/chat/uploads/:filename` | chat:1128 | lib/chat-upload-client.ts |
| GET | `/api/project/:projectName/chat/usage` | chat:153 | hooks/use-usage.ts |

## project/designs

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/designs` | designs:33 | lib/design/api-designs.ts |
| POST | `/api/project/:projectName/designs` | designs:43 | lib/design/api-designs.ts |
| DELETE | `/api/project/:projectName/designs/:slug` | designs:77 | lib/design/api-design-comments.ts |
| GET | `/api/project/:projectName/designs/:slug` | designs:58 | lib/design/api-design-comments.ts |
| PATCH | `/api/project/:projectName/designs/:slug` | designs:66 | lib/design/api-design-comments.ts |
| POST | `/api/project/:projectName/designs/:slug/check/:requestId` | design-check:22 | components/design/canvas/use-design-canvas-check.ts |
| GET | `/api/project/:projectName/designs/:slug/comments` | design-comments:34 | — |
| POST | `/api/project/:projectName/designs/:slug/comments` | design-comments:44 | — |
| DELETE | `/api/project/:projectName/designs/:slug/comments/:id` | design-comments:74 | — |
| PATCH | `/api/project/:projectName/designs/:slug/comments/:id` | design-comments:64 | — |
| POST | `/api/project/:projectName/designs/:slug/comments/:id/replies` | design-comments:84 | — |
| DELETE | `/api/project/:projectName/designs/:slug/comments/:id/replies/:replyId` | design-comments:106 | — |
| PATCH | `/api/project/:projectName/designs/:slug/comments/:id/replies/:replyId` | design-comments:95 | — |
| POST | `/api/project/:projectName/designs/:slug/comments/context` | design-comments:54 | — |
| GET | `/api/project/:projectName/designs/:slug/export/html` | design-export:61 | — |
| GET | `/api/project/:projectName/designs/:slug/export/zip` | design-export:51 | — |
| GET | `/api/project/:projectName/designs/:slug/history` | designs:88 | — |
| POST | `/api/project/:projectName/designs/:slug/history/:id/restore` | designs:96 | — |
| GET | `/api/project/:projectName/designs/:slug/shares` | design-shares:30 | lib/design/api-design-shares.ts |
| POST | `/api/project/:projectName/designs/:slug/shares` | design-shares:38 | lib/design/api-design-shares.ts |
| DELETE | `/api/project/:projectName/designs/:slug/shares/:id` | design-shares:83 | — |
| PATCH | `/api/project/:projectName/designs/:slug/shares/:id` | design-shares:61 | — |
| GET | `/api/project/:projectName/designs/:slug/shares/:id/changes` | design-shares:53 | — |
| DELETE | `/api/project/:projectName/designs/:slug/shares/:id/comments` | design-shares:75 | — |
| POST | `/api/project/:projectName/designs/:slug/style` | design-style:17 | — |
| GET | `/api/project/:projectName/designs/:slug/tweaks` | design-tweaks:19 | lib/design/api-design-tweaks.ts |
| POST | `/api/project/:projectName/designs/:slug/tweaks` | design-tweaks:27 | lib/design/api-design-tweaks.ts |
| POST | `/api/project/:projectName/designs/:slug/undo` | design-undo:18 | — |
| GET | `/api/project/:projectName/designs/systems` | design-systems:16 | lib/design/api-design-systems.ts |
| POST | `/api/project/:projectName/designs/systems` | design-systems:24 | lib/design/api-design-systems.ts |
| DELETE | `/api/project/:projectName/designs/systems/:id` | design-systems:53 | — |
| GET | `/api/project/:projectName/designs/systems/:id` | design-systems:34 | — |
| PATCH | `/api/project/:projectName/designs/systems/:id` | design-systems:42 | — |
| POST | `/api/project/:projectName/designs/systems/:id/showcase` | design-systems:75 | — |
| GET | `/api/project/:projectName/designs/systems/:id/stale` | design-systems:64 | — |

## project/files

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/files/compare` | files:352 | components/editor/diff-viewer.tsx |
| POST | `/api/project/:projectName/files/copy` | files:518 | — |
| POST | `/api/project/:projectName/files/create` | files:287 | components/explorer/file-tree.tsx |
| DELETE | `/api/project/:projectName/files/delete` | files:337 | components/explorer/file-actions.tsx |
| GET | `/api/project/:projectName/files/docx-html` | files:218 | components/editor/docx-preview.tsx |
| POST | `/api/project/:projectName/files/download/token` | file-download:14 | lib/file-download.ts |
| GET | `/api/project/:projectName/files/download/zip` | file-download:20 | lib/file-download.ts |
| GET | `/api/project/:projectName/files/index` | files:96 | stores/file-store.ts |
| GET | `/api/project/:projectName/files/index/search` | files:126 | hooks/use-remote-file-search.ts |
| GET | `/api/project/:projectName/files/list` | files:36 | components/onboarding/onboarding-file-help.tsx |
| POST | `/api/project/:projectName/files/list-batch` | files:56 | stores/file-store.ts |
| POST | `/api/project/:projectName/files/move` | files:503 | components/explorer/use-tree-row-dnd.ts |
| GET | `/api/project/:projectName/files/probe` | files:195 | — |
| GET | `/api/project/:projectName/files/raw` | files:155 | components/editor/diff-viewer.tsx |
| GET | `/api/project/:projectName/files/read` | files:257 | components/editor/code-editor.tsx |
| POST | `/api/project/:projectName/files/rename` | files:372 | components/explorer/file-tree.tsx |
| POST | `/api/project/:projectName/files/replace` | files:489 | lib/search/search-client.ts |
| GET | `/api/project/:projectName/files/resolve` | files:387 | — |
| GET | `/api/project/:projectName/files/search` | files:454 | lib/search/search-client.ts |
| DELETE | `/api/project/:projectName/files/transcode` | files:215 | — |
| GET | `/api/project/:projectName/files/transcode` | files:205 | — |
| GET | `/api/project/:projectName/files/tree` | files:143 | — |
| POST | `/api/project/:projectName/files/upload` | files:302 | components/explorer/use-file-upload-drag.ts |
| PUT | `/api/project/:projectName/files/write` | files:272 | components/editor/code-editor.tsx |
| GET | `/api/project/:projectName/files/xlsx-sheet` | files:241 | components/editor/xlsx-preview.tsx |

## project/git

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/git/blame` | git:500 | — |
| GET | `/api/project/:projectName/git/branch-diff` | git:263 | — |
| POST | `/api/project/:projectName/git/branch/create` | git:797 | — |
| POST | `/api/project/:projectName/git/branch/delete` | git:843 | — |
| GET | `/api/project/:projectName/git/branches` | git:381 | — |
| GET | `/api/project/:projectName/git/changes` | git:141 | — |
| GET | `/api/project/:projectName/git/changes/file` | git:150 | — |
| POST | `/api/project/:projectName/git/checkout` | git:826 | — |
| POST | `/api/project/:projectName/git/cherry-pick` | git:877 | — |
| POST | `/api/project/:projectName/git/commit` | git:649 | — |
| GET | `/api/project/:projectName/git/commit-draft` | git:162 | — |
| PUT | `/api/project/:projectName/git/commit-draft` | git:174 | — |
| GET | `/api/project/:projectName/git/commit-line` | git:543 | — |
| POST | `/api/project/:projectName/git/commit-message` | git:191 | — |
| POST | `/api/project/:projectName/git/commit/undo` | git:724 | — |
| GET | `/api/project/:projectName/git/diff` | git:224 | — |
| GET | `/api/project/:projectName/git/diff-stat` | git:239 | — |
| POST | `/api/project/:projectName/git/discard` | git:442 | — |
| POST | `/api/project/:projectName/git/discard-hunks` | git:626 | — |
| POST | `/api/project/:projectName/git/discard/undo` | git:213 | — |
| GET | `/api/project/:projectName/git/discards` | git:204 | — |
| POST | `/api/project/:projectName/git/fetch` | git:421 | — |
| GET | `/api/project/:projectName/git/file-blob` | git:337 | — |
| GET | `/api/project/:projectName/git/file-diff` | git:280 | — |
| GET | `/api/project/:projectName/git/file-full-diff` | git:300 | — |
| GET | `/api/project/:projectName/git/graph` | git:368 | — |
| GET | `/api/project/:projectName/git/hunks` | git:561 | — |
| GET | `/api/project/:projectName/git/index-base` | git:519 | — |
| POST | `/api/project/:projectName/git/merge` | git:860 | — |
| POST | `/api/project/:projectName/git/operation/:action{abort|continue}` | git:747 | — |
| GET | `/api/project/:projectName/git/pr-url` | git:408 | — |
| POST | `/api/project/:projectName/git/publish` | git:709 | — |
| POST | `/api/project/:projectName/git/pull` | git:697 | — |
| POST | `/api/project/:projectName/git/push` | git:671 | — |
| GET | `/api/project/:projectName/git/refs` | git:399 | — |
| GET | `/api/project/:projectName/git/repos` | git:121 | stores/git-repo-store.ts |
| POST | `/api/project/:projectName/git/revert` | git:893 | — |
| POST | `/api/project/:projectName/git/stage` | git:469 | — |
| POST | `/api/project/:projectName/git/stage-hunks` | git:597 | — |
| POST | `/api/project/:projectName/git/stash` | git:769 | — |
| POST | `/api/project/:projectName/git/stash/apply` | git:784 | — |
| POST | `/api/project/:projectName/git/stash/drop` | git:784 | — |
| POST | `/api/project/:projectName/git/stash/pop` | git:784 | — |
| GET | `/api/project/:projectName/git/stashes` | git:757 | — |
| GET | `/api/project/:projectName/git/status` | git:130 | — |
| POST | `/api/project/:projectName/git/tag` | git:909 | — |
| POST | `/api/project/:projectName/git/unstage` | git:482 | — |
| POST | `/api/project/:projectName/git/unstage-hunks` | git:610 | — |
| POST | `/api/project/:projectName/git/worktree/add` | git:940 | — |
| POST | `/api/project/:projectName/git/worktree/prune` | git:978 | — |
| POST | `/api/project/:projectName/git/worktree/remove` | git:960 | — |
| GET | `/api/project/:projectName/git/worktrees` | git:929 | — |

## project/lsp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/project/:projectName/lsp/install` | lsp:69 | hooks/use-lsp.ts |
| GET | `/api/project/:projectName/lsp/status` | lsp:45 | — |

## project/shell

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/project/:projectName/shell/run` | code-block-run:18 | components/shared/code-block-run-output.tsx |

## project/specs

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/specs` | specs:34 | lib/api-specs.ts |
| POST | `/api/project/:projectName/specs` | specs:42 | lib/api-specs.ts |
| GET | `/api/project/:projectName/specs/:slug` | specs:74 | — |
| POST | `/api/project/:projectName/specs/:slug/approve/:phase` | specs:113 | — |
| PUT | `/api/project/:projectName/specs/:slug/checks` | specs:82 | — |
| POST | `/api/project/:projectName/specs/:slug/request-changes/:phase` | specs:139 | — |
| POST | `/api/project/:projectName/specs/:slug/run` | specs:183 | — |
| POST | `/api/project/:projectName/specs/:slug/session` | specs:92 | — |
| POST | `/api/project/:projectName/specs/:slug/stop` | specs:200 | — |
| POST | `/api/project/:projectName/specs/:slug/submit/:phase` | specs:103 | — |
| POST | `/api/project/:projectName/specs/:slug/suite/check` | specs:174 | — |
| POST | `/api/project/:projectName/specs/:slug/tasks/:id/:action` | specs:152 | — |
| POST | `/api/project/:projectName/specs/:slug/undo-manager-approval/:phase` | specs:125 | — |
| GET | `/api/project/:projectName/specs/by-session/:sessionId` | specs:66 | — |

## project/tags

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/tags` | tag-routes:18 | components/settings/tag-settings-section.tsx |
| POST | `/api/project/:projectName/tags` | tag-routes:31 | components/settings/tag-settings-section.tsx |
| DELETE | `/api/project/:projectName/tags/:id` | tag-routes:86 | — |
| PATCH | `/api/project/:projectName/tags/:id` | tag-routes:71 | — |
| PATCH | `/api/project/:projectName/tags/default-tag` | tag-routes:45 | — |
| POST | `/api/project/:projectName/tags/reset` | tag-routes:61 | — |

## project/workspace

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/project/:projectName/workspace` | workspace:10 | stores/panel-utils.ts |
| PUT | `/api/project/:projectName/workspace` | workspace:25 | stores/panel-utils.ts |

## projects

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/projects` | projects:22 | components/extensions/extension-webview.tsx |
| POST | `/api/projects` | projects:32 | components/extensions/extension-webview.tsx |
| DELETE | `/api/projects/:name` | projects:299 | components/projects/project-list.tsx |
| PATCH | `/api/projects/:name` | projects:271 | components/projects/project-list.tsx |
| PATCH | `/api/projects/:name/color` | projects:122 | stores/project-store.ts |
| DELETE | `/api/projects/:name/image` | projects:179 | components/layout/project-avatar.tsx |
| GET | `/api/projects/:name/image` | projects:201 | components/layout/project-avatar.tsx |
| POST | `/api/projects/:name/image` | projects:142 | components/layout/project-avatar.tsx |
| GET | `/api/projects/:name/settings` | projects:220 | lib/api-files-settings.ts |
| PATCH | `/api/projects/:name/settings` | projects:234 | lib/api-files-settings.ts |
| POST | `/api/projects/git/clone` | projects:68 | components/layout/add-project-form.tsx |
| GET | `/api/projects/last-clone-dir` | projects:62 | components/layout/add-project-form.tsx |
| PATCH | `/api/projects/reorder` | projects:100 | stores/project-store.ts |
| GET | `/api/projects/suggest-dirs` | projects:50 | components/layout/add-project-form.tsx |

## proxy

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| OPTIONS | `/proxy/*` | proxy:42 | — |
| POST | `/proxy/:provider/v1/chat/completions` | proxy:141 | — |
| POST | `/proxy/:provider/v1/images/edits` | proxy:157 | — |
| POST | `/proxy/:provider/v1/images/generations` | proxy:148 | — |
| POST | `/proxy/:provider/v1/messages` | proxy:134 | — |
| GET | `/proxy/:provider/v1/models` | proxy:164 | — |
| GET | `/proxy/stats` | proxy:171 | — |
| POST | `/proxy/v1/chat/completions` | proxy:77 | — |
| POST | `/proxy/v1/messages` | proxy:55 | — |
| POST | `/proxy/v1/messages/count_tokens` | proxy:92 | — |

## remote-desktop

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/remote-desktop/capabilities` | remote-desktop:64 | components/remote-desktop/use-remote-desktop-readiness.ts |
| GET | `/api/remote-desktop/headless-helper` | remote-desktop:120 | components/settings/remote-desktop-headless-helper.tsx |
| POST | `/api/remote-desktop/headless-helper/:kind` | remote-desktop:136 | components/settings/remote-desktop-headless-helper.tsx |
| GET | `/api/remote-desktop/headless-helper/rescue` | remote-desktop:130 | components/remote-desktop/use-headless-rescue.ts |
| GET | `/api/remote-desktop/relay` | remote-desktop:218 | components/chat/settings-install-progress.tsx |
| POST | `/api/remote-desktop/relay/install` | remote-desktop:224 | components/settings/remote-desktop-settings-section.tsx |
| POST | `/api/remote-desktop/relay/uninstall` | remote-desktop:234 | components/settings/remote-desktop-settings-section.tsx |
| POST | `/api/remote-desktop/requirements/:id/:action` | remote-desktop:107 | components/remote-desktop/use-remote-desktop-readiness.ts |
| GET | `/api/remote-desktop/requirements/ffmpeg/install` | remote-desktop:83 | components/remote-desktop/ffmpeg-install-button.tsx |
| POST | `/api/remote-desktop/requirements/ffmpeg/install` | remote-desktop:89 | components/remote-desktop/ffmpeg-install-button.tsx |
| POST | `/api/remote-desktop/session` | remote-desktop:154 | components/remote-desktop/use-remote-desktop-connection.ts |
| POST | `/api/remote-desktop/whep/:ticket` | remote-desktop:175 | — |

## s

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/s` | design-share-guest:72 | — |
| ALL | `/s/*` | design-share-guest:73 | — |
| GET | `/s/:code` | design-share-guest:61 | — |
| GET | `/s/:code/comments` | design-share-guest-comments:77 | — |
| POST | `/s/:code/comments` | design-share-guest-comments:95 | — |
| DELETE | `/s/:code/comments/:id` | design-share-guest-comments:110 | — |
| PATCH | `/s/:code/comments/:id` | design-share-guest-comments:107 | — |
| POST | `/s/:code/comments/:id/replies` | design-share-guest-comments:101 | — |
| DELETE | `/s/:code/comments/:id/replies/:replyId` | design-share-guest-comments:118 | — |
| PATCH | `/s/:code/comments/:id/replies/:replyId` | design-share-guest-comments:115 | — |
| GET | `/s/:code/f/*` | design-share-guest-files:51 | — |
| GET | `/s/:code/info` | design-share-guest:37 | — |

## schedules

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/schedules` | schedules:66 | components/settings/schedules/schedule-form.tsx |
| POST | `/api/schedules` | schedules:100 | components/settings/schedules/schedule-form.tsx |
| DELETE | `/api/schedules/:id{[0-9]+}` | schedules:149 | components/chat/session-schedules-chip.tsx |
| GET | `/api/schedules/:id{[0-9]+}` | schedules:76 | components/chat/session-schedules-chip.tsx |
| PATCH | `/api/schedules/:id{[0-9]+}` | schedules:120 | components/chat/session-schedules-chip.tsx |
| POST | `/api/schedules/:id{[0-9]+}/dismiss` | schedules:86 | components/schedules/use-schedule-actions.ts |
| GET | `/api/schedules/:id{[0-9]+}/export` | schedules-script:77 | components/settings/schedules/schedule-row.tsx |
| GET | `/api/schedules/:id{[0-9]+}/logs` | schedules-script:38 | components/settings/schedules/schedule-logs-sheet.tsx |
| PATCH | `/api/schedules/:id{[0-9]+}/owner` | schedules-owners:48 | components/settings/schedules/schedule-owner-field.tsx |
| POST | `/api/schedules/:id{[0-9]+}/run-now` | schedules:168 | components/schedules/use-schedule-actions.ts |
| GET | `/api/schedules/:id{[0-9]+}/runs` | schedules:180 | hooks/use-schedules.ts |
| GET | `/api/schedules/:id{[0-9]+}/state` | schedules-script:45 | — |
| PUT | `/api/schedules/:id{[0-9]+}/state` | schedules-script:52 | — |
| POST | `/api/schedules/import` | schedules-script:92 | components/settings/schedules/schedule-import-sheet.tsx |
| GET | `/api/schedules/owners` | schedules-owners:35 | — |
| POST | `/api/schedules/owners` | schedules-owners:41 | — |

## sessions-collab

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/sessions-collab/approvals/:requestId` | session-collab:26 | lib/session-collab-client.ts |

## sessions-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/sessions-mcp` | index | — |

## settings

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/settings/ai` | settings:215 | lib/api-settings.ts |
| PUT | `/api/settings/ai` | settings:226 | lib/api-settings.ts |
| GET | `/api/settings/ai/providers/:id/effort-status` | settings:409 | — |
| GET | `/api/settings/ai/providers/:id/models` | settings:392 | components/settings/ai-settings-section.tsx |
| POST | `/api/settings/ai/providers/:id/probe` | settings:383 | components/settings/ai-settings-section.tsx |
| GET | `/api/settings/ai/providers/antigravity/account` | settings:421 | — |
| GET | `/api/settings/ai/providers/status` | settings:371 | components/settings/ai-settings-section.tsx |
| DELETE | `/api/settings/approval-rules` | settings:376 | components/settings/ai-settings-section.tsx |
| GET | `/api/settings/approval-rules` | settings:374 | components/settings/ai-settings-section.tsx |
| PUT | `/api/settings/auth/password` | settings:542 | components/settings/change-password-section.tsx |
| GET | `/api/settings/clawbot` | settings:699 | components/settings/assistant-telegram-settings.tsx |
| PUT | `/api/settings/clawbot` | settings:709 | components/settings/assistant-telegram-settings.tsx |
| GET | `/api/settings/clawbot/paired` | settings:754 | — |
| DELETE | `/api/settings/clawbot/paired/:chatId` | settings:762 | components/settings/assistant-telegram-settings.tsx |
| GET | `/api/settings/clawbot/telegram` | settings:779 | components/settings/assistant-telegram-settings.tsx |
| PUT | `/api/settings/clawbot/telegram` | settings:801 | components/settings/assistant-telegram-settings.tsx |
| DELETE | `/api/settings/clawbot/telegram/connect` | settings:837 | components/settings/assistant-telegram-settings.tsx |
| POST | `/api/settings/clawbot/telegram/connect` | settings:826 | components/settings/assistant-telegram-settings.tsx |
| PUT | `/api/settings/config-key` | settings-config-key:20 | — |
| GET | `/api/settings/design` | design-settings:67 | lib/design/api-design-settings.ts |
| PUT | `/api/settings/design` | design-settings:78 | lib/design/api-design-settings.ts |
| POST | `/api/settings/design/skill` | design-settings:101 | lib/design/api-design-settings.ts |
| PUT | `/api/settings/device-name` | settings:62 | lib/api-settings.ts |
| GET | `/api/settings/files` | settings:846 | lib/api-files-settings.ts |
| PATCH | `/api/settings/files` | settings:855 | lib/api-files-settings.ts |
| GET | `/api/settings/keybindings` | settings:435 | stores/keybindings-store.ts |
| PUT | `/api/settings/keybindings` | settings:442 | stores/keybindings-store.ts |
| GET | `/api/settings/mcp` | mcp:26 | lib/api-mcp.ts |
| POST | `/api/settings/mcp` | mcp:66 | lib/api-mcp.ts |
| DELETE | `/api/settings/mcp/:name` | mcp:90 | lib/api-mcp.ts |
| GET | `/api/settings/mcp/:name` | mcp:59 | lib/api-mcp.ts |
| PUT | `/api/settings/mcp/:name` | mcp:79 | lib/api-mcp.ts |
| POST | `/api/settings/mcp/import` | mcp:50 | lib/api-mcp.ts |
| GET | `/api/settings/mcp/import/preview` | mcp:43 | lib/api-mcp.ts |
| GET | `/api/settings/proxy` | settings-proxy:48 | — |
| PUT | `/api/settings/proxy` | settings-proxy:53 | — |
| GET | `/api/settings/query-audit` | settings:589 | lib/api-settings.ts |
| PUT | `/api/settings/query-audit` | settings:598 | lib/api-settings.ts |
| DELETE | `/api/settings/query-audit/logs` | settings:623 | lib/api-settings.ts |
| PUT | `/api/settings/session-trace` | settings:649 | lib/api-settings.ts |
| GET | `/api/settings/storage` | settings:639 | lib/api-settings.ts |
| GET | `/api/settings/telegram` | settings:489 | components/settings/telegram-bot-token-field.tsx |
| PUT | `/api/settings/telegram` | settings:499 | components/settings/telegram-bot-token-field.tsx |
| POST | `/api/settings/telegram/test` | settings:519 | components/settings/notifications-settings-section.tsx |
| GET | `/api/settings/theme` | settings:101 | lib/settings-live-refresh.ts |
| PUT | `/api/settings/theme` | settings:107 | lib/settings-live-refresh.ts |
| GET | `/api/settings/themes` | settings-themes:13 | lib/api-themes.ts |
| POST | `/api/settings/themes` | settings-themes:18 | lib/api-themes.ts |
| DELETE | `/api/settings/themes/:id` | settings-themes:39 | lib/api-themes.ts |
| PATCH | `/api/settings/themes/:id` | settings-themes:48 | lib/api-themes.ts |
| GET | `/api/settings/ui-prefs` | settings:183 | stores/project-store.ts |
| PUT | `/api/settings/ui-prefs` | settings:190 | stores/project-store.ts |

## share-host

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/share-host/enabled` | share-host:61 | lib/api-share-host.ts |
| POST | `/api/share-host/quick` | share-host:69 | lib/api-share-host.ts |
| POST | `/api/share-host/setup` | share-host:75 | lib/api-share-host.ts |
| GET | `/api/share-host/status` | share-host:27 | lib/api-share-host.ts |
| GET | `/api/share-host/zone` | share-host:52 | lib/api-share-host.ts |

## specs-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/specs-mcp` | index | — |

## speech

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/speech/gpu` | speech:79 | components/settings/whisper-gpu-settings.tsx |
| POST | `/api/speech/gpu/check` | speech:117 | components/settings/whisper-gpu-settings.tsx |
| POST | `/api/speech/install` | speech:49 | components/settings/voice-settings-section.tsx |
| GET | `/api/speech/status` | speech:46 | components/chat/settings-install-progress.tsx |
| POST | `/api/speech/test` | speech:93 | components/settings/whisper-test-panel.tsx |
| POST | `/api/speech/transcribe` | speech:134 | hooks/use-whisper-voice-input.ts |
| POST | `/api/speech/uninstall` | speech:69 | components/settings/voice-settings-section.tsx |
| POST | `/api/speech/voice-learn` | speech-voice-message:182 | lib/voice-message-client.ts |
| POST | `/api/speech/voice-message` | speech-voice-message:142 | lib/voice-message-client.ts |
| GET | `/api/speech/voice-settings` | speech-voice-message:127 | lib/voice-message-client.ts |
| PUT | `/api/speech/voice-settings` | speech-voice-message:129 | lib/voice-message-client.ts |

## system

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/system/app-icon/:id` | resources:54 | — |
| GET | `/api/system/event-loop` | index:336 | — |
| GET | `/api/system/hardware` | resources:50 | components/system/performance/use-hardware-inventory.ts |
| GET | `/api/system/host` | host-info:9 | components/os-explorer/use-host-info.ts |
| GET | `/api/system/resources` | resources:68 | — |
| POST | `/api/system/resources/kill` | resources:181 | components/system/use-process-kill.ts |
| GET | `/api/system/resources/process/:pid` | resources:147 | components/system/process-details-dialog.tsx |
| POST | `/api/system/resources/signal` | resources:163 | components/system/use-process-signal.ts |
| GET | `/api/system/resources/stream` | resources:70 | — |
| DELETE | `/api/system/resources/stream/:sid` | resources:139 | hooks/resource-monitor-lease.ts |
| POST | `/api/system/resources/stream/:sid/ping` | resources:133 | hooks/resource-monitor-lease.ts |
| GET | `/api/system/services` | system-services:36 | components/system/services/use-services.ts |
| GET | `/api/system/services/:scope/:unit` | system-services:38 | components/system/services/use-services.ts |
| POST | `/api/system/services/:scope/:unit/:action` | system-services:48 | components/system/services/use-services.ts |

## tab-tools-mcp

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| ALL | `/api/tab-tools-mcp` | index:262 | — |

## tailscale

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/tailscale/login` | tailscale:41 | lib/api-tailscale.ts |
| POST | `/api/tailscale/login/cancel` | tailscale:47 | lib/api-tailscale.ts |
| POST | `/api/tailscale/service` | tailscale:54 | lib/api-tailscale.ts |
| GET | `/api/tailscale/state` | tailscale:39 | lib/api-tailscale.ts |

## tasks

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/tasks` | ppm-tasks:57 | lib/ppm-tasks/ppm-tasks-client.ts |
| POST | `/api/tasks` | ppm-tasks:99 | lib/ppm-tasks/ppm-tasks-client.ts |
| POST | `/api/tasks/:id/reminders` | task-reminders:17 | components/ppm-tasks/task-reminder-button.tsx |
| GET | `/api/tasks/:id{[0-9a-fA-F-]+}` | ppm-tasks:86 | — |
| PATCH | `/api/tasks/:id{[0-9a-fA-F-]+}` | ppm-tasks:117 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/close` | ppm-tasks:140 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/decide` | ppm-tasks-actions:44 | — |
| GET | `/api/tasks/:id{[0-9a-fA-F-]+}/history` | ppm-tasks-actions:176 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/links` | ppm-tasks-actions:140 | — |
| DELETE | `/api/tasks/:id{[0-9a-fA-F-]+}/links/:linkId` | ppm-tasks-actions:160 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/reopen` | ppm-tasks:156 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/reorder` | ppm-tasks:168 | — |
| POST | `/api/tasks/:id{[0-9a-fA-F-]+}/start-chat` | ppm-tasks-actions:82 | — |
| POST | `/api/tasks/history/:historyId{[0-9]+}/undo` | ppm-tasks-actions:188 | — |
| GET | `/api/tasks/link-states` | ppm-tasks-actions:205 | — |
| POST | `/api/tasks/notify-manager` | ppm-tasks-actions:123 | — |
| GET | `/api/tasks/projects` | ppm-tasks-projects:40 | — |
| GET | `/api/tasks/projects/:name/settings` | ppm-tasks-projects:45 | — |
| PUT | `/api/tasks/projects/:name/settings` | ppm-tasks-projects:91 | — |

## teams

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/teams` | teams:13 | components/settings/ai-settings-section.tsx |
| DELETE | `/api/teams/:name` | teams:73 | components/settings/ai-settings-section.tsx |
| GET | `/api/teams/:name` | teams:18 | components/settings/ai-settings-section.tsx |
| GET | `/api/teams/:name/activity` | teams:33 | hooks/use-team-activity-feed.ts |
| GET | `/api/teams/:name/members/:member/transcript` | teams:54 | — |

## trace

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/trace` | trace:21 | lib/trace-client.ts |
| GET | `/api/trace/sessions/:sessionId` | trace:57 | — |

## tunnel

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/tunnel` | tunnel:16 | components/layout/cloud-share-popover.tsx |
| POST | `/api/tunnel/enabled` | tunnel:37 | lib/api-tunnels.ts |
| POST | `/api/tunnel/named/disable` | named-tunnel:130 | lib/api-named-tunnel.ts |
| POST | `/api/tunnel/named/dismiss` | named-tunnel:72 | lib/api-named-tunnel.ts |
| POST | `/api/tunnel/named/login` | named-tunnel:88 | components/settings/remote-access/review-address-setup.tsx |
| POST | `/api/tunnel/named/login/cancel` | named-tunnel:96 | lib/api-named-tunnel.ts |
| POST | `/api/tunnel/named/setup` | named-tunnel:103 | lib/api-named-tunnel.ts |
| GET | `/api/tunnel/named/status` | named-tunnel:44 | lib/api-named-tunnel.ts |
| GET | `/api/tunnel/named/zone` | named-tunnel:78 | lib/api-named-tunnel.ts |
| POST | `/api/tunnel/start` | tunnel:51 | components/layout/cloud-share-popover.tsx |
| POST | `/api/tunnel/stop` | tunnel:85 | — |

## tunnels

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/tunnels` | tunnels:66 | components/layout/cloud-share-named-tunnel-row.tsx |
| POST | `/api/tunnels` | tunnels:91 | components/layout/cloud-share-named-tunnel-row.tsx |
| DELETE | `/api/tunnels/:pid{[0-9]+}` | tunnels:124 | components/layout/cloud-share-named-tunnel-row.tsx |
| POST | `/api/tunnels/frame-ancestors` | tunnels:83 | lib/api-tunnels.ts |
| GET | `/api/tunnels/transports` | tunnels:75 | lib/api-tunnels.ts |

## upgrade

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/upgrade` | upgrade:63 | components/layout/upgrade-button.tsx |
| POST | `/api/upgrade/apply` | upgrade:75 | components/layout/upgrade-button.tsx |

## vault

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| POST | `/api/vault/cards/:requestId` | vault:299 | lib/vault-client.ts |
| GET | `/api/vault/cards/:requestId/prefill` | vault:307 | lib/vault-client.ts |
| PATCH | `/api/vault/files/:fileId` | vault:281 | lib/vault-client.ts |
| POST | `/api/vault/files/:fileId/content` | vault:251 | — |
| POST | `/api/vault/files/:fileId/delete` | vault:290 | — |
| GET | `/api/vault/items` | vault:80 | lib/vault-client.ts |
| POST | `/api/vault/items` | vault:143 | lib/vault-client.ts |
| PATCH | `/api/vault/items/:id` | vault:154 | lib/vault-client.ts |
| POST | `/api/vault/items/:id/delete` | vault:166 | — |
| POST | `/api/vault/items/:id/files` | vault:225 | — |
| POST | `/api/vault/items/:id/move` | vault:186 | — |
| POST | `/api/vault/items/:id/reveal` | vault:177 | — |
| POST | `/api/vault/lock` | vault:134 | lib/vault-client.ts |
| GET | `/api/vault/status` | vault:78 | lib/vault-client.ts |
| POST | `/api/vault/tiers/:tier/delete` | vault:111 | lib/vault-client.ts |
| POST | `/api/vault/tiers/:tier/enable` | vault:83 | lib/vault-client.ts |
| POST | `/api/vault/tiers/:tier/password` | vault:96 | lib/vault-client.ts |
| POST | `/api/vault/tiers/:tier/unlock` | vault:122 | — |

## web-browser

| Method | Mounted path | Handler | UI path evidence |
|---|---|---|---|
| GET | `/api/web-browser/capabilities` | web-browser:25 | components/settings/web-browser-settings-section.tsx |
| POST | `/api/web-browser/clear-data` | web-browser:150 | components/settings/web-browser-settings-section.tsx |
| GET | `/api/web-browser/download/:ticket` | web-browser:90 | — |
| GET | `/api/web-browser/downloads` | web-browser:71 | — |
| POST | `/api/web-browser/downloads/:id/ticket` | web-browser:78 | components/web-browser/web-browser-panels.tsx |
| POST | `/api/web-browser/session` | web-browser:121 | lib/web-browser/web-browser-client.ts |
| PUT | `/api/web-browser/settings` | web-browser:47 | components/settings/web-browser-settings-section.tsx |
| POST | `/api/web-browser/start` | web-browser:127 | components/web-browser/web-browser-view.tsx |
| POST | `/api/web-browser/stop` | web-browser:139 | components/web-browser/web-browser-view.tsx |
| POST | `/api/web-browser/uploads` | web-browser:105 | components/web-browser/web-browser-panels.tsx |

## WebSocket inventory

Ten upgrade patterns. Counts below are distinct named shapes per direction, including raw terminal records. Android and desktop additionally send binary media, and web-browser sends binary frames. A wildcard global subscription also accepts future names in its namespace. Its count is a static candidate count.

### `/ws/extensions`

src/types/extension-messages.ts

- Browser → server (11): `client:timezone`, `command:execute`, `composer:resolve`, `inputbox:resolve`, `notification:action`, `quickpick:resolve`, `ready`, `tree:click`, `tree:expand`, `webview:close`, `webview:message`
- Server → browser (19): `client:hello`, `composer:dismiss`, `composer:show`, `contributions:update`, `inputbox:dismiss`, `inputbox:show`, `notification`, `project:switch`, `quickpick:dismiss`, `quickpick:show`, `statusbar:remove`, `statusbar:update`, `tab:open`, `tree:refresh`, `tree:update`, `webview:create`, `webview:dispose`, `webview:html`, `webview:postMessage`

### `/ws/project/:project/group/:id`

src/types/group-chat-ws.ts

- Browser → server (3): `message`, `ready`, `stop`
- Server → browser (8): `error`, `group_done`, `group_message`, `group_state`, `member_status`, `ping`, `turn_done`, `typing`

### `/ws/android`

src/shared/android-protocol.ts

- Browser → server (13): `auth`, `hardware`, `heartbeat`, `input-reset`, `key`, `logcat`, `paste`, `quality`, `rotate`, `take-control`, `text`, `touch`, `visibility`
- Server → browser (9): `codec`, `controller`, `error`, `geometry`, `heartbeat`, `log`, `quality`, `ready`, `status`

### `/ws/web-browser`

src/shared/web-browser-protocol.ts

- Browser → server (27): `ai.release`, `ai.return`, `auth`, `back`, `clipboard.copyRequest`, `clipboard.paste`, `compose`, `dialog.answer`, `file.cancel`, `file.choose`, `forward`, `frame.ack`, `key`, `navigate`, `pointer`, `releaseAll`, `reload`, `stop`, `tab.activate`, `tab.close`, `tab.open`, `takeover`, `text`, `touch`, `viewport`, `visibility`, `wheel`
- Server → browser (12): `ai`, `blocked`, `clipboard.copy`, `controller`, `dialog`, `dialog.closed`, `download`, `error`, `fileChooser`, `hello`, `status`, `tabs`

### `/ws/project/:project/chat/:id`

src/types/api.ts, src/types/chat.ts, src/server/ws/chat*.ts (includes nested replay/provider events)

- Browser → server (14): `approval_response`, `assistant_ui_result`, `cancel`, `kill_background_shell`, `message`, `queue_send_now`, `queue_take_back`, `ready`, `resync`, `set_effort`, `set_model`, `set_thinking`, `stop_background_task`, `tab_open_result`
- Server → browser (44): `account_info`, `account_retry`, `approval_request`, `approval_resolved`, `approval_stale`, `assistant_ui`, `auto_approved`, `background_registry`, `background_tasks`, `bash_output`, `compact_status`, `done`, `effort_status`, `error`, `mcp_status`, `message_accepted`, `message_rejected`, `phase_changed`, `ping`, `prompt_suggestion`, `provider_continue`, `queue_lifecycle`, `queue_state`, `queue_taken_back`, `session_migrated`, `session_recovered`, `session_state`, `session_worktree`, `status_update`, `subagent_status`, `system`, `tab_open`, `team_detected`, `team_inbox`, `team_updated`, `text`, `thinking`, `title_updated`, `tool_result`, `tool_use`, `turn_events`, `turn_started`, `turn_stop`, `user_message`

### `/ws/project/:project/lsp`

src/server/ws/lsp.ts (discriminator t)

- Browser → server (6): `cancel`, `change`, `close`, `open`, `request`, `save`
- Server → browser (8): `error`, `hello`, `notice`, `notification`, `ready`, `response`, `resync`, `unavailable`

### `/ws/project/:project/terminal/:id`

src/server/ws/terminal.ts (SOH = 0x01)

- Browser → server (3): `SOH PING`, `SOH RESIZE:cols,rows`, `raw input`
- Server → browser (4): `SOH PONG`, `error`, `raw output/replay`, `session`

### `/ws/remote-desktop`

src/server/ws/remote-desktop.ts + src/services/remote-desktop/remote-desktop-session.ts

- Browser → server (16): `audio`, `auth`, `clipboard`, `clipboardRead`, `codec`, `cursor`, `key`, `ping`, `pointer`, `privacy`, `quality`, `releaseAll`, `resolution`, `stop`, `text`, `wheel`
- Server → browser (11): `audio`, `clipboard`, `codec`, `config`, `error`, `inputBlocked`, `privacy`, `quality`, `resolution`, `resolutionError`, `webrtc`
- Rust adds `showDesktop` both ways (Windows hosts; `/api/remote-desktop/capabilities` carries `showDesktop.available`): the viewer asks, the host minimises every window through the taskbar and answers `{ok}` or `{ok:false, error}`; `inputBlocked` is re-evaluated right after, so the "Windows is ignoring input" banner clears when the elevated window is no longer in front. The PPM Assistant tool `remote_desktop_show_desktop` does the same (a card unless a viewer session is open).

### `/ws/console-host-relay`

src/server/ws/console-host-relay.ts (Rust: `ops/console_host_relay.rs`). Added after `b22b8718`.

- Browser → server: binary frames only (1 to 4 MiB), each written to the service's relay pipe as one `u32 BE length || frame` record; a text or empty message closes with 1003
- Server → browser: each pipe record as one binary message; close codes 4000 replaced, 4404 no service, 4409 busy, 4410 the service closed, 1009 over a limit, 1003 not a frame, 1008 refused

### `/ws/health`

src/server/index.ts (upgrade probe)

- Browser → server (0): none
- Server → browser (0): none

### `/ws/global`

src/web/hooks/use-global-events.ts + src/server/ws/global.ts. Includes namespace literals from server/shared code as candidates for wildcard dispatch (see below).

- Browser → server (9): `agent-activity:subscribe`, `agent-activity:unsubscribe`, `agent-transcript:subscribe`, `agent-transcript:unsubscribe`, `logs:subscribe`, `logs:unsubscribe`, `ping`, `presence:input`, `watch`
- Server → browser (60): `agent-activity`, `agent-transcript:error`, `agent-transcript:events`, `approvals:rules_changed`, `assistant:card`, `assistant:main_session_changed`, `assistant:manager_spec_actions_changed`, `assistant:managers_changed`, `assistant:notes_changed`, `assistant:permission-mode`, `assistant:settings_changes_changed`, `assistant:telegram_binding_changed`, `assistant:telegram_quiet_changed`, `assistant:waiting_changed`, `db:connections_changed`, `design:check_request`, `design:comments_changed`, `design:history_changed`, `design:list_changed`, `extensions:changed`, `feature-intros:changed`, `file:changed`, `files:index-changed`, `git:changed`, `git:commit-draft`, `global_ready`, `jira:config_changed`, `jira:status_change`, `jira:watchers_changed`, `journal:changed`, `journal:settings_changed`, `logs:issues-changed`, `logs:lines`, `memory:changed`, `memory:embed-install`, `org:changed`, `pong`, `projects:changed`, `schedules:changed`, `session:collab_approval`, `session:created`, `session:file-changes`, `session:link_changed`, `session:migrated`, `session:phase_changed`, `session:unread_changed`, `sessions:list_changed`, `settings:changed`, `spec:changed`, `spec:open-design`, `tailscale:changed`, `tasks:changed`, `tasks:link_states`, `tasks:project_changed`, `tunnel:login_state`, `tunnel:login_url`, `tunnel:setup_done`, `tunnel:setup_error`, `tunnel:setup_pending`, `tunnel:setup_step`
