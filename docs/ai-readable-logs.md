# AI đọc được log nào của PPM (audit ppm/85)

Audit chỉ đọc, ngày 2026-12-09, trên `main` 5869e2f7 và dữ liệu live `~/.ppm-rs`. Không chạy cargo. TS tham chiếu: `~/Projects/ppm` (local/test).

Mục tiêu: AI trong chat đọc được mọi log của PPM để trace và debug. Ca gốc: một chat không đọc được log của schedule #39. `ppm schedule runs 39` chỉ in trạng thái từng lần chạy, còn dòng `ctx.log` chỉ hiện trong Settings → Schedules.

Quy ước cột "AI đọc bằng":
- **chat thường**: một chat Claude/Codex/Antigravity bình thường. Nó có `ppm-tabs`, `ppm-sessions`, Bash và Read.
- **Assistant**: PPM Assistant, có thêm các tool `ppm-assistant`.
- "đọc file" là dùng Read/`cat`/`sqlite3 -readonly` từ Bash. Chat thường làm được, vì không guard nào chặn tool Read của provider. Cách này không redact gì, và AI phải tự biết đường dẫn.

## Phát hiện lớn nhất: 99% `ppm.log` không có tiền tố

`~/.ppm-rs/ppm.log` (2,2 MB) có 24.815 dòng, nhưng chỉ 256 dòng mở đầu bằng `[ts] [LEVEL] [tag]`, và cả 256 dòng đều thuộc tag `[mem]`. Phần lớn ppm-rs ghi log bằng `eprintln!("[tag] …")`, không có thời gian và không có level, ví dụ:
- `schedules/scheduler.rs:386` ghi `Schedule N (…) fired (tick)`, khoảng 10.600 dòng;
- `[telegram] getUpdates failed`;
- stack của `[sdk-host]`;
- `[notify] …`, `[ExtService] …`, `[edge] …`, `[WARN] [ext] …`.

`logs/index.rs:346-360` chỉ coi một dòng là record khi nó khớp `PPM_HEAD` hoặc `STDERR_START` (`logs/index.rs:63`: `Error:`, `Warning:`, `[Bun.serve]`…). Mọi dòng khác bị **gộp vào record đứng trước** (`last.len = …`). Hậu quả:
- Logs window, `ppm_logs_search` và bộ phân loại issues không thấy các dòng đó là record riêng. Chúng không có thời gian, level hay tag riêng.
- Lọc theo nguồn (`ai`, `auto`, `ext`, `tunnel`…) gần như vô dụng, vì tag của chúng không bao giờ được đọc.
- Lọc WARN/ERROR bỏ sót lỗi thật, ví dụ `[notify] delivery of … failed`.

TS không bị vậy: `src/services/logger.ts` gắn tiền tố cho mọi dòng. Đây là chỗ bản port bị thụt lùi. Chỉ `supervisor/mod.rs:367` (`write_log_line`), `cli/lifecycle.rs:130` (`append_ppm_log`) và `memory_guard` ghi đúng định dạng.

## Bảng

| # | Log / trace | Nơi lưu | UI xem | AI đọc bằng | Bị chặn? | Secret / redact |
|---|---|---|---|---|---|---|
| 1 | **Server log** (`ppm.log` + `ppm.log.1..3`, xoay ở 20 MB) | `~/.ppm-rs/ppm.log` (`logs/store.rs:21`). Stdout/stderr của server, supervisor và sdk-host đều đổ vào đây (`cli/lifecycle.rs:215-223`) | Logs window (`/api/logs`, `logs/mod.rs:31`) | Assistant: `ppm_logs_search` (`assistant/system_tools.rs:596`; cửa sổ 24 h, tối đa 500 dòng, mỗi dòng ≤500 ký tự, có lọc theo nguồn). Chat thường: `ppm logs [-n N] [-l level] [-f]` (`cli/logs.rs:449`, đọc file thẳng), hoặc đọc file | `ppm logs` không bị chặn từ chat AI. `ppm_logs_search` không có ở chat thường. Lọc level/nguồn hỏng với các dòng không tiền tố (xem trên) | `ppm_logs_search` có redact (secret, đường dẫn home, email, tên project, chat id). **`ppm logs` in thô, không redact** (`cli/logs.rs` không gọi `redact_secrets`) |
| 2a | **Schedule script: `ctx.log` và stdout** | (a) Ring RAM 1000 dòng mỗi schedule (`schedules/script/log.rs:16-17`), **mất khi restart**. (b) Cột `schedule_runs.output_truncated` trong `~/.ppm-rs/ppm-rs.db`, 16 KB đầu và cuối (`schedules/run.rs:17-22`), đã mask secret. Schedule #39 có `output_truncated` dài 53 byte ở mọi lần chạy | Settings → Schedules (dòng live qua `GET /api/schedules/{id}/logs`, `schedules/script_routes.rs:37`) | **Không có cửa nào cho chat.** `ppm schedule runs <id>` (`cli/slice_c/schedule.rs:437`) chỉ in id, trạng thái, thời gian, cost và 80 ký tự `error`, bỏ `output_truncated`. `GET /api/schedules/{id}/runs` trả `SELECT *` (`schedules/store.rs:49`) nhưng cần token. `ppm-rs.db` nằm trong `Protected` (`protected.rs:59`), nên mọi cửa fs của PPM từ chối; `sqlite3 -readonly` từ Bash vẫn đọc được | Bị chặn trên thực tế, vì không có lệnh hay tool nào | Đã mask secret của schedule (`Masker`) trước khi cắt. Không cần redact thêm |
| 2b | **Schedule prompt/agent** (Claude/Codex chạy theo cron) | Như 2a, cột `output_truncated`, `error`, `session_id`. Toàn bộ hội thoại nằm trong transcript của provider | Settings → Schedules, và mở chat của lần chạy | `ppm schedule runs` (không in output). Transcript: `search_sessions` / `read_session_turns` (`ppm-tabs`), nếu chat cùng project | Đọc turn của project khác cần grant (`turn_grants.rs`) | Transcript có thể chứa output của tool |
| 2c | **Session schedule** (gửi prompt vào một chat có sẵn) | `schedule_runs` (status, error) và chính chat đích | Settings → Schedules, chip schedule trong chat | `ppm schedule runs`, `session_schedule_list` (`ppm-sessions`), đọc chat đích bằng `read_session_turns` | Như trên | Không |
| 2d | **Dòng "fired" của scheduler** | `ppm.log`, không tiền tố (`schedules/scheduler.rs:386`) | Logs window, bị gộp vào record trước | `ppm logs` hoặc đọc file. `ppm_logs_search` không tìm riêng được | Không | Không |
| 3 | **Session trace** (mọi event provider, quyết định duyệt, kết thúc turn, `ai_approved`, browser console) | `~/.ppm-rs/session-trace.db` (526 MB), bảng `session_events`, `trace_aliases`, `trace_devices` (`session_trace.rs:52,201`) | Logs window (chỉ dòng browser), timeline `GET /api/trace/sessions/{id}` (`session_trace.rs:44`) | Không có lệnh CLI hay tool nào. Chỉ đọc file bằng `sqlite3 -readonly` | Route cần token. File **không** nằm trong `Protected`, nên chat thường đọc được bằng sqlite3, còn Assistant gặp `private_paths` (thư mục PPM) | `payload_json` có thể chứa input/output của tool và nội dung prompt. Cần redact (`redact_secrets` + các scrubber vault) |
| 4 | **Query audit** (mọi câu SQL PPM chạy: UI, CLI, agent) | `~/.ppm-rs/query-audit.db`, bảng `query_log` (`database/audit.rs:78`) | Tab History của từng connection (`GET /api/db/connections/{id}/history`, `database/mod.rs:126`). Settings → Query audit chỉ có retention và nút xoá (`database/audit_retention.rs:105`) | Không có CLI đọc dòng audit. `ppm settings query-audit get` chỉ in cấu hình (`cli/slice_d/settings.rs:135`). Không tool | File nằm trong `Protected` (`protected.rs:63-67`) | `sql`, `params_json` và `result_head/tail` có thể chứa dữ liệu nhạy cảm. Cần redact tham số và kết quả |
| 5 | **Extension host** | Stderr được kế thừa vào `ppm.log` (`extensions/host.rs:32`). Dòng `[ExtService] …` (`extensions/mod.rs:114-147`), `[WARN] [ext] …` (`extensions/vscode_api.rs:150-192`, `:546`), không timestamp | Logs window (nguồn `ext` không bao giờ khớp, vì dòng bị gộp) | `ppm logs` hoặc đọc file | Không | Thông báo extension có thể chứa đường dẫn |
| 6a | **Quick tunnel** (cloudflared) | `~/.ppm-rs/cloudflared.log` (`supervisor/tunnel.rs:288`). Hiện không có file | Logs window (nguồn `tunnel`) | `ppm_logs_search source=tunnel` (Assistant). Chat thường đọc file | Không | URL `*.trycloudflare.com` (route `/recent` có che). Token của named tunnel có thể nằm trên command line, nhưng không ghi vào log |
| 6b | **Named tunnel** (login, connector) | `cloudflared.log`, dòng `[named-tunnel]` trong `ppm.log`, trạng thái login trong RAM (`network/named_tunnel.rs:234`) | Settings → Remote Access | Như 6a. Trạng thái login chỉ qua route có token | Không | `cert.pem` nằm trong `Protected` |
| 6c | **Share-host** (địa chỉ review) | `~/.ppm-rs/cloudflared-share.log` (`supervisor/share_host.rs:297`) và dòng `[supervisor] [share-host]` trong `ppm.log` (`supervisor/share_host_gateway.rs:871-924`) | Settings → Remote Access → Review links (chỉ báo lỗi cuối) | Dòng supervisor: `ppm_logs_search`. **`cloudflared-share.log` không nằm trong log store** (`logs/store.rs` chỉ có `ppm.log` và `cloudflared.log`), chỉ đọc được bằng file | Không | URL review |
| 7a | **Supervisor** | `ppm.log`, định dạng đúng `[ts] [LEVEL] [supervisor]` (`supervisor/mod.rs:367`). Dòng "Server started (PID" đánh dấu restart (`logs/index.rs:347`) | Logs window (mốc restart) | `ppm_logs_search`, `ppm logs`, `ppm_status` (`lastRestartLogged`, `assistant/system_tools.rs:281-311`) | Không | Không |
| 7b | **Edge** | `ppm.log`, `eprintln!("[edge] …")` không tiền tố (`supervisor/edge.rs:176-196`) | Logs window (bị gộp) | `ppm logs` hoặc đọc file | Không | Không |
| 8 | **Restart news / run log** | Hàng `server_run_log` (20 lần chạy gần nhất) và `assistant_restart_news` trong bảng settings của `ppm-rs.db` (`assistant/restart_news.rs:22-23`) | Không có UI. Assistant nhận qua một wake turn và shared-context | Chỉ Assistant (wake turn). `ppm_status` cho biết lần restart gần nhất. Chưa kiểm `ppm config get server_run_log` | `ppm-rs.db` nằm trong `Protected` | Không |
| 9 | **Deploy-check** (ngoài ppm-rs) | `<stage>/deploy-check.log`, `$W/rs-deploy.log`, `$W/rs-deploy-result.json`, `~/.local/share/ppm-deploy/rs-auto-retrigger/rs-auto-retrigger.log` (skill `ppm-deploy`, `tools/rs-deploy.ts:11`) | Không. Tin `[Tự động — script deploy …]` gửi vào chat deploy | Đọc file, nếu AI biết đường dẫn `$W` | Không | Có thể có SHA/đường dẫn. Không có token |
| 10 | **Browser / web log** (console, lỗi, chunk, render) | `session-trace.db`, `session_events` với 11 kiểu (`session_trace.rs:37-40`), vào qua `POST /api/trace` | Logs window, nguồn `browser` (`logs/browser.rs`) | `ppm_logs_search source=browser` (Assistant). Chat thường dùng sqlite3 | Như mục 3 | Có redact khi ghi (`redact_secrets`, `session_trace.rs`) |
| 11 | **Notification delivery** | Feed: bảng `notification_feed` trong `ppm-rs.db`, 500 dòng/30 ngày (`notifications/feed.rs:12`). Lỗi gửi: `eprintln!("[notify] …")` vào `ppm.log` (`notifications/dispatcher.rs:87-383`), không tiền tố | Chuông/feed trong UI (`GET /api/notifications/feed`, `notifications/routes.rs:16`) | Không CLI, không tool. Lỗi gửi chỉ qua `ppm logs` hoặc đọc file | Feed cần token. `ppm-rs.db` nằm trong `Protected` | ntfy có `loggable()` để che token. Tiêu đề/nội dung feed có thể chứa nội dung chat |
| 12 | **Memory pulse** | `~/.ppm-rs/memory-pulse/<pid>.json` (`memory_guard/pulse.rs:132`), 11 file, gồm cả file của pid cũ. Dòng `[mem]` trong `ppm.log` (định dạng đúng) | Không có UI riêng. Cảnh báo `memory` qua notification | Assistant: `ppm_memory_report` (đọc `mem-diag.log`, `assistant/system_tools.rs:841`, `ops/memory_diagnostics.rs:924`) và `ppm_logs_search` (`[mem]`). Chat thường: `ppm logs` hoặc đọc file JSON | Không | Không (chỉ số liệu và pid) |
| 13 | **File-index walk** | Không có log. `ppm-walk` là thư viện chạy trong process (`files/index.rs:57,162`). Chỉ trạng thái `truncated` / `tooLarge` trong response `/files/index` | Command palette (cờ truncated) | Không | — | — |
| 14 | **Logs issues** (lỗi được AI phân nhóm) | `~/.ppm-rs/logs-issues.json` | Logs window → Issues | `ppm logs issues [--json]` (cần server) | Không | Đã redact khi phân loại |
| 15 | **sdk-host** (Claude Agent SDK host) | `ppm.log`, `[sdk-host] …` không tiền tố, có stack nhiều dòng | Logs window (bị gộp) | `ppm logs` hoặc đọc file | Không | Stack có đường dẫn home. **Tuyệt đối không in command line của claude** (có MCP token) |

## Chỗ thiếu, xếp theo mức hữu ích cho debug

1. **Phần lớn log của ppm-rs không có tiền tố `[ts] [LEVEL] [tag]`.** 99% dòng `ppm.log` không có thời gian, level hay tag, nên Logs window, `ppm_logs_search` và issues gộp chúng vào record trước.
   - Cách lấp: một hàm log chung (ví dụ `ppm_log!(level, tag, …)`) in đúng định dạng TS, rồi thay các `eprintln!("[tag] …")`. Ưu tiên `schedules/scheduler.rs:386`, `notifications/dispatcher.rs:87-383`, `extensions/mod.rs:114-147`, `extensions/vscode_api.rs:150-192`, `supervisor/edge.rs:176-196`, `assistant/telegram/*`.
   - Đặt hàm cạnh `supervisor/mod.rs:367` (`write_log_line`), vì định dạng ở đó đã đúng. Thêm tạm một nhánh nhận diện `^\[[a-z-]+\] ` ở `logs/index.rs:352`, để dòng cũ thành record mang tag đó.
   - TS: `src/services/logger.ts` đã làm việc này. Đây là phần port còn thiếu.
2. **Log của schedule script / agent không có cửa nào cho chat** (ca #39).
   - Cách lấp: lệnh chỉ đọc `ppm schedule logs <id> [--run <runId>] [--live]`. Lệnh này in `output_truncated` của các lần chạy, và qua server thì in thêm ring live từ `GET /api/schedules/{id}/logs`.
   - Hoặc thêm cờ `--output` cho `ppm schedule runs`. Đăng ký ở `cli/slice_c/schedule.rs:51`, cài ở cạnh `:437`.
   - Ghi thêm ring ra file (ví dụ `schedule-runs/ppm-rs/<id>/log.jsonl`, `schedules/script/log.rs:23`) để khỏi mất khi restart.
   - TS: không có. `schedule-cmd.ts:103` cũng chỉ in trạng thái, ring nằm trong RAM (`script-log.ts`), route `schedules-script.ts:38`.
3. **Chat thường không có tool tìm log.** `ppm_logs_search` chỉ có ở Assistant (`assistant/system-tools.json:18`, `tool_policy.rs:84`), còn `ppm logs` in thô, không redact và không lọc theo nguồn hay thời gian.
   - Cách lấp: đưa đúng `ppm_logs_search` (cùng redact, cùng giới hạn 32 KB) vào `ppm-tabs`: entry ở `tab_tools/tools.json`, dispatch cạnh `tab_tools/mod.rs:63`, gọi lại `assistant/system_tools.rs:596`.
   - Đồng thời cho `ppm logs` thêm `--source/--grep/--since` và mặc định đi qua `redact_secrets` (`cli/logs.rs:449`).
   - TS: chỉ có `assistant-system-logs-tool.ts` cho Assistant. `ppm logs` của TS cũng in thô.
4. **Session trace không có lệnh hay tool đọc.** Đây là nguồn trace đầy đủ nhất: event provider, duyệt, turn stop.
   - Cách lấp: `ppm chat trace <sessionId> [--type …] [--since …] [--limit N]`, gọi `GET /api/trace/sessions/{id}` (`session_trace.rs:44`), có redact `payload_json` và giới hạn chỉ session trong project của caller (như `session_ownership`).
   - Thêm vào `cli/slice_c/chat_*.rs`, và có thể thêm một tool `read_session_trace` ở `ppm-tabs`.
   - TS: không có (chỉ có route `routes/trace.ts` và reader nội bộ `ai-approved-reader.ts`).
5. **Lỗi gửi notification chỉ nằm trong dòng `[notify]` không tiền tố, và feed không có lệnh đọc.**
   - Cách lấp: `ppm notify feed [--limit]` (chỉ đọc `GET /api/notifications/feed`, `notifications/routes.rs:16`). Sửa tiền tố log thì xong cùng mục 1.
   - TS: không có lệnh đọc feed.
6. **Query audit không có lệnh đọc dòng.**
   - Cách lấp: `ppm db history <connection> [--limit] [--status]`, gọi `GET /api/db/connections/{id}/history` (`database/mod.rs:126`), che `params_json` và `result_*`. Thêm ở `cli/slice_c/db/mod.rs`.
   - TS: route `database-query.ts:182` có, CLI không có.
7. **`cloudflared-share.log` không nằm trong log store.**
   - Cách lấp: thêm nó làm stream định dạng cloudflared ở `logs/store.rs:25` (cạnh `cloudflared_log_path`), với tag `share-host`.
   - TS: tương tự (`log-store.ts` không đọc file này; chưa kiểm sâu).
8. **Restart news / run log chỉ Assistant thấy.**
   - Cách lấp: `ppm status --runs` in hàng `server_run_log` (`assistant/restart_news.rs:23`) đã redact, kèm lý do start/stop.
   - TS: không có lệnh tương ứng.
9. **Memory pulse của chat thường.** Không cần tool mới: sau mục 3, chat thường dùng `ppm_logs_search` để thấy dòng `[mem]`. Có thể đưa `ppm_memory_report` ra `ppm-tabs` theo cùng cách. Có một chuyện nhỏ: file pulse của pid cũ không bị dọn (11 file).
10. **Deploy-check nằm ngoài PPM.** Ghi đường dẫn log vào kết quả deploy (`rs-deploy-result.json` đã có) và vào journal là đủ. Không cần tool.
11. **File-index walk không có log.** Ít giá trị. Nếu cần, ghi một dòng `[file-index] walk <project> N entries in X ms (truncated)` ở `files/index.rs:162`. TS cũng không log mỗi lần walk.

Những thứ giữ nguyên: `query-audit.db`, `ppm-rs.db` và `secrets` vẫn nằm trong `Protected`. Mọi cửa đọc mới đi qua route chỉ đọc có redact, không mở file thô.
