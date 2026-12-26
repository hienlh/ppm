# Phase 1 — chat token cho shell AI (báo cáo triển khai)

Nhánh `feat/ppm518-ai-shell-token`. **Chưa build, chưa chạy test** (máy này không chạy cargo). Cần chạy trên Mac.

## Tóm tắt
- Mỗi tiến trình provider của chat (Claude, Codex, Antigravity, Assistant, và chat của lịch chạy Codex/agy) nhận `PPM_CHAT_TOKEN` riêng.
- `api::protect`: Bearer không phải token chính nhưng là chat token → chỉ qua được 15 route trong danh sách, đúng project; còn lại 403 JSON. Gắn `Caller::Chat { session, project }` vào request extensions.
- Socket: không đổi gì, `ws_guard` / `ws_authorized` / `chat::socket::upgrade` chỉ so token chính, có test chứng minh chat token bị 401.

## File
Mới:
- `ppm-server/src/chat_cli_token.rs` (146 dòng): kho token + `ChatCliToken` (RAII) + `Caller`.
- `ppm-server/src/chat_cli_token_routes.rs` (144): danh sách route + `admit()` + unit test.
- `ppm-server/src/chat_cli_token_tests.rs` (86): test kho + env provider.
- `ppm-server/src/chat_cli_token_http_tests.rs` (196): test HTTP/socket.

Sửa: `main.rs` (field `chat_cli_tokens` ở 3 chỗ dựng `Server`; tách `protected_routes()` khỏi `build_app`, nội dung y nguyên), `api.rs` (`protect`), `chat/claude_spawn.rs`, `chat/claude_env.rs`, `chat/claude_spare.rs`, `chat/sdk_host.rs`, `chat/socket.rs`, `claude.rs`, `codex.rs`, `antigravity/acp.rs`, `antigravity/connection.rs` (chỉ test), `basic/sessions.rs`, `assistant/sessions.rs`, `schedules/providers.rs`, `schedules/run.rs`.

## Thiết kế
- **Kho riêng, không dùng lại `tab_tools::Tokens`.** Lý do: cần (1) gắn project, (2) **thu hồi khi tiến trình cuối cùng nhả token** (plan ghi "thu hồi khi tiến trình kết thúc"), không chỉ "cho phép bị đẩy ra" như tab token. Kho nhỏ: `Vec<Entry>` (digest SHA-256, session, project, số tiến trình đang giữ). Không cần LRU vì mỗi entry sống đúng bằng tiến trình giữ nó.
- **Token ổn định theo phiên khi còn tiến trình giữ**: `open(session, project)` trả token cũ nếu còn entry → CLI đang giữ ấm (warm) và lượt sau dùng cùng token.
- **Fingerprint CLI che token** (`claude_spawn::print`, giống cách bỏ `--session-id`): nếu không, mỗi spare có id khác nhau sẽ có fingerprint khác → spare bị thay liên tục.
- **Giữ sống**: Claude: `Plan.chat_token` → `Keep` khi park CLI (socket.rs) và spare (claude_spare.rs). Codex: biến cục bộ sống bằng app-server của lượt. Agy: field `LiveAcp::_chat_token`. Lịch chạy: biến cục bộ, `drop` cùng các access khác.
- **Thu hồi**: xoá chat (3 vòng lặp sau commit: `finish_delete_side_effects`, `delete_old`, `assistant::sessions::remove`), gọi `revoke` **trước** khi dừng tiến trình. Agy đổi id (ACP) → `rekey`, như tab token. Codex giữ id PPM nên không cần rekey.
- **Không thừa kế token cũ**: `strip_claude_child_env` (mọi CLI Claude), `claude_env::build` (env SDK host), `codex::open_with_cli_env`, cursor (chat + lịch) đều `env_remove(PPM_CHAT_TOKEN)`. Agy vốn `env_clear` + allowlist.
- **SDK host mở lại CLI** (`open_turn_host` retry): `respawn_options` mang `PPM_CHAT_TOKEN` từ options cũ sang (giống WINDOW_KEYS).
- **Auth tắt** (`auth.enabled=false`): chat token vẫn bị giới hạn danh sách (request không token thì vẫn qua như cũ).
- Token chính: đường cũ y nguyên (so token chính trước, rồi mới thử chat token).

## Danh sách route (`chat_cli_token_routes::ROUTES`)
| Method | Route | Lệnh CLI |
|---|---|---|
| GET | `/api/extensions` | `ppm ext list` |
| POST | `/api/extensions/commands/execute` | `ppm ext run`, alias lệnh của extension |
| GET | `/api/project/{name}/git/worktrees` | `ppm git worktree list` |
| POST | `/api/project/{name}/git/worktree/add` | `ppm git worktree add` |
| POST | `/api/project/{name}/git/worktree/remove` | `ppm git worktree remove` |
| POST | `/api/project/{name}/git/worktree/prune` | `ppm git worktree prune` |
| POST | `/api/project/{name}/git/tag` | `ppm git tag` |
| POST | `/api/project/{name}/git/operation/continue` | `ppm git continue` (xong rebase dừng giữa chừng) |
| POST | `/api/project/{name}/git/operation/abort` | `ppm git abort` |
| GET | `/api/project/{name}/designs` | `ppm design list` |
| POST | `/api/project/{name}/designs` | `ppm design create` |
| GET | `/api/logs/issues` | `ppm logs issues` |
| GET | `/api/project/{name}/chat/sessions/{id}/file-changes/turns` | `ppm chat changes list` |
| POST | `/api/project/{name}/chat/sessions/{id}/file-changes` | `ppm chat changes list` (chỉ đọc) |
| GET | `/api/project/{name}/chat/sessions/{id}/file-changes/diff` | `ppm chat changes diff` |

Không cần trong danh sách: `ppm chat list` (đọc DB trực tiếp), `ppm logs` tail (đọc file), `/api/cli/hello` (ngoài `protect`).

## Test thêm
- `chat_cli_token_http_tests.rs`: `chat_token_reaches_only_its_routes` (đọc bảng route thật của `protected_routes()` qua `Debug` của axum, gửi GET/POST/PUT/PATCH/DELETE cho từng route), `every_route_outside_protect_is_accounted_for` (danh sách route ngoài `protect` đọc từ source `main.rs`, có lý do từng nhóm), `chat_token_cannot_open_any_socket`, `chat_token_cannot_reach_another_project`, `chat_token_revoked_on_chat_delete` (xoá qua HTTP thật).
- `chat_cli_token_tests.rs`: `chat_token_released_when_process_access_drops`, `a_renamed_chat_keeps_its_token_and_a_revoked_one_loses_it`, `provider_envs_carry_the_chat_token` (env Claude argv + SDK host, fingerprint che token, fake Codex/agy trên unix ghi lại token nhận được).
- `chat_cli_token_routes.rs`: 3 unit test cho `admit`.
- Thêm assert: `claude_env` (token thừa kế bị bỏ), `claude.rs` strip test, `antigravity/connection.rs` env test, `claude_spawn` `respawn_options` giữ token.

## Chỗ chỉ compile mới biết (xem kỹ khi build trên Mac)
1. `chat/socket.rs:9345` `keep.hold(Some(chat_token))` trong closure `unwrap_or_else`: move giống `tab_access`, nhưng nếu borrowck kêu "moved in previous iteration" thì xử lý như `tab_access`.
2. `api.rs` `protect`: `req.extensions_mut()` sau khi đã mượn `path`/`bearer` từ `req` (NLL phải chấp nhận vì không dùng lại).
3. `chat_cli_token_routes.rs::fills`: `Cow<str> != &str`.
4. `chat_cli_token_http_tests.rs::protected_patterns`: dựa vào format `Debug` của axum 0.8.9 (`RouteId(n): "/path"` trước `fallback_router:`). Có assert > 300 route; nếu axum đổi format test sẽ đỏ rõ ràng.
5. `chat_cli_token_tests.rs`: closure `inputs(Some(&held))` / `inputs(None)` suy kiểu `Option<&ChatCliToken>`; closure `print` gọi `claude_spawn::print` với `Facts`.
6. `main.rs::protected_routes(state: &Server) -> Router<Server>`: chuỗi route chuyển nguyên văn từ `build_app`.
7. `antigravity/acp.rs`: field `pub _chat_token` kiểu `pub(crate)` trong struct `pub` (giống `_tab_access`).

## Chỗ test có thể đỏ vì lý do ngoài code
- `chat_token_reaches_only_its_routes`: route trong danh sách được chạy handler thật với dữ liệu giả (project "demo" không đăng ký) → kỳ vọng chỉ "không 401/403". Nếu handler nào panic thì test hỏng.
- `chat_token_revoked_on_chat_delete`: xoá chat qua `DELETE /api/project/demo/chat/sessions/chat-1` với token chính, kỳ vọng 200.

## Câu hỏi mở
1. **Assistant** (project `__assistant__`): token của nó chỉ vào route project của `__assistant__`. `ops.md` dặn Assistant dùng `ppm git worktree` cho project khác → sau phase 2 sẽ bị 403. Giữ chặt (đúng plan "chỉ project của chính nó") hay cho Assistant mọi project? Đổi ở `chat_cli_token_routes::admit`.
2. `ppm git pull --rebase` / `ppm git push` (đẩy tag) không có trong danh sách. Cần thêm không?
3. `ppm chat changes`: hiện cho đọc chat khác **cùng project**, không chỉ chat chính nó. Có cần siết theo session?
4. `ppm tags` (tag của chat) và `/api/project/{name}/tags` không thêm. Đúng ý "tag(s)" là git tag?
5. Terminal của PPM (`run_in_terminal`, terminal người dùng) không mang chat token; server khởi động từ shell chat vẫn có `PPM_CHAT_TOKEN` trong env của chính nó và terminal thừa kế. Để phase 2/3 xử lý?
6. Header `X-PPM-AI-Chat` chưa đổi sang đọc `Caller` (plan bước 4) — để phase sau.
