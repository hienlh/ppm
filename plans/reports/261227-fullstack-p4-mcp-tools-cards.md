# Phase 4 — tool MCP thay CLI, thẻ, instructions (báo cáo triển khai)

Nhánh `feat/ppm518-ai-shell-token`, trên commit phase 3 (`60691d664`). **Chưa build, chưa chạy test** (máy này không chạy cargo, bun test, tsc, e2e). Cần chạy trên Mac.

## Tóm tắt
- 7 tool mới trên `ppm-sessions`, gọi đúng route mà lệnh `ppm` gọi, trong tiến trình (không HTTP tới chính mình).
- Thẻ duyệt mới `kind: "tool_action"` cho các việc cần hỏi, **chỉ khi lệnh CLI cũ cũng phải hỏi**: chat ở Bypass chạy thẳng, không thẻ (vòng 2). Web, Telegram và bản sao thẻ của Assistant đều đọc được.
- Dòng thẻ trong chat cho cả 7 tool (tên Claude và Codex), test đơn vị, e2e mới.
- Instructions, cli_reference, feature hints, skill `ppm` chỉ sang tool thay vì CLI.
- Danh sách route của chat token còn 4.
- Terminal do `run_in_terminal` của chat mở mang `PPM_CHAT_TOKEN` của chat đó.

## Tool và mức bảo vệ
| Tool | Làm gì (route dùng lại) | Chat | Assistant |
|---|---|---|---|
| `ext_list` | `GET /api/extensions` (không trả manifest đầy đủ) | direct | direct |
| `ext_run` | `POST /api/extensions/commands/execute` | theo mode (*) | theo Full mode (**) |
| `ext_install` | `POST /api/extensions/install` | theo mode (*) | card (cài đặt luôn hỏi, cả Full mode) |
| `git_worktree` | `git/worktrees`, `git/worktree/add|remove|prune`, `git/operation/continue|abort`, `git/tag` | list, add: direct; remove, prune, continue, abort, tag: theo mode (*) | như chat nhưng theo Full mode (**), bắt buộc `project` |
| `design_create` | `POST /api/project/{p}/designs` | direct | direct, bắt buộc `project` |
| `session_stop` | `chats.cancel_by(.., "session")` (cùng lệnh cancel nút Stop gửi), chờ tối đa 10 s | direct, chỉ chat con/cháu (chuỗi `chat_spawns`) | không có (giữ `chat_stop`) |
| `session_delete` | `DELETE /api/project/{p}/chat/sessions/{id}?stopRunning=1` (route của `ppm chat delete`: dừng turn trước, từ chối manager chat, thu hồi token) | direct, chỉ chat con/cháu | không có (giữ `chat_delete`) |

- (*) **Theo mode của chat gọi**, như lệnh `ppm …` trong shell trước đây (vòng 2, QL quyết): mode lấy như tin nhắn tới chat đó sẽ chạy (`permission_mode::target_mode`: mode tiến trình đang chạy, rồi mode đã lưu, rồi mặc định project/provider). `bypassPermissions` (Codex dùng cùng tên cho full access) → chạy thẳng, không thẻ, kể cả turn không người (lịch chạy, Overnight). Mode khác → thẻ; turn không người thì bị từ chối như một thẻ không ai trả lời (`UNATTENDED_REFUSAL`, như trước).
- (**) Assistant: hỏi Full mode đúng như với lệnh Bash mà tool thay (`try_full_mode` với `tool: "Bash"`, `command: "ppm ext run …"` hoặc `"ppm git worktree remove … -p <project>"`): Full mode cho qua thì chạy, không thì thẻ. `ext_install` luôn hỏi (`always_ask`), như các lệnh cài đặt khác của Assistant.
- Thẻ dùng `collab::approvals::ask` như `design_share_create`: hết giờ, rút thẻ. `tool_action` **không** nhớ được (giống `design_share`, `mode`).
- Chat chỉ làm trong project của mình (`project` khác thì từ chối). Assistant phải nêu `project`.
- 7 tool không có công tắc trong Settings → Tools (lệnh CLI cũ cũng không có). `session_stop`/`session_delete` ẩn với Assistant; gọi thì nhận câu chỉ sang `chat_stop`/`chat_delete`.

## Quyết định ngoài bảng
1. **Server `ppm-sessions` gắn cho mọi chat.** Trước đây chat mặc định (không bật tool session nào) không có server này, nên không thấy tool mới. `collab::any_enabled` giờ luôn đúng: Claude, Codex, Antigravity (cả lịch chạy agy) đều có. Chat thiết kế, chat gắn extension, chat bị hạn chế vẫn như cũ. Hệ quả: chat mặc định thấy thêm 7 tool và `memory_wait` (vốn bật sẵn). Hai test cũ khẳng định "chat mặc định không có server" đã đổi.
2. **`git_worktree`**: cùng cổng cho `prune` và `tag` (theo chỉ dẫn: "card to remove, prune, rebase or tag"), giờ theo mode như trên.
3. **Routing safety net** (`turn_routing::acts`): 7 tool này không tính là "đã chuyển việc đi", như lệnh CLI trong shell trước đây.
4. **e2e**: `tests/e2e/ppm-tool-cards-e2e.mjs` không có trên nhánh Rust (chỉ có trên nhánh TS, dùng server Bun giả). Đã viết mới theo mẫu `card-open-chat-e2e.mjs`: server ppm-rs thật, Claude CLI thật, API Anthropic giả.
5. **Terminal** (QL yêu cầu giữa chừng): `RunOptions.chat_token_project`; `run_in_terminal` mở `chat_cli_tokens.open(session, project)` và terminal giữ nó tới khi đóng (`terminal::Session._chat_token`). Terminal người dùng mở: không đổi (vẫn bỏ token thừa hưởng). AI gõ vào terminal người dùng mở: không đổi (việc riêng). `terminal_type` của Assistant: không mang token, vì lệnh đó là của người dùng chạy (ví dụ đăng nhập).

## File
Mới:
- `ppm-server/src/collab/cli_tools.rs` (190): tên, cổng, dispatch, chọn project, `ask_first` (theo mode).
- `ppm-server/src/collab/design_create_tool.rs` (43): `design_create`.
- `ppm-server/src/collab/ext_tools.rs` (183): `ext_list`, `ext_run`, `ext_install` + unit test.
- `ppm-server/src/collab/git_worktree_tools.rs` (148): `git_worktree`.
- `ppm-server/src/collab/session_control_tools.rs` (126): `session_stop`, `session_delete`, kiểm chuỗi spawn.
- `ppm-server/src/collab/cli_tools_tests.rs`, `session_control_tools_tests.rs`.
- `src/web/lib/ppm-tool-summaries-cli-tools.ts` (141): dòng thẻ của 7 tool.
- `tests/unit/web/ppm-tool-summaries-cli-tools.test.ts`, `tests/e2e/ppm-tool-cards-e2e.mjs`.

Sửa (Rust): `collab/tools.json` (7 định nghĩa), `collab/mod.rs` (mod, `any_enabled`), `specs/mcp.rs` (cổng, dispatch, câu từ chối, test endpoint), `chat/allowed_tools.rs` (47 → 54), `assistant/tool_policy.rs`, `assistant/mcp.rs` (test: stop/delete không phải của Assistant), `assistant/settings_route.rs` (`dispatch_on`), `assistant/telegram/deciding_input.rs` (`tool_action`), `assistant/cli_reference.rs`, `assistant/instructions/approval.md`, `assistant/instructions/ops.md`, `assistant/terminal_type_tool.rs`, `collab/create.rs` (câu `ppm design create` → `design_create`), `collab/feature-hints.json` (+ test), `collab/turn_routing.rs`, `chat/claude_spawn.rs` (doc + 2 test), `chat_cli_token_routes.rs`, `chat_cli_token_http_tests.rs`, `cli/ai_chat_shell.rs` (câu từ chối thêm `session_stop`), `terminal/mod.rs`, `tab_tools/terminal.rs`, `assets/skills/ppm/SKILL.md`.

Sửa (web): `src/shared/session-collab.ts` (`CLI_REPLACEMENT_TOOLS`, `SessionCollabToolActionApproval`), `src/web/components/chat/collab-approval-card.tsx`, `src/web/hooks/use-chat.ts`, `src/web/lib/ppm-tool-summaries-sessions.ts` (dispatch sang file mới).

Thẻ: không thêm UI mới ngoài thẻ duyệt, dùng lại `SummaryBody` và nút sẵn có (28/26px theo rule 3). Nút mở chat của `session_stop`/`session_delete` là `OpenChatButton` sẵn có; `session_delete` chỉ có nút mở khi chưa xoá được (chat đã xoá thì không còn gì để mở).

## Assistant: lệnh `ppm` giờ bị 403 (vòng 2)
Assistant giữ chat token chặt (chỉ route của `__assistant__`, tổng 4 route). Với token đó, **mọi lệnh "qua server"** trong `SERVER_COMMANDS` của `cli_reference.rs` đều 403, trừ `ppm logs issues`. Lệnh "không cần server" (`DIRECT_ALLOWED_COMMANDS`: start/stop/status/logs/init/upgrade/autostart/cloud login…, `config get`, `projects list`, `chat list`, `db list/tables/schema/query/run`, `schedule list/runs/logs`, `chat trace`, `notify feed`, `db history`, backup/restore, skills, export skill) đọc file/DB trực tiếp, không dùng token: không đổi. (`chat send/resume` đã bị từ chối từ phase 2, thay bằng `send_to_session`.)

Đã sửa để không gì mất lặng lẽ:
- `cli_reference.rs`: mục mới "Your shell reaches almost nothing through the server" (`SHELL_TOKEN_NOTE`) nói rõ chỉ `ppm logs issues` chạy, lệnh khác 403, đừng thử lại, chỉ người dùng màn hình PPM hoặc lệnh để họ gõ ở terminal của họ. Mục "Commands that go through the running server" không còn "(prefer these)", nói đó là danh sách để người dùng chạy. Test: `the_extension_worktree_and_design_commands_point_at_their_tools` kiểm câu này.
- `approval.md`, `ops.md`, `read-tools.md`: bỏ mọi chỗ bảo Assistant dùng `ppm` trong shell cho việc qua server (đẩy tag, settings, việc tool bỏ sót); thay bằng "chỉ người dùng màn hình PPM". Golden phải ghi lại (đã nêu).

Vòng 4 (QL quyết): thêm 4 tool cho Assistant, xem mục dưới. Mọi chỗ còn thiếu khác trong bảng: **người dùng làm trong màn hình PPM**; nhóm đụng bí mật là **never** (`mcp …`, `proxy key generate`, `ppmbot token/revoke/connect`, `notify telegram connect/remove`).

Bảng theo nhóm lệnh (tool của Assistant ở `assistant/*-tools.json` và `ppm-sessions`):
| Nhóm lệnh | Tool làm cùng việc | Còn thiếu, cần quyết định (Assistant mất gì) |
|---|---|---|
| `config set` | `settings_set` (khoá trong catalog) | khoá ngoài catalog (`config set` tuỳ ý) |
| `projects add/remove/rename/move/color` | `project_add`, `project_update`, `project_remove` | `projects icon`, `reorder`, `clone`, `settings get/set` |
| `schedule add/edit/rm/enable/disable/run-now` | `schedules_list`, `schedule_get`, `schedule_save`, `schedule_delete`, `schedule_run_now`, `schedule_propose_script` | `schedule export/import/state/set-state/owners` |
| `chat create/rename/pin/tag/read/stop/delete/account/mode/changes/revert-turn` | `create_session`, `chat_organize`, `chat_stop`, `chat_delete`, `chat_switch_account`, `session_set_mode`, `chat_changes`, `chat_changes_answer` (keep/reopen/revert/undo/revert_turn) | `chat fork`, `chat cleanup`, `chat turns` (đọc thì có `chat_read_messages`) |
| `tags list/add/rename/remove` | `chat_organize` (gắn/bỏ tag cho chat) | quản lý danh sách tag (đổi tên, xoá tag) |
| `manager list/assign/unassign` | `manager_assign`, `manager_unassign`, `org_overview` | — |
| `git status/log/diff/stage/unstage/discard/commit/undo/fetch/pull/push/publish/branch…/cherry-pick/revert/tag/abort/continue/stash/worktree` | `git_*` (git_sync, git_branch, git_history có tag/abort/continue), `git_worktree` | đẩy tag (`git push` tag) nếu `git_sync` không đẩy tag |
| `db add/edit/remove/test` | `db_connection_save/delete/test` | `db duplicate`; `db import` (vốn đã bị từ chối từ chat AI) |
| `theme get/set/list` | `settings_get/set` (theme) | `theme import/remove/rename` (theme riêng) |
| `ai get/set` | `settings_get/set` (ai) | `ai providers/probe/models` |
| `keybindings list/set/reset` | — | toàn bộ (phím tắt) |
| `proxy get/set`, `device-name`, `settings files/query-audit/trace` | `settings_*` | `proxy key generate`: **never** |
| `notify get/set/delay/ntfy/telegram/push test` | `settings_*`, `settings_run notification_test` | `notify telegram connect/remove`: **never**; `notify telegram chats` → người dùng |
| `telegram-bot …`, `ppmbot …` | `settings_*` (clawbot) một phần | `ppmbot token/revoke/connect`: **never** |
| `mcp list/add/edit/remove/import` | — (settings tools cố ý không chạm MCP servers) | **never** (config MCP có thể chứa bí mật) |
| `accounts list/pick/verify/rename/priority/enable/disable/remove/settings` | `chat_account_status`, `settings_*` (accounts settings), **`account_set_enabled`, `account_pick`** (vòng 4) | `verify/rename/priority/remove` → người dùng |
| `ext list/install/run` | `ext_list`, `ext_install`, `ext_run` | `ext remove/enable/disable/dev` |
| `lsp …`, `speech …`, `db driver …` | `settings_install`, `settings_set` (voice) | `speech learned list` (đọc) |
| `vault status/lock` | `vault_list/read/propose` | `vault lock` |
| `jira config/watch/results/track` | `jira_config_get` (show), **`jira_config_test`** (vòng 4) | `jira config set/remove`, `jira watch …`, `jira results …`, `jira track` → người dùng |
| `system processes/process/kill/signal/resources/services/service` | `system_resources`, `machines_status` | `system kill/signal` (vốn đã chặn header AI), `system services/service` |
| `design list/create/share …` | `design_create`, `design_share_*` | `design list/rename/delete/history/restore/export` |
| `logs issues` (vẫn chạy), `logs issues analyze/auto/dismiss/undismiss`, `logs report draft` | `ppm_logs_search` | `analyze/auto/dismiss/undismiss`, `report draft` |
| `group-chat …`, `teams …` | — | toàn bộ (phần lớn vốn bị từ chối từ chat AI) |
| `cloud link/unlink/alias` | — | vốn bị từ chối từ chat AI |
| `forward list/start/stop` | `tunnels_status`, `port_forward_start/stop` | — |
| `console-host status/off` | `remote_desktop_*` một phần, **`console_host_off`** (vòng 4) | `console-host status` → người dùng (Settings → Remote Desktop) |
| `spec list/status/new/approve/checks/run/stop/reset/call` | — (tool spec là của manager chat) | toàn bộ cho Assistant |

## Context thêm mỗi chat (vòng 3)
Đo từ `collab/tools.json` trước phase này (`60691d664`) và sau. "Model-facing" = tên đầy đủ (`mcp__ppm-sessions__…`) + `description` + `inputSchema` (JSON gọn), phần provider đưa vào prompt; "served" = JSON gọn của cả định nghĩa trong `tools/list` (có `title`, `annotations`). Token ước ~4 ký tự/token.

| Phạm vi | Tool | Served (ký tự) | Model-facing (ký tự) | ~Token |
|---|---|---|---|---|
| Cả server, trước | 47 | 97 399 | 92 559 | 23 140 |
| Cả server, sau | 54 | 103 503 | 97 682 | 24 421 |
| 7 tool mới | 7 | 6 104 | 5 123 | 1 281 |
| Chat mặc định, trước (không gắn server) | 0 | 0 | 0 | 0 |
| Chat mặc định, sau (7 tool mới + 3 tool bật sẵn: `memory_wait`, `paper_use`, `blind_check_submit`) | 10 | 10 094 | 8 775 | ~2 194 |
| Assistant: 5 tool mới nó thấy | 5 | 4 784 | 4 084 | ~1 021 |

Từng tool (model-facing): `ext_list` 308, `ext_run` 856, `ext_install` 469, `git_worktree` 1 646, `design_create` 805, `session_stop` 528, `session_delete` 511.
Chat đã bật tool session trước đây: thêm đúng 5 123 ký tự (~1 281 token). Chat mặc định: thêm 8 775 ký tự (~2 194 token), trong đó 3 652 ký tự là 3 tool vốn bật sẵn nhưng trước không được gắn vì không có server.

## Assistant: 4 tool mới (vòng 4)
| Tool | Làm gì (dùng lại) | Bảo vệ |
|---|---|---|
| `console_host_off` | `ops::console_host_status::turn_off` (đúng lời gọi của route `POST /api/console-host/off` và `ppm console-host off`) | card, **luôn hỏi kể cả Full mode** (`always_ask`), chỉ nhận lần bấm thật (`Approved { auto: false }`, như `remote_desktop_passkey_remove`) |
| `account_set_enabled` | `PATCH /api/accounts/{id}` `{status: active|disabled}` (route của `ppm accounts enable/disable`) | card (Full mode theo luật chung); không đổi gì thì không hỏi |
| `account_pick` | `POST /api/accounts/pick` (route của `ppm accounts pick`) | card |
| `jira_config_test` | `POST /api/jira/config/{projectId}/test` (route của `ppm jira config test`) | direct (chỉ đọc) |

- Không lộ token: tài khoản chỉ hiện `id`, `label`, `status` (`shown`); test kiểm output không có token hay email. Jira chỉ trả "connected" hoặc lỗi của route.
- File: `assistant/console_account_jira_tools.rs` (170 dòng), `console-account-jira-tools.json`, test `console_account_jira_tools_tests.rs`. Đăng ký ở `assistant/mcp.rs` (định nghĩa + dispatch), `tool_policy.rs` (`OWN_MCP_TOOLS`), `provenance.rs` (3 tool trả lời bằng dữ liệu của PPM; `jira_config_test` thì không, vì lỗi là chữ của Jira), `cli_reference.rs` (`TOOLS_INSTEAD_OF_CLI` + test `the_console_account_and_jira_commands_point_at_their_tools`).
- Thẻ web: tool của Assistant chỉ cần tên đọc được (quy định thẻ); thẻ duyệt dùng summary của server (headline, facts, warning).
- Test (`assistant::console_account_jira_tools::tests`): `console_host_off_always_asks_and_full_mode_cannot_skip_it`, `console_host_off_does_nothing_on_a_no_and_reaches_the_service_on_a_yes` (máy test không có service: yes dừng ở "Could not switch the service off"), `account_set_enabled_turns_an_account_off_after_the_card_and_never_shows_a_token`, `account_set_enabled_declined_or_odd_changes_nothing`, `an_account_is_named_by_id_or_by_a_label_only_one_has`, `account_pick_waits_for_the_card`, `a_pick_reads_as_the_cli_prints_it_without_tokens`, `jira_config_test_reads_without_a_card_and_refuses_odd_input`, `a_working_jira_connection_says_so`, `every_tool_is_advertised_and_allowed_without_the_generic_card`.
- "Thành công" của `account_pick` và `jira_config_test` chỉ kiểm bằng hàm thuần (`pick_answer`, `jira_answer`): đường thật cần kiểm usage của Anthropic hoặc một Jira https thật.

## Assistant ppm usage, last 14 days
QL đếm từ transcript Claude của Assistant (thư mục `C--Users-PC--ppm-assistant-ppm`, 3 transcript kể cả subagent) và rollout Codex có cwd của Assistant (không có). Chỉ tên `ppm <nhóm> <lệnh>` trong lời gọi Bash/PowerShell, không đọc nội dung tin nhắn.

| Lệnh | Số lần | Kết quả |
|---|---|---|
| `ppm jira config` | 4 (test 2, show 1, không lệnh con 1) | đạt ngưỡng ≥3 → thêm `jira_config_test`; `show` đã có `jira_config_get` |
| `ppm restart` | 2 | không cần server, không bị ảnh hưởng |
| mọi lệnh khác | 0 | — |

Luật: lệnh chạy ≥3 lần thì có tool, trừ khi đụng bí mật ("never": `mcp …`, `proxy key generate`, `ppmbot token/revoke/connect`, `notify telegram connect/remove`). `console_host_off`, `account_set_enabled`, `account_pick` thêm theo quyết định của QL, không theo số đếm. Mọi chỗ còn thiếu khác: người dùng làm trong màn hình PPM.

## Ẩn `paper_use`/`blind_check_submit` (vòng 4)
**deferred**: không có "chat đang giữ giấy" để quyết lúc liệt kê tool.
- Một chat chỉ "giữ" giấy sau khi gọi `paper_use` (`papers::hold`, trong bộ nhớ); trước đó số giấy chỉ nằm trong tin nhắn giao việc. Ẩn `paper_use` khi chưa giữ giấy thì chat không bao giờ trình được giấy.
- `blind_check_submit` do chat **khác** chat giữ giấy viết (`papers::blind`): chat đó không bao giờ giữ giấy, ẩn đi là hỏng luồng kiểm mù.
- `tools/list` được Claude CLI đọc một lần mỗi tiến trình (CLI được giữ ấm qua nhiều lượt), và cổng hiện dùng một hàm `enabled` cho cả liệt kê lẫn gọi: muốn tách "liệt kê" khỏi "cho gọi" phải sửa endpoint, feature hints và test của chúng.
- Muốn tiết kiệm ~3 650 ký tự này thì cần một dấu hiệu khác (ví dụ: có giấy nào đang hiệu lực trong project), QL quyết.

## Danh sách route của chat token (sau)
`GET /api/logs/issues` và 3 route `chat changes` (turns, file-changes, diff). Bỏ: ext list/run, git worktree list/add/remove/prune, tag, continue, abort, design list/create. Hệ quả: lệnh alias của extension (`ppm <alias>`) và `ppm design list` trong shell chat giờ bị 403; `ext_run` thay alias, design list thì chat đọc thẳng thư mục `designs/`.

## Test thêm
Rust:
- `collab::cli_tools::tests`: `git_worktree_lists_and_adds_without_a_card`, `git_worktree_remove_and_tag_wait_for_the_card_and_a_no_does_nothing`, `git_worktree_refuses_odd_input_and_another_project_before_anything`, `ext_list_reads_the_catalog_without_the_manifest`, `ext_run_in_default_mode_asks`, `ext_run_in_bypass_runs_without_a_card`, `scheduled_bypass_turn_runs_ext_run_as_before`, `git_worktree_prune_in_bypass_runs_without_a_card`, `git_worktree_prune_in_default_mode_asks`, `scheduled_bypass_turn_runs_git_worktree_prune_as_before`, `ext_install_asks_first_and_odd_names_are_refused`, `design_create_makes_a_design_in_the_chats_own_project`, `the_assistant_names_a_project_and_is_not_offered_stop_or_delete`, `every_tool_is_served_by_the_session_tools_server`.
- `collab::session_control_tools::tests`: `session_stop_refuses_a_chat_it_did_not_create`, `session_stop_stops_a_child_as_the_stop_button_does`, `session_delete_reaches_a_grandchild` (token của cháu bị thu hồi), `session_delete_refuses_other_chats_and_odd_ids`, `the_assistant_is_sent_to_its_own_chat_tools`.
- `collab::ext_tools::tests` (2), `chat_cli_token_routes::tests::chat_token_allowlist_shrank_to_what_tools_do_not_cover`, `terminal::tests::a_terminal_a_chat_tool_opens_carries_that_chats_token`, `terminal::tests::a_user_terminal_carries_no_chat_token` (cả 2 chỉ unix), `specs::mcp::antigravity_vault_tests::every_chat_lists_the_cli_tools_and_the_assistant_keeps_its_own_stop_and_delete`, `assistant::cli_reference::tests::the_extension_worktree_and_design_commands_point_at_their_tools`, `assistant::telegram::deciding_input::tests::a_tool_action_card_reads_as_its_summary`.
- Sửa: `chat::claude_spawn::sessions_on_tests` (2), `chat::feature_hints` tests + e2e test (tên `design_create`), `collab::turn_routing` (`acts`), `chat_cli_token_routes::http_tests::chat_token_revoked_on_chat_delete` (dùng `/api/logs/issues`).

Web: `tests/unit/web/ppm-tool-summaries-cli-tools.test.ts` (output thật, lỗi, output/input lạ, tên Claude và Codex, nút mở chat, thẻ `tool_action`). Test coverage thẻ (`ppm-tool-card-coverage.test.ts`) tự đọc 7 tool mới từ `allowed_tools.rs`.

## Cần chạy trên Mac
1. `cargo test` với các bộ lọc (bộ lọc nào ra 0 test là hỏng): `assistant::console_account_jira_tools`, `assistant::provenance`, `collab::cli_tools`, `collab::session_control_tools`, `collab::ext_tools`, `collab::turn_routing`, `collab::create`, `chat_cli_token_routes`, `terminal::tests`, `specs::mcp`, `assistant::cli_reference`, `assistant::telegram::deciding_input`, `assistant::mcp`, `chat::allowed_tools`, `chat::feature_hints`, `chat::claude_spawn`, `cli::ai_chat_shell`. Rồi cả bộ.
2. Golden instructions: `approval.md`, `ops.md`, `read-tools.md` đã đổi → `RECORD_INSTRUCTION_GOLDEN=1 cargo test every_instruction_block`, xem diff `tests/contracts/instructions-golden/variants.json`, commit. Không sửa tay.
3. `bun test tests/unit/web/ppm-tool-summaries-cli-tools.test.ts tests/unit/web/ppm-tool-card-coverage.test.ts`, các test web của thẻ collab (`tests/web/design-share-tools-card.test.tsx`, `session-set-model-card.test.tsx`), rồi `bun test tests/unit`.
4. `tsc --noEmit` (bun x tsc, không `npx tsc`).
5. e2e: `PPM_RS_BINARY=… PPM_RS_WEB=… PLAYWRIGHT_MODULE=… CHROME=… CLAUDE_CLI=… PORT=<lẻ> node tests/e2e/ppm-tool-cards-e2e.mjs <out>` dưới `env -i`, desktop 1440 và điện thoại 390.
6. Chat Codex thật: gọi `ext_list`, `git_worktree list` qua `ppm_sessions`; Codex có hỏi duyệt riêng cho tool MCP không.

## Chỗ chỉ compile mới biết
1. `git_worktree_tools.rs`: tuple `(method, rest, body)` trong `match` phải suy ra `&'static str` cho `dispatch`; closure `base` gọi `facts(..)` (tránh closure trả về mượn tham số).
2. `ext_tools.rs`: or-pattern `(Err(e), _) | (_, Err(e))`; `ok_or_else(bad)` với closure không bắt biến (Copy).
3. `cli_tools.rs`: `Some(Value::String(named)) if named == caller_project` (`&String == &str`); `api::db` truyền `&mut Connection` vào hàm nhận `&Connection`.
4. `session_control_tools.rs`: `super::valid` (hàm private của `collab`), `chats.cancel_by` trả `storage::Result`, in lỗi bằng `{e}`.
5. `terminal/mod.rs`: field `_chat_token` trong `Session` (Arc dùng chéo luồng: `ChatCliToken` phải `Send + Sync`).
6. `cli_tools_tests.rs`: kiểu `_live` khớp kết quả `insert_test_handle` (`tokio::sync::mpsc::Receiver<Value>`, `Arc<std::sync::Mutex<Value>>`).
7. Web: `[present, past]: [string, string]` với `noUncheckedIndexedAccess`; thu hẹp `answer?.x` trong `Array.isArray`/`isObj`.
8. `cli_tools::ask_first`: `chat_target_states()` (HashMap) chuyển vào closure `api::db` rồi `target_mode(db, &ai, &chats, &original, provider)`; struct literal `FullModeAction { tool, input, connection_id, touches_private, always_ask }` (đủ trường tại commit này); `try_full_mode(s, &original, origin, &action)`.
9. `design_create_tool.rs`: tách từ `cli_tools.rs`, import `opt_text`, `project_for`… là `pub(super)` của module anh em.
10. `console_account_jira_tools.rs`: `[one] => Ok(*one)` trên `&[&Value]`; closure `api::db` trả `Ok(query_row(..).optional()?)`; `crate::jira::routes()` (module `jira` riêng của crate root, thấy được cả crate); test seed tài khoản bằng `crate::schedules::secrets::encrypt` vì route list giải mã sign-in.

## Test có thể đỏ vì lý do ngoài code
- `git_worktree_*` cần `git` trên PATH; thư mục tạm đã `canonicalize` (macOS `/var` → `/private/var`), vì route remove so đường dẫn đúng như git in ra.
- `design_create_*` dựa vào route design tạo `designs/` trong project tạm.
- Test Bypass của `ext_run` dùng extension bị tắt: route execute tự từ chối ("is disabled") trước khi bật extension host, nên test thấy đã qua cổng mà không chạy code extension.
- e2e gửi tin nhắn với `permissionMode: "default"`: mode mặc định của bản cài mới là Bypass, ở đó không có thẻ.
- Terminal tests đọc màn hình shell thật (`echo "[$PPM_CHAT_TOKEN]"`), chờ tối đa 10 s.

## Câu hỏi mở
1. Ẩn tool giấy: cần một dấu hiệu khác "chat đang giữ giấy" (xem mục deferred). Có làm không?
2. `session_stop`/`session_delete` theo chuỗi spawn không phân biệt project: chat con mở ở project khác (create_session chéo project) vẫn dừng/xoá được. Đúng ý?
3. `ppm design list` không có tool thay. Có cần `design_list`, hay đọc `designs/` là đủ?

**Status:** DONE_WITH_CONCERNS
**Summary:** 7 tool thay CLI trên ppm-sessions (thẻ chỉ khi chat không ở Bypass), dòng thẻ web, instructions, danh sách lệnh Assistant mất và số đo context; chưa compile/test vì chỉ chạy được trên Mac.
**Concerns/Blockers:** Câu hỏi mở 1–3; golden instructions phải ghi lại trên Mac; ẩn tool giấy deferred.
