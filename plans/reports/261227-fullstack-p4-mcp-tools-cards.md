# Phase 4 — tool MCP thay CLI, thẻ, instructions (báo cáo triển khai)

Nhánh `feat/ppm518-ai-shell-token`, trên commit phase 3 (`60691d664`). **Chưa build, chưa chạy test** (máy này không chạy cargo, bun test, tsc, e2e). Cần chạy trên Mac.

## Tóm tắt
- 7 tool mới trên `ppm-sessions`, gọi đúng route mà lệnh `ppm` gọi, trong tiến trình (không HTTP tới chính mình).
- Thẻ duyệt mới `kind: "tool_action"` cho các việc cần hỏi. Web, Telegram và bản sao thẻ của Assistant đều đọc được.
- Dòng thẻ trong chat cho cả 7 tool (tên Claude và Codex), test đơn vị, e2e mới.
- Instructions, cli_reference, feature hints, skill `ppm` chỉ sang tool thay vì CLI.
- Danh sách route của chat token còn 4.
- Terminal do `run_in_terminal` của chat mở mang `PPM_CHAT_TOKEN` của chat đó.

## Tool và mức bảo vệ
| Tool | Làm gì (route dùng lại) | Chat | Assistant |
|---|---|---|---|
| `ext_list` | `GET /api/extensions` (không trả manifest đầy đủ) | direct | direct |
| `ext_run` | `POST /api/extensions/commands/execute` | card | card |
| `ext_install` | `POST /api/extensions/install` | card | card |
| `git_worktree` | `git/worktrees`, `git/worktree/add|remove|prune`, `git/operation/continue|abort`, `git/tag` | list, add: direct; remove, prune, continue, abort, tag: card | như chat, bắt buộc `project` |
| `design_create` | `POST /api/project/{p}/designs` | direct | direct, bắt buộc `project` |
| `session_stop` | `chats.cancel_by(.., "session")` (cùng lệnh cancel nút Stop gửi), chờ tối đa 10 s | direct, chỉ chat con/cháu (chuỗi `chat_spawns`) | không có (giữ `chat_stop`) |
| `session_delete` | `DELETE /api/project/{p}/chat/sessions/{id}?stopRunning=1` (route của `ppm chat delete`: dừng turn trước, từ chối manager chat, thu hồi token) | direct, chỉ chat con/cháu | không có (giữ `chat_delete`) |

- Card dùng `collab::approvals::ask` như `design_share_create`: hết giờ, rút thẻ, turn không người (unattended) bị từ chối như các tool có card khác. `tool_action` **không** qua Full mode và **không** nhớ được (giống `design_share`, `mode`).
- Chat chỉ làm trong project của mình (`project` khác thì từ chối). Assistant phải nêu `project`.
- 7 tool không có công tắc trong Settings → Tools (lệnh CLI cũ cũng không có). `session_stop`/`session_delete` ẩn với Assistant; gọi thì nhận câu chỉ sang `chat_stop`/`chat_delete`.

## Quyết định ngoài bảng
1. **Server `ppm-sessions` gắn cho mọi chat.** Trước đây chat mặc định (không bật tool session nào) không có server này, nên không thấy tool mới. `collab::any_enabled` giờ luôn đúng: Claude, Codex, Antigravity (cả lịch chạy agy) đều có. Chat thiết kế, chat gắn extension, chat bị hạn chế vẫn như cũ. Hệ quả: chat mặc định thấy thêm 7 tool và `memory_wait` (vốn bật sẵn). Hai test cũ khẳng định "chat mặc định không có server" đã đổi.
2. **`git_worktree`**: card cả khi `prune` và `tag` (theo chỉ dẫn: "card to remove, prune, rebase or tag").
3. **Routing safety net** (`turn_routing::acts`): 7 tool này không tính là "đã chuyển việc đi", như lệnh CLI trong shell trước đây.
4. **e2e**: `tests/e2e/ppm-tool-cards-e2e.mjs` không có trên nhánh Rust (chỉ có trên nhánh TS, dùng server Bun giả). Đã viết mới theo mẫu `card-open-chat-e2e.mjs`: server ppm-rs thật, Claude CLI thật, API Anthropic giả.
5. **Terminal** (QL yêu cầu giữa chừng): `RunOptions.chat_token_project`; `run_in_terminal` mở `chat_cli_tokens.open(session, project)` và terminal giữ nó tới khi đóng (`terminal::Session._chat_token`). Terminal người dùng mở: không đổi (vẫn bỏ token thừa hưởng). AI gõ vào terminal người dùng mở: không đổi (việc riêng). `terminal_type` của Assistant: không mang token, vì lệnh đó là của người dùng chạy (ví dụ đăng nhập).

## File
Mới:
- `ppm-server/src/collab/cli_tools.rs` (189): tên, cổng, dispatch, chọn project, `ask_first`, `design_create`.
- `ppm-server/src/collab/ext_tools.rs` (181): `ext_list`, `ext_run`, `ext_install` + unit test.
- `ppm-server/src/collab/git_worktree_tools.rs` (135): `git_worktree`.
- `ppm-server/src/collab/session_control_tools.rs` (126): `session_stop`, `session_delete`, kiểm chuỗi spawn.
- `ppm-server/src/collab/cli_tools_tests.rs`, `session_control_tools_tests.rs`.
- `src/web/lib/ppm-tool-summaries-cli-tools.ts` (141): dòng thẻ của 7 tool.
- `tests/unit/web/ppm-tool-summaries-cli-tools.test.ts`, `tests/e2e/ppm-tool-cards-e2e.mjs`.

Sửa (Rust): `collab/tools.json` (7 định nghĩa), `collab/mod.rs` (mod, `any_enabled`), `specs/mcp.rs` (cổng, dispatch, câu từ chối, test endpoint), `chat/allowed_tools.rs` (47 → 54), `assistant/tool_policy.rs`, `assistant/mcp.rs` (test: stop/delete không phải của Assistant), `assistant/settings_route.rs` (`dispatch_on`), `assistant/telegram/deciding_input.rs` (`tool_action`), `assistant/cli_reference.rs`, `assistant/instructions/approval.md`, `assistant/instructions/ops.md`, `assistant/terminal_type_tool.rs`, `collab/create.rs` (câu `ppm design create` → `design_create`), `collab/feature-hints.json` (+ test), `collab/turn_routing.rs`, `chat/claude_spawn.rs` (doc + 2 test), `chat_cli_token_routes.rs`, `chat_cli_token_http_tests.rs`, `cli/ai_chat_shell.rs` (câu từ chối thêm `session_stop`), `terminal/mod.rs`, `tab_tools/terminal.rs`, `assets/skills/ppm/SKILL.md`.

Sửa (web): `src/shared/session-collab.ts` (`CLI_REPLACEMENT_TOOLS`, `SessionCollabToolActionApproval`), `src/web/components/chat/collab-approval-card.tsx`, `src/web/hooks/use-chat.ts`, `src/web/lib/ppm-tool-summaries-sessions.ts` (dispatch sang file mới).

Thẻ: không thêm UI mới ngoài thẻ duyệt, dùng lại `SummaryBody` và nút sẵn có (28/26px theo rule 3). Nút mở chat của `session_stop`/`session_delete` là `OpenChatButton` sẵn có; `session_delete` chỉ có nút mở khi chưa xoá được (chat đã xoá thì không còn gì để mở).

## Danh sách route của chat token (sau)
`GET /api/logs/issues` và 3 route `chat changes` (turns, file-changes, diff). Bỏ: ext list/run, git worktree list/add/remove/prune, tag, continue, abort, design list/create. Hệ quả: lệnh alias của extension (`ppm <alias>`) và `ppm design list` trong shell chat giờ bị 403; `ext_run` thay alias, design list thì chat đọc thẳng thư mục `designs/`.

## Test thêm
Rust:
- `collab::cli_tools::tests`: `git_worktree_lists_and_adds_without_a_card`, `git_worktree_remove_and_tag_wait_for_the_card_and_a_no_does_nothing`, `git_worktree_refuses_odd_input_and_another_project_before_anything`, `ext_list_reads_the_catalog_without_the_manifest`, `ext_run_asks_first_and_a_no_runs_nothing`, `ext_install_asks_first_and_odd_names_are_refused`, `design_create_makes_a_design_in_the_chats_own_project`, `the_assistant_names_a_project_and_is_not_offered_stop_or_delete`, `every_tool_is_served_by_the_session_tools_server`.
- `collab::session_control_tools::tests`: `session_stop_refuses_a_chat_it_did_not_create`, `session_stop_stops_a_child_as_the_stop_button_does`, `session_delete_reaches_a_grandchild` (token của cháu bị thu hồi), `session_delete_refuses_other_chats_and_odd_ids`, `the_assistant_is_sent_to_its_own_chat_tools`.
- `collab::ext_tools::tests` (2), `chat_cli_token_routes::tests::chat_token_allowlist_shrank_to_what_tools_do_not_cover`, `terminal::tests::a_terminal_a_chat_tool_opens_carries_that_chats_token`, `terminal::tests::a_user_terminal_carries_no_chat_token` (cả 2 chỉ unix), `specs::mcp::antigravity_vault_tests::every_chat_lists_the_cli_tools_and_the_assistant_keeps_its_own_stop_and_delete`, `assistant::cli_reference::tests::the_extension_worktree_and_design_commands_point_at_their_tools`, `assistant::telegram::deciding_input::tests::a_tool_action_card_reads_as_its_summary`.
- Sửa: `chat::claude_spawn::sessions_on_tests` (2), `chat::feature_hints` tests + e2e test (tên `design_create`), `collab::turn_routing` (`acts`), `chat_cli_token_routes::http_tests::chat_token_revoked_on_chat_delete` (dùng `/api/logs/issues`).

Web: `tests/unit/web/ppm-tool-summaries-cli-tools.test.ts` (output thật, lỗi, output/input lạ, tên Claude và Codex, nút mở chat, thẻ `tool_action`). Test coverage thẻ (`ppm-tool-card-coverage.test.ts`) tự đọc 7 tool mới từ `allowed_tools.rs`.

## Cần chạy trên Mac
1. `cargo test` với các bộ lọc (bộ lọc nào ra 0 test là hỏng): `collab::cli_tools`, `collab::session_control_tools`, `collab::ext_tools`, `collab::turn_routing`, `collab::create`, `chat_cli_token_routes`, `terminal::tests`, `specs::mcp`, `assistant::cli_reference`, `assistant::telegram::deciding_input`, `assistant::mcp`, `chat::allowed_tools`, `chat::feature_hints`, `chat::claude_spawn`, `cli::ai_chat_shell`. Rồi cả bộ.
2. Golden instructions: `approval.md`, `ops.md` đã đổi → `RECORD_INSTRUCTION_GOLDEN=1 cargo test every_instruction_block`, xem diff `tests/contracts/instructions-golden/variants.json`, commit. Không sửa tay.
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

## Test có thể đỏ vì lý do ngoài code
- `git_worktree_*` cần `git` trên PATH; thư mục tạm đã `canonicalize` (macOS `/var` → `/private/var`), vì route remove so đường dẫn đúng như git in ra.
- `design_create_*` dựa vào route design tạo `designs/` trong project tạm.
- Terminal tests đọc màn hình shell thật (`echo "[$PPM_CHAT_TOKEN]"`), chờ tối đa 10 s.

## Câu hỏi mở
1. `ext_run` luôn hỏi bằng card, kể cả chat ở Bypass (trước đây `ppm ext run` trong shell Bypass chạy luôn), và turn không người (lịch chạy, Overnight) giờ bị từ chối. Giữ vậy, hay bỏ card khi chat đang Bypass?
2. Shell của Assistant cũng dùng chat token: phần lớn lệnh trong `ppm_cli_reference` (config set, projects…, git push…) giờ 403. Các tool riêng của Assistant phủ được nhiều, nhưng reference vẫn liệt kê ~200 lệnh "qua server". Có cần một phase dọn reference, hoặc mở rộng danh sách route cho `__assistant__`? (câu hỏi mở phase 1 #1)
3. Gắn `ppm-sessions` cho mọi chat: thêm vài trăm token context mỗi chat, và lệch với TS. Chấp nhận?
4. `session_stop`/`session_delete` theo chuỗi spawn không phân biệt project: chat con mở ở project khác (create_session chéo project) vẫn dừng/xoá được. Đúng ý?
5. `ppm design list` không có tool thay. Có cần `design_list`, hay đọc `designs/` là đủ?

**Status:** DONE_WITH_CONCERNS
**Summary:** 7 tool thay CLI trên ppm-sessions, thẻ duyệt `tool_action`, dòng thẻ web, instructions và danh sách route đã thu hẹp; chưa compile/test vì chỉ chạy được trên Mac.
**Concerns/Blockers:** Câu hỏi mở 1–3 cần QL quyết; golden instructions phải ghi lại trên Mac.
