# Phase 3 — chặn lộ token hẹp (báo cáo triển khai)

Nhánh `feat/ppm518-ai-shell-token`, trên commit phase 2 (`ebdc142e8`). **Chưa build, chưa chạy test** (máy này không chạy cargo). Cần chạy trên Mac.

## Tóm tắt
- **File `--mcp-config` của Claude** chỉ có trên đĩa trong lúc CLI khởi động: ghi ngay trước khi spawn, xoá khi CLI trả lời `initialize`, hoặc khi spawn/handshake lỗi. Lần thử lại (respawn) ghi lại đúng đường dẫn cũ. Token không vào env của CLI.
- **Codex:** mọi server MCP của PPM (tabs, db, design, sessions, specs, Assistant) nhận token qua `http_headers` trong config của thread (đi qua pipe JSON-RPC). App-server không còn biến `PPM_*_MCP_TOKEN` nào, nên shell của Codex không thấy token, kể cả token của Assistant.
- **Lịch chạy Codex** giờ áp machine guard (`block_ppm_db`…). Lịch chạy Claude vốn đã có, vì nó đi qua socket chat.
- **Terminal, Run, script lịch chạy, extension** không thừa hưởng `PPM_CHAT_TOKEN`/`PPM_AI_CHAT` từ env của server.

## Spike: CLI có mở rộng `${VAR}` trong `--mcp-config` không?
- Đọc source không được: CLI ghim (`claude-agent-sdk-win32-x64@0.3.357`, `claude.exe` trong bun cache) là bytecode, chỉ thấy chuỗi rời (`expandedFromEnv`, `missingVars`, regex `^\$\{([^}]+)\}$`).
- Chạy thật trên máy này: HOME/USERPROFILE/CLAUDE_CONFIG_DIR tạm trong scratchpad, `ANTHROPIC_BASE_URL` và server MCP là một server Python giả ở `127.0.0.1:52817`, ghi lại header `Authorization`. Config: `"headers":{"Authorization":"Bearer ${PPM_SPIKE}"}`, env `PPM_SPIKE=spike-value-123`, lệnh `claude.exe -p hi --mcp-config <file> --strict-mcp-config --setting-sources "" --max-turns 1`. Không đụng `~/.ppm*`; đã kiểm hai PID mình mở đều đã tắt.
- Kết quả: server nhận `"auth": "Bearer spike-value-123"` ở cả 5 request tới `/mcp`. **CLI có mở rộng biến.**

## Quyết định (QL đã đồng ý qua tin nhắn)
1. **Không dùng `${VAR}`, chọn (b) cho mọi server.** Lý do: biến trong env của CLI lọt vào mọi shell Bash/PowerShell mà CLI mở. Shell sẽ gọi thẳng được `ppm-tabs` (có tool terminal), `ppm-db`, `ppm-sessions` bằng curl, bỏ qua bước xin quyền của Claude. Process khác cùng user cũng đọc được env (`/proc/<pid>/environ`, `ps -E`). Đường SDK host vốn đã làm (b) (`scripts/sdk-host/queries.ts` xoá file khi `initializationResult` xong).
2. **Codex: dùng `http_headers`, không dùng `shell_environment_policy`.** Codex 0.163 trên máy này có `shell_environment_policy` (`inherit, ignore_default_excludes, exclude, set, include_only, filters`), nhưng báo lỗi "cannot mix `filters` with legacy `exclude` or `include_only`". Một override `exclude` cũng thay mất danh sách `exclude` của anh trong `config.toml`. Codex 0.163 có `http_headers` trong `RawMcpServerConfig`, thấy được trong chuỗi của binary.

## File
Mới:
- `ppm-server/src/mcp_handoff.rs` (117 dòng): `McpConfigFile` (folder riêng `<PPM dir>/claude-cli-mcp/cli-*/`, chưa ghi gì khi tạo), `ConfigFiles::for_start()` → guard `BeingRead` (drop thì xoá file), `codex_http_headers`.
- `ppm-server/src/mcp_handoff_tests.rs` (107) và `mcp_handoff_turn_tests.rs` (135, chỉ unix): test ở dưới.
- `ppm-server/src/schedules/codex_guard.rs` (97): `policy`, `answer` cho approval của lịch chạy Codex, kèm test.

Sửa:
- Các access: `tab_tools/mod.rs`, `specs/mcp.rs`, `assistant/mcp.rs`, `database/mcp/mod.rs`, `design_mcp/mod.rs`, `extensions/mcp.rs`. Field `file` đổi sang `McpConfigFile`, thêm `config_file()`, bỏ `configure_child`/`configure`, `thread_config`/`sessions_config`/`config` dùng `http_headers`. Assistant thả token đang giữ nếu tạo folder lỗi; trước đây token bị giữ mãi.
- `chat/claude_spawn.rs`: `Plan::config_files()`; `host_options` lấy server từ `config()`, không đọc file.
- `chat/socket.rs`: spawn đầu (dòng ~7425) và respawn khi thử lại (~7810) bọc trong `for_start()`, `drop` ngay sau `initialize`. Hai lời gọi Codex bỏ 5 tham số access.
- `chat/claude_spare.rs`: spare cũng vậy.
- `codex.rs`: bỏ tham số access ở `open*` (gọn lại: `open`, `open_scoped(cwd, home)`, `open_with_cli(cli, cwd, home)`, `open_with_cli_env(cli, cwd, home, env)`), tách `app_server_command`, thêm `MCP_TOKEN_ENVS` (luôn `env_remove`, phòng server thừa hưởng). Caller: `accounts/codex_accounts.rs`, `chat/codex_catalog.rs`, `codex/cli.rs`, `proxy/agent.rs`, `schedules/run.rs`, `chat_cli_token_tests.rs`.
- `schedules/run.rs` + `schedules/mod.rs`: lịch Codex dùng `codex_guard`. Sửa 2 assert cũ `approvalPolicy: "never"` → `"untrusted"`, vì guard mặc định bật.
- `chat_cli_token.rs`: `SHELL_MARKS = [PPM_CHAT_TOKEN, PPM_AI_CHAT]`.
- `terminal/mod.rs` (tách `shell_env`), `terminal/run.rs` (tách `run_env`), `schedules/script/process.rs` (`WITHHELD_ENV` + `inherits`), `extensions/host.rs`, `extensions/vscode_api.rs`: bỏ hai biến đó.
- `main.rs`: `mod mcp_handoff`; test cổng 3210 đọc `config_file().config()` thay vì đọc file.
- `tests/e2e/fixtures/replay-codex.py`: lấy token từ `http_headers`, không từ env.
- `docs/known-gotchas.md`: gotcha số 5.

## Test thêm
- `mcp_handoff_tests.rs`:
  - `mcp_config_file_removed_after_init`: tab tools + Assistant. Chưa có file khi tạo access; `for_start` ghi đủ Bearer; drop guard thì mất file trong khi token vẫn sống; ghi lại cùng đường dẫn khi thử lại; folder mất theo access.
  - `mcp_config_file_removed_on_spawn_failure`: spawn CLI không tồn tại; file mất dù hai access còn sống.
  - `assistant_token_not_in_codex_shell_env`: config Assistant/specs/sessions/tabs có `http_headers`, không có `bearer_token_env_var`. Env của app-server: mọi `MCP_TOKEN_ENVS` bị gỡ, token Assistant không nằm trong biến nào, `PPM_CHAT_TOKEN` vẫn còn.
  - `codex_headers_carry_the_bearer`.
- `mcp_handoff_turn_tests.rs` (unix), qua turn chat thật với CLI giả: `a_turns_mcp_config_files_are_gone_once_its_cli_answered` (CLI giả đọc được file lúc khởi động; lúc nhận message thì file đã mất; sau turn, CLI được giữ ấm, file vẫn không có; thư mục PPM không còn file nào chứa `"Bearer `). `a_cli_that_fails_to_start_leaves_no_mcp_config_file` (CLI giả đọc file rồi exit 3).
- `schedules/codex_guard.rs`: `bypass_brings_calls_while_the_guard_is_on`, `schedule_runs_apply_the_ppm_db_guard` (`sqlite3 <home>/ppm-rs.db` → decline/denied; `make build` → accept/approved trong Bypass; ngoài Bypass vẫn từ chối như cũ; patch).
- `terminal/mod.rs`: `terminals_do_not_inherit_a_chat_token`. `terminal/run.rs`: `a_run_does_not_inherit_a_chat_token`. `schedules/script/process.rs`: `script_children_do_not_inherit_a_chat_token`.

## Chỗ chỉ compile mới biết
1. `mcp_handoff.rs`: `&self.0 .0` trong `Drop`; `OpenOptionsExt::mode(&mut open, 0o600)` dưới `#[cfg(unix)]` trên một câu lệnh; `use super::*` trong test lấy được `Path`/`io`/`Value` từ các `use` riêng của module cha.
2. `socket.rs`: `mcp_reading` (kiểu `Option<BeingRead>`) sống qua `.await` của `initialize` (cần `Send`: `Arc<Inner>` với `TempDir` + `Value`); `mcp_files` dùng trong khối thử lại, phải cùng hàm (không qua closure).
3. `schedules/run.rs`: arm `m if codex_guard::is_call_approval(m)`; `guard` (Copy) dùng trong khối `async`.
4. `schedules/script/process.rs`: `crate::chat_cli_token::SHELL_MARKS[0]` trong khởi tạo `const`.
5. `codex.rs`: `impl Client` bị tách hai khối quanh `app_server_command`; chữ ký `open*` mới ở mọi caller.
6. `mcp_handoff_tests.rs`: `drop((tabs, assistant, files, both))`; `mcp_handoff_turn_tests.rs`: `v == false` giữa `&Value` và `bool`; closure `start` trả `io::Result<Connection>`; `Connection::spawn` trên file không tồn tại trả `Err` (không panic về reactor, test đã là `#[tokio::test]`).
7. `extensions/mcp.rs`: bỏ `Write` khỏi `use std::io` (không còn `write!`).

## Test có thể đỏ vì lý do ngoài code
- `a_cli_that_fails_to_start_leaves_no_mcp_config_file`: dừng ở event `error` đầu tiên. Nếu socket thử lại turn khi `initialize` lỗi, CLI giả chạy lại và vẫn lỗi; file vẫn phải mất trong 10 s.
- Hai test schedule cũ (`codex_prompt_schedule_…`, test `start3`) giờ kỳ vọng `untrusted`. CLI Codex giả không gửi approval nên không ảnh hưởng gì khác.

## Phải kiểm trên Mac với CLI thật
1. Chat Claude thật có `ppm-tabs`, `ppm-sessions`, Assistant có `ppm-assistant`: tool chạy được. Trong lúc chat, `ls ~/.ppm*/claude-cli-mcp/*/` không có `mcp.json`. Khi thử lại (đổi account) chat vẫn chạy.
2. Chat Codex thật (thường và Assistant): tool PPM chạy được với `http_headers`. Trong shell của chat, `env | grep MCP_TOKEN` rỗng, `PPM_CHAT_TOKEN` có và `ppm ext list` chạy.
3. Rollout của Codex (`~/.codex/sessions/**/*.jsonl`) và log app-server không chứa token (grep `Bearer`). Codex có thể lưu config thread; chưa kiểm được ở đây.
4. `ignore_default_excludes` của Codex: nếu mặc định vẫn lọc `*TOKEN*` thì `PPM_CHAT_TOKEN` (phase 1) không tới shell Codex. Kiểm bằng `echo $PPM_CHAT_TOKEN` trong shell Codex.
5. Lịch chạy Codex ở Bypass: lệnh thường vẫn chạy (giờ đi qua approval → accept), `sqlite3 ~/.ppm-rs/ppm-rs.db` bị decline.

## Ngoài phạm vi, ghi lại
- Cursor: `specs::Access::configure_cursor_child` vẫn đặt `PPM_SPEC_TOKEN` trong env của cursor, shell của nó thừa hưởng.
- `basic/mcp_auth.rs` vẫn ghi file `--mcp-config` (server của chính anh, có thể kèm secret của anh) vào thẳng `s.home` trong lúc đăng nhập MCP.
- Token tab tools và Assistant không bị thu hồi ngay khi access drop (chỉ thả "giữ", chờ LRU đẩy ra). Một token lỡ lộ vẫn dùng được một lúc. Chuyện này có từ trước.
- Server crash giữa lúc CLI khởi động có thể để lại `claude-cli-mcp/cli-*/mcp.json` (token đã chết vì token chỉ sống trong bộ nhớ). Không có sweep lúc khởi động.

## Câu hỏi mở
1. Terminal mà AI gõ lệnh (`ai_mark`) có `PPM_AI_CHAT=1` nhưng không có chat token: `ppm` ở đó đi đường người dùng (đọc bảng `auth`). Có nên cấp chat token của chat đã gõ cho terminal đó?
2. Lịch chạy Codex với Smart hard limits bật: vẫn từ chối mọi lệnh như trước (không có người bấm). Giữ vậy?
