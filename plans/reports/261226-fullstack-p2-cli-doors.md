# Phase 2 — đóng cửa CLI và guard (báo cáo triển khai)

Nhánh `feat/ppm518-ai-shell-token`. **Chưa build, chưa chạy test** (máy này không chạy cargo). Cần chạy trên Mac.

## Tóm tắt
- CLI trong shell chat AI: có `PPM_CHAT_TOKEN` thì gửi chat token, **không mở DB** để đọc token của anh (cả bảng `auth` lẫn `settings('auth')`). Server từ chối thì in lời server và dừng, không thử lại bằng token chính, không chạy route offline trên DB.
- Hello (chứng minh danh tính server) chạy được với chat token: CLI gửi `chat=<hash>`, server ký proof bằng chính chat token đó.
- `ppm chat send/resume/stop` từ chối ngay trong chat AI, chỉ sang tool MCP.
- `ppm token` (cửa dev) và `ppm init` từ chối khi có `PPM_AI_CHAT=1` hoặc `PPM_CHAT_TOKEN`.
- Machine guard: áp cho Antigravity (chat và lịch chạy); chặn `ppm token`, `ppm init`; chặn code inline tự ghép đường dẫn tới `ppm-rs.db`/`ppm.db`.
- Các chỗ server đọc `X-PPM-AI-Chat` giờ đọc `chat_cli_token::from_ai_chat(headers, extensions)`: header **hoặc** `Caller::Chat`.

## File
Mới:
- `ppm-server/src/cli/ai_chat_shell.rs` (119 dòng): `AiShellMarks`, `chat_token_from_env`, `CliBearer`, `credential_for`, `dev_door_refusal`, câu từ chối.
- `ppm-server/src/cli/ai_chat_shell_tests.rs` (235): test CLI chạy với hello listener thật + API giả ghi lại request.
- `ppm-server/src/machine_guard/token_and_script_rules.rs` (91): `touches_access_token`, `script_names_database`.

Sửa:
- `cli/client.rs`: `CliClient::with_chat_token`, `socket_refusal`, `verified()` (gộp 3 khối discovery lặp lại), `read_db_port`, 401 với chat token → `ServerRefused`; bộ đếm `AUTH_TABLE_READS` (chỉ `#[cfg(test)]`).
- `cli/discovery.rs`: `DiscoveryInput.chat`, hello `&chat=`, `config_port == 0` thì không dò port, câu "Unproven" riêng cho chat.
- `ops/cli_hello.rs`: `?chat=<id>` → ký bằng chat token; id lạ → 403.
- `chat_cli_token.rs`: `AI_CHAT_HEADER`, `from_ai_chat`, `hello_id`, `ChatCliTokens::hello_key`.
- `cli/slice_c/project_ctx.rs` (`api_download`): cùng cách chọn credential, không fallback offline khi là chat.
- `cli/slice_c/chat_live.rs`: `send`/`resume`/`stop` gọi `refuse_without_socket` đầu tiên.
- `cli/lifecycle.rs`: `init_refusal` trong `cmd_init`; `ppm start`/`open`/restart đọc port bằng `read_db_port` (không còn đọc token chỉ để lấy port).
- `main.rs`: cửa `ppm token` từ chối khi có dấu chat AI.
- `machine_guard/mod.rs`: `Refusal::AccessToken` (rule `access_token`), gọi 2 luật mới trong nhánh `block_ppm_db`, `acp_call`.
- `chat/socket.rs` (turn Antigravity) và `schedules/providers.rs` (lịch chạy Antigravity): gọi `machine_guard::refusal_for` trước card/auto-allow, kể cả Bypass.
- Đổi header → helper: `basic/settings_access.rs`, `basic/settings_config.rs`, `basic/system_procs.rs` (kill, signal), `ops/console_host.rs` (admin_unlock, restart), `overnight/mod.rs` (`actor`), `assistant/managers_spec_grant.rs` (`refused_caller`; `specs/manager_actions.rs` test gọi thẳng `turn_on` thêm `Extensions::new()`).
- Test: `machine_guard/tests.rs`, `chat/socket_agy_door_tests.rs` (fake agy nhận `CMD:` trong prompt), `chat_cli_token_tests.rs`, `assistant/managers_spec_grant_tests.rs`.

## Thiết kế
- **Không mở DB khi có chat token.** Port cấu hình chỉ dùng để báo "có gì đó đang nghe port" khi không thấy endpoint file. Chat token chỉ sống khi server cấp nó đang chạy, nên với chat: không mở DB, `config_port = 0`, không dò port. Không thấy server → từ chối với câu riêng (`no_server_for_chat`), thay vì `ServerDown` (vốn kích hoạt `request_with_fallback` chạy route offline bằng token toàn quyền — lỗ hổng vượt danh sách route).
- **Hello với chat token (đã làm, không bỏ qua bước chứng minh).** CLI gửi `chat=hello_id(token)` = SHA-256 của token với nhãn riêng (không phải token, không phải digest kho dùng để tra). Server tìm entry có `hello_id` đó (lưu sẵn trong `Entry`), ký HMAC bằng chat token. CLI kiểm bằng chat token như cũ → chỉ gửi token cho đúng server đã cấp. Id lạ (chat bị xoá, server khởi động lại) → 403, CLI báo "did not prove it holds this chat's PPM token", không gửi gì. Server cũ không biết `chat=` sẽ ký bằng token chính → CLI kiểm không khớp → từ chối (an toàn).
- **Test không đọc env thật.** `chat_token_from_env()` trả `None` trong bản test: bộ test chạy ngay trong shell chat AI (có `PPM_CHAT_TOKEN`), nếu đọc env thì mọi test client sẽ nói bằng chat token. Test truyền token tường minh (`CliClient::with_chat_token`), cửa `init` nhận `AiShellMarks` qua tham số, `AiShellMarks::from_lookup` nhận closure.
- **401 với chat token** → `ClientError::ServerRefused` (in lời server + giải thích). Nhờ vậy `ppm ext run` không in nhầm "auth.token changed?".
- **`ppm init` chặn mọi lần chạy trừ `--help`**: lần nào cũng ghi `settings('auth')` và token (nhập, tự sinh, hoặc `--no-auth`). Dùng chính `parse_init_args`, nên `--password -h` (mật khẩu là "-h") vẫn bị chặn; dòng lệnh sai cú pháp để parser báo lỗi (không ghi gì).
- **Socket**: `socket_refusal()` theo chat token (lý do: chat token không bao giờ mở socket). Mọi chat sau phase 1 đều có chat token.
- **Machine guard với Antigravity**: `acp_call` đưa card ACP về dạng guard hiểu (card không phải Bash nhưng có `command`/`CommandLine` → Bash). Gọi trước khi xét Bypass, nên Bypass cũng bị chặn; từ chối = `reject_once`, không hiện card, ghi log `machine-guard`.
- **Luật script đọc DB**: chương trình chạy code inline (`python*`, `node`, `bun`, `deno`, `perl`…) hoặc `sqlite3`/`litecli`, chữ trong lệnh có tên file DB (`ppm*.db*`) **và** (tên thư mục `.ppm`/`.ppm-rs`/backup — trừ khi lệnh tự đặt `HOME=`) **hoặc** (biến `PPM_RS_HOME`/`PPM_HOME`/`PPM_LIVE_HOME` — trừ khi lệnh tự đặt biến đó). Đường dẫn literal vẫn do luật path cũ bắt.

## Advisory only
- Các lời từ chối dựa vào `PPM_AI_CHAT` / `PPM_CHAT_TOKEN` (cửa `ppm token`, `ppm init`, `ppm chat send/resume/stop`, việc CLI không đọc bảng `auth`) **chỉ là khuyên**: shell bỏ env đi (`env -u PPM_CHAT_TOKEN ppm …`, `unset`) là CLI quay về đường cũ và đọc token chính trong DB.
- Machine guard **chỉ soi chữ** của lệnh trước khi chạy: file script (`python3 read.py`), heredoc, đường dẫn ghép từ mảnh không nhắc tên thư mục, chương trình đổi tên, hay chép DB ra chỗ khác rồi đọc… đều lọt. Cùng user OS thì file DB vẫn đọc được.
- Chặn thật: (1) danh sách route của chat token và việc chat token không mở socket (phase 1, ở server, có test); (2) đưa token dạng rõ ra khỏi DB (phase 5). Trước phase 5, shell cố ý vẫn lấy được token chính.

## Test thêm
- `cli/ai_chat_shell_tests.rs`: `cli_in_ai_chat_sends_chat_token_and_never_reads_auth_table` (hello thật ký bằng chat token; Bearer = chat token; `AUTH_TABLE_READS` = 0; terminal thường cùng server vẫn gửi `test-token` và đọc 1 lần), `cli_in_ai_chat_does_not_fall_back_to_auth_on_refusal` (403 in nguyên lời server, 401 → `ServerRefused`, mỗi lỗi đúng 1 request bằng chat token; token bị thu hồi → hello từ chối, không gửi gì), `a_chat_cli_with_no_server_never_works_on_the_database`, `a_chat_cli_never_opens_the_database` (DB hỏng: đường chat vẫn chạy, đường user báo lỗi đọc), `socket_commands_refuse_in_ai_chat`, `dev_door_token_refused_in_ai_chat`.
- `cli/lifecycle.rs`: `init_password_refused_in_ai_chat`, `init_password_still_allowed_without_the_ai_marks`.
- `machine_guard/tests.rs`: `machine_guard_blocks_ppm_token_and_init_password`, `machine_guard_blocks_script_reads_of_ppm_db`, `machine_guard_covers_antigravity_commands`.
- `chat/socket_agy_door_tests.rs`: `machine_guard_refuses_an_antigravity_command_even_in_bypass` (agy giả xin quyền `sqlite3 <home>/ppm-rs.db` trong Bypass → `no`, không card; `make build` → `yes`).
- `ai_chat_checks_honour_caller_without_header`: ở `chat_cli_token_tests.rs` (helper), `managers_spec_grant_tests.rs` (qua router thật, extension `Caller` không header → 403 NOT_FROM_AI), `console_host.rs` (`restart_refusal`), `overnight/mod.rs` (`actor`). Thêm `the_hello_finds_a_live_token_by_its_name_only`.

## Chỗ chỉ compile mới biết
1. `ai_chat_shell_tests.rs`: `use super::*` lấy `CliContext` từ `use` riêng của module cha; closure handler của `Router::fallback(any(...))`; `AiShellMarks::from_lookup(move |k| …)` với closure lồng.
2. `client.rs`: `#[cfg(test)]` trên câu lệnh `AUTH_TABLE_READS.with(...)`; `thread_local!` với `pub(crate) static … = const { … }`; `resolve()` mượn `self.ctx` và `self.chat_token` cùng lúc.
3. `token_and_script_rules.rs`: `file_words().any(is_database_name)` (fn item làm closure), import hàm private `is_database_name`/`runs_inline_code` từ module cha.
4. Các handler thêm extractor `axum::http::Extensions` (đã có tiền lệ ở `cli_hello.rs`); `overnight::write_settings`/`dismiss`, `turn_on` đổi chữ ký.
5. `chat/socket.rs`: `req_id` bị move trong nhánh guard rồi `continue`.
6. `schedules/providers.rs`: `log_warn!` với `{run_id}`/`{guard_tool}` trong chuỗi; `refusal_for(s, …, cwd)` với `cwd: &Path`.

## Test có thể đỏ vì lý do ngoài code
- `machine_guard_refuses_an_antigravity_command_even_in_bypass`: dựa vào việc `permissionMode: bypassPermissions` trong message được turn agy dùng (`live.permission_mode`). Nếu không, nhánh `make build` sẽ ra card thay vì `yes`.
- Test e2e CLI mở hello listener và đánh dấu port edge-forwarded; `Drop` của fixture bỏ đánh dấu.

## Câu hỏi mở
1. `ppm init` bị chặn toàn bộ (trừ help) trong chat AI, rộng hơn chữ của plan (`--password|--no-auth`) vì mọi lần chạy đều ghi token. Giữ vậy?
2. Lịch chạy Claude/Codex (`schedules/`) không gọi machine guard ở đâu cả (chỉ chat có). Phase này chỉ thêm cho lịch Antigravity. Có cần thêm cho Claude/Codex trong lịch?
3. Câu hỏi mở phase 1 về Assistant (`__assistant__`) bị 403 ở route project khác vẫn còn: CLI giờ không fallback, nên `ppm git worktree` của Assistant cho project khác sẽ báo lỗi rõ ràng chứ không âm thầm dùng token chính.

## Quyết định sau review (chat điều phối)
- **`ppm chat stop` / `ppm chat delete` hỏng trong chat AI sau P2:**
  - `stop` đi qua socket, mà chat token không mở được socket;
  - `delete` dùng route không có trong danh sách của chat token.
  - Luật hiện hành bắt chat dừng chat thử qua PPM, không kill PID.
  - Quyết định: P4 thêm tool `session_stop` và `session_delete` trên ppm-sessions, mỗi tool có thẻ. Hai tool chỉ dừng hay xoá được chat do chính chat gọi mở ra (hoặc chat con/cháu, theo spawnedBy), ở mức direct. Chat khác thì bị từ chối.
  - Phần 1 chỉ cài sau khi P4 xong, nên không có bản nào thiếu cả lệnh lẫn tool.
- **Lịch chạy dạng script** (`session_schedule_propose_script`): không bị ảnh hưởng. Process script được spawn với env của server, không có `PPM_AI_CHAT`/`PPM_CHAT_TOKEN` (schedules/script/process.rs ~226-236), nên `ppm chat send` trong script vẫn đi đường token của anh. P3 thêm việc bỏ `PPM_CHAT_TOKEN`/`PPM_AI_CHAT` khỏi env của script, phòng khi server được khởi động từ shell của một chat.
- **`ppm init`** bị chặn mọi lần chạy trong chat AI: giữ, vì lần nào cũng ghi `auth`.
- **Lịch chạy Claude/Codex chưa gọi machine guard:** làm ở P3.