# ppm/518 phần 1: kiểm bằng CLI thật trên HIEN-PC (27/12/2026)

## TL;DR
- PPM nháp trên Windows chạy exe cross-build ở dd22d07df (sha256 khớp Mac), PPM_RS_HOME=D:\ppm-wt\ppm518-scratch\rust, cổng 8521, env sạch (bỏ mọi `PPM_*` của chat gọi).
- Claude thật:
  - shell có PPM_CHAT_TOKEN, không có `*_MCP_TOKEN`;
  - file mcp-config tạm bị xoá sau khi CLI khởi động;
  - ppm-tabs và ppm-assistant gọi được;
  - terminal do run_in_terminal mở mang chat token (ảnh chụp).
- Codex thật: lượt hỏng vì đăng nhập Codex mặc định (~/.codex) trên HIEN-PC đã hết hạn. Rollout không chứa token. Env shell Codex để kiểm sau cài (xem dưới).

## Kết quả
| Kiểm | Kết quả | Bằng chứng |
|---|---|---|
| Claude: env shell | Có PPM_CHAT_TOKEN; không biến nào kết thúc `_MCP_TOKEN` | Chat in TÊN biến (probe.py): PPM_AI_CHAT, PPM_CHAT_TOKEN, PPM_INSTANCE_ID, PPM_PROFILE, PPM_RS_CLAUDE_CLI, PPM_RS_CLAUDE_SDK_HOST, PPM_RS_HOME, PPM_RS_PORT |
| Claude: file mcp-config tạm | Thư mục `rust\claude-cli-mcp\cli-*` rỗng sau init; khi CLI thoát thì không còn thư mục nào | CLI Assistant chạy với 2 `--mcp-config`, cả 2 file không còn (`Test-Path` = False) |
| ppm-tabs (Claude) | list_tabs, run_in_terminal và read_terminal gọi được qua MCP | transcript chat `cf27a931…` |
| ppm-assistant | Assistant liệt kê đủ tool `mcp__ppm-assistant__*`, kể cả console_host_off và account_pick; gọi chat_list_sessions thì server trả lời (lỗi kiểm tham số, đúng) | ask.py, chat `2455c6b4…` |
| Terminal do run_in_terminal mở | `PPM_CHAT_TOKEN` có trong shell của terminal: dòng in `R1=YES=R2` | terminal-after-enter.png. Lệnh `cmd /v:on` chỉ in YES/NO, không in giá trị |
| Codex: rollout | 0 "Bearer", 0 "Authorization", 0 "http_headers"; 6 lần "_MCP_TOKEN" đều nằm trong câu lệnh của người kiểm | rollout_peek.py |
| Codex: env shell | CHƯA kiểm: Codex báo "access token could not be refreshed" (đăng nhập mặc định đã hết hạn) | — |
| Assistant: env shell | Không kiểm qua chat được: lệnh shell của Assistant bị từ chối khi không ai duyệt (đúng chính sách) | Đã có unit test của P3 |

Ghi chú: trong phiên Assistant nháp không có `settings_get`, có lẽ do tool settings bị tắt theo setting Assistant trên bản cài mới. Không thuộc phạm vi nhánh này.

## Bước kiểm SAU KHI CÀI phần 1 (QL chọn phương án a)
- Mở một chat Codex thật trên PPM thật, nhờ chat in **TÊN** biến môi trường (không in giá trị).
- Đạt khi có PPM_CHAT_TOKEN và không có biến nào kết thúc `_MCP_TOKEN`.
- Không dùng thư mục tài khoản Codex của PPM thật cho PPM nháp, vì hai tiến trình cùng làm mới token có thể làm PPM thật mất đăng nhập.

## Tiến trình đã chạy và đã dừng (đúng PID)
- Server nháp: PID 106848, dừng bằng `taskkill /PID 106848 /T /F`. Cùng lúc dừng 12 tiến trình con: 2 claude.exe, cmd.exe/conhost.exe của các terminal, powershell.exe.
- Chrome qua Playwright: PID của node 110108, 109776, 95736, mỗi lần tự đóng (exit 0).
- Sau khi dừng: không còn tiến trình nào có `ppm518-scratch` trong dòng lệnh; cổng 8521 trống.

## Script
- Nằm cùng thư mục này: probe.py, ask.py, peek.py, rollout_peek.py, terminal_probe.py, open-chat.mjs, term-check.mjs.
- Các script đọc token của PPM nháp từ DB của chính PPM nháp (giống e2e trong repo) và không in token ra.
